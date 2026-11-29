//! Progression, task observation and transactional rewards.
//!
//! The engine is host-agnostic. It owns the state machine
//! `Locked → Unlocked → Complete → Claimed` and the task counters; the host
//! owns the world (inventory, experience, advancements, position). A claim
//! checks every precondition before it mutates anything: an item handed in and
//! a reward handed out either both happen or neither does.
//!
//! Time is injected. Nothing here reads the system clock: callers pass the
//! current tick or second count to [`Engine::evaluate_at`] and
//! [`Engine::claim_at`], so repeat cooldowns are deterministic and testable.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::id::{QuestId, ResourceId};
use crate::model::{
    Bounds3i, ItemRequirement, ItemStackSpec, Quest, QuestBook, RepeatPolicy, Reward, Task,
    Visibility,
};

/// The counter key experience points use.
const XP_POINTS: &str = "experience:points";
/// The counter key experience levels use.
const XP_LEVELS: &str = "experience:levels";

/// Where a quest stands for one player.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QuestStatus {
    /// Prerequisites are not met yet.
    #[default]
    Locked,
    /// Prerequisites are met; tasks are in progress.
    Unlocked,
    /// Every task is done; rewards are waiting.
    Complete,
    /// Rewards were taken.
    Claimed,
}

impl QuestStatus {
    /// Whether the quest counts as done for prerequisite logic.
    pub fn is_done(self) -> bool {
        matches!(self, Self::Complete | Self::Claimed)
    }

    /// A short label for chat and reports.
    pub fn label(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Unlocked => "unlocked",
            Self::Complete => "complete",
            Self::Claimed => "claimed",
        }
    }
}

/// One task's counters.
///
/// `counts` is keyed by the thing observed (`item`, `entity`, `tag`,
/// `kind|id`, `block`, `fluid`), so a multi-target task keeps one counter each.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgress {
    /// Per-key counters.
    pub counts: BTreeMap<String, u32>,
    /// Whether a one-shot task (advancement, checkbox, trigger) is done.
    pub done: bool,
}

impl TaskProgress {
    /// Add `amount` to `key`, saturating.
    pub fn add(&mut self, key: &str, amount: u32) {
        let counter = self.counts.entry(key.to_owned()).or_default();
        *counter = counter.saturating_add(amount);
    }

    /// Raise `key` to at least `value`.
    pub fn raise_to(&mut self, key: &str, value: u32) {
        let counter = self.counts.entry(key.to_owned()).or_default();
        if value > *counter {
            *counter = value;
        }
    }

    /// The counter for `key`.
    pub fn count(&self, key: &str) -> u32 {
        self.counts.get(key).copied().unwrap_or(0)
    }

    /// The greatest counter, useful for single-target tasks.
    pub fn total(&self) -> u32 {
        self.counts.values().copied().max().unwrap_or(0)
    }

    /// Reset every counter and the one-shot flag.
    pub fn reset(&mut self) {
        self.counts.clear();
        self.done = false;
    }
}

/// One quest's saved progress.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestProgress {
    /// The state machine position.
    pub status: QuestStatus,
    /// One entry per task, in book order.
    pub tasks: Vec<TaskProgress>,
    /// How many times a repeatable quest was claimed.
    #[serde(default)]
    pub repeats: u32,
    /// When the quest was last claimed, in caller-supplied seconds.
    #[serde(default)]
    pub claimed_at: Option<u64>,
    /// When the quest last became complete, in caller-supplied seconds.
    #[serde(default)]
    pub completed_at: Option<u64>,
}

impl QuestProgress {
    /// Fresh progress for `quest`: locked, every task empty.
    pub fn new(quest: &Quest) -> Self {
        Self {
            status: QuestStatus::Locked,
            tasks: vec![TaskProgress::default(); quest.tasks.len()],
            repeats: 0,
            claimed_at: None,
            completed_at: None,
        }
    }

    /// Reset the task counters but keep the claim history.
    pub fn reset_tasks(&mut self) {
        for task in &mut self.tasks {
            task.reset();
        }
        self.claimed_at = None;
        self.completed_at = None;
    }
}

/// Every quest's progress for one player.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// The per-quest entries.
    pub quests: BTreeMap<QuestId, QuestProgress>,
}

impl Progress {
    /// An empty progress.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensure every quest in `book` has an entry, keeping known state.
    pub fn ensure(&mut self, book: &QuestBook) {
        for chapter in book.chapters() {
            for quest in &chapter.quests {
                self.quests
                    .entry(quest.id.clone())
                    .or_insert_with(|| QuestProgress::new(quest));
            }
        }
    }

    /// The entry for `id`.
    pub fn get(&self, id: &QuestId) -> Option<&QuestProgress> {
        self.quests.get(id)
    }

    /// The mutable entry for `id`.
    pub fn get_mut(&mut self, id: &QuestId) -> Option<&mut QuestProgress> {
        self.quests.get_mut(id)
    }

    /// The state of `id`, defaulting to locked when absent.
    pub fn status(&self, id: &QuestId) -> QuestStatus {
        self.quests
            .get(id)
            .map_or(QuestStatus::Locked, |q| q.status)
    }

    /// How many quests are done or claimed.
    pub fn done_count(&self) -> usize {
        self.quests
            .values()
            .filter(|state| state.status.is_done())
            .count()
    }
}

/// A world position the location task can match, supplied by the host.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    /// The dimension.
    pub dimension: ResourceId,
    /// The biome, when the host knows it.
    pub biome: Option<ResourceId>,
    /// A structure id, when the host knows one.
    pub structure: Option<ResourceId>,
    /// Block coordinates.
    pub block: [i32; 3],
}

impl Position {
    /// A position in `dimension` with no biome or structure filter.
    pub fn new(dimension: ResourceId, block: [i32; 3]) -> Self {
        Self {
            dimension,
            biome: None,
            structure: None,
            block,
        }
    }

    /// The same position with a known biome.
    pub fn with_biome(mut self, biome: ResourceId) -> Self {
        self.biome = Some(biome);
        self
    }

    /// The same position with a known structure.
    pub fn with_structure(mut self, structure: ResourceId) -> Self {
        self.structure = Some(structure);
        self
    }
}

/// Something the game observed.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestEvent {
    /// The player picked up items.
    Pickup {
        /// The item.
        item: ResourceId,
        /// How many.
        count: u32,
    },
    /// The player picked up items carrying a tag.
    Tag {
        /// The tag.
        tag: ResourceId,
        /// How many.
        count: u32,
    },
    /// The player crafted an item.
    Craft {
        /// The item.
        item: ResourceId,
        /// How many.
        count: u32,
    },
    /// An advancement was earned.
    Advancement {
        /// The advancement id.
        id: ResourceId,
    },
    /// A named trigger fired.
    Trigger {
        /// The trigger id.
        id: ResourceId,
    },
    /// A mob was killed.
    Kill {
        /// The entity type.
        entity: ResourceId,
        /// How many.
        count: u32,
    },
    /// A statistic reached a value.
    Stat {
        /// The statistic kind.
        kind: ResourceId,
        /// The statistic id.
        id: ResourceId,
        /// Its value.
        value: u32,
    },
    /// The player ticked a checkbox.
    Checkbox {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: usize,
    },
    /// A block was broken.
    BlockBreak {
        /// The block id.
        block: ResourceId,
        /// How many.
        count: u32,
    },
    /// An item was used.
    InteractItem {
        /// The item.
        item: ResourceId,
        /// How many uses.
        count: u32,
    },
    /// An entity was interacted with.
    InteractEntity {
        /// The entity type.
        entity: ResourceId,
        /// How many.
        count: u32,
    },
    /// The player came near an entity.
    Meet {
        /// The entity type.
        entity: ResourceId,
        /// How many.
        count: u32,
    },
    /// The player handled a volume of fluid.
    Fluid {
        /// The fluid id.
        fluid: ResourceId,
        /// The volume in millibuckets.
        amount: u32,
    },
    /// Experience was collected.
    Experience {
        /// Points or levels.
        amount: u32,
        /// Whether `amount` counts levels.
        levels: bool,
    },
}

