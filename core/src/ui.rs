//! The book's UI-ready projection layer, with no renderer.
//!
//! Everything `QuestScreen` needs to paint is computed here: immutable view
//! models for the book, chapter canvas and quest detail; a bounded 2-D viewport
//! with pan, zoom, fit-to-bounds, spatial culling and hit-testing; search and
//! status filters; and a one-way `UiState` + `UiIntent` → `UiEffect` machine.
//!
//! This module is pure Rust. It reads the model, the engine and a `Progress`
//! snapshot, never the world, the filesystem or the clock. A native adapter
//! only paints these values and forwards the effects as server requests.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::engine::{
    Engine, Position, Progress, QuestStatus, task_percent, task_progress, task_satisfied,
};
use crate::id::{ChapterId, PlayerId, QuestId, ResourceId};
use crate::model::{Chapter, Quest, QuestBook, Reward, Task};
use crate::net::PartyAction;
use crate::party::{PartyInfo, PartyMemberInfo, RewardPolicy};

/// The default side of a quest node in graph units.
pub const NODE_SIZE: i32 = 28;
/// The closest zoom, in percent.
pub const MIN_ZOOM: u16 = 50;
/// The furthest zoom, in percent.
pub const MAX_ZOOM: u16 = 200;
/// The margin kept around a fitted chapter.
pub const FIT_MARGIN: i32 = 32;

/// Why a view operation was refused.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiError {
    /// No chapter has that id.
    UnknownChapter {
        /// The id.
        id: ChapterId,
    },
    /// A camera coordinate would overflow.
    Overflow,
    /// No quest has that id.
    UnknownQuest {
        /// The id.
        id: QuestId,
    },
    /// A choice index is outside the reward's options.
    InvalidChoice {
        /// The index supplied.
        index: usize,
        /// How many options there are.
        options: usize,
    },
    /// The screen is too small to fit the chapter.
    EmptyViewport,
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownChapter { id } => write!(f, "unknown chapter {id}"),
            Self::Overflow => f.write_str("the camera coordinate overflowed"),
            Self::UnknownQuest { id } => write!(f, "unknown quest {id}"),
            Self::InvalidChoice { index, options } => {
                write!(f, "choice {index} is out of range for {options} options")
            }
            Self::EmptyViewport => f.write_str("the viewport has no area"),
        }
    }
}

impl std::error::Error for UiError {}

/// A rectangle in screen or graph coordinates.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width, at least zero.
    pub w: i32,
    /// Height, at least zero.
    pub h: i32,
}

impl Rect {
    /// A rectangle, with negative extents clamped to zero.
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self {
            x,
            y,
            w: w.max(0),
            h: h.max(0),
        }
    }

    /// Whether a point is inside, both edges included.
    pub fn contains(&self, point: (i32, i32)) -> bool {
        point.0 >= self.x
            && point.0 <= self.x.saturating_add(self.w)
            && point.1 >= self.y
            && point.1 <= self.y.saturating_add(self.h)
    }

    /// Whether two rectangles overlap, edges included.
    pub fn intersects(&self, other: &Rect) -> bool {
        self.x <= other.x.saturating_add(other.w)
            && other.x <= self.x.saturating_add(self.w)
            && self.y <= other.y.saturating_add(other.h)
            && other.y <= self.y.saturating_add(self.h)
    }

    /// The smallest rectangle containing both.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self
            .x
            .saturating_add(self.w)
            .max(other.x.saturating_add(other.w));
        let bottom = self
            .y
            .saturating_add(self.h)
            .max(other.y.saturating_add(other.h));
        Rect::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
    }

    /// The centre.
    pub fn center(&self) -> (i32, i32) {
        (
            self.x.saturating_add(self.w / 2),
            self.y.saturating_add(self.h / 2),
        )
    }
}

/// How a quest node should look.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QuestVisualState {
    /// Prerequisites are missing.
    Locked,
    /// Available, no progress yet.
    Unlocked,
    /// Available, some task progress.
    InProgress,
    /// Every task is done; the reward is waiting.
    Claimable,
    /// Rewards were taken and the quest does not repeat.
    Completed,
    /// A repeatable quest that is available again.
    Repeatable,
}

impl QuestVisualState {
    /// A short label for filters and tooltips.
    pub fn label(self) -> &'static str {
        match self {
            Self::Locked => "locked",
            Self::Unlocked => "available",
            Self::InProgress => "in progress",
            Self::Claimable => "claimable",
            Self::Completed => "completed",
            Self::Repeatable => "repeatable",
        }
    }
}

/// Derive the visual state from the persisted state and task counters.
pub fn visual_state(progress: &Progress, quest: &Quest) -> QuestVisualState {
    let status = progress.status(&quest.id);
    let state = progress.get(&quest.id);
    match status {
        QuestStatus::Locked => QuestVisualState::Locked,
        QuestStatus::Complete => QuestVisualState::Claimable,
        QuestStatus::Claimed if quest.is_repeatable() => QuestVisualState::Repeatable,
        QuestStatus::Claimed => QuestVisualState::Completed,
        QuestStatus::Unlocked if quest.is_repeatable() => QuestVisualState::Repeatable,
        QuestStatus::Unlocked => {
            let touched = state
                .is_some_and(|state| state.tasks.iter().any(|task| task.done || task.total() > 0));
            if touched {
                QuestVisualState::InProgress
            } else {
                QuestVisualState::Unlocked
            }
        }
    }
}

/// One chapter row in the book view.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterListView {
    /// The chapter.
    pub id: ChapterId,
    /// Its title.
    pub title: String,
    /// Its icon.
    pub icon: Option<ResourceId>,
    /// Sort order.
    pub order: i32,
    /// Visible quests done.
    pub done: u32,
    /// Visible quests total.
    pub total: u32,
    /// Visible quests with a reward waiting.
    pub claimable: u32,
}

/// The whole-book view: chapters with counters.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestBookView {
    /// The chapters in display order.
    pub chapters: Vec<ChapterListView>,
    /// Every visible quest done.
    pub done: u32,
    /// Every visible quest.
    pub total: u32,
    /// Every visible quest with a reward waiting.
    pub claimable: u32,
}

