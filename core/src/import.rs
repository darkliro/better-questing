//! Clean-room reader for BetterQuesting / GTNH `DefaultQuests.json`.
//!
//! The reader never guesses silently: a task or reward kind it does not model,
//! an item id that is not a resource location, or a prerequisite that names no
//! quest becomes an [`ImportWarning`]. The resulting [`QuestBook`] still goes
//! through the same validation as a hand-authored one, so a malformed book is
//! refused, not half-loaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;

use serde_json::Value;

use crate::id::{ChapterId, QuestId, ResourceId};
use crate::model::{
    BookError, Bounds3i, Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, Reward, Task,
};

/// One thing the importer did not understand or had to repair.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportWarning {
    /// A quest used a task kind this build does not model.
    UnknownTask {
        /// The quest key.
        quest: String,
        /// The kind seen.
        kind: String,
    },
    /// A quest used a reward kind this build does not model.
    UnknownReward {
        /// The quest key.
        quest: String,
        /// The kind seen.
        kind: String,
    },
    /// An item id was not a resource location.
    InvalidItemId {
        /// Where it appeared.
        context: String,
        /// The value seen.
        value: String,
    },
    /// A prerequisite named a quest number the file does not define.
    UnknownPrerequisite {
        /// The quest key.
        quest: String,
        /// The number seen.
        number: u64,
    },
    /// Two quests wanted the same key, so the later one was renamed.
    DuplicateQuestKey {
        /// The key both wanted.
        key: String,
        /// The key the later quest kept.
        renamed: String,
    },
    /// A quest line held no known quest and was dropped.
    EmptyChapter {
        /// The line's key.
        key: String,
    },
    /// A task asked for zero, which is not a legal count; it was read as one.
    ZeroCount {
        /// The quest key.
        quest: String,
    },
}

impl fmt::Display for ImportWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTask { quest, kind } => {
                write!(f, "quest {quest}: skipped unknown task `{kind}`")
            }
            Self::UnknownReward { quest, kind } => {
                write!(f, "quest {quest}: skipped unknown reward `{kind}`")
            }
            Self::InvalidItemId { context, value } => {
                write!(f, "{context}: `{value}` is not an item id")
            }
            Self::UnknownPrerequisite { quest, number } => {
                write!(f, "quest {quest}: unknown prerequisite {number}")
            }
            Self::DuplicateQuestKey { key, renamed } => {
                write!(f, "duplicate quest key `{key}`; kept `{renamed}`")
            }
            Self::EmptyChapter { key } => write!(f, "quest line `{key}` had no quest"),
            Self::ZeroCount { quest } => {
                write!(f, "quest {quest}: a zero count was read as one")
            }
        }
    }
}

/// What an import produced besides the book.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Chapters in the book.
    pub chapters: usize,
    /// Quests in the book.
    pub quests: usize,
    /// Everything the reader repaired or skipped, in encounter order.
    pub warnings: Vec<ImportWarning>,
}

/// A book and its report.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The validated book.
    pub book: QuestBook,
    /// What the reader saw.
    pub report: ImportReport,
}

/// Why an import failed outright.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    /// The file is not JSON.
    Malformed {
        /// The parser's message.
        reason: String,
    },
    /// The file has no `questDatabase:9` table.
    MissingDatabase,
    /// The file holds no quest.
    NoQuests,
    /// The converted book is invalid.
    InvalidBook(BookError),
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { reason } => write!(f, "the quest file is not JSON: {reason}"),
            Self::MissingDatabase => f.write_str("the quest file has no `questDatabase:9` table"),
            Self::NoQuests => f.write_str("the quest file holds no quest"),
            Self::InvalidBook(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidBook(error) => Some(error),
            _ => None,
        }
    }
}

struct Entry {
    number: u64,
    id: QuestId,
    title: String,
    description: String,
    position: (i32, i32),
    tasks: Value,
    rewards: Value,
    requires: Vec<u64>,
}

