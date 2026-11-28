//! Progression and transactional rewards.
//!
//! The engine is host-agnostic. It owns the state machine
//! `Locked → Unlocked → Complete → Claimed` and the task counters; the host
//! owns the world (inventory, experience, advancements, position). A claim
//! checks every precondition before it mutates anything: an item handed in and
//! a reward handed out either both happen or neither does.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::id::{QuestId, ResourceId};
use crate::model::{ItemRequirement, ItemStackSpec, Quest, QuestBook, Task, Visibility};

/// Where a quest stands for one player.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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
}

/// One task's counters.
///
/// `counts` is keyed by the thing observed (`item`, `entity`, `tag`,
/// `kind|id`), so a retrieval task with several items keeps one counter each.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskProgress {
    /// Per-key counters.
    pub counts: BTreeMap<String, u32>,
    /// Whether a one-shot task (advancement, checkbox) is done.
    pub done: bool,
}

impl TaskProgress {
    fn add(&mut self, key: &str, amount: u32) {
        let counter = self.counts.entry(key.to_owned()).or_default();
        *counter = counter.saturating_add(amount);
    }

    fn raise_to(&mut self, key: &str, value: u32) {
        let counter = self.counts.entry(key.to_owned()).or_default();
        if value > *counter {
            *counter = value;
        }
    }

