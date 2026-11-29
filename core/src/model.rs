//! The validated quest book: chapters, quests, tasks and rewards.
//!
//! [`QuestBook::new`] checks the whole book once. A book that exists is safe
//! to store, send and render: ids are unique, prerequisites name real quests,
//! the dependency graph is acyclic (validated by [`crate::graph`]), every quest
//! has at least one task, and no `Choice` reward is empty.
//!
//! Quantities are [`NonZeroU32`]. GTNH books routinely ask for more than a
//! thousand items, so the model never clamps to a stack size.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU32;

use crate::graph::{self, GraphError};
use serde::{Deserialize, Serialize};

use crate::id::{ChapterId, QuestId, ResourceId};

/// A point or volume in the world, in block coordinates.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds3i {
    /// The included minimum corner.
    pub min: [i32; 3],
    /// The included maximum corner.
    pub max: [i32; 3],
}

impl Bounds3i {
    /// A box from `min` to `max`, with corners ordered.
    pub fn new(min: [i32; 3], max: [i32; 3]) -> Self {
        Self {
            min: [min[0].min(max[0]), min[1].min(max[1]), min[2].min(max[2])],
            max: [min[0].max(max[0]), min[1].max(max[1]), min[2].max(max[2])],
        }
    }

    /// Whether `point` lies inside the box, both corners included.
    pub fn contains(&self, point: [i32; 3]) -> bool {
        (0..3).all(|axis| point[axis] >= self.min[axis] && point[axis] <= self.max[axis])
    }

    /// The centre of the box, rounded down.
    pub fn center(&self) -> [i32; 3] {
        [
            self.min[0] + (self.max[0] - self.min[0]) / 2,
            self.min[1] + (self.max[1] - self.min[1]) / 2,
            self.min[2] + (self.max[2] - self.min[2]) / 2,
        ]
    }

    /// Whether `point` lies within `range` blocks of the box (a point box for a
    /// single coordinate).
    pub fn within(&self, point: [i32; 3], range: u32) -> bool {
        let squared = (0..3)
            .map(|axis| {
                let value = i64::from(point[axis]);
                let min = i64::from(self.min[axis]);
                let max = i64::from(self.max[axis]);
                let delta = if value < min {
                    min - value
                } else if value > max {
                    value - max
                } else {
                    0
                };
                delta * delta
            })
            .sum::<i64>();
        squared <= i64::from(range) * i64::from(range)
    }
}

/// One item and how many of it a task needs.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRequirement {
    /// The item.
    pub item: ResourceId,
    /// How many, never zero.
    pub count: NonZeroU32,
}

impl ItemRequirement {
    /// `count` of `item`.
    pub fn new(item: ResourceId, count: NonZeroU32) -> Self {
        Self { item, count }
    }
}

/// One stack a reward hands out.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemStackSpec {
    /// The item.
    pub item: ResourceId,
    /// How many, never zero.
    pub count: NonZeroU32,
    /// An opaque component/NBT blob the host compares when it is present.
    #[serde(default)]
    pub nbt: Option<String>,
}

impl ItemStackSpec {
    /// `count` of `item`, without component data.
    pub fn new(item: ResourceId, count: NonZeroU32) -> Self {
        Self {
            item,
            count,
            nbt: None,
        }
    }

    /// The same stack with component data attached.
    pub fn with_nbt(mut self, nbt: impl Into<String>) -> Self {
        self.nbt = Some(nbt.into());
        self
    }
}

/// How a quest's prerequisites, or its tasks, combine.
///
/// `All`, `Any` and `Exact` are BetterQuesting's original modes. `Xor`,
/// `Nand`, `Nor` and `Xnor` cover the remaining boolean combinations that
/// GTNH books use through `questLogic` / `taskLogic`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RequirementLogic {
    /// Every prerequisite/task.
    #[default]
    All,
    /// At least one prerequisite/task.
    Any,
    /// Exactly one prerequisite/task.
    Xor,
    /// Not all: at least one is missing.
    Nand,
    /// None.
    Nor,
    /// All or none.
    Xnor,
    /// At least this many (BetterQuesting's counted requirement).
    Exact(NonZeroU32),
}

impl RequirementLogic {
    /// Whether `completed` of `total` prerequisites or tasks satisfy this mode.
    pub fn is_satisfied(self, completed: usize, total: usize) -> bool {
        match self {
            Self::All => completed == total,
            Self::Any => completed >= 1,
            Self::Xor => completed == 1,
            Self::Nand => completed < total,
            Self::Nor => completed == 0,
            Self::Xnor => completed == 0 || completed == total,
            Self::Exact(required) => completed >= required.get() as usize,
        }
    }

    /// The number of prerequisites/tasks that must be complete, when the mode
    /// has a fixed count. `None` for modes whose answer depends on the total.
    pub fn required_count(self, total: usize) -> Option<usize> {
        match self {
            Self::All => Some(total),
            Self::Any => Some(1.min(total)),
            Self::Xor => Some(1),
            Self::Nand => Some(1),
            Self::Nor => Some(0),
            Self::Xnor => Some(0),
            Self::Exact(required) => Some(required.get() as usize),
        }
    }