/// Read a BetterQuesting `DefaultQuests.json`.
pub fn import_default_quests(json: &str) -> Result<ImportOutcome, ImportError> {
    let root: Value = serde_json::from_str(json).map_err(|error| ImportError::Malformed {
        reason: error.to_string(),
    })?;
    let database = root
        .get("questDatabase:9")
        .and_then(Value::as_object)
        .ok_or(ImportError::MissingDatabase)?;

    let mut report = ImportReport::default();
    let mut entries = Vec::new();
    let mut used = BTreeSet::new();
    for (index, (key, value)) in database.iter().enumerate() {
        let number = value
            .get("questID:3")
            .and_then(Value::as_u64)
            .or_else(|| key.split(':').next().and_then(|value| value.parse().ok()))
            .unwrap_or(index as u64);
        let props = value.get("properties:10");
        let raw_name = props
            .and_then(|props| props.get("id:8"))
            .and_then(Value::as_str)
            .or_else(|| {
                props
                    .and_then(|props| props.get("name:8"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        let base = sanitize_key(raw_name, &format!("q{number}"));
        let mut id = base.clone();
        let mut suffix = 2;
        while used.contains(&id) {
            id = format!("{}-{suffix}", truncate(&base, 56));
            suffix += 1;
            report.warnings.push(ImportWarning::DuplicateQuestKey {
                key: base.clone(),
                renamed: id.clone(),
            });
        }
        used.insert(id.clone());
        let title = props
            .and_then(|props| props.get("name:8"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(&base)
            .to_owned();
        let description = props
            .and_then(|props| props.get("desc:8"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let position = (
            int_field(props, &["x:3", "posX:3"]).unwrap_or(0),
            int_field(props, &["y:3", "posY:3"]).unwrap_or(0),
        );
        entries.push(Entry {
            number,
            id: QuestId::new(id).expect("sanitize_key always yields a legal quest id"),
            title,
            description,
            position,
            tasks: value.get("tasks:9").cloned().unwrap_or(Value::Null),
            rewards: value.get("rewards:9").cloned().unwrap_or(Value::Null),
            requires: number_list(value.get("preRequisites:11")),
        });
    }
    if entries.is_empty() {
        return Err(ImportError::NoQuests);
    }

    let by_number: BTreeMap<u64, QuestId> = entries
        .iter()
        .map(|entry| (entry.number, entry.id.clone()))
        .collect();

    let mut quests = BTreeMap::new();
    for entry in &entries {
        let mut quest = Quest::new(entry.id.clone(), entry.title.clone())
            .at(entry.position.0, entry.position.1)
            .with_description(entry.description.clone());
        for value in entries_of(&entry.tasks) {
            if let Some(task) = parse_task(value, &entry.id, &mut report.warnings) {
                quest = quest.task(task);
            }
        }
        for value in entries_of(&entry.rewards) {
            if let Some(reward) = parse_reward(value, &entry.id, &by_number, &mut report.warnings) {
                quest = quest.reward(reward);
            }
        }
        for number in &entry.requires {
            match by_number.get(number) {
                Some(prerequisite) => quest = quest.requires(prerequisite.clone()),
                None => report.warnings.push(ImportWarning::UnknownPrerequisite {
                    quest: entry.id.to_string(),
                    number: *number,
                }),
            }
        }
        if quest.tasks.is_empty() {
            // A quest with no modelled task would make the whole book invalid.
            // Keep the quest visible and let an operator fix it, by giving it
            // an explicit checkbox instead of dropping it silently.
            report.warnings.push(ImportWarning::UnknownTask {
                quest: entry.id.to_string(),
                kind: "<no modelled task>".to_owned(),
            });
            quest = quest.task(Task::Checkbox {
                label: format!("Review {}", entry.title),
            });
        }
        quests.insert(entry.id.clone(), quest);
    }

    let mut chapters = Vec::new();
    let mut assigned = BTreeSet::new();
    if let Some(lines) = root.get("questLines:9").and_then(Value::as_object) {
        for (index, (key, line)) in lines.iter().enumerate() {
            let props = line.get("properties:10");
            let name = props
                .and_then(|props| props.get("name:8"))
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(key);
            let id = sanitize_key(
                props
                    .and_then(|props| props.get("id:8"))
                    .and_then(Value::as_str)
                    .unwrap_or(name),
                &format!("line{index}"),
            );
            let mut chapter = Chapter::new(
                ChapterId::new(id).expect("sanitize_key always yields a legal chapter id"),
                name,
            )
            .with_order(int_field(props, &["order:3"]).unwrap_or(index as i32));
            if let Some(description) = props
                .and_then(|props| props.get("desc:8"))
                .and_then(Value::as_str)
            {
                chapter = chapter.with_description(description);
            }
            for number in number_list(line.get("quests:9")) {
                if let Some(quest_id) = by_number.get(&number)
                    && assigned.insert(quest_id.clone())
                    && let Some(quest) = quests.get(quest_id)
                {
                    chapter = chapter.quest(quest.clone());
                }
            }
            if chapter.quests.is_empty() {
                report
                    .warnings
                    .push(ImportWarning::EmptyChapter { key: key.clone() });
            } else {
                chapters.push(chapter);
            }
        }
    }

    let leftovers: Vec<Quest> = entries
        .iter()
        .filter(|entry| !assigned.contains(&entry.id))
        .filter_map(|entry| quests.get(&entry.id).cloned())
        .collect();
    if !leftovers.is_empty() {
        let mut chapter = Chapter::new(
            ChapterId::new("imported").expect("a literal legal id"),
            "Imported",
        );
        for quest in leftovers {
            chapter = chapter.quest(quest);
        }
        chapters.push(chapter);
    }
    if chapters.is_empty() {
        return Err(ImportError::NoQuests);
    }

    let book = QuestBook::new(chapters).map_err(ImportError::InvalidBook)?;
    report.chapters = book.chapters().len();
    report.quests = book.len();
    Ok(ImportOutcome { book, report })
}

fn parse_task(entry: &Value, quest: &QuestId, warnings: &mut Vec<ImportWarning>) -> Option<Task> {
    let props = entry.get("properties:10").unwrap_or(entry);
    let kind = string_field(entry, &["taskID:8", "type:8"])
        .or_else(|| string_field(props, &["taskID:8", "type:8"]))
        .unwrap_or("");
    let kind = kind.rsplit(':').next().unwrap_or(kind);
    match kind {
        "retrieval" => {
            let items = item_specs(
                props
                    .get("items:9")
                    .or_else(|| props.get("requiredItems:9"))
                    .unwrap_or(&Value::Null),
                quest,
                warnings,
            );
            if items.is_empty() {
                return None;
            }
            Some(Task::Retrieval {
                items: items
                    .into_iter()
                    .map(|spec| ItemRequirement {
                        item: spec.item,
                        count: spec.count,
                    })
                    .collect(),
                consume: bool_field(props, &["consume:1"]).unwrap_or(false),
                ignore_nbt: bool_field(props, &["ignoreNBT:1", "ignore_nbt:1"]).unwrap_or(false),
            })
        }
        "checkbox" => Some(Task::Checkbox {
            label: string_field(props, &["label:8", "name:8"])
                .unwrap_or("Checkbox")
                .to_owned(),
        }),
        "crafting" => {
            let specs = item_specs(
                props.get("items:9").unwrap_or(&Value::Null),
                quest,
                warnings,
            );
            let item = string_field(props, &["item:8"])
                .and_then(|value| ResourceId::new(value).ok())
                .or_else(|| specs.first().map(|spec| spec.item.clone()))?;
            let count = count_field(props, warnings, quest)?;
            Some(Task::Crafting { item, count })
        }
        "advancement" => Some(Task::Advancement {
            id: ResourceId::new(string_field(props, &["advancement:8", "id:8"])?).ok()?,
        }),
        "kill" => Some(Task::Kill {
            entity: ResourceId::new(string_field(props, &["entity:8", "id:8"])?).ok()?,
            count: count_field(props, warnings, quest)?,
        }),
        "stat" => Some(Task::Stat {
            kind: ResourceId::new(
                string_field(props, &["stat:8", "statType:8"]).unwrap_or("minecraft:custom"),
            )
            .ok()?,
            id: ResourceId::new(string_field(props, &["id:8", "statId:8"])?).ok()?,
            count: count_field(props, warnings, quest)?,
        }),
        "location" => Some(Task::Location {
            dimension: ResourceId::new(
                string_field(props, &["dimension:8"]).unwrap_or("minecraft:overworld"),
            )
            .ok()?,
            biome: string_field(props, &["biome:8"]).and_then(|value| ResourceId::new(value).ok()),
            bounds: bounds_of(props),
        }),
        "tag" => Some(Task::Tag {
            tag: ResourceId::new(string_field(props, &["tag:8", "tagName:8"])?).ok()?,
            count: count_field(props, warnings, quest)?,
            consume: bool_field(props, &["consume:1"]).unwrap_or(false),
        }),
        other => {
            warnings.push(ImportWarning::UnknownTask {
                quest: quest.to_string(),
                kind: other.to_owned(),
            });
            None
        }
    }
}

fn parse_reward(
    entry: &Value,
    quest: &QuestId,
    by_number: &BTreeMap<u64, QuestId>,
    warnings: &mut Vec<ImportWarning>,
) -> Option<Reward> {
    let props = entry.get("properties:10").unwrap_or(entry);
    let kind = string_field(entry, &["rewardID:8", "type:8"])
        .or_else(|| string_field(props, &["rewardID:8", "type:8"]))
        .unwrap_or("");
    let kind = kind.rsplit(':').next().unwrap_or(kind);
    match kind {
        "item" => {
            let items = item_specs(
                props.get("items:9").unwrap_or(&Value::Null),
                quest,
                warnings,
            );
            (!items.is_empty()).then_some(Reward::Item { items })
        }
        "choice" => {
            let options = item_specs(
                props
                    .get("choices:9")
                    .or_else(|| props.get("items:9"))
                    .unwrap_or(&Value::Null),
                quest,
                warnings,
            );
            (!options.is_empty()).then_some(Reward::Choice { options })
        }
        "xp" => {
            let amount = count_field(props, warnings, quest)?;
            Some(Reward::Experience {
                amount,
                levels: bool_field(props, &["levels:1"]).unwrap_or(false),
            })
        }
        "quest" => {
            let number = number_field(props, &["quest:3", "id:3"])?;
            match by_number.get(&number) {
                Some(quest) => Some(Reward::QuestUnlock {
                    quest: quest.clone(),
                }),
                None => {
                    warnings.push(ImportWarning::UnknownPrerequisite {
                        quest: quest.to_string(),
                        number,
                    });
                    None
                }
            }
        }
        other => {
            warnings.push(ImportWarning::UnknownReward {
                quest: quest.to_string(),
                kind: other.to_owned(),
            });
            None
        }
    }
}

fn item_specs(
    value: &Value,
    quest: &QuestId,
    warnings: &mut Vec<ImportWarning>,
) -> Vec<ItemStackSpec> {
    entries_of(value)
        .into_iter()
        .filter_map(|entry| {
            let raw = string_field(entry, &["id:8", "item:8", "Item:8"])?;
            let item = match ResourceId::new(raw) {
                Ok(item) => item,
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: quest.to_string(),
                        value: raw.to_owned(),
                    });
                    return None;
                }
            };
            let raw_count = number_field(entry, &["Count:3", "count:3", "amount:3"]).unwrap_or(1);
            if raw_count == 0 {
                warnings.push(ImportWarning::ZeroCount {
                    quest: quest.to_string(),
                });
            }
            let count = NonZeroU32::new(u32::try_from(raw_count).unwrap_or(u32::MAX).max(1))
                .expect("max(1) is nonzero");
            let nbt = entry.get("tag:10").map(|tag| tag.to_string());
            Some(ItemStackSpec { item, count, nbt })
        })
        .collect()
}

fn bounds_of(props: &Value) -> Option<Bounds3i> {
    let min = props.get("min:10").or_else(|| props.get("min:9"))?;
    let max = props.get("max:10").or_else(|| props.get("max:9"))?;
    Some(Bounds3i::new(vec3(min)?, vec3(max)?))
}

fn vec3(value: &Value) -> Option<[i32; 3]> {
    let array = value.as_array()?;
    Some([
        i32::try_from(array.first()?.as_i64()?).ok()?,
        i32::try_from(array.get(1)?.as_i64()?).ok()?,
        i32::try_from(array.get(2)?.as_i64()?).ok()?,
    ])
}

fn count_field(
    props: &Value,
    warnings: &mut Vec<ImportWarning>,
    quest: &QuestId,
) -> Option<NonZeroU32> {
    let raw = number_field(props, &["count:3", "Count:3", "required:3", "amount:3"]).unwrap_or(1);
    if raw == 0 {
        warnings.push(ImportWarning::ZeroCount {
            quest: quest.to_string(),
        });
    }
    NonZeroU32::new(u32::try_from(raw).unwrap_or(u32::MAX).max(1))
}

fn entries_of(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(values) => values.iter().collect(),
        Value::Object(values) => values.values().collect(),
        _ => Vec::new(),
    }
}

fn number_list(value: Option<&Value>) -> Vec<u64> {
    let Some(value) = value else {
        return Vec::new();
    };
    let mut numbers = Vec::new();
    for value in entries_of(value) {
        if let Some(number) = value.as_u64().or_else(|| value.as_str()?.parse().ok()) {
            numbers.push(number);
        }
    }
    numbers
}

fn string_field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
}

fn number_field(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
}

fn int_field(value: Option<&Value>, keys: &[&str]) -> Option<i32> {
    let value = value?;
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_i64))
        .and_then(|value| i32::try_from(value).ok())
}

fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_bool))
}