/// The host side of a claim: the world the engine is not allowed to own.
///
/// `take_many` and `give_all` are atomic: on `Err` they must leave the
/// inventory exactly as it was. The engine checks `can_take_many` and
/// `can_accept` first, so a well-behaved host never has to roll back.
pub trait ClaimHost {
    /// How many of `item` the player carries in total.
    fn item_count(&self, item: &ResourceId) -> u32;

    /// Whether one more `stack` fits.
    fn can_accept(&self, stack: &ItemStackSpec) -> bool;

    /// Remove every requirement, or nothing.
    fn take_many(&mut self, items: &[ItemRequirement]) -> Result<(), EngineError>;

    /// Add every stack, or nothing.
    fn give_all(&mut self, stacks: &[ItemStackSpec]) -> Result<(), EngineError>;

    /// Whether [`ClaimHost::drop_stack`] can place a stack in the world.
    fn can_drop(&self) -> bool {
        false
    }

    /// Drop one reward stack at the player, so a full inventory never loses it.
    ///
    /// The engine only calls this when `can_drop` is true and the stack does not fit.
    fn drop_stack(&mut self, stack: &ItemStackSpec) -> bool {
        let _ = stack;
        false
    }

    /// Award experience points or levels.
    fn add_experience(&mut self, amount: NonZeroU32, levels: bool);

    /// Record a direct quest unlock.
    fn unlock_quest(&mut self, quest: &QuestId);

    /// The player's experience points and levels, when the host knows them.
    fn experience(&self) -> (u32, u32) {
        (0, 0)
    }

    /// Spend experience points or levels.
    fn take_experience(&mut self, _amount: NonZeroU32, _levels: bool) -> Result<(), EngineError> {
        Err(EngineError::InsufficientExperience)
    }

    /// Resolve a loot table to the stacks it drops, when the host can.
    fn resolve_loot(&self, _table: &ResourceId, _rolls: NonZeroU32) -> Option<Vec<ItemStackSpec>> {
        None
    }

    /// Set a scoreboard value.
    fn set_scoreboard(&mut self, _objective: &str, _score: i32) {}

    /// Values available to a command reward's `VAR_NAME` placeholders.
    fn command_variables(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Whether every requirement is available, grouping duplicates.
    fn can_take_many(&self, items: &[ItemRequirement]) -> bool {
        let mut need: BTreeMap<&ResourceId, u64> = BTreeMap::new();
        for requirement in items {
            *need.entry(&requirement.item).or_default() += u64::from(requirement.count.get());
        }
        need.into_iter()
            .all(|(item, count)| u64::from(self.item_count(item)) >= count)
    }
}

/// Why a claim was refused.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EngineError {
    /// The quest is not in the book.
    UnknownQuest {
        /// The quest.
        quest: QuestId,
    },
    /// The quest has no progress entry.
    NotInitialized {
        /// The quest.
        quest: QuestId,
    },
    /// The tasks are not all done.
    NotComplete {
        /// The quest.
        quest: QuestId,
    },
    /// The rewards were already taken.
    AlreadyClaimed {
        /// The quest.
        quest: QuestId,
    },
    /// A choice reward was answered with no index or an index out of range.
    InvalidChoice {
        /// The quest.
        quest: QuestId,
        /// The index supplied, when one was.
        choice: Option<usize>,
    },
    /// The player lacks the items a consume task asks for.
    InsufficientItems,
    /// The player lacks the experience a consume task asks for.
    InsufficientExperience,
    /// The reward does not fit in the inventory.
    InventoryFull,
    /// A consuming task cannot be settled by this host yet.
    UnsupportedConsume {
        /// The task index.
        task: usize,
    },
    /// The host cannot resolve a loot table.
    UnresolvedLoot {
        /// The table.
        table: ResourceId,
    },
    /// The host refused an operation after its preconditions passed.
    HostRefused {
        /// What the host was doing.
        operation: &'static str,
    },
    /// A submit found nothing of the requested item in the inventory.
    NothingToSubmit,
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownQuest { quest } => write!(f, "unknown quest {quest}"),
            Self::NotInitialized { quest } => write!(f, "quest {quest} has no progress"),
            Self::NotComplete { quest } => write!(f, "quest {quest} is not complete"),
            Self::AlreadyClaimed { quest } => write!(f, "quest {quest} is already claimed"),
            Self::InvalidChoice { quest, choice } => match choice {
                Some(choice) => write!(f, "quest {quest} has no choice option {choice}"),
                None => write!(f, "quest {quest} needs a choice option"),
            },
            Self::InsufficientItems => f.write_str("the player does not have the required items"),
            Self::InsufficientExperience => {
                f.write_str("the player does not have the required experience")
            }
            Self::InventoryFull => f.write_str("the reward does not fit in the inventory"),
            Self::UnsupportedConsume { task } => {
                write!(f, "task {task} cannot consume its target on this host")
            }
            Self::UnresolvedLoot { table } => write!(f, "loot table {table} is not known here"),
            Self::HostRefused { operation } => write!(f, "the host refused {operation}"),
            Self::NothingToSubmit => f.write_str("there is nothing to hand in"),
        }
    }
}

impl std::error::Error for EngineError {}

/// What a successful claim did.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ClaimOutcome {
    /// The stacks handed out.
    pub granted: Vec<ItemStackSpec>,
    /// The items taken in.
    pub consumed: Vec<ItemRequirement>,
    /// Experience points or levels awarded.
    pub experience: Option<(NonZeroU32, bool)>,
    /// Quests unlocked directly.
    pub unlocked: Vec<QuestId>,
    /// Commands the host must run after the state is saved.
    pub commands: Vec<String>,
    /// Scoreboard updates already applied through the host.
    pub scoreboard: Vec<(String, i32)>,
    /// Whether the quest reset for another round.
    pub repeated: bool,
    /// Stacks that did not fit and were dropped at the player instead.
    pub dropped: Vec<ItemStackSpec>,
}

/// What a partial retrieval submission did.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SubmitOutcome {
    /// The items handed in by this call.
    pub handed_in: Vec<ItemRequirement>,
    /// Whether the task is now satisfied.
    pub done: bool,
    /// Quests that became complete because of this submission.
    pub completed: Vec<QuestId>,
}

/// The progression engine for one book.
pub struct Engine {
    book: Arc<QuestBook>,
}

impl Engine {
    /// An engine over `book`.
    pub fn new(book: Arc<QuestBook>) -> Self {
        Self { book }
    }

    /// The book.
    pub fn book(&self) -> &QuestBook {
        &self.book
    }