    /// A short label for reports.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "AND",
            Self::Any => "OR",
            Self::Xor => "XOR",
            Self::Nand => "NAND",
            Self::Nor => "NOR",
            Self::Xnor => "XNOR",
            Self::Exact(_) => "EXACT",
        }
    }
}

/// When a quest is shown in the book.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Visibility {
    /// Always shown.
    #[default]
    Always,
    /// Shown once the quest is unlocked or done (GTNH `NORMAL`).
    Normal,
    /// Shown once the quest is unlocked or done (GTNH `UNLOCKED`).
    Unlocked,
    /// Shown once any prerequisite is complete.
    Chain,
    /// Never shown (still awarded and counted when completed).
    Hidden,
    /// Shown only once complete or claimed.
    Completed,
}

impl Visibility {
    /// Parse the numeric GTNH visibility value.
    pub fn from_gtnh(value: u32) -> Self {
        match value {
            1 => Self::Unlocked,
            2 => Self::Completed,
            3 => Self::Hidden,
            4 => Self::Chain,
            5 => Self::Always,
            _ => Self::Normal,
        }
    }

    /// The numeric GTNH visibility value this mode writes.
    pub fn to_gtnh(self) -> u32 {
        match self {
            Self::Normal => 0,
            Self::Unlocked => 1,
            Self::Completed => 2,
            Self::Hidden => 3,
            Self::Chain => 4,
            Self::Always => 5,
        }
    }
}

/// How a repeatable quest becomes available again.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatPolicy {
    /// How long after a claim (or completion, when `relative`) it repeats.
    pub cooldown_seconds: u64,
    /// Whether the cooldown starts at completion rather than at claim.
    #[serde(default)]
    pub relative: bool,
    /// The most times it may be claimed, if the author capped it.
    #[serde(default)]
    pub max_repeats: Option<NonZeroU32>,
}

impl RepeatPolicy {
    /// A repeat with `cooldown_seconds` and no cap.
    pub fn new(cooldown_seconds: u64) -> Self {
        Self {
            cooldown_seconds,
            relative: false,
            max_repeats: None,
        }
    }

    /// The same policy with a claim cap.
    pub fn with_cap(mut self, max: NonZeroU32) -> Self {
        self.max_repeats = Some(max);
        self
    }

    /// The same policy counting from completion instead of claim.
    pub fn relative(mut self) -> Self {
        self.relative = true;
        self
    }
}

/// One thing a player must do.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    /// Have (or hand in) a set of items.
    Retrieval {
        /// The items and their counts.
        items: Vec<ItemRequirement>,
        /// Whether claiming removes them.
        consume: bool,
        /// Whether component data is ignored when matching.
        ignore_nbt: bool,
        /// Whether a partial stack counts toward the total.
        partial_match: bool,
        /// Whether the task is settled by scanning the inventory instead of
        /// by pickup events.
        detect: bool,
    },
    /// Have (or hand in) a number of items carrying a tag.
    Tag {
        /// The item tag.
        tag: ResourceId,
        /// How many.
        count: NonZeroU32,
        /// Whether claiming removes them.
        consume: bool,
    },
    /// Craft a number of one or more items.
    Crafting {
        /// The crafted items and their counts.
        items: Vec<ItemRequirement>,
    },
    /// Earn an advancement.
    Advancement {
        /// The advancement id.
        id: ResourceId,
    },
    /// Kill a number of an entity (GTNH `hunt`).
    Kill {
        /// The entity type.
        entity: ResourceId,
        /// How many.
        count: NonZeroU32,
    },
    /// Reach a statistic value.
    Stat {
        /// The statistic kind, such as `minecraft:custom`.
        kind: ResourceId,
        /// The statistic id.
        id: ResourceId,
        /// The value to reach.
        count: NonZeroU32,
    },
    /// Stand in a place.
    Location {
        /// The dimension.
        dimension: ResourceId,
        /// A biome, when the author narrowed it.
        biome: Option<ResourceId>,
        /// A box, when the author narrowed it.
        bounds: Option<Bounds3i>,
        /// A range in blocks around `bounds`, when the author gave one.
        range: Option<u32>,
        /// A structure id, when the host can identify one.
        structure: Option<ResourceId>,
    },
    /// Tick a box by hand.
    Checkbox {
        /// The label shown next to the box.
        label: String,
    },
    /// Earn (or spend) experience points or levels.
    Experience {
        /// How many points or levels.
        amount: NonZeroU32,
        /// Whether `amount` counts levels instead of points.
        levels: bool,
        /// Whether claiming spends the experience.
        consume: bool,
    },
    /// Break a number of a block.
    BlockBreak {
        /// The block id.
        block: ResourceId,
        /// How many.
        count: NonZeroU32,
    },
    /// Meet (come near) a number of an entity.
    Meeting {
        /// The entity type.
        entity: ResourceId,
        /// How many distinct meetings or how many entities.
        count: NonZeroU32,
        /// The proximity radius in blocks.
        radius: u32,
    },
    /// Hold or hand in a volume of a fluid.
    Fluid {
        /// The fluid id.
        fluid: ResourceId,
        /// The volume in millibuckets.
        amount: NonZeroU32,
        /// Whether claiming drains it.
        consume: bool,
    },
    /// Fire a named trigger.
    Trigger {
        /// The trigger id.
        id: ResourceId,
    },
    /// Use an item.
    InteractItem {
        /// The item.
        item: ResourceId,
        /// How many uses.
        count: NonZeroU32,
    },
    /// Interact with an entity.
    InteractEntity {
        /// The entity type.
        entity: ResourceId,
        /// How many interactions.
        count: NonZeroU32,
    },
    /// A task kind this build does not model. It is preserved, never
    /// completed by observation, and can be completed by an operator.
    Unknown {
        /// The original task id.
        kind: String,
    },
}