impl QuestBookView {
    /// Project `book` and `progress` into the book view.
    pub fn build(book: &QuestBook, progress: &Progress, engine: &Engine) -> Self {
        let mut view = Self::default();
        for chapter in book.display_order() {
            let mut row = ChapterListView {
                id: chapter.id.clone(),
                title: chapter.title.clone(),
                icon: chapter.icon.clone(),
                order: chapter.order,
                done: 0,
                total: 0,
                claimable: 0,
            };
            for quest in &chapter.quests {
                if !engine.is_visible(progress, quest) {
                    continue;
                }
                row.total += 1;
                if progress.status(&quest.id).is_done() {
                    row.done += 1;
                }
                if progress.status(&quest.id) == QuestStatus::Complete {
                    row.claimable += 1;
                }
            }
            view.done += row.done;
            view.total += row.total;
            view.claimable += row.claimable;
            view.chapters.push(row);
        }
        view
    }

    /// The chapter row with `id`.
    pub fn chapter(&self, id: &ChapterId) -> Option<&ChapterListView> {
        self.chapters.iter().find(|chapter| &chapter.id == id)
    }
}

/// One node on the chapter canvas.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasNodeView {
    /// The quest.
    pub id: QuestId,
    /// Its title.
    pub title: String,
    /// Its icon, when it has one.
    pub icon: Option<ResourceId>,
    /// Its graph rectangle.
    pub rect: Rect,
    /// Its visual state.
    pub status: QuestVisualState,
    /// Whether it is a main quest.
    pub is_main: bool,
    /// Whether it repeats.
    pub repeatable: bool,
    /// Tasks satisfied.
    pub done_tasks: u32,
    /// Tasks total.
    pub total_tasks: u32,
    /// Completion percentage, 0 to 100.
    pub percent: u8,
}

/// The visual style of a prerequisite edge.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeStyle {
    /// A normal prerequisite.
    Solid,
    /// A chain-only prerequisite.
    Dashed,
}

/// How an edge should look.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeState {
    /// Neither end is done.
    Locked,
    /// The source is done.
    Unlocked,
    /// Both ends are done.
    Completed,
}

/// One prerequisite edge, precomputed.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasEdgeView {
    /// The prerequisite.
    pub from: QuestId,
    /// The dependent.
    pub to: QuestId,
    /// The style.
    pub style: EdgeStyle,
    /// The state.
    pub state: EdgeState,
}

/// One chapter's canvas, with nodes and edges.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterCanvasView {
    /// The chapter.
    pub chapter: ChapterId,
    /// The title.
    pub title: String,
    /// The graph bounds of every node.
    pub bounds: Rect,
    /// The nodes, in chapter order.
    pub nodes: Vec<CanvasNodeView>,
    /// The prerequisite edges inside the chapter.
    pub edges: Vec<CanvasEdgeView>,
}

impl ChapterCanvasView {
    /// Project one chapter.
    pub fn build(
        book: &QuestBook,
        chapter: &Chapter,
        progress: &Progress,
        engine: &Engine,
    ) -> Self {
        let mut nodes = Vec::new();
        let mut bounds: Option<Rect> = None;
        for quest in &chapter.quests {
            if !engine.is_visible(progress, quest) {
                continue;
            }
            let width = quest.size.0.max(1);
            let height = quest.size.1.max(1);
            let rect = Rect::new(quest.position.0, quest.position.1, width, height);
            bounds = Some(match bounds {
                Some(bounds) => bounds.union(&rect),
                None => rect,
            });
            let state = progress.get(&quest.id);
            let done_tasks = quest
                .tasks
                .iter()
                .enumerate()
                .filter(|(index, task)| {
                    state
                        .and_then(|state| state.tasks.get(*index))
                        .is_some_and(|state| task_satisfied(task, state, None))
                })
                .count() as u32;
            let percent = if quest.tasks.is_empty() {
                100
            } else {
                quest
                    .tasks
                    .iter()
                    .enumerate()
                    .map(|(index, task)| {
                        state
                            .and_then(|state| state.tasks.get(index))
                            .map_or(0, |state| u64::from(task_percent(task, state, None)))
                    })
                    .sum::<u64>()
                    .checked_div(quest.tasks.len() as u64)
                    .unwrap_or(0) as u8
            };
            nodes.push(CanvasNodeView {
                id: quest.id.clone(),
                title: quest.title.clone(),
                icon: quest.icon.clone(),
                rect,
                status: visual_state(progress, quest),
                is_main: quest.is_main,
                repeatable: quest.is_repeatable(),
                done_tasks,
                total_tasks: quest.tasks.len() as u32,
                percent,
            });
        }
        let mut edges = Vec::new();
        for quest in &chapter.quests {
            if !engine.is_visible(progress, quest) {
                continue;
            }
            for prerequisite in &quest.requires {
                if book
                    .chapter_of(prerequisite)
                    .is_some_and(|c| c.id == chapter.id)
                {
                    let source_done = progress.status(prerequisite).is_done();
                    let target_done = progress.status(&quest.id).is_done();
                    edges.push(CanvasEdgeView {
                        from: prerequisite.clone(),
                        to: quest.id.clone(),
                        style: if quest.visibility == crate::model::Visibility::Chain {
                            EdgeStyle::Dashed
                        } else {
                            EdgeStyle::Solid
                        },
                        state: if source_done && target_done {
                            EdgeState::Completed
                        } else if source_done {
                            EdgeState::Unlocked
                        } else {
                            EdgeState::Locked
                        },
                    });
                }
            }
        }
        Self {
            chapter: chapter.id.clone(),
            title: chapter.title.clone(),
            bounds: bounds.unwrap_or_else(|| Rect::new(0, 0, 1, 1)),
            nodes,
            edges,
        }
    }

    /// The node with `id`.
    pub fn node(&self, id: &QuestId) -> Option<&CanvasNodeView> {
        self.nodes.iter().find(|node| &node.id == id)
    }
}

/// One task row in the detail panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDetailView {
    /// The task index.
    pub index: u32,
    /// Its kind.
    pub kind: String,
    /// The label.
    pub label: String,
    /// Current progress.
    pub current: u32,
    /// Required progress.
    pub required: u32,
    /// Percentage, 0 to 100.
    pub percent: u8,
    /// Whether it is satisfied.
    pub done: bool,
    /// Whether the Detect button is enabled.
    pub can_detect: bool,
    /// Whether the Check button is enabled.
    pub can_check: bool,
}