    /// Feed one observation to every matching task.
    ///
    /// Counters accumulate even for quests still locked, which matches
    /// BetterQuesting: the work is not lost by a late unlock.
    pub fn observe(&self, progress: &mut Progress, event: &QuestEvent) {
        progress.ensure(&self.book);
        let QuestEvent::Checkbox { quest, task } = event else {
            for chapter in self.book.chapters() {
                for quest in &chapter.quests {
                    let Some(state) = progress.quests.get_mut(&quest.id) else {
                        continue;
                    };
                    for (index, definition) in quest.tasks.iter().enumerate() {
                        let Some(state) = state.tasks.get_mut(index) else {
                            continue;
                        };
                        observe_task(definition, state, event);
                    }
                }
            }
            return;
        };
        let Some(definition) = self.book.quest(quest) else {
            return;
        };
        let Some(definition) = definition.tasks.get(*task) else {
            return;
        };
        if !matches!(definition, Task::Checkbox { .. }) {
            return;
        }
        if let Some(state) = progress.quests.get_mut(quest)
            && let Some(state) = state.tasks.get_mut(*task)
        {
            state.done = true;
        }
    }

    /// Feed one observation to one task only.
    ///
    /// This is what proximity tasks need: a meeting can count for one quest's
    /// radius and not another's on the same tick.
    pub fn observe_one(
        &self,
        progress: &mut Progress,
        quest_id: &QuestId,
        task_index: usize,
        event: &QuestEvent,
    ) {
        progress.ensure(&self.book);
        let Some(definition) = self
            .book
            .quest(quest_id)
            .and_then(|quest| quest.tasks.get(task_index))
        else {
            return;
        };
        let Some(state) = progress
            .quests
            .get_mut(quest_id)
            .and_then(|state| state.tasks.get_mut(task_index))
        else {
            return;
        };
        // Checkbox events carry the quest and task they target, so they bypass
        // `observe_task`; refuse a mismatched target instead of trusting it.
        if let QuestEvent::Checkbox { quest, task } = event {
            if quest == quest_id
                && *task == task_index
                && matches!(definition, Task::Checkbox { .. })
            {
                state.done = true;
            }
            return;
        }
        observe_task(definition, state, event);
    }

    /// Recompute unlock and completion states, returning newly completed quests.
    ///
    /// `position` lets location tasks match; pass `None` when the host has no
    /// player loaded. `now` is the caller's clock in seconds.
    pub fn evaluate_at(
        &self,
        progress: &mut Progress,
        position: Option<&Position>,
        now: u64,
    ) -> Vec<QuestId> {
        progress.ensure(&self.book);
        let mut completed = Vec::new();
        for id in self.book.order() {
            let Some(quest) = self.book.quest(id) else {
                continue;
            };
            let status = progress.status(id);

            // A claimed repeatable quest may become available again.
            if status == QuestStatus::Claimed {
                let Some(state) = progress.quests.get(id) else {
                    continue;
                };
                if !repeat_ready(quest, state, now) {
                    continue;
                }
                if let Some(state) = progress.quests.get_mut(id) {
                    state.status = QuestStatus::Locked;
                    state.reset_tasks();
                }
            }

            let status = progress.status(id);
            let prerequisites_done = quest
                .requires
                .iter()
                .filter(|prerequisite| progress.status(prerequisite).is_done())
                .count();
            let unlocked = quest
                .logic
                .is_satisfied(prerequisites_done, quest.requires.len());
            if !unlocked {
                if status != QuestStatus::Complete
                    && let Some(state) = progress.quests.get_mut(id)
                {
                    state.status = QuestStatus::Locked;
                }
                continue;
            }
            let Some(state) = progress.quests.get_mut(id) else {
                continue;
            };
            if state.status == QuestStatus::Locked {
                state.status = QuestStatus::Unlocked;
            }
            let done_tasks = quest
                .tasks
                .iter()
                .enumerate()
                .filter(|(index, task)| {
                    state
                        .tasks
                        .get(*index)
                        .is_some_and(|state| task_satisfied(task, state, position))
                })
                .count();
            let done = quest.task_logic.is_satisfied(done_tasks, quest.tasks.len());
            if done && state.status == QuestStatus::Unlocked {
                state.status = QuestStatus::Complete;
                state.completed_at = Some(now);
                completed.push(id.clone());
            }
        }
        completed
    }

    /// [`Engine::evaluate_at`] with a zero clock.
    pub fn evaluate(&self, progress: &mut Progress, position: Option<&Position>) -> Vec<QuestId> {
        self.evaluate_at(progress, position, 0)
    }

    /// Whether `quest` should be listed for this progress (visibility rules).
    pub fn is_visible(&self, progress: &Progress, quest: &Quest) -> bool {
        let status = progress.status(&quest.id);
        match quest.visibility {
            Visibility::Always => true,
            Visibility::Normal | Visibility::Unlocked => status != QuestStatus::Locked,
            Visibility::Chain => {
                status.is_done()
                    || quest
                        .requires
                        .iter()
                        .any(|prerequisite| progress.status(prerequisite).is_done())
            }
            Visibility::Hidden => false,
            Visibility::Completed => status.is_done(),
        }
    }

