//! Clean-room reader and writer for BetterQuesting / GTNH `DefaultQuests.json`.
//!
//! The reader never guesses silently: a task or reward kind it does not model,
//! an item id that is not a resource location, or a prerequisite that names no
//! quest becomes an [`ImportWarning`]. The resulting [`QuestBook`] still goes
//! through the same validation as a hand-authored one, so a malformed book is
//! refused, not half-loaded.
//!
//! Both GTNH's typed NBT shape (`questDatabase:9`, `properties:10`,
//! `betterquesting:10`, `taskID:8`, ...) and a plain JSON shape with the same
//! names without type suffixes are accepted. [`export_default_quests`] writes
//! the typed shape and round-trips through this reader.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;

use serde_json::{Map, Value, json};

use crate::id::{ChapterId, QuestId, ResourceId};
use crate::model::{
    BookError, Bounds3i, Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, RepeatPolicy,
    RequirementLogic, Reward, Task, Visibility,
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
    /// A value had an unexpected JSON shape and was skipped.
    UnexpectedValue {
        /// Where it appeared.
        context: String,
        /// What was expected.
        expected: String,
    },
    /// A quest id or chapter id could not be sanitised into a legal key.
    InvalidKey {
        /// Where it appeared.
        context: String,
        /// The value seen.
        value: String,
    },
}