/// One reward row in the detail panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardDetailView {
    /// Its kind.
    pub kind: String,
    /// The label.
    pub label: String,
    /// Whether it was granted.
    pub claimed: bool,
    /// Whether a choice reward needs an option.
    pub needs_choice: bool,
    /// The choice options, as item ids.
    pub options: Vec<String>,
    /// Whether the claim button applies to this reward.
    pub can_take: bool,
}

/// The quest detail panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestDetailView {
    /// The quest.
    pub quest: QuestId,
    /// The title.
    pub title: String,
    /// The body.
    pub description: String,
    /// The persisted status.
    pub status: QuestStatus,
    /// The visual state.
    pub visual: QuestVisualState,
    /// One row per task.
    pub tasks: Vec<TaskDetailView>,
    /// One row per reward.
    pub rewards: Vec<RewardDetailView>,
    /// Whether the Claim button is enabled.
    pub can_claim: bool,
    /// Whether the Detect button applies to any task.
    pub can_detect: bool,
    /// Whether the Check button applies to any task.
    pub can_check: bool,
    /// The choice option selected locally.
    pub selected_choice: Option<usize>,
}

impl QuestDetailView {
    /// Build the panel for `quest_id`.
    pub fn build(
        book: &QuestBook,
        progress: &Progress,
        quest_id: &QuestId,
        selected_choice: Option<usize>,
        position: Option<&Position>,
    ) -> Option<Self> {
        let quest = book.quest(quest_id)?;
        let state = progress.get(quest_id);
        let status = progress.status(quest_id);
        let tasks: Vec<TaskDetailView> = quest
            .tasks
            .iter()
            .enumerate()
            .map(|(index, task)| {
                let task_state = state.and_then(|state| state.tasks.get(index));
                let (current, required) =
                    task_state.map_or((0, 0), |state| task_progress(task, state));
                let done = task_state.is_some_and(|state| task_satisfied(task, state, position));
                TaskDetailView {
                    index: index as u32,
                    kind: task.kind().to_owned(),
                    label: task_label(task),
                    current,
                    required,
                    percent: task_state.map_or(0, |state| task_percent(task, state, position)),
                    done,
                    can_detect: matches!(task, Task::Retrieval { .. } | Task::Experience { .. }),
                    can_check: matches!(task, Task::Checkbox { .. }),
                }
            })
            .collect();
        let claimed = status == QuestStatus::Claimed;
        let choice_options = quest
            .choice_options()
            .map(<[crate::model::ItemStackSpec]>::to_vec);
        let rewards: Vec<RewardDetailView> = quest
            .rewards
            .iter()
            .map(|reward| RewardDetailView {
                kind: reward.kind().to_owned(),
                label: reward_label(reward),
                claimed,
                needs_choice: matches!(reward, Reward::Choice { .. }),
                options: match reward {
                    Reward::Choice { options } => {
                        options.iter().map(|stack| stack.item.to_string()).collect()
                    }
                    _ => Vec::new(),
                },
                can_take: status == QuestStatus::Complete,
            })
            .collect();
        let can_detect = tasks.iter().any(|task| task.can_detect);
        let can_check = tasks.iter().any(|task| task.can_check);
        Some(Self {
            quest: quest.id.clone(),
            title: quest.title.clone(),
            description: quest.description.clone(),
            status,
            visual: visual_state(progress, quest),
            tasks,
            rewards,
            can_claim: status == QuestStatus::Complete
                && (choice_options.is_none() || selected_choice.is_some()),
            can_detect,
            can_check,
            selected_choice,
        })
    }
}

fn task_label(task: &Task) -> String {
    match task {
        Task::Retrieval { items, .. } => {
            if items.len() == 1 {
                format!("Retrieve {} x{}", items[0].item, items[0].count.get())
            } else {
                format!("Retrieve {} stacks", items.len())
            }
        }
        Task::Tag { tag, count, .. } => format!("Tag {tag} x{}", count.get()),
        Task::Crafting { items } => {
            if items.len() == 1 {
                format!("Craft {} x{}", items[0].item, items[0].count.get())
            } else {
                format!("Craft {} stacks", items.len())
            }
        }
        Task::Advancement { id } => format!("Advancement {id}"),
        Task::Kill { entity, count } => format!("Kill {entity} x{}", count.get()),
        Task::Stat { kind, id, count } => format!("Stat {kind}:{id} = {}", count.get()),
        Task::Location { dimension, .. } => format!("Visit {dimension}"),
        Task::Checkbox { label } => label.clone(),
        Task::Experience { amount, levels, .. } => {
            if *levels {
                format!("Reach {} levels", amount.get())
            } else {
                format!("Earn {} XP", amount.get())
            }
        }
        Task::BlockBreak { block, count } => format!("Break {block} x{}", count.get()),
        Task::Meeting {
            entity,
            count,
            radius,
        } => format!("Meet {entity} x{} within {radius}", count.get()),
        Task::Fluid { fluid, amount, .. } => format!("{} mB of {fluid}", amount.get()),
        Task::Trigger { id } => format!("Trigger {id}"),
        Task::InteractItem { item, count } => format!("Use {item} x{}", count.get()),
        Task::InteractEntity { entity, count } => {
            format!("Interact with {entity} x{}", count.get())
        }
        Task::Unknown { kind } => format!("Unknown task {kind}"),
    }
}

fn reward_label(reward: &Reward) -> String {
    match reward {
        Reward::Item { items } => format!("{} stacks", items.len()),
        Reward::Choice { options } => format!("Choose 1 of {}", options.len()),
        Reward::Experience { amount, levels } => {
            if *levels {
                format!("{} levels", amount.get())
            } else {
                format!("{} XP", amount.get())
            }
        }
        Reward::QuestUnlock { quest } => format!("Unlock {quest}"),
        Reward::Command { command, title } => title
            .clone()
            .unwrap_or_else(|| format!("Command: {command}")),
        Reward::Scoreboard { objective, score } => format!("{objective} = {score}"),
        Reward::Loot { table, rolls } => format!("Loot {table} x{}", rolls.get()),
    }
}

/// One party member in the party panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyMemberView {
    /// The player.
    pub player: PlayerId,
    /// Whether they lead.
    pub leader: bool,
    /// Whether they are online.
    pub online: bool,
    /// Whether the local player may kick them.
    pub can_kick: bool,
}

