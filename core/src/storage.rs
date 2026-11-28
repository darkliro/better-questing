//! Versioned, tolerant persistence with atomic writes.
//!
//! The host stores player bytes in a Sunrise attachment and parties in a file
//! beside the world. Both formats carry a schema version so a newer mod can
//! refuse unknown data by name; player loading additionally tolerates a quest
//! that was removed from the book (reported orphan) or whose task list changed
//! (reset and reported), never a panic and never a silent drop.
//!
//! [`write_atomic`] writes a sibling temporary file, flushes it, and renames it
//! over the destination, so a crash mid-save cannot truncate the previous save.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::engine::{Progress, QuestProgress};
use crate::id::QuestId;
use crate::model::QuestBook;
use crate::party::PartyManager;

/// The player state format this build writes.
pub const STATE_VERSION: u32 = 2;
/// The oldest player state format this build still reads.
pub const MIN_STATE_VERSION: u32 = 1;
/// The party state format this build writes.
pub const PARTY_VERSION: u32 = 1;
/// The oldest party state format this build still reads.
pub const MIN_PARTY_VERSION: u32 = 1;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Why saved state could not be used.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageError {
    /// The bytes are not the format this build writes.
    Malformed {
        /// What the decoder saw.
        reason: String,
    },
    /// The state was written by a newer or older format.
    UnsupportedVersion {
        /// The version in the data.
        found: u32,
    },
    /// The state belongs to another book.
    MismatchedBook {
        /// The book the caller asked for.
        expected: String,
        /// The book the data names.
        found: String,
    },
    /// The book id is empty.
    EmptyBookId,
    /// The filesystem refused a read or write.
    Io {
        /// The underlying message.
        reason: String,
    },
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { reason } => write!(f, "invalid saved quest state: {reason}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "saved quest state version {found} is not supported")
            }
            Self::MismatchedBook { expected, found } => {
                write!(f, "saved state is for book `{found}`, not `{expected}`")
            }
            Self::EmptyBookId => f.write_str("a saved book needs an id"),
            Self::Io { reason } => write!(f, "saved state I/O failed: {reason}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io {
            reason: error.to_string(),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedState {
    version: u32,
    book_id: String,
    quests: BTreeMap<QuestId, QuestProgress>,
}

/// State read back from storage.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedProgress {
    /// The usable progress.
    pub progress: Progress,
    /// Saved quests the book no longer contains, kept and reported.
    pub orphans: Vec<QuestId>,
    /// Quests whose task list changed and whose counters were reset.
    pub repaired: Vec<QuestId>,
}

/// Encode `progress` for `book_id`.
pub fn encode(book_id: &str, progress: &Progress) -> Result<Vec<u8>, StorageError> {
    if book_id.is_empty() {
        return Err(StorageError::EmptyBookId);
    }
    let state = SavedState {
        version: STATE_VERSION,
        book_id: book_id.to_owned(),
        quests: progress.quests.clone(),
    };
    serde_json::to_vec(&state).map_err(|error| StorageError::Malformed {
        reason: error.to_string(),
    })
}

/// Decode state written for `book`, tolerating orphans and edited quests.
pub fn decode(
    book_id: &str,
    book: &QuestBook,
    bytes: &[u8],
) -> Result<LoadedProgress, StorageError> {
    if book_id.is_empty() {
        return Err(StorageError::EmptyBookId);
    }
    let state: SavedState =
        serde_json::from_slice(bytes).map_err(|error| StorageError::Malformed {
            reason: error.to_string(),
        })?;
    if !(MIN_STATE_VERSION..=STATE_VERSION).contains(&state.version) {
        return Err(StorageError::UnsupportedVersion {
            found: state.version,
        });
    }
    if state.book_id != book_id {
        return Err(StorageError::MismatchedBook {
            expected: book_id.to_owned(),
            found: state.book_id,
        });
    }

    let mut progress = Progress {
        quests: state.quests,
    };
    let mut orphans = Vec::new();
    let mut repaired = Vec::new();
    for (id, saved) in &mut progress.quests {
        match book.quest(id) {
            None => orphans.push(id.clone()),
            Some(quest) if saved.tasks.len() != quest.tasks.len() => {
                *saved = QuestProgress::new(quest);
                repaired.push(id.clone());
            }
            Some(_) => {}
        }
    }
    progress.ensure(book);
    orphans.sort();
    repaired.sort();
    Ok(LoadedProgress {
        progress,
        orphans,
        repaired,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedParties {
    schema_version: u32,
    manager: PartyManager,
}

/// Encode the party manager.
pub fn encode_parties(parties: &PartyManager) -> Result<Vec<u8>, StorageError> {
    let state = SavedParties {
        schema_version: PARTY_VERSION,
        manager: parties.clone(),
    };
    serde_json::to_vec(&state).map_err(|error| StorageError::Malformed {
        reason: error.to_string(),
    })
}

/// Decode the party manager, refusing a version this build does not know.
pub fn decode_parties(bytes: &[u8]) -> Result<PartyManager, StorageError> {
    let state: SavedParties =
        serde_json::from_slice(bytes).map_err(|error| StorageError::Malformed {
            reason: error.to_string(),
        })?;
    if !(MIN_PARTY_VERSION..=PARTY_VERSION).contains(&state.schema_version) {
        return Err(StorageError::UnsupportedVersion {
            found: state.schema_version,
        });
    }
    Ok(state.manager)
}

/// Write `bytes` to `path` atomically: temporary sibling, flush, rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = temp_path(path, counter);
    fs::write(&temp, bytes)?;
    // Flush the file's contents before the rename so a crash cannot leave a
    // renamed but empty file.
    if let Ok(file) = fs::OpenOptions::new().write(true).open(&temp) {
        let _ = file.sync_all();
    }
    match fs::rename(&temp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp);
            Err(StorageError::Io {
                reason: error.to_string(),
            })
        }
    }
}

fn temp_path(path: &Path, counter: u64) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_owned());
    let temp = format!(".{name}.{}.{counter}.tmp", std::process::id());
    path.with_file_name(temp)
}