    /// Every visible quest, in dependency order.
    pub fn visible_quests<'a>(&'a self, progress: &Progress) -> Vec<&'a Quest> {
        self.book
            .quests_in_order()
            .filter(|quest| self.is_visible(progress, quest))
            .collect()
    }

    /// Settle retrieval and experience tasks from the host's current state,
    /// without consuming anything.
    ///
    /// This is `/bq_user detect` and the screen's Detect button. Returns the
    /// quests that became complete.
    pub fn detect(
        &self,
        progress: &mut Progress,
        host: &dyn ClaimHost,
        quest_id: &QuestId,
        position: Option<&Position>,
        now: u64,
    ) -> Result<Vec<QuestId>, EngineError> {
        let quest = self
            .book
            .quest(quest_id)
            .ok_or_else(|| EngineError::UnknownQuest {
                quest: quest_id.clone(),
            })?;
        progress.ensure(&self.book);
        let (points, levels) = host.experience();
        for (index, task) in quest.tasks.iter().enumerate() {
            let Some(state) = progress
                .quests
                .get_mut(quest_id)
                .and_then(|state| state.tasks.get_mut(index))
            else {
                continue;
            };
            match task {
                Task::Retrieval {
                    items,
                    detect: true,
                    ..
                } => {
                    for requirement in items {
                        state.raise_to(
                            &requirement.item.to_string(),
                            host.item_count(&requirement.item),
                        );
                    }
                }
                Task::Experience {
                    amount,
                    levels: is_levels,
                    ..
                } => {
                    let held = if *is_levels { levels } else { points };
                    state.raise_to(experience_key(*is_levels), held.min(amount.get()));
                }
                Task::Tag { .. } | Task::Fluid { .. } => {
                    // Tags and fluids are host-specific and are settled by the
                    // host's observation events; detect leaves them untouched.
                }
                _ => {}
            }
        }
        Ok(self.evaluate_at(progress, position, now))
    }

    /// Hand in as much of a retrieval (or experience) task as the player has.
    ///
    /// BetterQuesting's consume tasks are settled by the player: a partial hand-in removes
    /// what is available, adds it to the persisted counters, and leaves the rest for a later
    /// submission. Non-consume retrieval tasks are scan-only, so submitting them behaves like
    /// [`Engine::detect`] for that one task: nothing leaves the inventory.
    pub fn submit_task(
        &self,
        progress: &mut Progress,
        host: &mut dyn ClaimHost,
        quest_id: &QuestId,
        task_index: usize,
        now: u64,
    ) -> Result<SubmitOutcome, EngineError> {
        let quest = self
            .book
            .quest(quest_id)
            .ok_or_else(|| EngineError::UnknownQuest {
                quest: quest_id.clone(),
            })?;
        let Some(task) = quest.tasks.get(task_index) else {
            return Err(EngineError::NotInitialized {
                quest: quest_id.clone(),
            });
        };
        progress.ensure(&self.book);
        let Some(state) = progress
            .quests
            .get_mut(quest_id)
            .and_then(|state| state.tasks.get_mut(task_index))
        else {
            return Err(EngineError::NotInitialized {
                quest: quest_id.clone(),
            });
        };

        let mut handed_in = Vec::new();
        match task {
            Task::Retrieval {
                items,
                consume: true,
                ..
            } => {
                for requirement in items {
                    let key = requirement.item.to_string();
                    let missing = requirement.count.get().saturating_sub(state.count(&key));
                    if missing == 0 {
                        continue;
                    }
                    let available = host.item_count(&requirement.item);
                    let take = missing.min(available);
                    if take == 0 {
                        continue;
                    }
                    handed_in.push(ItemRequirement::new(
                        requirement.item.clone(),
                        NonZeroU32::new(take).unwrap_or(NonZeroU32::MIN),
                    ));
                }
                if handed_in.is_empty() {
                    return Err(EngineError::NothingToSubmit);
                }
                host.take_many(&handed_in)?;
                for requirement in &handed_in {
                    state.add(&requirement.item.to_string(), requirement.count.get());
                }
            }
            Task::Retrieval { items, .. } => {
                // Display-only retrieval: scan the inventory, take nothing.
                for requirement in items {
                    state.raise_to(
                        &requirement.item.to_string(),
                        host.item_count(&requirement.item),
                    );
                }
            }
            Task::Experience {
                amount,
                levels,
                consume: true,
            } => {
                let (points, level_count) = host.experience();
                let held = if *levels { level_count } else { points };
                let key = experience_key(*levels);
                let missing = amount.get().saturating_sub(state.count(key));
                let take = missing.min(held);
                if take == 0 {
                    return Err(EngineError::NothingToSubmit);
                }
                let take = NonZeroU32::new(take).unwrap_or(NonZeroU32::MIN);
                host.take_experience(take, *levels)?;
                state.add(key, take.get());
            }
            Task::Tag { consume: true, .. } | Task::Fluid { consume: true, .. } => {
                return Err(EngineError::UnsupportedConsume { task: task_index });
            }
            _ => return Err(EngineError::UnsupportedConsume { task: task_index }),
        }

        let done = progress
            .quests
            .get(quest_id)
            .and_then(|state| state.tasks.get(task_index))
            .is_some_and(|state| task_satisfied(task, state, None));
        let completed = self.evaluate_at(progress, None, now);
        Ok(SubmitOutcome {
            handed_in,
            done,
            completed,
        })
    }

    /// Detect every visible quest that has a detectable task.
    pub fn detect_all(
        &self,
        progress: &mut Progress,
        host: &dyn ClaimHost,
        position: Option<&Position>,
        now: u64,
    ) -> Vec<QuestId> {
        let ids: Vec<QuestId> =
            self.visible_quests(progress)
                .into_iter()
                .filter(|quest| {
                    quest.tasks.iter().any(|task| {
                        matches!(task, Task::Retrieval { .. } | Task::Experience { .. })
                    })
                })
                .map(|quest| quest.id.clone())
                .collect();
        let mut completed = Vec::new();
        for id in ids {
            if let Ok(mut newly) = self.detect(progress, host, &id, position, now) {
                completed.append(&mut newly);
            }
        }
        completed.sort();
        completed.dedup();
        completed
    }

    /// Claim `quest`'s rewards, atomically from the player's point of view.
    pub fn claim(
        &self,
        progress: &mut Progress,
        host: &mut dyn ClaimHost,
        quest_id: &QuestId,
        choice: Option<usize>,
    ) -> Result<ClaimOutcome, EngineError> {
        self.claim_at(progress, host, quest_id, choice, 0)
    }

    /// [`Engine::claim`] recording the claim time for repeat cooldowns.
    pub fn claim_at(
        &self,
        progress: &mut Progress,
        host: &mut dyn ClaimHost,
        quest_id: &QuestId,
        choice: Option<usize>,
        now: u64,
    ) -> Result<ClaimOutcome, EngineError> {
        let quest = self
            .book
            .quest(quest_id)
            .ok_or_else(|| EngineError::UnknownQuest {
                quest: quest_id.clone(),
            })?;
        progress.ensure(&self.book);
        let state = progress
            .quests
            .get(quest_id)
            .ok_or_else(|| EngineError::NotInitialized {
                quest: quest_id.clone(),
            })?;
        match state.status {
            QuestStatus::Complete => {}
            QuestStatus::Claimed => {
                return Err(EngineError::AlreadyClaimed {
                    quest: quest_id.clone(),
                });
            }
            _ => {
                return Err(EngineError::NotComplete {
                    quest: quest_id.clone(),
                });
            }
        }

        let chosen = match (quest.choice_options(), choice) {
            (Some(options), Some(index)) if index < options.len() => options.get(index).cloned(),
            (Some(_), _) => {
                return Err(EngineError::InvalidChoice {
                    quest: quest_id.clone(),
                    choice,
                });
            }
            (None, Some(_)) => {
                return Err(EngineError::InvalidChoice {
                    quest: quest_id.clone(),
                    choice,
                });
            }
            (None, None) => None,
        };

        let mut consumed = Vec::new();
        let mut consumed_experience: Option<(NonZeroU32, bool)> = None;
        for (index, task) in quest.tasks.iter().enumerate() {
            match task {
                Task::Retrieval {
                    items,
                    consume: true,
                    ..
                } => {
                    consumed.extend(items.iter().cloned());
                }
                Task::Experience {
                    amount,
                    levels,
                    consume: true,
                } => {
                    consumed_experience = Some((*amount, *levels));
                }
                Task::Tag { consume: true, .. } | Task::Fluid { consume: true, .. } => {
                    return Err(EngineError::UnsupportedConsume { task: index });
                }
                _ => {}
            }
        }

        let mut granted = Vec::new();
        let mut experience = None;
        let mut unlocked = Vec::new();
        let mut commands = Vec::new();
        let mut scoreboard = Vec::new();
        let variables = host.command_variables();
        for reward in &quest.rewards {
            match reward {
                Reward::Item { items } => granted.extend(items.iter().cloned()),
                Reward::Choice { .. } => {
                    if let Some(stack) = &chosen {
                        granted.push(stack.clone());
                    }
                }
                Reward::Experience { amount, levels } => {
                    experience = Some((*amount, *levels));
                }
                Reward::QuestUnlock { quest } => unlocked.push(quest.clone()),
                Reward::Command { command, .. } => {
                    commands.push(substitute_command(command, &variables));
                }
                Reward::Scoreboard { objective, score } => {
                    scoreboard.push((objective.clone(), *score));
                }
                Reward::Loot { table, rolls } => {
                    let stacks = host.resolve_loot(table, *rolls).ok_or_else(|| {
                        EngineError::UnresolvedLoot {
                            table: table.clone(),
                        }
                    })?;
                    granted.extend(stacks);
                }
            }
        }

        if !consumed.is_empty() && !host.can_take_many(&consumed) {
            return Err(EngineError::InsufficientItems);
        }
        if let Some((amount, levels)) = consumed_experience {
            let (points, level_count) = host.experience();
            let held = if levels { level_count } else { points };
            if held < amount.get() {
                return Err(EngineError::InsufficientExperience);
            }
        }
        // Split the rewards the inventory can take from the overflow. A host that can drop
        // stacks at the player keeps the claim possible; otherwise it is refused intact, so a
        // full inventory never silently loses a reward.
        let mut fitting = Vec::new();
        let mut overflow = Vec::new();
        for stack in granted {
            if host.can_accept(&stack) {
                fitting.push(stack);
            } else {
                overflow.push(stack);
            }
        }
        if !overflow.is_empty() && !host.can_drop() {
            return Err(EngineError::InventoryFull);
        }

        if !consumed.is_empty() {
            host.take_many(&consumed)
                .map_err(|_| EngineError::HostRefused {
                    operation: "take items",
                })?;
        }
        if let Some((amount, levels)) = consumed_experience {
            host.take_experience(amount, levels)
                .map_err(|_| EngineError::HostRefused {
                    operation: "take experience",
                })?;
        }
        if !fitting.is_empty() {
            host.give_all(&fitting)
                .map_err(|_| EngineError::HostRefused {
                    operation: "give items",
                })?;
        }
        for stack in &overflow {
            if !host.drop_stack(stack) {
                return Err(EngineError::HostRefused {
                    operation: "drop an overflowing reward",
                });
            }
        }
        if let Some((amount, levels)) = experience {
            host.add_experience(amount, levels);
        }
        for quest in &unlocked {
            host.unlock_quest(quest);
        }
        for (objective, score) in &scoreboard {
            host.set_scoreboard(objective, *score);
        }

        let state =
            progress
                .quests
                .get_mut(quest_id)
                .ok_or_else(|| EngineError::NotInitialized {
                    quest: quest_id.clone(),
                })?;
        state.status = QuestStatus::Claimed;
        state.claimed_at = Some(now);
        state.repeats = state.repeats.saturating_add(1);
        let repeats_left = quest
            .repeatable
            .and_then(|policy| policy.max_repeats)
            .is_none_or(|max| state.repeats < max.get());
        let repeated = quest.repeatable.is_some() && repeats_left;
        if repeated
            && quest
                .repeatable
                .is_some_and(|policy| policy.cooldown_seconds == 0)
        {
            state.status = QuestStatus::Unlocked;
            state.reset_tasks();
        }

        Ok(ClaimOutcome {
            granted: fitting,
            consumed,
            experience,
            unlocked,
            commands,
            scoreboard,
            repeated,
            dropped: overflow,
        })
    }

    /// Claim every complete quest that has no choice reward.
    pub fn claim_all(
        &self,
        progress: &mut Progress,
        host: &mut dyn ClaimHost,
        now: u64,
    ) -> Vec<(QuestId, ClaimOutcome)> {
        let ids: Vec<QuestId> = self
            .book
            .order()
            .iter()
            .filter(|id| progress.status(id) == QuestStatus::Complete)
            .filter(|id| {
                self.book
                    .quest(id)
                    .is_some_and(|quest| quest.choice_options().is_none())
            })
            .cloned()
            .collect();
        let mut outcomes = Vec::new();
        for id in ids {
            if let Ok(outcome) = self.claim_at(progress, host, &id, None, now) {
                outcomes.push((id, outcome));
            }
        }
        outcomes
    }

    /// Mark `quest` complete for an operator, whatever its tasks say.
    pub fn force_complete(
        &self,
        progress: &mut Progress,
        quest_id: &QuestId,
    ) -> Result<(), EngineError> {
        let quest = self
            .book
            .quest(quest_id)
            .ok_or_else(|| EngineError::UnknownQuest {
                quest: quest_id.clone(),
            })?;
        progress.ensure(&self.book);
        let state =
            progress
                .quests
                .get_mut(quest_id)
                .ok_or_else(|| EngineError::NotInitialized {
                    quest: quest_id.clone(),
                })?;
        state.status = QuestStatus::Complete;
        for (index, task) in quest.tasks.iter().enumerate() {
            if let Some(task_state) = state.tasks.get_mut(index) {
                task_state.done = true;
                fill_counters(task, task_state);
            }
        }
        Ok(())
    }

    /// Forget one quest's progress.
    pub fn reset_quest(&self, progress: &mut Progress, quest_id: &QuestId) {
        if let Some(quest) = self.book.quest(quest_id) {
            progress
                .quests
                .insert(quest_id.clone(), QuestProgress::new(quest));
        }
    }

    /// Forget every quest's progress and reinsert defaults.
    pub fn reset_all(&self, progress: &mut Progress) {
        *progress = Progress::new();
        progress.ensure(&self.book);
    }

    /// Allow a claim again without touching the task counters.
    pub fn claim_reset(&self, progress: &mut Progress, quest_id: &QuestId) -> bool {
        let Some(state) = progress.quests.get_mut(quest_id) else {
            return false;
        };
        if state.status != QuestStatus::Claimed {
            return false;
        }
        state.status = QuestStatus::Complete;
        state.claimed_at = None;
        true
    }
}