/// The party panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyView {
    /// The party id.
    pub id: u64,
    /// Its name.
    pub name: Option<String>,
    /// The leader.
    pub leader: PlayerId,
    /// The reward policy.
    pub policy: RewardPolicy,
    /// Members.
    pub members: Vec<PartyMemberView>,
    /// Outstanding invitations.
    pub invites: Vec<PlayerId>,
    /// Quests complete for the party.
    pub completed: Vec<QuestId>,
    /// Whether the local player leads the party.
    pub is_leader: bool,
}

impl PartyView {
    /// Project a [`PartyInfo`] for `viewer`.
    pub fn build(info: &PartyInfo, viewer: &PlayerId, online: &BTreeSet<PlayerId>) -> Self {
        let is_leader = &info.leader == viewer;
        Self {
            id: info.id.get(),
            name: info.name.clone(),
            leader: info.leader.clone(),
            policy: info.policy,
            members: info
                .members
                .iter()
                .map(|member: &PartyMemberInfo| PartyMemberView {
                    player: member.player.clone(),
                    leader: member.leader,
                    online: online.contains(&member.player),
                    can_kick: is_leader && &member.player != viewer,
                })
                .collect(),
            invites: info.invites.clone(),
            completed: info.completed.clone(),
            is_leader,
        }
    }
}

/// The distance, in GUI pixels, a press may travel before it becomes a drag.
pub const DRAG_THRESHOLD: i32 = 4;

/// What a finished press turned out to be.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// The pointer never passed [`DRAG_THRESHOLD`]; treat it as a click at this point.
    Click {
        /// Where the press ended, in screen pixels.
        at: (i32, i32),
    },
    /// The pointer moved far enough to be a drag; the click is consumed.
    Dragged,
}

/// The thin state machine that tells a click apart from a canvas drag.
///
/// The renderer feeds pointer events here and only forwards the deltas it returns, so the same
/// sequence of raw events always selects or pans the same way.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragGesture {
    start: (i32, i32),
    last: (i32, i32),
    held: bool,
    moved: bool,
}

impl DragGesture {
    /// Start a press at `at`.
    pub fn begin(&mut self, at: (i32, i32)) {
        self.start = at;
        self.last = at;
        self.held = true;
        self.moved = false;
    }

    /// Whether a button is still held.
    pub const fn is_held(self) -> bool {
        self.held
    }

    /// Whether the press became a drag.
    pub const fn is_dragging(self) -> bool {
        self.moved
    }

    /// Feed one drag event. Returns the incremental pan once the threshold is crossed.
    pub fn drag(&mut self, at: (i32, i32)) -> Option<(i32, i32)> {
        if !self.held {
            return None;
        }
        let travel = (at.0 - self.start.0).abs().max((at.1 - self.start.1).abs());
        if !self.moved {
            if travel <= DRAG_THRESHOLD {
                self.last = at;
                return None;
            }
            self.moved = true;
        }
        let delta = (at.0 - self.last.0, at.1 - self.last.1);
        self.last = at;
        if delta == (0, 0) { None } else { Some(delta) }
    }

    /// Finish the press, reporting whether it was a click.
    pub fn end(&mut self, at: (i32, i32)) -> DragOutcome {
        let moved = self.moved
            || (at.0 - self.start.0).abs().max((at.1 - self.start.1).abs()) > DRAG_THRESHOLD;
        self.held = false;
        self.moved = false;
        if moved {
            DragOutcome::Dragged
        } else {
            DragOutcome::Click { at }
        }
    }
}

/// Clamp a tooltip's top-left so a `size` box stays fully inside `screen`.
pub fn clamp_tooltip(desired: (i32, i32), size: (i32, i32), screen: Rect) -> (i32, i32) {
    let min_x = screen.x;
    let min_y = screen.y;
    let max_x = screen.x + (screen.w - size.0.max(1)).max(0);
    let max_y = screen.y + (screen.h - size.1.max(1)).max(0);
    (
        desired.0.clamp(min_x, max_x.max(min_x)),
        desired.1.clamp(min_y, max_y.max(min_y)),
    )
}

/// The graph camera.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasViewport {
    /// The graph coordinate shown at the screen origin.
    pub pan: (i32, i32),
    /// Zoom in percent.
    pub zoom: u16,
    /// The screen rectangle the canvas occupies.
    pub view: Rect,
}

impl Default for CanvasViewport {
    fn default() -> Self {
        Self {
            pan: (0, 0),
            zoom: 100,
            view: Rect::new(0, 0, 800, 600),
        }
    }
}

impl CanvasViewport {
    /// A viewport over `view`.
    pub fn new(view: Rect) -> Self {
        Self {
            pan: (0, 0),
            zoom: 100,
            view,
        }
    }

    /// Move by `dx`, `dy`, refusing an overflow.
    pub fn pan_by(&mut self, dx: i32, dy: i32) -> Result<(), UiError> {
        self.pan.0 = self.pan.0.checked_add(dx).ok_or(UiError::Overflow)?;
        self.pan.1 = self.pan.1.checked_add(dy).ok_or(UiError::Overflow)?;
        Ok(())
    }

    /// Zoom by `delta` percent, clamped.
    pub fn zoom_by(&mut self, delta: i32) {
        let zoom = i64::from(self.zoom) + i64::from(delta);
        self.zoom = zoom.clamp(i64::from(MIN_ZOOM), i64::from(MAX_ZOOM)) as u16;
    }