impl Task {
    /// A short kind name for reports and UI.
    pub fn kind(&self) -> &str {
        match self {
            Self::Retrieval { .. } => "retrieval",
            Self::Tag { .. } => "tag",
            Self::Crafting { .. } => "crafting",
            Self::Advancement { .. } => "advancement",
            Self::Kill { .. } => "kill",
            Self::Stat { .. } => "stat",
            Self::Location { .. } => "location",
            Self::Checkbox { .. } => "checkbox",
            Self::Experience { .. } => "experience",
            Self::BlockBreak { .. } => "block_break",
            Self::Meeting { .. } => "meeting",
            Self::Fluid { .. } => "fluid",
            Self::Trigger { .. } => "trigger",
            Self::InteractItem { .. } => "interact_item",
            Self::InteractEntity { .. } => "interact_entity",
            Self::Unknown { kind } => kind,
        }
    }

    /// Whether the player settles this task by an explicit action (checkbox,
    /// detect, or operator completion) rather than passive observation.
    pub fn is_manual(&self) -> bool {
        matches!(self, Self::Checkbox { .. } | Self::Unknown { .. })
    }

    /// Whether this task consumes something when the quest is claimed.
    pub fn consumes(&self) -> bool {
        match self {
            Self::Retrieval { consume, .. }
            | Self::Tag { consume, .. }
            | Self::Experience { consume, .. }
            | Self::Fluid { consume, .. } => *consume,
            _ => false,
        }
    }
}

/// One thing a completed quest gives.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reward {
    /// Every listed stack.
    Item {
        /// The stacks.
        items: Vec<ItemStackSpec>,
    },
    /// One of the listed stacks, chosen by the player.
    Choice {
        /// The options; at least one.
        options: Vec<ItemStackSpec>,
    },
    /// Experience points or levels.
    Experience {
        /// How much.
        amount: NonZeroU32,
        /// Whether `amount` counts levels instead of points.
        levels: bool,
    },
    /// Unlock another quest directly.
    QuestUnlock {
        /// The quest to unlock.
        quest: QuestId,
    },
    /// Run a server command, with `VAR_NAME` placeholders substituted.
    Command {
        /// The command, without its leading slash.
        command: String,
        /// An optional label shown in the reward list.
        #[serde(default)]
        title: Option<String>,
    },
    /// Set a scoreboard value.
    Scoreboard {
        /// The objective.
        objective: String,
        /// The score to set.
        score: i32,
    },
    /// Give the contents of a loot table, resolved by the host.
    Loot {
        /// The loot table id.
        table: ResourceId,
        /// How many rolls.
        rolls: NonZeroU32,
    },
}

impl Reward {
    /// A short kind name for reports and UI.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Item { .. } => "item",
            Self::Choice { .. } => "choice",
            Self::Experience { .. } => "experience",
            Self::QuestUnlock { .. } => "quest_unlock",
            Self::Command { .. } => "command",
            Self::Scoreboard { .. } => "scoreboard",
            Self::Loot { .. } => "loot",
        }
    }
}