fn experience_key(levels: bool) -> &'static str {
    if levels { XP_LEVELS } else { XP_POINTS }
}

fn repeat_ready(quest: &Quest, state: &QuestProgress, now: u64) -> bool {
    let Some(policy) = quest.repeatable else {
        return false;
    };
    if let Some(max) = policy.max_repeats
        && state.repeats >= max.get()
    {
        return false;
    }
    let start = if policy.relative {
        state.completed_at.or(state.claimed_at)
    } else {
        state.claimed_at
    };
    let Some(start) = start else {
        return true;
    };
    now >= start.saturating_add(policy.cooldown_seconds)
}

fn observe_task(definition: &Task, state: &mut TaskProgress, event: &QuestEvent) {
    match (definition, event) {
        (Task::Retrieval { items, .. }, QuestEvent::Pickup { item, count }) => {
            if items.iter().any(|required| &required.item == item) {
                state.add(&item.to_string(), *count);
            }
        }
        (
            Task::Tag { tag, .. },
            QuestEvent::Tag {
                tag: observed,
                count,
            },
        ) if tag == observed => {
            state.add(&tag.to_string(), *count);
        }
        (
            Task::Crafting { items },
            QuestEvent::Craft {
                item: observed,
                count,
            },
        ) if items.iter().any(|required| &required.item == observed) => {
            state.add(&observed.to_string(), *count);
        }
        (Task::Advancement { id }, QuestEvent::Advancement { id: observed }) if id == observed => {
            state.done = true;
        }
        (Task::Trigger { id }, QuestEvent::Trigger { id: observed }) if id == observed => {
            state.done = true;
        }
        (
            Task::Kill { entity, .. },
            QuestEvent::Kill {
                entity: observed,
                count,
            },
        ) if entity == observed => {
            state.add(&entity.to_string(), *count);
        }
        (
            Task::Stat { kind, id, .. },
            QuestEvent::Stat {
                kind: observed_kind,
                id: observed_id,
                value,
            },
        ) if kind == observed_kind && id == observed_id => {
            state.raise_to(&format!("{kind}|{id}"), *value);
        }
        (
            Task::BlockBreak { block, .. },
            QuestEvent::BlockBreak {
                block: observed,
                count,
            },
        ) if block == observed => {
            state.add(&block.to_string(), *count);
        }
        (
            Task::InteractItem { item, .. },
            QuestEvent::InteractItem {
                item: observed,
                count,
            },
        ) if item == observed => {
            state.add(&item.to_string(), *count);
        }
        (
            Task::InteractEntity { entity, .. },
            QuestEvent::InteractEntity {
                entity: observed,
                count,
            },
        ) if entity == observed => {
            state.add(&entity.to_string(), *count);
        }
        (
            Task::Meeting { entity, .. },
            QuestEvent::Meet {
                entity: observed,
                count,
            },
        ) if entity == observed => {
            state.add(&entity.to_string(), *count);
        }
        (
            Task::Fluid { fluid, .. },
            QuestEvent::Fluid {
                fluid: observed,
                amount,
            },
        ) if fluid == observed => {
            state.add(&fluid.to_string(), *amount);
        }
        (
            Task::Experience {
                levels: is_levels, ..
            },
            QuestEvent::Experience { amount, levels },
        ) if is_levels == levels => {
            state.add(experience_key(*levels), *amount);
        }
        _ => {}
    }
}