    /// The screen position of a graph point.
    pub fn world_to_screen(&self, world: (i32, i32)) -> Option<(i32, i32)> {
        let x = i64::from(world.0)
            .checked_sub(i64::from(self.pan.0))?
            .checked_mul(i64::from(self.zoom))?
            .checked_div(100)?
            .checked_add(i64::from(self.view.x))?;
        let y = i64::from(world.1)
            .checked_sub(i64::from(self.pan.1))?
            .checked_mul(i64::from(self.zoom))?
            .checked_div(100)?
            .checked_add(i64::from(self.view.y))?;
        Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))
    }

    /// The graph point under a screen position.
    pub fn screen_to_world(&self, screen: (i32, i32)) -> Option<(i32, i32)> {
        let x = i64::from(screen.0)
            .checked_sub(i64::from(self.view.x))?
            .checked_mul(100)?
            .checked_div(i64::from(self.zoom))?
            .checked_add(i64::from(self.pan.0))?;
        let y = i64::from(screen.1)
            .checked_sub(i64::from(self.view.y))?
            .checked_mul(100)?
            .checked_div(i64::from(self.zoom))?
            .checked_add(i64::from(self.pan.1))?;
        Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))
    }

    /// The screen rectangle of a graph rectangle.
    pub fn world_rect_to_screen(&self, rect: &Rect) -> Option<Rect> {
        let (x, y) = self.world_to_screen((rect.x, rect.y))?;
        let zoom = i64::from(self.zoom);
        let w = i64::from(rect.w).checked_mul(zoom)?.checked_div(100)?;
        let h = i64::from(rect.h).checked_mul(zoom)?.checked_div(100)?;
        Some(Rect::new(
            x,
            y,
            i32::try_from(w).ok()?,
            i32::try_from(h).ok()?,
        ))
    }

    /// Centre and zoom so `bounds` fits inside the viewport.
    pub fn fit_to_bounds(&mut self, bounds: &Rect) -> Result<(), UiError> {
        if self.view.w <= 0 || self.view.h <= 0 {
            return Err(UiError::EmptyViewport);
        }
        let available_w = i64::from(self.view.w.saturating_sub(FIT_MARGIN * 2).max(1));
        let available_h = i64::from(self.view.h.saturating_sub(FIT_MARGIN * 2).max(1));
        let world_w = i64::from(bounds.w.max(1));
        let world_h = i64::from(bounds.h.max(1));
        let zoom_x = available_w.saturating_mul(100).saturating_div(world_w);
        let zoom_y = available_h.saturating_mul(100).saturating_div(world_h);
        let zoom = zoom_x
            .min(zoom_y)
            .clamp(i64::from(MIN_ZOOM), i64::from(MAX_ZOOM)) as u16;
        self.zoom = zoom;
        let (cx, cy) = bounds.center();
        let half_w = i64::from(self.view.w)
            .saturating_mul(100)
            .saturating_div(i64::from(self.zoom) * 2);
        let half_h = i64::from(self.view.h)
            .saturating_mul(100)
            .saturating_div(i64::from(self.zoom) * 2);
        let pan_x = i64::from(cx).saturating_sub(half_w);
        let pan_y = i64::from(cy).saturating_sub(half_h);
        self.pan = (
            i32::try_from(pan_x).map_err(|_| UiError::Overflow)?,
            i32::try_from(pan_y).map_err(|_| UiError::Overflow)?,
        );
        Ok(())
    }

    /// The nodes whose screen rectangle intersects the viewport.
    pub fn visible_nodes<'a>(&self, canvas: &'a ChapterCanvasView) -> Vec<&'a CanvasNodeView> {
        canvas
            .nodes
            .iter()
            .filter(|node| {
                self.world_rect_to_screen(&node.rect)
                    .is_some_and(|rect| rect.intersects(&self.view))
            })
            .collect()
    }

    /// The edges whose two endpoint nodes are both on screen.
    pub fn visible_edges<'a>(&self, canvas: &'a ChapterCanvasView) -> Vec<&'a CanvasEdgeView> {
        let visible: BTreeSet<QuestId> = self
            .visible_nodes(canvas)
            .into_iter()
            .map(|node| node.id.clone())
            .collect();
        canvas
            .edges
            .iter()
            .filter(|edge| visible.contains(&edge.from) && visible.contains(&edge.to))
            .collect()
    }

    /// The topmost node under a screen point.
    pub fn quest_at(&self, canvas: &ChapterCanvasView, screen: (i32, i32)) -> Option<QuestId> {
        canvas
            .nodes
            .iter()
            .rev()
            .find(|node| {
                self.world_rect_to_screen(&node.rect)
                    .is_some_and(|rect| rect.contains(screen))
            })
            .map(|node| node.id.clone())
    }
}

/// A search and status filter over canvas nodes.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilter {
    /// Free text matched against the id and title, case-insensitively.
    pub text: String,
    /// Visual states to keep; empty keeps every state.
    pub statuses: BTreeSet<QuestVisualState>,
}

impl SearchFilter {
    /// A filter with text.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            statuses: BTreeSet::new(),
        }
    }

    /// Whether `node` passes.
    pub fn matches(&self, node: &CanvasNodeView) -> bool {
        if !self.statuses.is_empty() && !self.statuses.contains(&node.status) {
            return false;
        }
        if self.text.is_empty() {
            return true;
        }
        let needle = self.text.to_lowercase();
        node.title.to_lowercase().contains(&needle)
            || node.id.as_str().to_lowercase().contains(&needle)
    }

    /// The nodes that pass, in canvas order.
    pub fn apply<'a>(&self, canvas: &'a ChapterCanvasView) -> Vec<&'a CanvasNodeView> {
        canvas
            .nodes
            .iter()
            .filter(|node| self.matches(node))
            .collect()
    }
}

/// A local intent from `QuestScreen`.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiIntent {
    /// Open the book on the first chapter.
    OpenBook,
    /// Close the book.
    Close,
    /// Show a chapter.
    SelectChapter(ChapterId),
    /// Select a quest.
    SelectQuest(QuestId),
    /// Clear the selected quest.
    ClearSelection,
    /// Pan the canvas.
    Pan {
        /// Horizontal delta in screen pixels.
        dx: i32,
        /// Vertical delta in screen pixels.
        dy: i32,
    },
    /// Zoom the canvas.
    Zoom {
        /// Delta in percent.
        delta: i32,
    },
    /// Centre and fit the active chapter.
    FitChapter,
    /// Replace the search text.
    Search(String),
    /// Toggle a visual state in the filter.
    ToggleStatus(QuestVisualState),
    /// Tick a checkbox task.
    ToggleCheckbox {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Ask the server to scan the inventory.
    RequestDetect {
        /// The quest, or every visible quest.
        quest: Option<QuestId>,
    },
    /// Claim a quest's rewards.
    ClaimReward {
        /// The quest.
        quest: QuestId,
        /// The chosen option.
        choice: Option<u32>,
    },
    /// Select a choice option locally.
    SelectChoice {
        /// The quest.
        quest: QuestId,
        /// The option.
        choice: usize,
    },
    /// Claim every eligible reward.
    ClaimAll,
    /// A party command.
    PartyAction(PartyAction),
    /// Ask the server for a fresh snapshot.
    RequestSnapshot,
}