/// One quest.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quest {
    /// The quest id.
    pub id: QuestId,
    /// The title shown in the book.
    pub title: String,
    /// The body shown in the detail panel.
    #[serde(default)]
    pub description: String,
    /// The icon; the host falls back to a book icon when absent.
    #[serde(default)]
    pub icon: Option<ResourceId>,
    /// The node position in the chapter graph.
    pub position: (i32, i32),
    /// The node size, in graph units.
    #[serde(default = "default_size")]
    pub size: (i32, i32),
    /// How prerequisites combine.
    #[serde(default = "RequirementLogic::all")]
    pub logic: RequirementLogic,
    /// How tasks combine.
    #[serde(default = "RequirementLogic::all")]
    pub task_logic: RequirementLogic,
    /// When the quest is shown.
    #[serde(default = "Visibility::always")]
    pub visibility: Visibility,
    /// How it repeats, when it does.
    #[serde(default)]
    pub repeatable: Option<RepeatPolicy>,
    /// Whether the quest is a main-line quest.
    #[serde(default)]
    pub is_main: bool,
    /// Whether completion is announced.
    #[serde(default)]
    pub is_silent: bool,
    /// Whether it may be worked on beside its siblings.
    #[serde(default)]
    pub simultaneous: bool,
    /// Whether rewards are paid without a claim.
    #[serde(default)]
    pub auto_claim: bool,
    /// Whether completion is shared across the whole server.
    #[serde(default)]
    pub global_share: bool,
    /// Whether a party pays this quest's reward once.
    #[serde(default)]
    pub party_single_reward: bool,
    /// What the player must do; at least one.
    pub tasks: Vec<Task>,
    /// What completing it gives.
    #[serde(default)]
    pub rewards: Vec<Reward>,
    /// The quests that must come first.
    #[serde(default)]
    pub requires: Vec<QuestId>,
}

impl RequirementLogic {
    const fn all() -> Self {
        Self::All
    }
}

impl Visibility {
    const fn always() -> Self {
        Self::Always
    }
}

fn default_size() -> (i32, i32) {
    (28, 28)
}

impl Quest {
    /// A quest with an id and a title, no task yet.
    pub fn new(id: QuestId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
            icon: None,
            position: (0, 0),
            size: default_size(),
            logic: RequirementLogic::All,
            task_logic: RequirementLogic::All,
            visibility: Visibility::Always,
            repeatable: None,
            is_main: false,
            is_silent: false,
            simultaneous: false,
            auto_claim: false,
            global_share: false,
            party_single_reward: false,
            tasks: Vec::new(),
            rewards: Vec::new(),
            requires: Vec::new(),
        }
    }

    /// Set the body text.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Set the icon.
    pub fn with_icon(mut self, icon: ResourceId) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Place the node.
    pub fn at(mut self, x: i32, y: i32) -> Self {
        self.position = (x, y);
        self
    }

    /// Set the node size.
    pub fn with_size(mut self, width: i32, height: i32) -> Self {
        self.size = (width.max(1), height.max(1));
        self
    }

    /// Choose how prerequisites combine.
    pub fn with_logic(mut self, logic: RequirementLogic) -> Self {
        self.logic = logic;
        self
    }

    /// Choose how tasks combine.
    pub fn with_task_logic(mut self, logic: RequirementLogic) -> Self {
        self.task_logic = logic;
        self
    }

    /// Choose when the node is shown.
    pub fn with_visibility(mut self, visibility: Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    /// Make the quest repeat.
    pub fn repeatable(mut self, policy: RepeatPolicy) -> Self {
        self.repeatable = Some(policy);
        self
    }

    /// Mark the quest as a main quest.
    pub fn main_quest(mut self) -> Self {
        self.is_main = true;
        self
    }

    /// Silence completion notices.
    pub fn silent(mut self) -> Self {
        self.is_silent = true;
        self
    }

    /// Pay rewards without a claim.
    pub fn auto_claim(mut self) -> Self {
        self.auto_claim = true;
        self
    }

    /// Share completion server-wide.
    pub fn globally_shared(mut self) -> Self {
        self.global_share = true;
        self
    }

    /// Pay the reward once per party.
    pub fn party_single_reward(mut self) -> Self {
        self.party_single_reward = true;
        self
    }

    /// Add a task.
    pub fn task(mut self, task: Task) -> Self {
        self.tasks.push(task);
        self
    }

    /// Add a reward.
    pub fn reward(mut self, reward: Reward) -> Self {
        self.rewards.push(reward);
        self
    }

    /// Add a prerequisite.
    pub fn requires(mut self, prerequisite: QuestId) -> Self {
        self.requires.push(prerequisite);
        self
    }

    /// Whether the quest repeats.
    pub fn is_repeatable(&self) -> bool {
        self.repeatable.is_some()
    }

    /// The choice reward's options, when it has one.
    pub fn choice_options(&self) -> Option<&[ItemStackSpec]> {
        self.rewards.iter().find_map(|reward| match reward {
            Reward::Choice { options } => Some(options.as_slice()),
            _ => None,
        })
    }
}

/// One chapter (quest line).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chapter {
    /// The chapter id.
    pub id: ChapterId,
    /// The title shown in the chapter list.
    pub title: String,
    /// The body shown above the graph.
    #[serde(default)]
    pub description: String,
    /// The icon.
    #[serde(default)]
    pub icon: Option<ResourceId>,
    /// Sort order; lower first, then id.
    #[serde(default)]
    pub order: i32,
    /// The chapter's quests.
    #[serde(default)]
    pub quests: Vec<Quest>,
}