/// Whether one task is satisfied by its counters and the host position.
///
/// The screen uses it for per-task ticks; the engine uses it for completion.
pub fn task_satisfied(task: &Task, state: &TaskProgress, position: Option<&Position>) -> bool {
    match task {
        Task::Retrieval { items, .. } => items
            .iter()
            .all(|required| state.count(&required.item.to_string()) >= required.count.get()),
        Task::Tag { tag, count, .. } => state.count(&tag.to_string()) >= count.get(),
        Task::Crafting { items } => items
            .iter()
            .all(|required| state.count(&required.item.to_string()) >= required.count.get()),
        Task::Advancement { .. } | Task::Checkbox { .. } | Task::Trigger { .. } => state.done,
        Task::Unknown { .. } => state.done,
        Task::Kill { entity, count } => state.count(&entity.to_string()) >= count.get(),
        Task::Stat { kind, id, count } => state.count(&format!("{kind}|{id}")) >= count.get(),
        Task::Location {
            dimension,
            biome,
            bounds,
            range,
            structure,
        } => position.is_some_and(|position| {
            &position.dimension == dimension
                && biome
                    .as_ref()
                    .is_none_or(|biome| position.biome.as_ref() == Some(biome))
                && structure
                    .as_ref()
                    .is_none_or(|structure| position.structure.as_ref() == Some(structure))
                && bounds.is_none_or(|bounds| {
                    bounds.contains(position.block)
                        && range.is_none_or(|range| bounds.within(position.block, range))
                })
        }),
        Task::Experience { amount, levels, .. } => {
            state.count(experience_key(*levels)) >= amount.get()
        }
        Task::BlockBreak { block, count } => state.count(&block.to_string()) >= count.get(),
        Task::Meeting { entity, count, .. } => state.count(&entity.to_string()) >= count.get(),
        Task::Fluid { fluid, amount, .. } => state.count(&fluid.to_string()) >= amount.get(),
        Task::InteractItem { item, count } => state.count(&item.to_string()) >= count.get(),
        Task::InteractEntity { entity, count } => state.count(&entity.to_string()) >= count.get(),
    }
}

/// How far one task has progressed, from 0 to 100.
pub fn task_percent(task: &Task, state: &TaskProgress, position: Option<&Position>) -> u8 {
    if task_satisfied(task, state, position) {
        return 100;
    }
    let (current, required) = task_progress(task, state);
    if required == 0 {
        return 0;
    }
    ((u64::from(current) * 100) / u64::from(required)).min(100) as u8
}

/// The `(current, required)` counters a task shows.
pub fn task_progress(task: &Task, state: &TaskProgress) -> (u32, u32) {
    match task {
        Task::Retrieval { items, .. } | Task::Crafting { items } => {
            let current = items
                .iter()
                .map(|item| state.count(&item.item.to_string()).min(item.count.get()))
                .sum();
            let required = items.iter().map(|item| item.count.get()).sum();
            (current, required)
        }
        Task::Tag { tag, count, .. } => (state.count(&tag.to_string()), count.get()),
        Task::Kill { entity, count } => (state.count(&entity.to_string()), count.get()),
        Task::Stat { kind, id, count } => (state.count(&format!("{kind}|{id}")), count.get()),
        Task::Experience { amount, levels, .. } => {
            (state.count(experience_key(*levels)), amount.get())
        }
        Task::BlockBreak { block, count } => (state.count(&block.to_string()), count.get()),
        Task::Meeting { entity, count, .. } => (state.count(&entity.to_string()), count.get()),
        Task::Fluid { fluid, amount, .. } => (state.count(&fluid.to_string()), amount.get()),
        Task::InteractItem { item, count } => (state.count(&item.to_string()), count.get()),
        Task::InteractEntity { entity, count } => (state.count(&entity.to_string()), count.get()),
        Task::Advancement { .. }
        | Task::Location { .. }
        | Task::Checkbox { .. }
        | Task::Trigger { .. }
        | Task::Unknown { .. } => (u32::from(state.done), 1),
    }
}

fn fill_counters(task: &Task, state: &mut TaskProgress) {
    match task {
        Task::Retrieval { items, .. } | Task::Crafting { items } => {
            for item in items {
                state.raise_to(&item.item.to_string(), item.count.get());
            }
        }
        Task::Tag { tag, count, .. } => state.raise_to(&tag.to_string(), count.get()),
        Task::Kill { entity, count } => state.raise_to(&entity.to_string(), count.get()),
        Task::Stat { kind, id, count } => {
            state.raise_to(&format!("{kind}|{id}"), count.get());
        }
        Task::Experience { amount, levels, .. } => {
            state.raise_to(experience_key(*levels), amount.get());
        }
        Task::BlockBreak { block, count } => state.raise_to(&block.to_string(), count.get()),
        Task::Meeting { entity, count, .. } => state.raise_to(&entity.to_string(), count.get()),
        Task::Fluid { fluid, amount, .. } => state.raise_to(&fluid.to_string(), amount.get()),
        Task::InteractItem { item, count } => state.raise_to(&item.to_string(), count.get()),
        Task::InteractEntity { entity, count } => {
            state.raise_to(&entity.to_string(), count.get());
        }
        _ => {}
    }
}

/// Replace `VAR_NAME` and `{VAR_NAME}` placeholders in a command reward.
///
/// Only names the host supplied are substituted; an unknown placeholder is
/// left verbatim so a typo is visible rather than silently becoming empty.
pub fn substitute_command(command: &str, variables: &BTreeMap<String, String>) -> String {
    let mut output = String::with_capacity(command.len());
    let bytes = command.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'{'
            && let Some(end) = command[index + 1..].find('}')
        {
            let name = &command[index + 1..index + 1 + end];
            if let Some(value) = variables.get(name) {
                output.push_str(value);
                index += end + 2;
                continue;
            }
        }
        if bytes[index].is_ascii_uppercase() {
            let start = index;
            let mut end = index;
            while end < bytes.len()
                && (bytes[end].is_ascii_uppercase()
                    || bytes[end].is_ascii_digit()
                    || bytes[end] == b'_')
            {
                end += 1;
            }
            let name = &command[start..end];
            if end > start && variables.contains_key(name) {
                output.push_str(&variables[name]);
            } else {
                output.push_str(name);
            }
            index = end;
            continue;
        }
        let character = command[index..].chars().next().unwrap_or('\0');
        output.push(character);
        index += character.len_utf8();
    }
    output
}

/// A default repeat policy helper used by importers and tests.
pub fn repeat_policy(seconds: u64, relative: bool, cap: Option<NonZeroU32>) -> RepeatPolicy {
    RepeatPolicy {
        cooldown_seconds: seconds,
        relative,
        max_repeats: cap,
    }
}