/// A server request or local consequence produced by a [`UiIntent`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiEffect {
    /// The active chapter changed.
    ChapterChanged(ChapterId),
    /// The selected quest changed.
    QuestSelected(Option<QuestId>),
    /// Ask for a full snapshot.
    SnapshotRequested,
    /// Ask the server to scan the inventory.
    Detect {
        /// The quest, or all.
        quest: Option<QuestId>,
    },
    /// Ask the server to tick a checkbox.
    Check {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Ask the server to claim.
    Claim {
        /// The quest.
        quest: QuestId,
        /// The chosen option.
        choice: Option<u32>,
    },
    /// Ask the server to claim everything eligible.
    ClaimAll,
    /// Forward a party action.
    Party(PartyAction),
    /// The filter changed.
    SearchChanged(String),
    /// The viewport changed.
    ViewportChanged,
}

/// The screen's local state. It never mutates the book or the progress.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiState {
    /// The open chapter.
    pub active_chapter: Option<ChapterId>,
    /// The selected quest.
    pub selected: Option<QuestId>,
    /// The canvas camera.
    pub viewport: CanvasViewport,
    /// The search filter.
    pub filter: SearchFilter,
    /// Locally selected choice options.
    pub choices: BTreeMap<QuestId, usize>,
    /// The party panel, when known.
    pub party: Option<PartyView>,
    /// The book panel.
    pub book: QuestBookView,
}

impl UiState {
    /// A state with a viewport over `view`.
    pub fn new(view: Rect) -> Self {
        Self {
            active_chapter: None,
            selected: None,
            viewport: CanvasViewport::new(view),
            filter: SearchFilter::default(),
            choices: BTreeMap::new(),
            party: None,
            book: QuestBookView::default(),
        }
    }

    /// Rebuild the book and party panels from a snapshot.
    pub fn refresh(&mut self, book: &QuestBook, progress: &Progress, engine: &Engine) {
        self.book = QuestBookView::build(book, progress, engine);
    }

    /// The active chapter's canvas.
    pub fn canvas(
        &self,
        book: &QuestBook,
        progress: &Progress,
        engine: &Engine,
    ) -> Option<ChapterCanvasView> {
        let id = self.active_chapter.as_ref()?;
        let chapter = book.chapter(id)?;
        Some(ChapterCanvasView::build(book, chapter, progress, engine))
    }

    /// The selected quest's detail panel.
    pub fn detail(
        &self,
        book: &QuestBook,
        progress: &Progress,
        position: Option<&Position>,
    ) -> Option<QuestDetailView> {
        let id = self.selected.as_ref()?;
        QuestDetailView::build(book, progress, id, self.choices.get(id).copied(), position)
    }

    /// Apply one intent, returning the effects to send onward.
    pub fn apply(
        &mut self,
        intent: UiIntent,
        book: &QuestBook,
        progress: &Progress,
        engine: &Engine,
    ) -> Vec<UiEffect> {
        let mut effects = Vec::new();
        match intent {
            UiIntent::OpenBook => {
                self.refresh(book, progress, engine);
                if self.active_chapter.is_none() {
                    self.active_chapter =
                        self.book.chapters.first().map(|chapter| chapter.id.clone());
                }
                if let Some(canvas) = self.canvas(book, progress, engine)
                    && self.viewport.fit_to_bounds(&canvas.bounds).is_ok()
                {
                    effects.push(UiEffect::ViewportChanged);
                }
                effects.push(UiEffect::SnapshotRequested);
            }
            UiIntent::Close => {
                self.selected = None;
            }
            UiIntent::SelectChapter(id) => {
                if book.chapter(&id).is_some() {
                    self.active_chapter = Some(id.clone());
                    self.selected = None;
                    if let Some(canvas) = self.canvas(book, progress, engine)
                        && self.viewport.fit_to_bounds(&canvas.bounds).is_ok()
                    {
                        effects.push(UiEffect::ViewportChanged);
                    }
                    effects.push(UiEffect::ChapterChanged(id));
                    effects.push(UiEffect::QuestSelected(None));
                }
            }
            UiIntent::SelectQuest(id) => {
                if book.quest(&id).is_some() {
                    self.selected = Some(id.clone());
                    effects.push(UiEffect::QuestSelected(Some(id)));
                }
            }
            UiIntent::ClearSelection => {
                self.selected = None;
                effects.push(UiEffect::QuestSelected(None));
            }
            UiIntent::Pan { dx, dy } => {
                if self.viewport.pan_by(dx, dy).is_ok() {
                    effects.push(UiEffect::ViewportChanged);
                }
            }
            UiIntent::Zoom { delta } => {
                self.viewport.zoom_by(delta);
                effects.push(UiEffect::ViewportChanged);
            }
            UiIntent::FitChapter => {
                if let Some(canvas) = self.canvas(book, progress, engine)
                    && self.viewport.fit_to_bounds(&canvas.bounds).is_ok()
                {
                    effects.push(UiEffect::ViewportChanged);
                }
            }
            UiIntent::Search(text) => {
                self.filter.text = text.clone();
                effects.push(UiEffect::SearchChanged(text));
            }
            UiIntent::ToggleStatus(status) => {
                if !self.filter.statuses.insert(status) {
                    self.filter.statuses.remove(&status);
                }
                effects.push(UiEffect::SearchChanged(self.filter.text.clone()));
            }
            UiIntent::ToggleCheckbox { quest, task } => {
                effects.push(UiEffect::Check { quest, task });
            }
            UiIntent::RequestDetect { quest } => {
                effects.push(UiEffect::Detect { quest });
            }
            UiIntent::SelectChoice { quest, choice } => {
                if let Some(options) = book
                    .quest(&quest)
                    .and_then(|quest| quest.choice_options())
                    .map(<[crate::model::ItemStackSpec]>::len)
                    && choice < options
                {
                    self.choices.insert(quest, choice);
                }
            }
            UiIntent::ClaimReward { quest, choice } => {
                if let Some(choice) = choice {
                    self.choices.insert(quest.clone(), choice as usize);
                }
                effects.push(UiEffect::Claim { quest, choice });
            }
            UiIntent::ClaimAll => {
                effects.push(UiEffect::ClaimAll);
            }
            UiIntent::PartyAction(action) => {
                effects.push(UiEffect::Party(action));
            }
            UiIntent::RequestSnapshot => {
                effects.push(UiEffect::SnapshotRequested);
            }
        }
        effects
    }
}