impl Chapter {
    /// An empty chapter.
    pub fn new(id: ChapterId, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            description: String::new(),
            icon: None,
            order: 0,
            quests: Vec::new(),
        }
    }

    /// Set the body text.
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Set the icon.
    pub fn with_icon(mut self, icon: ResourceId) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Set the sort order.
    pub fn with_order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }

    /// Add a quest.
    pub fn quest(mut self, quest: Quest) -> Self {
        self.quests.push(quest);
        self
    }
}

/// Why a book is not a valid quest book.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookError {
    /// Two chapters share an id.
    DuplicateChapter {
        /// The repeated id.
        id: ChapterId,
    },
    /// Two quests share an id, across all chapters.
    DuplicateQuest {
        /// The repeated id.
        id: QuestId,
    },
    /// A quest has no task.
    EmptyTasks {
        /// The quest.
        quest: QuestId,
    },
    /// A quest named by an edit does not exist.
    UnknownQuest {
        /// The missing quest.
        quest: QuestId,
    },
    /// A prerequisite names no quest in the book.
    UnknownPrerequisite {
        /// The quest that lists it.
        quest: QuestId,
        /// The missing prerequisite.
        prerequisite: QuestId,
    },
    /// A quest lists the same prerequisite twice.
    DuplicatePrerequisite {
        /// The quest that lists it.
        quest: QuestId,
        /// The repeated prerequisite.
        prerequisite: QuestId,
    },
    /// An item or choice reward carries no stack.
    EmptyReward {
        /// The quest.
        quest: QuestId,
    },
    /// A `Choice` reward has no option.
    EmptyChoice {
        /// The quest.
        quest: QuestId,
    },
    /// A task has no target.
    EmptyTask {
        /// The quest.
        quest: QuestId,
    },
    /// A quest has more than one `Choice` reward, so one index could not name
    /// which choice it answers.
    MultipleChoices {
        /// The quest.
        quest: QuestId,
    },
    /// `RequirementLogic::Exact` asks for more prerequisites than the quest has.
    ExactExceedsPrerequisites {
        /// The quest.
        quest: QuestId,
        /// How many it asks for.
        required: NonZeroU32,
        /// How many it lists.
        listed: usize,
    },
    /// `RequirementLogic::Exact` asks for more tasks than the quest has.
    ExactExceedsTasks {
        /// The quest.
        quest: QuestId,
        /// How many it asks for.
        required: NonZeroU32,
        /// How many it has.
        listed: usize,
    },
    /// The dependency graph itself is invalid.
    Graph {
        /// The refusal from [`crate::graph`].
        source: GraphError,
    },
}

impl fmt::Display for BookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateChapter { id } => write!(f, "duplicate chapter id {id}"),
            Self::DuplicateQuest { id } => write!(f, "duplicate quest id {id}"),
            Self::EmptyTasks { quest } => write!(f, "quest {quest} has no task"),
            Self::UnknownQuest { quest } => write!(f, "unknown quest {quest}"),
            Self::UnknownPrerequisite {
                quest,
                prerequisite,
            } => {
                write!(f, "quest {quest} requires unknown quest {prerequisite}")
            }
            Self::DuplicatePrerequisite {
                quest,
                prerequisite,
            } => {
                write!(f, "quest {quest} lists prerequisite {prerequisite} twice")
            }
            Self::EmptyReward { quest } => {
                write!(f, "quest {quest} has an empty item reward")
            }
            Self::EmptyChoice { quest } => {
                write!(f, "quest {quest} has an empty choice reward")
            }
            Self::EmptyTask { quest } => write!(f, "quest {quest} has an empty task"),
            Self::MultipleChoices { quest } => {
                write!(f, "quest {quest} has more than one choice reward")
            }
            Self::ExactExceedsPrerequisites {
                quest,
                required,
                listed,
            } => write!(
                f,
                "quest {quest} requires exactly {required} of {listed} prerequisites"
            ),
            Self::ExactExceedsTasks {
                quest,
                required,
                listed,
            } => write!(
                f,
                "quest {quest} requires exactly {required} of {listed} tasks"
            ),
            Self::Graph { source } => write!(f, "{source}"),
        }
    }
}

impl std::error::Error for BookError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Graph { source } => Some(source),
            _ => None,
        }
    }
}

/// One book's chapters, validated as a whole.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BookData", into = "BookData")]
pub struct QuestBook {
    chapters: Vec<Chapter>,
    index: BTreeMap<QuestId, (usize, usize)>,
    order: Vec<QuestId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BookData {
    chapters: Vec<Chapter>,
}

impl From<QuestBook> for BookData {
    fn from(book: QuestBook) -> Self {
        Self {
            chapters: book.chapters,
        }
    }
}

impl TryFrom<BookData> for QuestBook {
    type Error = BookError;