/// A task's bounds helper shared by import and UI.
pub fn location_center(bounds: &Bounds3i) -> [i32; 3] {
    bounds.center()
}

/// A small in-memory [`ClaimHost`] used by tests and headless tools.
pub mod testing {
    use super::*;
    use std::collections::BTreeSet;

    /// An inventory with a total item capacity.
    #[derive(Clone, Debug, Default)]
    pub struct FakeHost {
        /// Item -> count.
        pub items: BTreeMap<String, u32>,
        /// Total item capacity.
        pub capacity: u32,
        /// Experience points held/awarded, depending on the test.
        pub experience: u32,
        /// Experience levels held/awarded.
        pub levels: u32,
        /// Quests unlocked directly.
        pub unlocked: BTreeSet<QuestId>,
        /// Loot tables this host can resolve.
        pub loot: BTreeMap<String, Vec<ItemStackSpec>>,
        /// Scoreboard updates applied.
        pub scoreboard: BTreeMap<String, i32>,
        /// Command variables.
        pub variables: BTreeMap<String, String>,
        /// Whether the host can drop overflow stacks at the player.
        pub allow_drop: bool,
        /// Stacks the host dropped instead of refusing a claim.
        pub dropped: Vec<ItemStackSpec>,
    }

    impl FakeHost {
        /// A host with `capacity` total items.
        pub fn with_capacity(capacity: u32) -> Self {
            Self {
                capacity,
                ..Self::default()
            }
        }

        /// Add items without capacity checks (test setup).
        pub fn put(&mut self, item: &str, count: u32) {
            *self.items.entry(item.to_owned()).or_default() += count;
        }

        /// How many items are held.
        pub fn used(&self) -> u32 {
            self.items.values().copied().sum()
        }
    }

    impl ClaimHost for FakeHost {
        fn item_count(&self, item: &ResourceId) -> u32 {
            self.items.get(&item.to_string()).copied().unwrap_or(0)
        }

        fn can_accept(&self, stack: &ItemStackSpec) -> bool {
            self.used().saturating_add(stack.count.get()) <= self.capacity
        }

        fn take_many(&mut self, items: &[ItemRequirement]) -> Result<(), EngineError> {
            if !self.can_take_many(items) {
                return Err(EngineError::InsufficientItems);
            }
            let mut need: BTreeMap<String, u32> = BTreeMap::new();
            for requirement in items {
                *need.entry(requirement.item.to_string()).or_default() += requirement.count.get();
            }
            for (item, count) in need {
                if let Some(have) = self.items.get_mut(&item) {
                    *have -= count;
                } else {
                    return Err(EngineError::InsufficientItems);
                }
            }
            self.items.retain(|_, count| *count > 0);
            Ok(())
        }

        fn give_all(&mut self, stacks: &[ItemStackSpec]) -> Result<(), EngineError> {
            if !stacks.iter().all(|stack| self.can_accept(stack)) {
                return Err(EngineError::InventoryFull);
            }
            for stack in stacks {
                self.put(&stack.item.to_string(), stack.count.get());
            }
            Ok(())
        }

        fn add_experience(&mut self, amount: NonZeroU32, levels: bool) {
            if levels {
                self.levels = self.levels.saturating_add(amount.get());
            } else {
                self.experience = self.experience.saturating_add(amount.get());
            }
        }

        fn unlock_quest(&mut self, quest: &QuestId) {
            self.unlocked.insert(quest.clone());
        }

        fn experience(&self) -> (u32, u32) {
            (self.experience, self.levels)
        }

        fn take_experience(&mut self, amount: NonZeroU32, levels: bool) -> Result<(), EngineError> {
            if levels {
                if self.levels < amount.get() {
                    return Err(EngineError::InsufficientExperience);
                }
                self.levels -= amount.get();
            } else {
                if self.experience < amount.get() {
                    return Err(EngineError::InsufficientExperience);
                }
                self.experience -= amount.get();
            }
            Ok(())
        }

        fn resolve_loot(
            &self,
            table: &ResourceId,
            rolls: NonZeroU32,
        ) -> Option<Vec<ItemStackSpec>> {
            let base = self.loot.get(&table.to_string())?;
            let mut stacks = Vec::new();
            for _ in 0..rolls.get() {
                stacks.extend(base.iter().cloned());
            }
            Some(stacks)
        }

        fn set_scoreboard(&mut self, objective: &str, score: i32) {
            self.scoreboard.insert(objective.to_owned(), score);
        }

        fn command_variables(&self) -> BTreeMap<String, String> {
            self.variables.clone()
        }

        fn can_drop(&self) -> bool {
            self.allow_drop
        }

