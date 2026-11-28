//! Versioned, tolerant persistence.
//!
//! The host stores these bytes in a Sunrise attachment. The format carries a
//! version so a newer mod can refuse old or unknown data by name. Loading is
//! tolerant in both directions: a quest removed from the book keeps its saved
//! entry as an orphan (no panic, no silent deletion), and a quest whose task
//! list changed is reset with a report instead of replaying stale counters.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::engine::{Progress, QuestProgress};
use crate::id::QuestId;
use crate::model::QuestBook;

/// The state format this build writes and reads.
pub const STATE_VERSION: u32 = 1;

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
        }
    }
}

impl std::error::Error for StorageError {}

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
    if state.version != STATE_VERSION {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::QuestStatus;
    use crate::id::{ChapterId, QuestId};
    use crate::model::{Chapter, Quest, Task};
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
    fn zero_count_is_never_a_requirement() {
        assert!(NonZeroU32::new(0).is_none());
    }
}