    fn try_from(data: BookData) -> Result<Self, Self::Error> {
        Self::new(data.chapters)
    }
}

impl QuestBook {
    /// Validate `chapters` as one book.
    pub fn new(chapters: impl IntoIterator<Item = Chapter>) -> Result<Self, BookError> {
        let chapters: Vec<Chapter> = chapters.into_iter().collect();

        let mut chapter_ids = BTreeSet::new();
        for chapter in &chapters {
            if !chapter_ids.insert(chapter.id.clone()) {
                return Err(BookError::DuplicateChapter {
                    id: chapter.id.clone(),
                });
            }
        }

        let mut index = BTreeMap::new();
        for (chapter_index, chapter) in chapters.iter().enumerate() {
            for (quest_index, quest) in chapter.quests.iter().enumerate() {
                if index
                    .insert(quest.id.clone(), (chapter_index, quest_index))
                    .is_some()
                {
                    return Err(BookError::DuplicateQuest {
                        id: quest.id.clone(),
                    });
                }
            }
        }

        for chapter in &chapters {
            for quest in &chapter.quests {
                if quest.tasks.is_empty() {
                    return Err(BookError::EmptyTasks {
                        quest: quest.id.clone(),
                    });
                }
                let mut seen = BTreeSet::new();
                for prerequisite in &quest.requires {
                    if !index.contains_key(prerequisite) {
                        return Err(BookError::UnknownPrerequisite {
                            quest: quest.id.clone(),
                            prerequisite: prerequisite.clone(),
                        });
                    }
                    if !seen.insert(prerequisite.clone()) {
                        return Err(BookError::DuplicatePrerequisite {
                            quest: quest.id.clone(),
                            prerequisite: prerequisite.clone(),
                        });
                    }
                }
                if let RequirementLogic::Exact(required) = quest.logic
                    && required.get() as usize > quest.requires.len()
                {
                    return Err(BookError::ExactExceedsPrerequisites {
                        quest: quest.id.clone(),
                        required,
                        listed: quest.requires.len(),
                    });
                }
                if let RequirementLogic::Exact(required) = quest.task_logic
                    && required.get() as usize > quest.tasks.len()
                {
                    return Err(BookError::ExactExceedsTasks {
                        quest: quest.id.clone(),
                        required,
                        listed: quest.tasks.len(),
                    });
                }
                for task in &quest.tasks {
                    let empty = match task {
                        Task::Retrieval { items, .. } | Task::Crafting { items } => {
                            items.is_empty()
                        }
                        Task::Unknown { .. } => false,
                        _ => false,
                    };
                    if empty {
                        return Err(BookError::EmptyTask {
                            quest: quest.id.clone(),
                        });
                    }
                }
                let mut choices = 0;
                for reward in &quest.rewards {
                    match reward {
                        Reward::Item { items } if items.is_empty() => {
                            return Err(BookError::EmptyReward {
                                quest: quest.id.clone(),
                            });
                        }
                        Reward::Choice { options } if options.is_empty() => {
                            return Err(BookError::EmptyChoice {
                                quest: quest.id.clone(),
                            });
                        }
                        Reward::Choice { .. } => choices += 1,
                        _ => {}
                    }
                }
                if choices > 1 {
                    return Err(BookError::MultipleChoices {
                        quest: quest.id.clone(),
                    });
                }
            }
        }

        let mut nodes = Vec::with_capacity(index.len());
        for chapter in &chapters {
            for quest in &chapter.quests {
                nodes.push((quest.id.clone(), quest.requires.clone()));
            }
        }
        let order = graph::order(&nodes).map_err(|source| BookError::Graph { source })?;

        Ok(Self {
            chapters,
            index,
            order,
        })
    }

    /// The chapters, in declaration order.
    pub fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }

    /// The same book with `quest` moved to `(x, y)`.
    ///
    /// Positions are presentation data, so the move never changes tasks, rewards or
    /// prerequisites; the result still goes through full validation, which lets an editor
    /// write a moved book back without keeping a second copy of the invariants.
    pub fn place_quest(&self, quest: &QuestId, x: i32, y: i32) -> Result<Self, BookError> {
        let (chapter_index, quest_index) =
            *self
                .index
                .get(quest)
                .ok_or_else(|| BookError::UnknownQuest {
                    quest: quest.clone(),
                })?;
        let mut chapters = self.chapters.clone();
        if let Some(entry) = chapters
            .get_mut(chapter_index)
            .and_then(|chapter| chapter.quests.get_mut(quest_index))
        {
            entry.position = (x, y);
        }
        Self::new(chapters)
    }

    /// The same book with `quest` renamed, for an editor's title field.
    pub fn rename_quest(
        &self,
        quest: &QuestId,
        title: impl Into<String>,
    ) -> Result<Self, BookError> {
        let (chapter_index, quest_index) =
            *self
                .index
                .get(quest)
                .ok_or_else(|| BookError::UnknownQuest {
                    quest: quest.clone(),
                })?;
        let mut chapters = self.chapters.clone();
        if let Some(entry) = chapters
            .get_mut(chapter_index)
            .and_then(|chapter| chapter.quests.get_mut(quest_index))
        {
            entry.title = title.into();
        }
        Self::new(chapters)
    }