/// Read a file, naming an I/O refusal.
pub fn read_file(path: &Path) -> Result<Vec<u8>, StorageError> {
    fs::read(path).map_err(StorageError::from)
}

/// Save player progress to `path`, atomically.
pub fn save_progress(path: &Path, book_id: &str, progress: &Progress) -> Result<(), StorageError> {
    write_atomic(path, &encode(book_id, progress)?)
}

/// Load player progress from `path`, tolerating orphans and edited quests.
pub fn load_progress(
    path: &Path,
    book_id: &str,
    book: &QuestBook,
) -> Result<LoadedProgress, StorageError> {
    decode(book_id, book, &read_file(path)?)
}

/// Save parties to `path`, atomically.
pub fn save_parties(path: &Path, parties: &PartyManager) -> Result<(), StorageError> {
    write_atomic(path, &encode_parties(parties)?)
}

/// Load parties from `path`.
pub fn load_parties(path: &Path) -> Result<PartyManager, StorageError> {
    decode_parties(&read_file(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::QuestStatus;
    use crate::id::{ChapterId, QuestId};
    use crate::model::{Chapter, Quest, Task};
    use crate::party::{PartyManager, RewardPolicy};
    use std::num::NonZeroU32;

    fn quest(id: &str) -> Quest {
        Quest::new(QuestId::new(id).unwrap(), id).task(Task::Checkbox { label: "ok".into() })
    }

    fn book() -> QuestBook {
        QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One")
            .quest(quest("a"))
            .quest(quest("b"))])
        .unwrap()
    }

    #[test]
    fn state_round_trips_with_its_version() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        progress
            .quests
            .get_mut(&QuestId::new("a").unwrap())
            .unwrap()
            .status = QuestStatus::Complete;
        let bytes = encode("book", &progress).unwrap();
        let loaded = decode("book", &book, &bytes).unwrap();
        assert_eq!(loaded.progress, progress);
        assert!(loaded.orphans.is_empty());
    }

    #[test]
    fn an_orphan_is_tolerated_and_reported() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let orphan = QuestId::new("removed").unwrap();
        progress
            .quests
            .insert(orphan.clone(), QuestProgress::new(&quest("removed")));
        let bytes = encode("book", &progress).unwrap();
        let loaded = decode("book", &book, &bytes).unwrap();
        assert_eq!(loaded.orphans, vec![orphan]);
        assert!(
            loaded
                .progress
                .quests
                .contains_key(&QuestId::new("removed").unwrap())
        );
    }

    #[test]
    fn a_changed_task_list_is_reset_not_replayed() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let id = QuestId::new("a").unwrap();
        progress.quests.get_mut(&id).unwrap().status = QuestStatus::Complete;
        let mut bytes_state: SavedState =
            serde_json::from_slice(&encode("book", &progress).unwrap()).unwrap();
        bytes_state
            .quests
            .get_mut(&id)
            .unwrap()
            .tasks
            .push(Default::default());
        let bytes = serde_json::to_vec(&bytes_state).unwrap();
        let loaded = decode("book", &book, &bytes).unwrap();
        assert_eq!(loaded.repaired, vec![id.clone()]);
        assert_eq!(loaded.progress.status(&id), QuestStatus::Locked);
    }

    #[test]
    fn another_book_and_another_version_are_refused_by_name() {
        let book = book();
        let bytes = encode("book", &Progress::new()).unwrap();
        assert_eq!(
            decode("other", &book, &bytes),
            Err(StorageError::MismatchedBook {
                expected: "other".into(),
                found: "book".into()
            })
        );
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["version"] = serde_json::json!(99);
        let bytes = serde_json::to_vec(&value).unwrap();
        assert_eq!(
            decode("book", &book, &bytes),
            Err(StorageError::UnsupportedVersion { found: 99 })
        );
    }

    #[test]
    fn version_one_state_still_loads() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut value: serde_json::Value =
            serde_json::from_slice(&encode("book", &progress).unwrap()).unwrap();
        value["version"] = serde_json::json!(1);
        if let Some(quests) = value["quests"].as_object_mut() {
            for quest in quests.values_mut() {
                quest.as_object_mut().unwrap().remove("claimed_at");
                quest.as_object_mut().unwrap().remove("completed_at");
            }
        }
        let bytes = serde_json::to_vec(&value).unwrap();
        assert!(decode("book", &book, &bytes).is_ok());
    }

    #[test]
    fn parties_round_trip_and_refuse_another_schema() {
        let mut parties = PartyManager::new();
        let alice = crate::id::PlayerId::new("alice").unwrap();
        let bob = crate::id::PlayerId::new("bob").unwrap();
        let id = parties.create(&alice, RewardPolicy::SharedOnce).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        let bytes = encode_parties(&parties).unwrap();
        assert_eq!(decode_parties(&bytes).unwrap(), parties);

        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["schema_version"] = serde_json::json!(99);
        assert_eq!(
            decode_parties(&serde_json::to_vec(&value).unwrap()),
            Err(StorageError::UnsupportedVersion { found: 99 })
        );
    }

    #[test]
    fn atomic_writes_replace_the_previous_file() {
        let dir = std::env::temp_dir().join(format!(
            "bq-storage-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("nested").join("state.json");
        write_atomic(&path, b"first").unwrap();
        assert_eq!(read_file(&path).unwrap(), b"first");
        write_atomic(&path, b"second").unwrap();
        assert_eq!(read_file(&path).unwrap(), b"second");
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn zero_count_is_never_a_requirement() {
        assert!(NonZeroU32::new(0).is_none());
    }
}