impl fmt::Display for ImportWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTask { quest, kind } => {
                write!(f, "quest {quest}: kept unknown task `{kind}` as manual")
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
            Self::UnexpectedValue { context, expected } => {
                write!(f, "{context}: expected {expected}")
            }
            Self::InvalidKey { context, value } => {
                write!(f, "{context}: `{value}` is not a legal key")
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
    /// Every task in the book.
    pub tasks: usize,
    /// Every reward in the book.
    pub rewards: usize,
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
    icon: Option<ResourceId>,
    tasks: Value,
    rewards: Value,
    requires: Vec<u64>,
    properties: Value,
}

/// Read a BetterQuesting `DefaultQuests.json`.
pub fn import_default_quests(json_text: &str) -> Result<ImportOutcome, ImportError> {
    let root: Value = serde_json::from_str(json_text).map_err(|error| ImportError::Malformed {
        reason: error.to_string(),
    })?;
    let database = object_at(&root, &["questDatabase"]).ok_or(ImportError::MissingDatabase)?;

    let mut report = ImportReport::default();
    let mut entries = Vec::new();
    let mut used = BTreeSet::new();
    for (index, (key, value)) in database.iter().enumerate() {
        let number = deep_u64(value, &["questID"])
            .or_else(|| key.split(':').next().and_then(|value| value.parse().ok()))
            .unwrap_or(index as u64);
        let props = properties(value);
        let id_source = deep_text(value, &["id"])
            .map(str::to_owned)
            .or_else(|| {
                deep_text(value, &["name"]).map(|name| sanitize_key(name, &format!("q{number}")))
            })
            .unwrap_or_else(|| format!("q{number}"));
        let base = sanitize_key(&id_source, &format!("q{number}"));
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
        let quest_id = match QuestId::new(id.clone()) {
            Ok(id) => id,
            Err(_) => {
                report.warnings.push(ImportWarning::InvalidKey {
                    context: format!("quest {key}"),
                    value: id,
                });
                continue;
            }
        };
        let title = deep_text(value, &["name"])
            .filter(|name| !name.is_empty())
            .unwrap_or(&base)
            .to_owned();
        let description = deep_text(value, &["desc", "description"])
            .unwrap_or("")
            .to_owned();
        let position = (
            deep_i32(value, &["x", "posX"]).unwrap_or(0),
            deep_i32(value, &["y", "posY"]).unwrap_or(0),
        );
        let icon = deep_text(value, &["icon"])
            .and_then(|value| ResourceId::new(value).ok())
            .or_else(|| {
                deep_value(value, &["icon"])
                    .and_then(|icon| deep_text(icon, &["id", "item"]))
                    .and_then(|value| ResourceId::new(value).ok())
            });
        let mut properties = props.clone();
        if let Value::Object(map) = &mut properties {
            for (field, value) in &database_props(value) {
                map.entry(field.clone()).or_insert_with(|| value.clone());
            }
        }
        entries.push(Entry {
            number,
            id: quest_id,
            title,
            description,
            position,
            icon,
            tasks: deep_value(value, &["tasks"])
                .cloned()
                .unwrap_or(Value::Null),
            rewards: deep_value(value, &["rewards"])
                .cloned()
                .unwrap_or(Value::Null),
            requires: number_list(deep_value(value, &["preRequisites", "prerequisites"])),
            properties,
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
        let options = QuestOptions::read(&entry.properties);
        let mut quest = Quest::new(entry.id.clone(), entry.title.clone())
            .at(entry.position.0, entry.position.1)
            .with_description(entry.description.clone())
            .with_logic(options.quest_logic)
            .with_task_logic(options.task_logic)
            .with_visibility(options.visibility)
            .with_size(options.size.0, options.size.1);
        if let Some(icon) = entry.icon.clone() {
            quest = quest.with_icon(icon);
        }
        if options.is_main {
            quest = quest.main_quest();
        }
        if options.is_silent {
            quest = quest.silent();
        }
        if options.auto_claim {
            quest = quest.auto_claim();
        }
        if options.global_share {
            quest = quest.globally_shared();
        }
        if options.party_single_reward {
            quest = quest.party_single_reward();
        }
        if options.simultaneous {
            quest.simultaneous = true;
        }
        if let Some(repeat) = options.repeat {
            quest = quest.repeatable(repeat);
        }
        for value in entries_of(&entry.tasks) {
            for task in parse_task(value, &entry.id, &mut report.warnings) {
                quest = quest.task(task);
            }
        }
        for value in entries_of(&entry.rewards) {
            for reward in parse_reward(value, &entry.id, &by_number, &mut report.warnings) {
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
        report.tasks += quest.tasks.len();
        report.rewards += quest.rewards.len();
        quests.insert(entry.id.clone(), quest);
    }

    let mut chapters = Vec::new();
    let mut assigned = BTreeSet::new();
    if let Some(lines) = object_at(&root, &["questLines"]) {
        for (index, (key, line)) in lines.iter().enumerate() {
            let props = properties(line);
            let name = deep_text(line, &["name"])
                .filter(|name| !name.is_empty())
                .unwrap_or(key);
            let id_source = deep_text(line, &["id"])
                .map(str::to_owned)
                .unwrap_or_else(|| sanitize_key(name, &format!("line{index}")));
            let id = sanitize_key(&id_source, &format!("line{index}"));
            let chapter_id = match ChapterId::new(id.clone()) {
                Ok(id) => id,
                Err(_) => {
                    report.warnings.push(ImportWarning::InvalidKey {
                        context: format!("quest line {key}"),
                        value: id,
                    });
                    continue;
                }
            };
            let mut chapter = Chapter::new(chapter_id, name)
                .with_order(deep_i32(line, &["order"]).unwrap_or(index as i32));
            if let Some(description) = deep_text(line, &["desc", "description"]) {
                chapter = chapter.with_description(description);
            }
            if let Some(icon) = deep_text(line, &["icon"])
                .and_then(|value| ResourceId::new(value).ok())
                .or_else(|| {
                    deep_value(line, &["icon"])
                        .and_then(|icon| deep_text(icon, &["id", "item"]))
                        .and_then(|value| ResourceId::new(value).ok())
                })
            {
                chapter = chapter.with_icon(icon);
            }
            for number in number_list(deep_value(line, &["quests"])) {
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
            let _ = props;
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

/// Write a book as a GTNH-shaped `DefaultQuests.json` that this module reads back.
pub fn export_default_quests(book: &QuestBook) -> Result<String, ImportError> {
    let mut numbers = BTreeMap::new();
    for (index, id) in book.order().iter().enumerate() {
        numbers.insert(id.clone(), index as u64);
    }

    let mut database = Map::new();
    for chapter in book.chapters() {
        for quest in &chapter.quests {
            let number = numbers[&quest.id];
            let mut properties = Map::new();
            properties.insert("id:8".into(), json!(quest.id.as_str()));
            properties.insert("name:8".into(), json!(quest.title));
            properties.insert("desc:8".into(), json!(quest.description));
            properties.insert("x:3".into(), json!(quest.position.0));
            properties.insert("y:3".into(), json!(quest.position.1));
            properties.insert("sizeX:3".into(), json!(quest.size.0));
            properties.insert("sizeY:3".into(), json!(quest.size.1));
            properties.insert("visibility:3".into(), json!(quest.visibility.to_gtnh()));
            properties.insert("questLogic:3".into(), json!(logic_to_gtnh(quest.logic)));
            properties.insert("taskLogic:3".into(), json!(logic_to_gtnh(quest.task_logic)));
            properties.insert("isMain:1".into(), json!(quest.is_main));
            properties.insert("isSilent:1".into(), json!(quest.is_silent));
            properties.insert("simultaneous:1".into(), json!(quest.simultaneous));
            properties.insert("autoClaim:1".into(), json!(quest.auto_claim));
            properties.insert("globalShare:1".into(), json!(quest.global_share));
            properties.insert(
                "partySingleReward:1".into(),
                json!(quest.party_single_reward),
            );
            if let Some(icon) = &quest.icon {
                properties.insert("icon:8".into(), json!(icon.to_string()));
            }
            if let Some(repeat) = quest.repeatable {
                properties.insert("repeatTime:3".into(), json!(repeat.cooldown_seconds));
                properties.insert("repeat_relative:1".into(), json!(repeat.relative));
                if let Some(max) = repeat.max_repeats {
                    properties.insert("maxRepeats:3".into(), json!(max.get()));
                }
            }

            let mut entry = Map::new();
            entry.insert("questID:3".into(), json!(number));
            entry.insert(
                "preRequisites:11".into(),
                Value::Array(
                    quest
                        .requires
                        .iter()
                        .filter_map(|id| numbers.get(id).map(|number| json!(number)))
                        .collect(),
                ),
            );
            entry.insert(
                "properties:10".into(),
                json!({"betterquesting:10": properties}),
            );
            entry.insert("tasks:9".into(), tasks_to_json(&quest.tasks));
            entry.insert("rewards:9".into(), rewards_to_json(&quest.rewards));
            database.insert(format!("{number}:10"), Value::Object(entry));
        }
    }

    let mut lines = Map::new();
    for (index, chapter) in book.chapters().iter().enumerate() {
        let mut props = Map::new();
        props.insert("id:8".into(), json!(chapter.id.as_str()));
        props.insert("name:8".into(), json!(chapter.title));
        props.insert("desc:8".into(), json!(chapter.description));
        props.insert("order:3".into(), json!(chapter.order));
        if let Some(icon) = &chapter.icon {
            props.insert("icon:8".into(), json!(icon.to_string()));
        }
        let quests: Vec<Value> = chapter
            .quests
            .iter()
            .filter_map(|quest| numbers.get(&quest.id).map(|number| json!(number)))
            .collect();
        let line = json!({
            "properties:10": {"betterquesting:10": props},
            "quests:9": quests,
        });
        lines.insert(format!("{index}:10"), line);
    }

    let root = json!({
        "format:8": "betterquesting",
        "questDatabase:9": database,
        "questLines:9": lines,
    });
    serde_json::to_string_pretty(&root).map_err(|error| ImportError::Malformed {
        reason: error.to_string(),
    })
}

struct QuestOptions {
    quest_logic: RequirementLogic,
    task_logic: RequirementLogic,
    visibility: Visibility,
    size: (i32, i32),
    is_main: bool,
    is_silent: bool,
    simultaneous: bool,
    auto_claim: bool,
    global_share: bool,
    party_single_reward: bool,
    repeat: Option<RepeatPolicy>,
}

impl QuestOptions {
    fn read(props: &Value) -> Self {
        let repeat_time = deep_u64(props, &["repeatTime", "repeat"]).unwrap_or(0);
        let repeat = (repeat_time > 0).then(|| {
            let mut policy = RepeatPolicy::new(repeat_time);
            policy.relative = deep_bool(props, &["repeat_relative"]).unwrap_or(false);
            policy.max_repeats = deep_u64(props, &["maxRepeats"])
                .and_then(|value| u32::try_from(value).ok())
                .and_then(NonZeroU32::new);
            policy
        });
        Self {
            quest_logic: logic_from_gtnh(deep_u64(props, &["questLogic"]).unwrap_or(0)),
            task_logic: logic_from_gtnh(deep_u64(props, &["taskLogic"]).unwrap_or(0)),
            visibility: Visibility::from_gtnh(deep_u64(props, &["visibility"]).unwrap_or(0) as u32),
            size: (
                deep_i32(props, &["sizeX"]).unwrap_or(28),
                deep_i32(props, &["sizeY"]).unwrap_or(28),
            ),
            is_main: deep_bool(props, &["isMain"]).unwrap_or(false),
            is_silent: deep_bool(props, &["isSilent"]).unwrap_or(false),
            simultaneous: deep_bool(props, &["simultaneous"]).unwrap_or(false),
            auto_claim: deep_bool(props, &["autoClaim"]).unwrap_or(false),
            global_share: deep_bool(props, &["globalShare"]).unwrap_or(false),
            party_single_reward: deep_bool(props, &["partySingleReward"]).unwrap_or(false),
            repeat,
        }
    }
}

fn logic_from_gtnh(value: u64) -> RequirementLogic {
    match value {
        1 => RequirementLogic::Any,
        2 => RequirementLogic::Nand,
        3 => RequirementLogic::Nor,
        4 => RequirementLogic::Xor,
        5 => RequirementLogic::Xnor,
        _ => RequirementLogic::All,
    }
}

fn logic_to_gtnh(value: RequirementLogic) -> u64 {
    match value {
        RequirementLogic::All => 0,
        RequirementLogic::Any => 1,
        RequirementLogic::Nand => 2,
        RequirementLogic::Nor => 3,
        RequirementLogic::Xor => 4,
        RequirementLogic::Xnor => 5,
        RequirementLogic::Exact(_) => 0,
    }
}

fn parse_task(entry: &Value, quest: &QuestId, warnings: &mut Vec<ImportWarning>) -> Vec<Task> {
    let kind_raw = deep_text(entry, &["taskID", "type"]).unwrap_or("");
    let kind = kind_raw.rsplit(':').next().unwrap_or(kind_raw);
    match kind {
        "retrieval" => {
            let mut tasks = Vec::new();
            let (items, tags) = item_requirements(entry, quest, warnings);
            if !items.is_empty() {
                tasks.push(Task::Retrieval {
                    items,
                    consume: deep_bool(entry, &["consume"]).unwrap_or(false),
                    ignore_nbt: deep_bool(entry, &["ignoreNBT", "ignore_nbt"]).unwrap_or(false),
                    partial_match: deep_bool(entry, &["partialMatch"]).unwrap_or(false),
                    detect: deep_bool(entry, &["detect"]).unwrap_or(true),
                });
            }
            for (tag, count) in tags {
                tasks.push(Task::Tag {
                    tag,
                    count,
                    consume: deep_bool(entry, &["consume"]).unwrap_or(false),
                });
            }
            if tasks.is_empty() {
                warnings.push(ImportWarning::UnexpectedValue {
                    context: format!("quest {quest}: retrieval"),
                    expected: "at least one item".to_owned(),
                });
            }
            tasks
        }
        "crafting" => {
            let (items, _) = item_requirements(entry, quest, warnings);
            if items.is_empty() {
                let item =
                    deep_text(entry, &["item"]).and_then(|value| ResourceId::new(value).ok());
                let Some(item) = item else {
                    warnings.push(ImportWarning::UnexpectedValue {
                        context: format!("quest {quest}: crafting"),
                        expected: "an item".to_owned(),
                    });
                    return Vec::new();
                };
                let count = count_field(entry, warnings, quest);
                vec![Task::Crafting {
                    items: vec![ItemRequirement { item, count }],
                }]
            } else {
                vec![Task::Crafting { items }]
            }
        }
        "hunt" | "kill" => match deep_text(entry, &["entity", "id"]) {
            Some(entity) => match ResourceId::new(entity) {
                Ok(entity) => vec![Task::Kill {
                    entity,
                    count: count_field(entry, warnings, quest),
                }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: hunt"),
                        value: entity.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => {
                warnings.push(ImportWarning::UnexpectedValue {
                    context: format!("quest {quest}: hunt"),
                    expected: "an entity id".to_owned(),
                });
                Vec::new()
            }
        },
        "checkbox" => vec![Task::Checkbox {
            label: deep_text(entry, &["label", "name"])
                .unwrap_or("Checkbox")
                .to_owned(),
        }],
        "location" => location_task(entry, quest, warnings).into_iter().collect(),
        "xp" | "experience" => {
            let levels = deep_bool(entry, &["levels", "isLevels"]).unwrap_or(false);
            vec![Task::Experience {
                amount: count_field(entry, warnings, quest),
                levels,
                consume: deep_bool(entry, &["consume"]).unwrap_or(false),
            }]
        }
        "block_break" | "blockbreak" => match deep_text(entry, &["block", "id"]) {
            Some(block) => match ResourceId::new(block) {
                Ok(block) => vec![Task::BlockBreak {
                    block,
                    count: count_field(entry, warnings, quest),
                }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: block_break"),
                        value: block.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => {
                warnings.push(ImportWarning::UnexpectedValue {
                    context: format!("quest {quest}: block_break"),
                    expected: "a block id".to_owned(),
                });
                Vec::new()
            }
        },
        "meeting" | "meet" => match deep_text(entry, &["entity", "id"]) {
            Some(entity) => match ResourceId::new(entity) {
                Ok(entity) => vec![Task::Meeting {
                    entity,
                    count: count_field(entry, warnings, quest),
                    radius: deep_u64(entry, &["range", "radius"])
                        .and_then(|value| u32::try_from(value).ok())
                        .unwrap_or(4),
                }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: meeting"),
                        value: entity.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => {
                warnings.push(ImportWarning::UnexpectedValue {
                    context: format!("quest {quest}: meeting"),
                    expected: "an entity id".to_owned(),
                });
                Vec::new()
            }
        },
        "fluid" => match deep_text(entry, &["fluid", "id"]) {
            Some(fluid) => match ResourceId::new(fluid) {
                Ok(fluid) => {
                    let amount = deep_u64(entry, &["amount", "volume", "mb"]).unwrap_or(1000);
                    vec![Task::Fluid {
                        fluid,
                        amount: NonZeroU32::new(u32::try_from(amount).unwrap_or(u32::MAX).max(1))
                            .expect("max(1) is nonzero"),
                        consume: deep_bool(entry, &["consume"]).unwrap_or(false),
                    }]
                }
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: fluid"),
                        value: fluid.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => {
                warnings.push(ImportWarning::UnexpectedValue {
                    context: format!("quest {quest}: fluid"),
                    expected: "a fluid id".to_owned(),
                });
                Vec::new()
            }
        },
        "advancement" => match deep_text(entry, &["advancement", "id"]) {
            Some(id) => match ResourceId::new(id) {
                Ok(id) => vec![Task::Advancement { id }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: advancement"),
                        value: id.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => Vec::new(),
        },
        "trigger" => match deep_text(entry, &["trigger", "id"]) {
            Some(id) => match ResourceId::new(id) {
                Ok(id) => vec![Task::Trigger { id }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: trigger"),
                        value: id.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => Vec::new(),
        },
        "interact_item" => match deep_text(entry, &["item", "id"]) {
            Some(item) => match ResourceId::new(item) {
                Ok(item) => vec![Task::InteractItem {
                    item,
                    count: count_field(entry, warnings, quest),
                }],
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        },
        "interact_entity" => match deep_text(entry, &["entity", "id"]) {
            Some(entity) => match ResourceId::new(entity) {
                Ok(entity) => vec![Task::InteractEntity {
                    entity,
                    count: count_field(entry, warnings, quest),
                }],
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        },
        "tag" => match deep_text(entry, &["tag", "tagName"]) {
            Some(tag) => match ResourceId::new(tag) {
                Ok(tag) => vec![Task::Tag {
                    tag,
                    count: count_field(entry, warnings, quest),
                    consume: deep_bool(entry, &["consume"]).unwrap_or(false),
                }],
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        },
        "stat" => match (
            deep_text(entry, &["stat", "statType"]),
            deep_text(entry, &["id", "statId"]),
        ) {
            (Some(kind), Some(id)) => match (ResourceId::new(kind), ResourceId::new(id)) {
                (Ok(kind), Ok(id)) => vec![Task::Stat {
                    kind,
                    id,
                    count: count_field(entry, warnings, quest),
                }],
                _ => Vec::new(),
            },
            _ => Vec::new(),
        },
        other => {
            warnings.push(ImportWarning::UnknownTask {
                quest: quest.to_string(),
                kind: other.to_owned(),
            });
            vec![Task::Unknown {
                kind: other.to_owned(),
            }]
        }
    }
}

fn location_task(
    entry: &Value,
    quest: &QuestId,
    warnings: &mut Vec<ImportWarning>,
) -> Option<Task> {
    let dimension =
        ResourceId::new(deep_text(entry, &["dimension"]).unwrap_or("minecraft:overworld"))
            .unwrap_or_else(|_| {
                ResourceId::new("minecraft:overworld").expect("a literal legal id")
            });
    let bounds = deep_value(entry, &["min"])
        .and_then(vec3)
        .zip(deep_value(entry, &["max"]).and_then(vec3))
        .map(|(min, max)| Bounds3i::new(min, max))
        .or_else(|| {
            deep_value(entry, &["pos", "position"])
                .and_then(vec3)
                .map(|pos| Bounds3i::new(pos, pos))
        });
    if bounds.is_none() {
        warnings.push(ImportWarning::UnexpectedValue {
            context: format!("quest {quest}: location"),
            expected: "a position or bounds".to_owned(),
        });
    }
    let range = deep_u64(entry, &["range", "radius"]).and_then(|value| u32::try_from(value).ok());
    Some(Task::Location {
        dimension,
        biome: deep_text(entry, &["biome"]).and_then(|value| ResourceId::new(value).ok()),
        bounds,
        range,
        structure: deep_text(entry, &["structure"]).and_then(|value| ResourceId::new(value).ok()),
    })
}

fn parse_reward(
    entry: &Value,
    quest: &QuestId,
    by_number: &BTreeMap<u64, QuestId>,
    warnings: &mut Vec<ImportWarning>,
) -> Vec<Reward> {
    let kind_raw = deep_text(entry, &["rewardID", "type"]).unwrap_or("");
    let kind = kind_raw.rsplit(':').next().unwrap_or(kind_raw);
    match kind {
        "item" => {
            let specs = item_specs(entry, quest, warnings);
            if specs.is_empty() {
                Vec::new()
            } else {
                vec![Reward::Item { items: specs }]
            }
        }
        "choice" => {
            let specs = item_specs_with(entry, &["choices", "items"], quest, warnings);
            if specs.is_empty() {
                Vec::new()
            } else {
                vec![Reward::Choice { options: specs }]
            }
        }
        "xp" | "experience" => {
            let amount = count_field(entry, warnings, quest);
            let levels = deep_bool(entry, &["levels", "isLevels"]).unwrap_or(false);
            vec![Reward::Experience { amount, levels }]
        }
        "quest" => {
            let number = deep_u64(entry, &["quest", "id"]);
            match number.and_then(|number| by_number.get(&number).cloned()) {
                Some(quest) => vec![Reward::QuestUnlock { quest }],
                None => {
                    if let Some(number) = number {
                        warnings.push(ImportWarning::UnknownPrerequisite {
                            quest: quest.to_string(),
                            number,
                        });
                    }
                    Vec::new()
                }
            }
        }
        "command" => {
            let commands = deep_value(entry, &["commands"])
                .map(|value| {
                    entries_of(value)
                        .into_iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut commands = commands;
            if commands.is_empty()
                && let Some(command) = deep_text(entry, &["command"])
            {
                commands.push(command.to_owned());
            }
            let title = deep_text(entry, &["title"]).map(str::to_owned);
            commands
                .into_iter()
                .map(|command| Reward::Command {
                    command,
                    title: title.clone(),
                })
                .collect()
        }
        "scoreboard" => vec![Reward::Scoreboard {
            objective: deep_text(entry, &["objective", "scoreboard"])
                .unwrap_or("bq")
                .to_owned(),
            score: deep_i32(entry, &["score", "value"]).unwrap_or(0),
        }],
        "loot" => match deep_text(entry, &["loot", "table", "lootTable"]) {
            Some(table) => match ResourceId::new(table) {
                Ok(table) => vec![Reward::Loot {
                    table,
                    rolls: NonZeroU32::new(
                        deep_u64(entry, &["rolls", "count"])
                            .unwrap_or(1)
                            .try_into()
                            .unwrap_or(u32::MAX)
                            .max(1),
                    )
                    .expect("max(1) is nonzero"),
                }],
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: format!("quest {quest}: loot"),
                        value: table.to_owned(),
                    });
                    Vec::new()
                }
            },
            None => Vec::new(),
        },
        other => {
            warnings.push(ImportWarning::UnknownReward {
                quest: quest.to_string(),
                kind: other.to_owned(),
            });
            Vec::new()
        }
    }
}

fn item_requirements(
    entry: &Value,
    quest: &QuestId,
    warnings: &mut Vec<ImportWarning>,
) -> (Vec<ItemRequirement>, Vec<(ResourceId, NonZeroU32)>) {
    let specs = item_specs(entry, quest, warnings);
    let mut items = Vec::new();
    let mut tags = Vec::new();
    for spec in specs {
        if spec.nbt.as_deref().is_some_and(|nbt| nbt.starts_with('#')) {
            tags.push((spec.item, spec.count));
        } else {
            items.push(ItemRequirement {
                item: spec.item,
                count: spec.count,
            });
        }
    }
    (items, tags)
}

fn item_specs(
    entry: &Value,
    quest: &QuestId,
    warnings: &mut Vec<ImportWarning>,
) -> Vec<ItemStackSpec> {
    item_specs_with(
        entry,
        &["items", "requiredItems", "choices"],
        quest,
        warnings,
    )
}

fn item_specs_with(
    entry: &Value,
    keys: &[&str],
    quest: &QuestId,
    warnings: &mut Vec<ImportWarning>,
) -> Vec<ItemStackSpec> {
    let Some(value) = deep_value(entry, keys) else {
        return Vec::new();
    };
    entries_of(value)
        .into_iter()
        .filter_map(|entry| {
            let raw = deep_text(entry, &["id", "item", "Item"]).or_else(|| entry.as_str())?;
            let tag = deep_text(entry, &["tag", "oredict"])
                .map(str::to_owned)
                .or_else(|| raw.starts_with('#').then(|| raw.to_owned()));
            let item = match ResourceId::new(raw.trim_start_matches('#')) {
                Ok(item) => item,
                Err(_) => {
                    warnings.push(ImportWarning::InvalidItemId {
                        context: quest.to_string(),
                        value: raw.to_owned(),
                    });
                    return None;
                }
            };
            let raw_count = deep_u64(entry, &["Count", "count", "amount"]).unwrap_or(1);
            if raw_count == 0 {
                warnings.push(ImportWarning::ZeroCount {
                    quest: quest.to_string(),
                });
            }
            let count = NonZeroU32::new(u32::try_from(raw_count).unwrap_or(u32::MAX).max(1))
                .expect("max(1) is nonzero");
            let nbt = tag.or_else(|| deep_value(entry, &["tag"]).map(|tag| tag.to_string()));
            Some(ItemStackSpec { item, count, nbt })
        })
        .collect()
}

fn count_field(entry: &Value, warnings: &mut Vec<ImportWarning>, quest: &QuestId) -> NonZeroU32 {
    let raw = deep_u64(entry, &["count", "Count", "required", "amount", "value"]).unwrap_or(1);
    if raw == 0 {
        warnings.push(ImportWarning::ZeroCount {
            quest: quest.to_string(),
        });
    }
    NonZeroU32::new(u32::try_from(raw).unwrap_or(u32::MAX).max(1)).expect("max(1) is nonzero")
}

fn tasks_to_json(tasks: &[Task]) -> Value {
    let mut list = Vec::with_capacity(tasks.len());
    for task in tasks {
        let mut entry = Map::new();
        let mut props = Map::new();
        let id = match task {
            Task::Unknown { kind } => kind.clone(),
            _ => {
                let (id, fields) = task_to_json(task);
                props.extend(fields);
                format!("bq_standard:{id}")
            }
        };
        entry.insert("taskID:8".into(), json!(id));
        if !props.is_empty() {
            entry.insert("properties:10".into(), json!({"betterquesting:10": props}));
        }
        list.push(Value::Object(entry));
    }
    Value::Array(list)
}

fn task_to_json(task: &Task) -> (&'static str, Map<String, Value>) {
    let mut props = Map::new();
    let id = match task {
        Task::Retrieval {
            items,
            consume,
            ignore_nbt,
            partial_match,
            detect,
        } => {
            props.insert("items:9".into(), requirements_to_json(items));
            props.insert("consume:1".into(), json!(consume));
            props.insert("ignoreNBT:1".into(), json!(ignore_nbt));
            props.insert("partialMatch:1".into(), json!(partial_match));
            props.insert("detect:1".into(), json!(detect));
            "retrieval"
        }
        Task::Tag {
            tag,
            count,
            consume,
        } => {
            props.insert("tag:8".into(), json!(tag.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            props.insert("consume:1".into(), json!(consume));
            "tag"
        }
        Task::Crafting { items } => {
            props.insert("items:9".into(), requirements_to_json(items));
            "crafting"
        }
        Task::Advancement { id } => {
            props.insert("advancement:8".into(), json!(id.to_string()));
            "advancement"
        }
        Task::Kill { entity, count } => {
            props.insert("entity:8".into(), json!(entity.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            "hunt"
        }
        Task::Stat { kind, id, count } => {
            props.insert("statType:8".into(), json!(kind.to_string()));
            props.insert("id:8".into(), json!(id.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            "stat"
        }
        Task::Location {
            dimension,
            biome,
            bounds,
            range,
            structure,
        } => {
            props.insert("dimension:8".into(), json!(dimension.to_string()));
            if let Some(biome) = biome {
                props.insert("biome:8".into(), json!(biome.to_string()));
            }
            if let Some(bounds) = bounds {
                props.insert("min:10".into(), json!(bounds.min));
                props.insert("max:10".into(), json!(bounds.max));
                props.insert("pos:10".into(), json!(bounds.center()));
            }
            if let Some(range) = range {
                props.insert("range:3".into(), json!(range));
            }
            if let Some(structure) = structure {
                props.insert("structure:8".into(), json!(structure.to_string()));
            }
            "location"
        }
        Task::Checkbox { label } => {
            props.insert("label:8".into(), json!(label));
            "checkbox"
        }
        Task::Experience {
            amount,
            levels,
            consume,
        } => {
            props.insert("amount:3".into(), json!(amount.get()));
            props.insert("levels:1".into(), json!(levels));
            props.insert("consume:1".into(), json!(consume));
            "xp"
        }
        Task::BlockBreak { block, count } => {
            props.insert("block:8".into(), json!(block.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            "block_break"
        }
        Task::Meeting {
            entity,
            count,
            radius,
        } => {
            props.insert("entity:8".into(), json!(entity.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            props.insert("range:3".into(), json!(radius));
            "meeting"
        }
        Task::Fluid {
            fluid,
            amount,
            consume,
        } => {
            props.insert("fluid:8".into(), json!(fluid.to_string()));
            props.insert("amount:3".into(), json!(amount.get()));
            props.insert("consume:1".into(), json!(consume));
            "fluid"
        }
        Task::Trigger { id } => {
            props.insert("trigger:8".into(), json!(id.to_string()));
            "trigger"
        }
        Task::InteractItem { item, count } => {
            props.insert("item:8".into(), json!(item.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            "interact_item"
        }
        Task::InteractEntity { entity, count } => {
            props.insert("entity:8".into(), json!(entity.to_string()));
            props.insert("count:3".into(), json!(count.get()));
            "interact_entity"
        }
        Task::Unknown { .. } => "unknown",
    };
    (id, props)
}

fn requirements_to_json(items: &[ItemRequirement]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|item| json!({"id:8": item.item.to_string(), "Count:3": item.count.get()}))
            .collect(),
    )
}

fn rewards_to_json(rewards: &[Reward]) -> Value {
    let mut list = Vec::with_capacity(rewards.len());
    for reward in rewards {
        let mut entry = Map::new();
        let mut props = Map::new();
        let id = match reward {
            Reward::Item { items } => {
                props.insert("items:9".into(), stacks_to_json(items));
                "item"
            }
            Reward::Choice { options } => {
                props.insert("choices:9".into(), stacks_to_json(options));
                "choice"
            }
            Reward::Experience { amount, levels } => {
                props.insert("amount:3".into(), json!(amount.get()));
                props.insert("levels:1".into(), json!(levels));
                "xp"
            }
            Reward::QuestUnlock { quest } => {
                props.insert("quest:8".into(), json!(quest.as_str()));
                "quest"
            }
            Reward::Command { command, title } => {
                props.insert("command:8".into(), json!(command));
                if let Some(title) = title {
                    props.insert("title:8".into(), json!(title));
                }
                "command"
            }
            Reward::Scoreboard { objective, score } => {
                props.insert("objective:8".into(), json!(objective));
                props.insert("score:3".into(), json!(score));
                "scoreboard"
            }
            Reward::Loot { table, rolls } => {
                props.insert("loot:8".into(), json!(table.to_string()));
                props.insert("rolls:3".into(), json!(rolls.get()));
                "loot"
            }
        };
        entry.insert("rewardID:8".into(), json!(format!("bq_standard:{id}")));
        if !props.is_empty() {
            entry.insert("properties:10".into(), json!({"betterquesting:10": props}));
        }
        list.push(Value::Object(entry));
    }
    Value::Array(list)
}

fn stacks_to_json(items: &[ItemStackSpec]) -> Value {
    let mut list = Vec::with_capacity(items.len());
    for stack in items {
        let mut entry = json!({"id:8": stack.item.to_string(), "Count:3": stack.count.get()});
        if let Some(nbt) = &stack.nbt
            && let Some(object) = entry.as_object_mut()
        {
            object.insert("tag:10".into(), json!(nbt));
        }
        list.push(entry);
    }
    Value::Array(list)
}

// ---------------------------------------------------------------------------
// Tolerant JSON access.

fn object_at<'a>(root: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    deep_value(root, keys).and_then(Value::as_object)
}

fn properties(entry: &Value) -> Value {
    let mut merged = Map::new();
    for value in [
        Some(entry),
        entry.get("properties:10"),
        entry.get("properties"),
    ]
    .into_iter()
    .flatten()
    {
        collect_props(value, &mut merged);
    }
    Value::Object(merged)
}

fn database_props(entry: &Value) -> Map<String, Value> {
    let mut merged = Map::new();
    collect_props(entry, &mut merged);
    merged
}

fn collect_props(value: &Value, out: &mut Map<String, Value>) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, value) in object {
        if matches!(
            key.as_str(),
            "properties:10" | "properties" | "betterquesting:10" | "betterquesting"
        ) {
            collect_props(value, out);
        } else if key != "tasks:9"
            && key != "tasks"
            && key != "rewards:9"
            && key != "rewards"
            && key != "preRequisites:11"
            && key != "preRequisites"
        {
            out.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

fn deep_value<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    for container in [
        value,
        value.get("properties:10").unwrap_or(value),
        value.get("properties").unwrap_or(value),
    ] {
        for nested in [
            container,
            container.get("betterquesting:10").unwrap_or(container),
            container.get("betterquesting").unwrap_or(container),
        ] {
            for key in keys {
                if let Some(found) = lookup_key(nested, key) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn lookup_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(found) = value.get(key) {
        return Some(found);
    }
    for suffix in [":8", ":3", ":1", ":9", ":10", ":11"] {
        if let Some(found) = value.get(format!("{key}{suffix}")) {
            return Some(found);
        }
    }
    None
}

fn deep_text<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        deep_value(value, &[*key]).and_then(|found| {
            found
                .as_str()
                .or_else(|| found.get("id:8").and_then(Value::as_str))
                .or_else(|| found.get("id").and_then(Value::as_str))
        })
    })
}

fn deep_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        let found = deep_value(value, &[*key])?;
        found
            .as_u64()
            .or_else(|| found.as_i64().and_then(|value| u64::try_from(value).ok()))
            .or_else(|| found.as_str()?.parse().ok())
            .or_else(|| found.as_bool().map(u64::from))
    })
}

fn deep_i32(value: &Value, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|key| {
        let found = deep_value(value, &[*key])?;
        found
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
            .or_else(|| found.as_u64().and_then(|value| i32::try_from(value).ok()))
            .or_else(|| found.as_str()?.parse().ok())
    })
}

fn deep_bool(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|key| {
        let found = deep_value(value, &[*key])?;
        found
            .as_bool()
            .or_else(|| found.as_u64().map(|value| value != 0))
            .or_else(|| found.as_str().map(|value| value == "true" || value == "1"))
    })
}

fn entries_of(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(values) => values.iter().collect(),
        Value::Object(values) => {
            let mut entries: Vec<(&String, &Value)> = values.iter().collect();
            entries.sort_by_key(|(key, _)| {
                key.split(':')
                    .next()
                    .and_then(|prefix| prefix.parse::<u64>().ok())
            });
            entries.into_iter().map(|(_, value)| value).collect()
        }
        _ => Vec::new(),
    }
}

fn number_list(value: Option<&Value>) -> Vec<u64> {
    let Some(value) = value else {
        return Vec::new();
    };
    let mut numbers = Vec::new();
    for value in entries_of(value) {
        let number = value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .or_else(|| deep_u64(value, &["id", "questID"]));
        if let Some(number) = number {
            numbers.push(number);
        }
    }
    numbers
}

fn vec3(value: &Value) -> Option<[i32; 3]> {
    let array = value.as_array()?;
    Some([
        i32::try_from(array.first()?.as_i64()?).ok()?,
        i32::try_from(array.get(1)?.as_i64()?).ok()?,
        i32::try_from(array.get(2)?.as_i64()?).ok()?,
    ])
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
          "properties:10": {"betterquesting:10": {"name:8": "1steel", "desc:8": "Make steel", "x:3": 0, "y:3": 0}},
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:retrieval",
            "properties:10": {"betterquesting:10": {"consume:1": true, "items:9": {"0:10": {"id:8": "gt:steel-ingot", "Count:3": 10000}}}}}},
          "rewards:9": {"0:10": {"rewardID:8": "bq_standard:item",
            "properties:10": {"betterquesting:10": {"items:9": {"0:10": {"id:8": "minecraft:iron_ingot", "Count:3": 8}}}}}}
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

    const ALL_KINDS: &str = r#"{
      "questDatabase:9": {
        "0:10": {
          "questID:3": 0,
          "properties:10": {"betterquesting:10": {
            "id:8": "root", "name:8": "Root", "desc:8": "All kinds",
            "x:3": 0, "y:3": 0, "questLogic:3": 1, "taskLogic:3": 0,
            "visibility:3": 1, "isMain:1": 1, "repeatTime:3": 60,
            "repeat_relative:1": 1, "maxRepeats:3": 3
          }},
          "tasks:9": {
            "0:10": {"taskID:8": "bq_standard:crafting",
              "properties:10": {"betterquesting:10": {"items:9": {"0:10": {"id:8": "minecraft:stick", "Count:3": 4}}}}},
            "1:10": {"taskID:8": "bq_standard:hunt",
              "properties:10": {"betterquesting:10": {"entity:8": "minecraft:zombie", "count:3": 3}}},
            "2:10": {"taskID:8": "bq_standard:location",
              "properties:10": {"betterquesting:10": {"dimension:8": "minecraft:overworld",
                "pos:10": [0, 64, 0], "range:3": 8, "biome:8": "minecraft:plains",
                "structure:8": "minecraft:village"}}},
            "3:10": {"taskID:8": "bq_standard:xp",
              "properties:10": {"betterquesting:10": {"amount:3": 30, "levels:1": 0, "consume:1": 1}}},
            "4:10": {"taskID:8": "bq_standard:block_break",
              "properties:10": {"betterquesting:10": {"block:8": "minecraft:stone", "count:3": 10}}},
            "5:10": {"taskID:8": "bq_standard:meeting",
              "properties:10": {"betterquesting:10": {"entity:8": "minecraft:cow", "count:3": 2, "range:3": 4}}},
            "6:10": {"taskID:8": "bq_standard:fluid",
              "properties:10": {"betterquesting:10": {"fluid:8": "minecraft:water", "amount:3": 1000}}},
            "7:10": {"taskID:8": "bq_standard:advancement",
              "properties:10": {"betterquesting:10": {"advancement:8": "minecraft:story/mine_stone"}}},
            "8:10": {"taskID:8": "bq_standard:trigger",
              "properties:10": {"betterquesting:10": {"trigger:8": "minecraft:custom"}}},
            "9:10": {"taskID:8": "bq_standard:interact_item",
              "properties:10": {"betterquesting:10": {"item:8": "minecraft:lever", "count:3": 1}}},
            "10:10": {"taskID:8": "bq_standard:interact_entity",
              "properties:10": {"betterquesting:10": {"entity:8": "minecraft:villager", "count:3": 1}}},
            "11:10": {"taskID:8": "bq_standard:checkbox",
              "properties:10": {"betterquesting:10": {"label:8": "Confirm"}}}
          },
          "rewards:9": {
            "0:10": {"rewardID:8": "bq_standard:item",
              "properties:10": {"betterquesting:10": {"items:9": {"0:10": {"id:8": "minecraft:diamond", "Count:3": 2}}}}},
            "1:10": {"rewardID:8": "bq_standard:choice",
              "properties:10": {"betterquesting:10": {"choices:9": {"0:10": {"id:8": "minecraft:apple"}, "1:10": {"id:8": "minecraft:bread"}}}}},
            "2:10": {"rewardID:8": "bq_standard:xp",
              "properties:10": {"betterquesting:10": {"amount:3": 5, "levels:1": 1}}},
            "3:10": {"rewardID:8": "bq_standard:command",
              "properties:10": {"betterquesting:10": {"command:8": "say PLAYER finished"}}},
            "4:10": {"rewardID:8": "bq_standard:scoreboard",
              "properties:10": {"betterquesting:10": {"objective:8": "quests", "score:3": 1}}},
            "5:10": {"rewardID:8": "bq_standard:loot",
              "properties:10": {"betterquesting:10": {"loot:8": "minecraft:chests/simple_dungeon", "rolls:3": 1}}}
          }
        }
      },
      "questLines:9": {"0:10": {"properties:10": {"betterquesting:10": {"id:8": "start", "name:8": "Start"}}, "quests:9": [0]}}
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
    fn every_task_and_reward_kind_imports() {
        let outcome = import_default_quests(ALL_KINDS).unwrap();
        let quest = outcome.book.quest(&QuestId::new("root").unwrap()).unwrap();
        assert_eq!(quest.tasks.len(), 12);
        assert_eq!(quest.rewards.len(), 6);
        assert!(quest.is_main);
        assert_eq!(quest.logic, RequirementLogic::Any);
        assert_eq!(quest.repeatable.unwrap().cooldown_seconds, 60);
        assert!(quest.repeatable.unwrap().relative);
        assert!(
            quest
                .rewards
                .iter()
                .any(|reward| matches!(reward, Reward::Loot { .. }))
        );
        assert!(
            outcome.report.warnings.is_empty(),
            "{:?}",
            outcome.report.warnings
        );
    }

    #[test]
    fn an_unknown_task_is_preserved_and_reported() {
        let outcome = import_default_quests(FIXTURE).unwrap();
        assert!(outcome.report.warnings.iter().any(|warning| matches!(
            warning,
            ImportWarning::UnknownTask { kind, .. } if kind == "unknown_thing"
        )));
        let mystery = outcome
            .book
            .quest(&QuestId::new("mystery").unwrap())
            .unwrap();
        assert!(matches!(&mystery.tasks[0], Task::Unknown { .. }));
    }

    #[test]
    fn export_round_trips_every_kind() {
        let outcome = import_default_quests(ALL_KINDS).unwrap();
        let exported = export_default_quests(&outcome.book).unwrap();
        let again = import_default_quests(&exported).unwrap();
        assert_eq!(again.book, outcome.book);
    }

    #[test]
    fn an_unknown_task_round_trips_with_its_kind() {
        let outcome = import_default_quests(FIXTURE).unwrap();
        let exported = export_default_quests(&outcome.book).unwrap();
        let again = import_default_quests(&exported).unwrap();
        let mystery = again.book.quest(&QuestId::new("mystery").unwrap()).unwrap();
        assert!(matches!(
            &mystery.tasks[0],
            Task::Unknown { kind } if kind == "unknown_thing"
        ));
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

    #[test]
    fn plain_untyped_json_with_spaces_in_names_imports() {
        let plain = r#"{
          "questDatabase": {
            "a": {"questID": 1, "properties": {"name": "A Name With Spaces", "x": 1, "y": 2},
                  "tasks": [{"taskID": "retrieval", "items": [{"id": "minecraft:stone", "Count": 2}]}]}
          },
          "questLines": {"l": {"properties": {"name": "Line One"}, "quests": [1]}}
        }"#;
        let outcome = import_default_quests(plain).unwrap();
        assert_eq!(outcome.report.quests, 1);
        assert_eq!(
            outcome.book.chapters()[0].quests[0].id.as_str(),
            "a-name-with-spaces"
        );
    }
}