    /// The chapter with `id`.
    pub fn chapter(&self, id: &ChapterId) -> Option<&Chapter> {
        self.chapters.iter().find(|chapter| &chapter.id == id)
    }

    /// The quest with `id`, across chapters.
    pub fn quest(&self, id: &QuestId) -> Option<&Quest> {
        let (chapter, quest) = *self.index.get(id)?;
        self.chapters[chapter].quests.get(quest)
    }

    /// The chapter a quest belongs to.
    pub fn chapter_of(&self, id: &QuestId) -> Option<&Chapter> {
        let (chapter, _) = *self.index.get(id)?;
        self.chapters.get(chapter)
    }

    /// The quests' ids, prerequisites before dependents.
    pub fn order(&self) -> &[QuestId] {
        &self.order
    }

    /// Every quest id, in book order.
    pub fn quest_ids(&self) -> impl Iterator<Item = &QuestId> {
        self.order.iter()
    }

    /// How many quests the book has.
    pub fn len(&self) -> usize {
        self.index.len()
    }

    /// Whether the book has no quest.
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// The quests that name `id` as a prerequisite.
    pub fn dependents(&self, id: &QuestId) -> Vec<QuestId> {
        let mut dependents = Vec::new();
        for chapter in &self.chapters {
            for quest in &chapter.quests {
                if quest.requires.contains(id) {
                    dependents.push(quest.id.clone());
                }
            }
        }
        dependents
    }

    /// The chapters sorted for display: `order`, then id.
    pub fn display_order(&self) -> Vec<&Chapter> {
        let mut chapters: Vec<&Chapter> = self.chapters.iter().collect();
        chapters.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        chapters
    }