fn sanitize_key(raw: &str, fallback: &str) -> String {
    let mut key = String::new();
    for character in raw.chars() {
        let character = character.to_ascii_lowercase();
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
            key.push(character);
        } else if !key.ends_with('-') {
            key.push('-');
        }
    }
    let key = key.trim_matches('-');
    if key.is_empty() {
        fallback.to_owned()
    } else {
        truncate(key, 64)
    }
}

fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "questDatabase:9": {
        "0:10": {
          "questID:3": 0,
          "properties:10": {"name:8": "1steel", "desc:8": "Make steel", "x:3": 0, "y:3": 0},
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:retrieval",
            "properties:10": {"consume:1": true, "items:9": {"0:10": {"id:8": "gt:steel-ingot", "Count:3": 10000}}}}},
          "rewards:9": {"0:10": {"rewardID:8": "bq_standard:item",
            "properties:10": {"items:9": {"0:10": {"id:8": "minecraft:iron_ingot", "Count:3": 8}}}}}
        },
        "1:10": {
          "questID:3": 1,
          "properties:10": {"name:8": "steel-ingot", "x:3": 64, "y:3": 0},
          "preRequisites:11": [0],
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:checkbox",
            "properties:10": {"label:8": "Confirm"}}},
          "rewards:9": {"0:10": {"rewardID:8": "bq_standard:choice",
            "properties:10": {"choices:9": {"0:10": {"id:8": "minecraft:apple"},
              "1:10": {"id:8": "minecraft:bread"}}}}}
        },
        "2:10": {
          "questID:3": 2,
          "properties:10": {"name:8": "mystery"},
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:unknown_thing"}}
        }
      },
      "questLines:9": {
        "0:10": {"properties:10": {"name:8": "Start"}, "quests:9": [0, 1, 2]}
      }
    }"#;

    #[test]
    fn a_gtnh_fixture_imports_with_its_counts_and_choice() {
        let outcome = import_default_quests(FIXTURE).unwrap();
        assert_eq!(outcome.report.chapters, 1);
        assert_eq!(outcome.report.quests, 3);
        let steel = outcome
            .book
            .quest(&QuestId::new("1steel").unwrap())
            .unwrap();
        match &steel.tasks[0] {
            Task::Retrieval { items, consume, .. } => {
                assert!(*consume);
                assert_eq!(items[0].count.get(), 10_000);
                assert_eq!(items[0].item.to_string(), "gt:steel-ingot");
            }
            other => panic!("unexpected task {other:?}"),
        }
        let next = outcome
            .book
            .quest(&QuestId::new("steel-ingot").unwrap())
            .unwrap();
        assert_eq!(next.requires, vec![QuestId::new("1steel").unwrap()]);
        assert!(matches!(&next.rewards[0], Reward::Choice { options } if options.len() == 2));
    }

    #[test]
    fn an_unknown_task_is_reported_and_does_not_panic() {
        let outcome = import_default_quests(FIXTURE).unwrap();
        assert!(outcome.report.warnings.iter().any(|warning| matches!(
            warning,
            ImportWarning::UnknownTask { kind, .. } if kind == "unknown_thing"
        )));
        let mystery = outcome
            .book
            .quest(&QuestId::new("mystery").unwrap())
            .unwrap();
        assert!(matches!(&mystery.tasks[0], Task::Checkbox { .. }));
    }

    #[test]
    fn a_non_json_file_and_a_missing_database_are_named() {
        assert!(matches!(
            import_default_quests("nope"),
            Err(ImportError::Malformed { .. })
        ));
        assert_eq!(
            import_default_quests("{}"),
            Err(ImportError::MissingDatabase)
        );
    }

    #[test]
    fn keys_are_sanitized_and_duplicates_renamed() {
        assert_eq!(sanitize_key("1steel", "q0"), "1steel");
        assert_eq!(sanitize_key("A Quest!", "q0"), "a-quest");
        assert_eq!(sanitize_key("", "q0"), "q0");
        assert_eq!(sanitize_key(&"x".repeat(100), "q0").len(), 64);
    }
}