        fn drop_stack(&mut self, stack: &ItemStackSpec) -> bool {
            if !self.allow_drop {
                return false;
            }
            self.dropped.push(stack.clone());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ChapterId;
    use crate::model::{Chapter, ItemStackSpec, Quest, Reward};
    use std::num::NonZeroU32;

    fn nz(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn book() -> Arc<QuestBook> {
        let quest = Quest::new(QuestId::new("a").unwrap(), "A")
            .task(Task::Checkbox { label: "ok".into() })
            .reward(Reward::Item {
                items: vec![ItemStackSpec::new(
                    ResourceId::new("minecraft:stone").unwrap(),
                    nz(2),
                )],
            });
        Arc::new(
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap(),
        )
    }

    #[test]
    fn a_checkbox_completes_and_claim_pays_once() {
        let engine = Engine::new(book());
        let mut progress = Progress::new();
        let id = QuestId::new("a").unwrap();
        engine.observe(
            &mut progress,
            &QuestEvent::Checkbox {
                quest: id.clone(),
                task: 0,
            },
        );
        assert_eq!(engine.evaluate(&mut progress, None), vec![id.clone()]);
        let mut host = testing::FakeHost::with_capacity(10);
        let outcome = engine.claim(&mut progress, &mut host, &id, None).unwrap();
        assert_eq!(outcome.granted.len(), 1);
        assert_eq!(host.item_count(&ResourceId::new("stone").unwrap()), 2);
        assert_eq!(
            engine.claim(&mut progress, &mut host, &id, None),
            Err(EngineError::AlreadyClaimed { quest: id })
        );
    }

    #[test]
    fn observe_one_ticks_only_the_matching_checkbox() {
        let engine = Engine::new(book());
        let id = QuestId::new("a").unwrap();
        let mut progress = Progress::new();

        // A checkbox aimed at another quest or another task must not tick.
        engine.observe_one(
            &mut progress,
            &id,
            0,
            &QuestEvent::Checkbox {
                quest: QuestId::new("elsewhere").unwrap(),
                task: 0,
            },
        );
        engine.observe_one(
            &mut progress,
            &id,
            0,
            &QuestEvent::Checkbox {
                quest: id.clone(),
                task: 1,
            },
        );
        assert_eq!(progress.status(&id), QuestStatus::Locked);
        assert!(engine.evaluate(&mut progress, None).is_empty());

        // The matching event ticks the checkbox and completes the quest.
        engine.observe_one(
            &mut progress,
            &id,
            0,
            &QuestEvent::Checkbox {
                quest: id.clone(),
                task: 0,
            },
        );
        assert!(progress.quests[&id].tasks[0].done);
        assert_eq!(engine.evaluate(&mut progress, None), vec![id.clone()]);
        let mut host = testing::FakeHost::with_capacity(10);
        let outcome = engine.claim(&mut progress, &mut host, &id, None).unwrap();
        assert_eq!(outcome.granted.len(), 1);
    }

    #[test]
    fn detect_only_scans_tasks_that_opt_in() {
        let quest = Quest::new(QuestId::new("a").unwrap(), "A").task(Task::Retrieval {
            items: vec![crate::model::ItemRequirement::new(
                ResourceId::new("minecraft:stone").unwrap(),
                nz(1),
            )],
            consume: false,
            ignore_nbt: true,
            partial_match: false,
            detect: false,
        });
        let engine = Engine::new(Arc::new(
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap(),
        ));
        let mut progress = Progress::new();
        let mut host = testing::FakeHost::with_capacity(8);
        host.put("minecraft:stone", 1);
        let _ = engine
            .detect(&mut progress, &host, &QuestId::new("a").unwrap(), None, 0)
            .unwrap();
        assert_eq!(
            progress.status(&QuestId::new("a").unwrap()),
            QuestStatus::Unlocked
        );
    }

    #[test]
    fn command_substitution_only_replaces_known_names() {
        let variables = BTreeMap::from([
            ("PLAYER".to_owned(), "alice".to_owned()),
            ("QUEST".to_owned(), "1steel".to_owned()),
        ]);
        assert_eq!(
            substitute_command("give {PLAYER} diamond; say PLAYER done QUEST", &variables),
            "give alice diamond; say alice done 1steel"
        );
        assert_eq!(substitute_command("say UNKNOWN", &variables), "say UNKNOWN");
        // GTNH command rewards spell the same idea as bare VAR_NAME / VAR_UUID tokens.
        let legacy = BTreeMap::from([
            ("VAR_NAME".to_owned(), "alice".to_owned()),
            ("VAR_UUID".to_owned(), "0000-1111".to_owned()),
        ]);
        assert_eq!(
            substitute_command("say VAR_NAME done VAR_UUID", &legacy),
            "say alice done 0000-1111"
        );
        assert_eq!(
            substitute_command("say {VAR_NAME} {VAR_UUID}", &legacy),
            "say alice 0000-1111"
        );
    }

    #[test]
    fn task_percent_is_bounded() {
        let task = Task::Kill {
            entity: ResourceId::new("minecraft:zombie").unwrap(),
            count: nz(3),
        };
        let mut state = TaskProgress::default();
        assert_eq!(task_percent(&task, &state, None), 0);
        state.add("minecraft:zombie", 1);
        assert_eq!(task_percent(&task, &state, None), 33);
        state.add("minecraft:zombie", 2);
        assert_eq!(task_percent(&task, &state, None), 100);
    }

    fn submit_book(consume: bool) -> (Arc<QuestBook>, QuestId) {
        let id = QuestId::new("a").unwrap();
        let quest = Quest::new(id.clone(), "A")
            .task(Task::Retrieval {
                items: vec![crate::model::ItemRequirement::new(
                    ResourceId::new("minecraft:stone").unwrap(),
                    nz(5),
                )],
                consume,
                ignore_nbt: true,
                partial_match: true,
                detect: !consume,
            })
            .reward(Reward::Item {
                items: vec![ItemStackSpec::new(
                    ResourceId::new("minecraft:stone").unwrap(),
                    nz(2),
                )],
            });
        let book =
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap();
        (Arc::new(book), id)
    }

    #[test]
    fn a_consume_task_is_handed_in_partially_and_persists() {
        let (book, id) = submit_book(true);
        let engine = Engine::new(book);
        let mut progress = Progress::new();
        let mut host = testing::FakeHost::with_capacity(64);
        host.put("minecraft:stone", 2);

        let first = engine
            .submit_task(&mut progress, &mut host, &id, 0, 0)
            .unwrap();
        assert_eq!(first.handed_in.len(), 1);
        assert_eq!(first.handed_in[0].count.get(), 2);
        assert!(!first.done);
        assert_eq!(
            host.item_count(&ResourceId::new("minecraft:stone").unwrap()),
            0
        );
        assert_eq!(
            progress.get(&id).unwrap().tasks[0].count("minecraft:stone"),
            2
        );

        // Nothing left: the hand-in is refused, and the counters stay where they were.
        assert_eq!(
            engine.submit_task(&mut progress, &mut host, &id, 0, 0),
            Err(EngineError::NothingToSubmit)
        );
        assert_eq!(
            progress.get(&id).unwrap().tasks[0].count("minecraft:stone"),
            2
        );

        host.put("minecraft:stone", 5);
        let second = engine
            .submit_task(&mut progress, &mut host, &id, 0, 0)
            .unwrap();
        assert_eq!(second.handed_in[0].count.get(), 3);
        assert!(second.done);
        assert_eq!(second.completed, vec![id.clone()]);
        assert_eq!(
            host.item_count(&ResourceId::new("minecraft:stone").unwrap()),
            2
        );
    }

    #[test]
    fn a_detect_only_task_is_scanned_without_consuming() {
        let (book, id) = submit_book(false);
        let engine = Engine::new(book);
        let mut progress = Progress::new();
        let mut host = testing::FakeHost::with_capacity(64);
        host.put("minecraft:stone", 5);
        let outcome = engine
            .submit_task(&mut progress, &mut host, &id, 0, 0)
            .unwrap();
        assert!(outcome.handed_in.is_empty());
        assert!(outcome.done);
        assert_eq!(
            host.item_count(&ResourceId::new("minecraft:stone").unwrap()),
            5
        );
    }

    #[test]
    fn a_consuming_experience_task_hands_in_what_the_player_has() {
        let id = QuestId::new("a").unwrap();
        let quest = Quest::new(id.clone(), "A").task(Task::Experience {
            amount: nz(30),
            levels: false,
            consume: true,
        });
        let engine = Engine::new(Arc::new(
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap(),
        ));
        let mut progress = Progress::new();
        let mut host = testing::FakeHost::with_capacity(8);
        host.experience = 12;
        let outcome = engine
            .submit_task(&mut progress, &mut host, &id, 0, 0)
            .unwrap();
        assert_eq!(outcome.handed_in.len(), 0);
        assert_eq!(host.experience, 0);
        assert!(!outcome.done);
        assert_eq!(
            progress.get(&id).unwrap().tasks[0].count("experience:points"),
            12
        );
    }

    #[test]
    fn a_full_inventory_drops_the_overflow_instead_of_losing_it() {
        let (book, id) = submit_book(false);
        let engine = Engine::new(book);
        let mut progress = Progress::new();
        engine.force_complete(&mut progress, &id).unwrap();
        let mut host = testing::FakeHost::with_capacity(0);
        host.allow_drop = true;
        let outcome = engine.claim(&mut progress, &mut host, &id, None).unwrap();
        assert!(outcome.granted.is_empty());
        assert_eq!(outcome.dropped.len(), 1);
        assert_eq!(outcome.dropped[0].item.to_string(), "minecraft:stone");
        assert_eq!(progress.status(&id), QuestStatus::Claimed);
    }

    #[test]
    fn a_full_inventory_without_drop_support_refuses_the_claim_intact() {
        let (book, id) = submit_book(false);
        let engine = Engine::new(book);
        let mut progress = Progress::new();
        engine.force_complete(&mut progress, &id).unwrap();
        let mut host = testing::FakeHost::with_capacity(0);
        assert_eq!(
            engine.claim(&mut progress, &mut host, &id, None),
            Err(EngineError::InventoryFull)
        );
        assert_eq!(progress.status(&id), QuestStatus::Complete);
    }
}