/// The default screen size a headless adapter starts with.
pub const DEFAULT_VIEW: Rect = Rect {
    x: 0,
    y: 0,
    w: 800,
    h: 600,
};

/// Build a book view with the conventional entry point.
pub fn book_view(book: &QuestBook, progress: &Progress, engine: &Engine) -> QuestBookView {
    QuestBookView::build(book, progress, engine)
}

/// Build a chapter canvas with the conventional entry point.
pub fn canvas_view(
    book: &QuestBook,
    chapter: &Chapter,
    progress: &Progress,
    engine: &Engine,
) -> ChapterCanvasView {
    ChapterCanvasView::build(book, chapter, progress, engine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ClaimHost;
    use crate::engine::QuestEvent;
    use crate::engine::testing::FakeHost;
    use crate::id::ChapterId;
    use crate::model::{
        Chapter, ItemRequirement, ItemStackSpec, Quest, RepeatPolicy, Reward, Task, Visibility,
    };
    use std::num::NonZeroU32;
    use std::sync::Arc;

    fn nz(value: u32) -> NonZeroU32 {
        NonZeroU32::new(value).unwrap()
    }

    fn qid(value: &str) -> QuestId {
        QuestId::new(value).unwrap()
    }

    fn book() -> (Arc<QuestBook>, Arc<Engine>) {
        let a = Quest::new(qid("a"), "Alpha")
            .at(0, 0)
            .task(Task::Checkbox {
                label: "Confirm".into(),
            })
            .reward(Reward::Item {
                items: vec![ItemStackSpec::new(
                    ResourceId::new("minecraft:stone").unwrap(),
                    nz(2),
                )],
            });
        let b = Quest::new(qid("b"), "Beta")
            .at(120, 0)
            .task(Task::Retrieval {
                items: vec![ItemRequirement::new(
                    ResourceId::new("minecraft:iron_ingot").unwrap(),
                    nz(4),
                )],
                consume: false,
                ignore_nbt: true,
                partial_match: false,
                detect: true,
            })
            .with_visibility(Visibility::Chain)
            .requires(qid("a"))
            .repeatable(RepeatPolicy::new(60))
            .reward(Reward::Choice {
                options: vec![
                    ItemStackSpec::new(ResourceId::new("minecraft:apple").unwrap(), nz(1)),
                    ItemStackSpec::new(ResourceId::new("minecraft:bread").unwrap(), nz(1)),
                ],
            });
        let c = Quest::new(qid("c"), "Gamma")
            .at(0, 120)
            .task(Task::Checkbox {
                label: "Other".into(),
            });
        let book = Arc::new(
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One")
                .quest(a)
                .quest(b)
                .quest(c)])
            .unwrap(),
        );
        let engine = Arc::new(Engine::new(book.clone()));
        (book, engine)
    }

    #[test]
    fn the_book_view_counts_only_visible_quests() {
        let (book, engine) = book();
        let progress = Progress::new();
        let view = QuestBookView::build(&book, &progress, &engine);
        assert_eq!(view.chapters.len(), 1);
        assert_eq!(view.total, 2, "the chain quest is hidden until a is done");
        assert_eq!(view.chapters[0].id.as_str(), "one");
    }

    #[test]
    fn the_viewport_pans_zooms_fits_culls_and_hit_tests() {
        let (book, engine) = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let chapter = book.chapter(&ChapterId::new("one").unwrap()).unwrap();
        let canvas = ChapterCanvasView::build(&book, chapter, &progress, &engine);
        let mut viewport = CanvasViewport::new(Rect::new(0, 0, 400, 300));
        viewport.fit_to_bounds(&canvas.bounds).unwrap();
        assert!(
            viewport
                .world_rect_to_screen(&canvas.nodes[0].rect)
                .is_some()
        );
        let screen = viewport
            .world_to_screen((canvas.nodes[0].rect.x + 2, canvas.nodes[0].rect.y + 2))
            .unwrap();
        assert_eq!(viewport.quest_at(&canvas, screen), Some(qid("a")));
        assert!(!viewport.visible_nodes(&canvas).is_empty());
        let before = viewport.zoom;
        viewport.zoom_by(-1000);
        assert_eq!(viewport.zoom, MIN_ZOOM);
        viewport.zoom_by(1000);
        assert_eq!(viewport.zoom, MAX_ZOOM);
        assert_ne!(before, viewport.zoom);
        assert_eq!(
            viewport.screen_to_world(viewport.world_to_screen((10, 20)).unwrap()),
            Some((10, 20))
        );
    }

    #[test]
    fn the_search_filter_matches_text_and_status() {
        let (book, engine) = book();
        let progress = Progress::new();
        let chapter = book.chapter(&ChapterId::new("one").unwrap()).unwrap();
        let canvas = ChapterCanvasView::build(&book, chapter, &progress, &engine);
        let filter = SearchFilter::text("alph");
        assert_eq!(filter.apply(&canvas).len(), 1);
        let mut filter = SearchFilter::default();
        filter.statuses.insert(QuestVisualState::Unlocked);
        assert!(
            filter
                .apply(&canvas)
                .iter()
                .all(|node| node.status == QuestVisualState::Unlocked)
        );
    }

    #[test]
    fn the_detail_panel_exposes_task_and_choice_state() {
        let (book, engine) = book();
        let mut progress = Progress::new();
        engine.observe(
            &mut progress,
            &QuestEvent::Checkbox {
                quest: qid("a"),
                task: 0,
            },
        );
        engine.evaluate(&mut progress, None);
        let detail = QuestDetailView::build(&book, &progress, &qid("a"), None, None).unwrap();
        assert!(detail.can_claim);
        assert_eq!(detail.tasks.len(), 1);
        assert_eq!(detail.tasks[0].percent, 100);
        assert!(detail.rewards[0].can_take);

        engine.observe(
            &mut progress,
            &QuestEvent::Checkbox {
                quest: qid("a"),
                task: 0,
            },
        );
        let _ = &mut progress;
        assert_eq!(
            visual_state(&progress, book.quest(&qid("a")).unwrap()),
            QuestVisualState::Claimable
        );
    }

    #[test]
    fn a_full_headless_journey_produces_the_expected_effects() {
        let (book, engine) = book();
        let mut progress = Progress::new();
        let mut state = UiState::new(Rect::new(0, 0, 640, 480));
        let effects = state.apply(UiIntent::OpenBook, &book, &progress, &engine);
        assert!(effects.contains(&UiEffect::SnapshotRequested));
        assert_eq!(state.active_chapter.as_ref().unwrap().as_str(), "one");

        let canvas = state.canvas(&book, &progress, &engine).unwrap();
        let screen = state
            .viewport
            .world_to_screen((canvas.nodes[1].rect.x + 2, canvas.nodes[1].rect.y + 2))
            .unwrap();
        // Beta is hidden by its Chain visibility until Alpha is done.
        assert_eq!(state.viewport.quest_at(&canvas, screen), Some(qid("c")));

        let effects = state.apply(UiIntent::SelectQuest(qid("a")), &book, &progress, &engine);
        assert_eq!(effects, vec![UiEffect::QuestSelected(Some(qid("a")))]);
        let effects = state.apply(
            UiIntent::ToggleCheckbox {
                quest: qid("a"),
                task: 0,
            },
            &book,
            &progress,
            &engine,
        );
        assert_eq!(
            effects,
            vec![UiEffect::Check {
                quest: qid("a"),
                task: 0
            }]
        );
        engine.observe(
            &mut progress,
            &QuestEvent::Checkbox {
                quest: qid("a"),
                task: 0,
            },
        );
        engine.evaluate(&mut progress, None);
        let effects = state.apply(
            UiIntent::ClaimReward {
                quest: qid("a"),
                choice: None,
            },
            &book,
            &progress,
            &engine,
        );
        assert_eq!(
            effects,
            vec![UiEffect::Claim {
                quest: qid("a"),
                choice: None
            }]
        );

        let effects = state.apply(UiIntent::Search("beta".into()), &book, &progress, &engine);
        assert_eq!(effects, vec![UiEffect::SearchChanged("beta".into())]);
        let effects = state.apply(UiIntent::Zoom { delta: 30 }, &book, &progress, &engine);
        assert_eq!(effects, vec![UiEffect::ViewportChanged]);
        let effects = state.apply(UiIntent::Pan { dx: 10, dy: -5 }, &book, &progress, &engine);
        assert_eq!(effects, vec![UiEffect::ViewportChanged]);
        let effects = state.apply(
            UiIntent::RequestDetect {
                quest: Some(qid("b")),
            },
            &book,
            &progress,
            &engine,
        );
        assert_eq!(
            effects,
            vec![UiEffect::Detect {
                quest: Some(qid("b"))
            }]
        );
        let effects = state.apply(UiIntent::ClaimAll, &book, &progress, &engine);
        assert_eq!(effects, vec![UiEffect::ClaimAll]);

        // A real claim through the fake host completes the loop.
        let mut host = FakeHost::with_capacity(64);
        engine.observe(
            &mut progress,
            &QuestEvent::Pickup {
                item: ResourceId::new("minecraft:iron_ingot").unwrap(),
                count: 4,
            },
        );
        engine.evaluate(&mut progress, None);
        let outcome = engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .unwrap();
        assert_eq!(outcome.granted.len(), 1);
        assert_eq!(
            host.item_count(&ResourceId::new("minecraft:stone").unwrap()),
            2
        );
    }

    #[test]
    fn a_choice_index_out_of_range_is_ignored_locally() {
        let (book, engine) = book();
        let progress = Progress::new();
        let mut state = UiState::new(DEFAULT_VIEW);
        state.apply(
            UiIntent::SelectChoice {
                quest: qid("b"),
                choice: 9,
            },
            &book,
            &progress,
            &engine,
        );
        assert_eq!(state.choices.get(&qid("b")), None);
        state.apply(
            UiIntent::SelectChoice {
                quest: qid("b"),
                choice: 1,
            },
            &book,
            &progress,
            &engine,
        );
        assert_eq!(state.choices.get(&qid("b")), Some(&1));
    }

    #[test]
    fn edges_are_precomputed_and_styled() {
        let (book, engine) = book();
        let mut progress = Progress::new();
        engine.observe(
            &mut progress,
            &QuestEvent::Checkbox {
                quest: qid("a"),
                task: 0,
            },
        );
        engine.evaluate(&mut progress, None);
        let chapter = book.chapter(&ChapterId::new("one").unwrap()).unwrap();
        let canvas = ChapterCanvasView::build(&book, chapter, &progress, &engine);
        assert_eq!(canvas.edges.len(), 1);
        assert_eq!(canvas.edges[0].from, qid("a"));
        assert_eq!(canvas.edges[0].to, qid("b"));
        assert_eq!(canvas.edges[0].style, EdgeStyle::Dashed);
        assert_eq!(canvas.edges[0].state, EdgeState::Unlocked);
    }

    #[test]
    fn a_small_move_stays_a_click_and_a_long_one_pans() {
        let mut gesture = DragGesture::default();
        gesture.begin((10, 10));
        assert_eq!(gesture.drag((12, 11)), None);
        assert_eq!(gesture.end((12, 11)), DragOutcome::Click { at: (12, 11) });
        assert!(!gesture.is_held());

        gesture.begin((10, 10));
        assert_eq!(gesture.drag((11, 10)), None);
        assert_eq!(gesture.drag((20, 10)), Some((9, 0)));
        assert!(gesture.is_dragging());
        assert_eq!(gesture.drag((22, 14)), Some((2, 4)));
        assert_eq!(gesture.end((22, 14)), DragOutcome::Dragged);
    }

    #[test]
    fn a_release_far_from_the_press_is_a_drag_even_without_move_events() {
        let mut gesture = DragGesture::default();
        gesture.begin((0, 0));
        assert_eq!(gesture.end((0, DRAG_THRESHOLD + 1)), DragOutcome::Dragged);
    }

    #[test]
    fn tooltips_are_clamped_inside_the_screen() {
        let screen = Rect::new(0, 0, 200, 100);
        assert_eq!(clamp_tooltip((10, 10), (50, 20), screen), (10, 10));
        assert_eq!(clamp_tooltip((190, 95), (50, 20), screen), (150, 80));
        assert_eq!(clamp_tooltip((-8, -8), (10, 10), screen), (0, 0));
        assert_eq!(clamp_tooltip((0, 0), (400, 400), screen), (0, 0));
    }
}