    /// The counter for `key`.
    pub fn count(&self, key: &str) -> u32 {
        self.counts.get(key).copied().unwrap_or(0)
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
    pub repeats: u32,
}

impl QuestProgress {
    /// Fresh progress for `quest`: locked, every task empty.
    pub fn new(quest: &Quest) -> Self {
        Self {
            status: QuestStatus::Locked,
            tasks: vec![TaskProgress::default(); quest.tasks.len()],
            repeats: 0,
        }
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

    /// The state of `id`, defaulting to locked when absent.
    pub fn status(&self, id: &QuestId) -> QuestStatus {
        self.quests
            .get(id)
            .map_or(QuestStatus::Locked, |q| q.status)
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
    /// Block coordinates.
    pub block: [i32; 3],
}

impl Position {
    /// A position in `dimension` with no biome filter.
    pub fn new(dimension: ResourceId, block: [i32; 3]) -> Self {
        Self {
            dimension,
            biome: None,
            block,
        }
    }

    /// The same position with a known biome.
    pub fn with_biome(mut self, biome: ResourceId) -> Self {
        self.biome = Some(biome);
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

    /// Award experience points or levels.
    fn add_experience(&mut self, amount: NonZeroU32, levels: bool);

    /// Record a direct quest unlock.
    fn unlock_quest(&mut self, quest: &QuestId);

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
    /// The reward does not fit in the inventory.
    InventoryFull,
    /// A consuming tag task cannot be settled by this host yet.
    UnsupportedConsume {
        /// The task index.
        task: usize,
    },
    /// The host refused an operation after its preconditions passed.
    HostRefused {
        /// What the host was doing.
        operation: &'static str,
    },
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
            Self::InventoryFull => f.write_str("the reward does not fit in the inventory"),
            Self::UnsupportedConsume { task } => {
                write!(f, "task {task} cannot consume a tag on this host")
            }
            Self::HostRefused { operation } => write!(f, "the host refused {operation}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// What a successful claim did.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimOutcome {
    /// The stacks handed out.
    pub granted: Vec<ItemStackSpec>,
    /// The items taken in.
    pub consumed: Vec<ItemRequirement>,
    /// Experience points or levels awarded.
    pub experience: Option<(NonZeroU32, bool)>,
    /// Quests unlocked directly.
    pub unlocked: Vec<QuestId>,
    /// Whether the quest reset for another round.
    pub repeated: bool,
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

    /// Recompute unlock and completion states, returning newly completed quests.
    ///
    /// `position` lets location tasks match; pass `None` when the host has no
    /// player loaded. Calling this is cheap enough for a throttled tick.
    pub fn evaluate(&self, progress: &mut Progress, position: Option<&Position>) -> Vec<QuestId> {
        progress.ensure(&self.book);
        let mut completed = Vec::new();
        for id in self.book.order() {
            let quest = self
                .book
                .quest(id)
                .expect("the order only names quests in the book");
            let status = progress.status(id);
            if status == QuestStatus::Claimed {
                continue;
            }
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
            let done = quest.tasks.iter().enumerate().all(|(index, task)| {
                state
                    .tasks
                    .get(index)
                    .is_some_and(|state| task_satisfied(task, state, position))
            });
            if done && state.status == QuestStatus::Unlocked {
                state.status = QuestStatus::Complete;
                completed.push(id.clone());
            }
        }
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

        let choice_reward = quest.rewards.iter().find_map(|reward| match reward {
            crate::model::Reward::Choice { options } => Some(options),
            _ => None,
        });
        let chosen = match (choice_reward, choice) {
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
        for (index, task) in quest.tasks.iter().enumerate() {
            match task {
                Task::Retrieval {
                    items,
                    consume: true,
                    ..
                } => {
                    consumed.extend(items.iter().cloned());
                }
                Task::Tag { consume: true, .. } => {
                    return Err(EngineError::UnsupportedConsume { task: index });
                }
                _ => {}
            }
        }

        let mut granted = Vec::new();
        let mut experience = None;
        let mut unlocked = Vec::new();
        for reward in &quest.rewards {
            match reward {
                crate::model::Reward::Item { items } => granted.extend(items.iter().cloned()),
                crate::model::Reward::Choice { .. } => {
                    if let Some(stack) = &chosen {
                        granted.push(stack.clone());
                    }
                }
                crate::model::Reward::Experience { amount, levels } => {
                    experience = Some((*amount, *levels));
                }
                crate::model::Reward::QuestUnlock { quest } => unlocked.push(quest.clone()),
            }
        }

        if !consumed.is_empty() && !host.can_take_many(&consumed) {
            return Err(EngineError::InsufficientItems);
        }
        if !granted.iter().all(|stack| host.can_accept(stack)) {
            return Err(EngineError::InventoryFull);
        }

        if !consumed.is_empty() {
            host.take_many(&consumed)
                .map_err(|_| EngineError::HostRefused {
                    operation: "take items",
                })?;
        }
        if !granted.is_empty() {
            host.give_all(&granted)
                .map_err(|_| EngineError::HostRefused {
                    operation: "give items",
                })?;
        }
        if let Some((amount, levels)) = experience {
            host.add_experience(amount, levels);
        }
        for quest in &unlocked {
            host.unlock_quest(quest);
        }

        let state = progress
            .quests
            .get_mut(quest_id)
            .expect("checked above and the map is not mutated until now");
        state.status = QuestStatus::Claimed;
        state.repeats = state.repeats.saturating_add(1);
        let repeats_left = quest
            .repeatable
            .and_then(|policy| policy.max_repeats)
            .is_none_or(|max| state.repeats < max.get());
        let repeated = quest.repeatable.is_some() && repeats_left;
        if repeated {
            state.status = QuestStatus::Unlocked;
            for task in &mut state.tasks {
                *task = TaskProgress::default();
            }
        }

        Ok(ClaimOutcome {
            granted,
            consumed,
            experience,
            unlocked,
            repeated,
        })
    }

    /// Whether `quest` should be listed for this progress (visibility rules).
    pub fn is_visible(&self, progress: &Progress, quest: &Quest) -> bool {
        let status = progress.status(&quest.id);
        match quest.visibility {
            Visibility::Always => true,
            Visibility::Unlocked => status != QuestStatus::Locked,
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
            Task::Crafting { item, .. },
            QuestEvent::Craft {
                item: observed,
                count,
            },
        ) if item == observed => {
            state.add(&item.to_string(), *count);
        }
        (Task::Advancement { id }, QuestEvent::Advancement { id: observed }) if id == observed => {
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
        Task::Crafting { item, count } => state.count(&item.to_string()) >= count.get(),
        Task::Advancement { .. } | Task::Checkbox { .. } => state.done,
        Task::Kill { entity, count } => state.count(&entity.to_string()) >= count.get(),
        Task::Stat { kind, id, count } => state.count(&format!("{kind}|{id}")) >= count.get(),
        Task::Location {
            dimension,
            biome,
            bounds,
        } => position.is_some_and(|position| {
            &position.dimension == dimension
                && biome
                    .as_ref()
                    .is_none_or(|biome| position.biome.as_ref() == Some(biome))
                && bounds.is_none_or(|bounds| bounds.contains(position.block))
        }),
    }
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
        /// Experience points awarded.
        pub experience: u32,
        /// Experience levels awarded.
        pub levels: u32,
        /// Quests unlocked directly.
        pub unlocked: BTreeSet<QuestId>,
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
}