    /// Every quest, in dependency order.
    pub fn quests_in_order(&self) -> impl Iterator<Item = &Quest> {
        self.order.iter().filter_map(|id| self.quest(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> QuestId {
        QuestId::new(value).unwrap()
    }

    fn chapter(id: &str) -> Chapter {
        Chapter::new(ChapterId::new(id).unwrap(), id)
    }

    fn checkbox() -> Task {
        Task::Checkbox {
            label: "done".into(),
        }
    }

    fn count(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    #[test]
    fn a_valid_book_keeps_prerequisites_before_dependents() {
        let book = QuestBook::new([chapter("start")
            .quest(Quest::new(id("a"), "A").task(checkbox()))
            .quest(Quest::new(id("c"), "C").task(checkbox()).requires(id("b")))
            .quest(Quest::new(id("b"), "B").task(checkbox()).requires(id("a")))])
        .unwrap();
        assert_eq!(book.order(), [id("a"), id("b"), id("c")].as_slice());
        assert_eq!(book.len(), 3);
        assert_eq!(book.chapter_of(&id("b")).unwrap().id.as_str(), "start");
        assert_eq!(book.dependents(&id("b")), vec![id("c")]);
    }

    #[test]
    fn ids_are_unique_across_chapters_and_cycles_are_refused() {
        let duplicate = QuestBook::new([
            chapter("one").quest(Quest::new(id("a"), "A").task(checkbox())),
            chapter("two").quest(Quest::new(id("a"), "A").task(checkbox())),
        ]);
        assert_eq!(duplicate, Err(BookError::DuplicateQuest { id: id("a") }));

        let cycle = QuestBook::new([chapter("one")
            .quest(Quest::new(id("a"), "A").task(checkbox()).requires(id("b")))
            .quest(Quest::new(id("b"), "B").task(checkbox()).requires(id("a")))]);
        assert!(matches!(cycle, Err(BookError::Graph { .. })));

        let unknown = QuestBook::new([
            chapter("one").quest(Quest::new(id("a"), "A").task(checkbox()).requires(id("z")))
        ]);
        assert_eq!(
            unknown,
            Err(BookError::UnknownPrerequisite {
                quest: id("a"),
                prerequisite: id("z"),
            })
        );
    }

    #[test]
    fn empty_tasks_and_bad_rewards_are_refused() {
        let empty = QuestBook::new([chapter("one").quest(Quest::new(id("a"), "A"))]);
        assert_eq!(empty, Err(BookError::EmptyTasks { quest: id("a") }));

        let choice = QuestBook::new([chapter("one").quest(
            Quest::new(id("a"), "A")
                .task(checkbox())
                .reward(Reward::Choice { options: vec![] }),
        )]);
        assert_eq!(choice, Err(BookError::EmptyChoice { quest: id("a") }));

        let item = QuestBook::new([chapter("one").quest(
            Quest::new(id("a"), "A")
                .task(checkbox())
                .reward(Reward::Item { items: vec![] }),
        )]);
        assert_eq!(item, Err(BookError::EmptyReward { quest: id("a") }));

        let retrieval = QuestBook::new([chapter("one").quest(Quest::new(id("a"), "A").task(
            Task::Retrieval {
                items: vec![],
                consume: false,
                ignore_nbt: false,
                partial_match: false,
                detect: true,
            },
        ))]);
        assert_eq!(retrieval, Err(BookError::EmptyTask { quest: id("a") }));
    }

    #[test]
    fn counts_are_nonzero_and_gtnh_sized() {
        let requirement =
            ItemRequirement::new(ResourceId::new("gt:steel-ingot").unwrap(), count(10_000));
        assert_eq!(requirement.count.get(), 10_000);
        assert!(NonZeroU32::new(0).is_none());

        let book = QuestBook::new([chapter("one").quest(Quest::new(id("a"), "A").task(
            Task::Retrieval {
                items: vec![requirement],
                consume: true,
                ignore_nbt: true,
                partial_match: false,
                detect: true,
            },
        ))])
        .unwrap();
        assert_eq!(book.len(), 1);
    }

    #[test]
    fn exact_logic_cannot_ask_for_more_than_it_lists() {
        let book = QuestBook::new([chapter("one")
            .quest(Quest::new(id("a"), "A").task(checkbox()))
            .quest(Quest::new(id("b"), "B").task(checkbox()))
            .quest(
                Quest::new(id("c"), "C")
                    .task(checkbox())
                    .requires(id("a"))
                    .with_logic(RequirementLogic::Exact(count(2))),
            )]);
        assert_eq!(
            book,
            Err(BookError::ExactExceedsPrerequisites {
                quest: id("c"),
                required: count(2),
                listed: 1,
            })
        );

        let tasks = QuestBook::new([chapter("one").quest(
            Quest::new(id("a"), "A")
                .task(checkbox())
                .with_task_logic(RequirementLogic::Exact(count(2))),
        )]);
        assert_eq!(
            tasks,
            Err(BookError::ExactExceedsTasks {
                quest: id("a"),
                required: count(2),
                listed: 1,
            })
        );
    }

    #[test]
    fn every_logic_mode_is_evaluated_explicitly() {
        for (mode, expected) in [
            (RequirementLogic::All, [false, false, true]),
            (RequirementLogic::Any, [false, true, true]),
            (RequirementLogic::Xor, [false, true, false]),
            (RequirementLogic::Nand, [true, true, false]),
            (RequirementLogic::Nor, [true, false, false]),
            (RequirementLogic::Xnor, [true, false, true]),
            (RequirementLogic::Exact(count(2)), [false, false, true]),
        ] {
            for (completed, want) in expected.into_iter().enumerate() {
                assert_eq!(
                    mode.is_satisfied(completed, 2),
                    want,
                    "{mode:?} with {completed} of 2"
                );
            }
        }
    }

    #[test]
    fn a_book_round_trips_through_serde_and_revalidates() {
        let book = QuestBook::new([chapter("one")
            .with_order(-1)
            .quest(Quest::new(id("1steel"), "Steel").task(checkbox()))])
        .unwrap();
        let json = serde_json::to_string(&book).unwrap();
        assert_eq!(serde_json::from_str::<QuestBook>(&json).unwrap(), book);

        let broken = serde_json::json!({"chapters": [{
            "id": "one", "title": "One", "quests": [{
                "id": "a", "title": "A", "position": [0, 0], "tasks": []
            }]
        }]});
        assert!(serde_json::from_value::<QuestBook>(broken).is_err());
    }

    #[test]
    fn display_order_sorts_by_order_then_id() {
        let book = QuestBook::new([
            chapter("z").with_order(2),
            chapter("a").with_order(1),
            chapter("b").with_order(1),
        ])
        .unwrap();
        let ids: Vec<_> = book
            .display_order()
            .iter()
            .map(|chapter| chapter.id.as_str().to_owned())
            .collect();
        assert_eq!(ids, ["a", "b", "z"]);
    }

    #[test]
    fn visibility_maps_to_and_from_gtnh_numbers() {
        for value in 0..=5 {
            assert_eq!(Visibility::from_gtnh(value).to_gtnh(), value);
        }
        assert_eq!(Visibility::from_gtnh(3), Visibility::Hidden);
        assert_eq!(Visibility::from_gtnh(9), Visibility::Normal);
    }

    #[test]
    fn moving_a_quest_keeps_the_book_valid_and_the_rest_untouched() {
        let quest = Quest::new(QuestId::new("a").unwrap(), "A")
            .at(0, 0)
            .task(Task::Checkbox { label: "ok".into() });
        let book =
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap();
        let moved = book
            .place_quest(&QuestId::new("a").unwrap(), 120, -40)
            .unwrap();
        let entry = moved.quest(&QuestId::new("a").unwrap()).unwrap();
        assert_eq!(entry.position, (120, -40));
        assert_eq!(entry.tasks.len(), 1);
        assert_eq!(book.len(), moved.len());
        assert!(matches!(
            book.place_quest(&QuestId::new("missing").unwrap(), 0, 0),
            Err(BookError::UnknownQuest { .. })
        ));
    }
}
