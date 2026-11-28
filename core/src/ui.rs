//! The book's view model, with no renderer.
//!
//! Everything the screen needs to draw is computed here: the active chapter,
//! the camera's bounded pan and zoom, which nodes are visible, the
//! prerequisite edges, screen-space hit-testing and the detail panel. A native
//! adapter only paints these values on Sunrise's `GuiLayer` and widgets.

use std::collections::BTreeMap;
use std::fmt;

use crate::engine::{Engine, Progress, QuestStatus};
use crate::id::{ChapterId, QuestId};
use crate::model::{QuestBook, Task};

/// The side of a quest node in world units.
pub const NODE_SIZE: i32 = 28;
/// The closest zoom, in percent.
pub const MIN_ZOOM: u16 = 50;
/// The furthest zoom, in percent.
pub const MAX_ZOOM: u16 = 200;
const ORIGIN: (i32, i32) = (120, 120);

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
        }
    }
}

impl std::error::Error for UiError {}

/// The graph camera. `zoom` is a percentage clamped to [`MIN_ZOOM`]..=[`MAX_ZOOM`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Camera {
    /// The world coordinate shown at the view's origin.
    pub pan: (i32, i32),
    /// Zoom in percent.
    pub zoom: u16,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan: (0, 0),
            zoom: 100,
        }
    }
}

impl Camera {
    /// A camera at the origin and 100%.
    pub fn new() -> Self {
        Self::default()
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

    /// The screen position of a world point.
    pub fn world_to_screen(&self, world: (i32, i32)) -> Option<(i32, i32)> {
        let x = i64::from(world.0)
            .checked_sub(i64::from(self.pan.0))?
            .checked_mul(i64::from(self.zoom))?
            .checked_div(100)?
            .checked_add(i64::from(ORIGIN.0))?;
        let y = i64::from(world.1)
            .checked_sub(i64::from(self.pan.1))?
            .checked_mul(i64::from(self.zoom))?
            .checked_div(100)?
            .checked_add(i64::from(ORIGIN.1))?;
        Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))
    }

    /// The world point under a screen position.
    pub fn screen_to_world(&self, screen: (i32, i32)) -> Option<(i32, i32)> {
        let x = i64::from(screen.0)
            .checked_sub(i64::from(ORIGIN.0))?
            .checked_mul(100)?
            .checked_div(i64::from(self.zoom))?
            .checked_add(i64::from(self.pan.0))?;
        let y = i64::from(screen.1)
            .checked_sub(i64::from(ORIGIN.1))?
            .checked_mul(100)?
            .checked_div(i64::from(self.zoom))?
            .checked_add(i64::from(self.pan.1))?;
        Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))
    }
}

/// One visible quest node.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestNodeView {
    /// The quest.
    pub id: QuestId,
    /// Its title.
    pub title: String,
    /// Its world position.
    pub position: (i32, i32),
    /// Its state.
    pub status: QuestStatus,
    /// How many tasks are satisfied (best effort from counters).
    pub done_tasks: u32,
    /// How many tasks it has.
    pub total_tasks: u32,
}

/// One task row in the detail panel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskView {
    /// The row label.
    pub label: String,
    /// How far the player is.
    pub current: u32,
    /// What the task asks for (0 for one-shot tasks).
    pub required: u32,
    /// Whether it is satisfied.
    pub done: bool,
}

/// The detail panel's contents.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailView {
    /// The quest.
    pub quest: QuestId,
    /// Its title.
    pub title: String,
    /// Its body.
    pub description: String,
    /// Its state.
    pub status: QuestStatus,
    /// One row per task.
    pub tasks: Vec<TaskView>,
    /// Whether the claim button is enabled.
    pub can_claim: bool,
    /// The display names of a choice reward's options.
    pub choice_options: Vec<String>,
    /// The option the player selected.
    pub selected_choice: Option<usize>,
}

/// The screen's state, separate from the game's.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookViewModel {
    active: Option<ChapterId>,
    /// The graph camera.
    pub camera: Camera,
    selected: Option<QuestId>,
    choices: BTreeMap<QuestId, usize>,
}

impl BookViewModel {
    /// A view opening on the first chapter in display order.
    pub fn new(book: &QuestBook) -> Self {
        let active = book
            .display_order()
            .first()
            .map(|chapter| chapter.id.clone());
        Self {
            active,
            camera: Camera::new(),
            selected: None,
            choices: BTreeMap::new(),
        }
    }

    /// The open chapter.
    pub fn active_chapter(&self) -> Option<&ChapterId> {
        self.active.as_ref()
    }

    /// The selected quest.
    pub fn selected(&self) -> Option<&QuestId> {
        self.selected.as_ref()
    }

    /// Open `id`.
    pub fn select_chapter(&mut self, book: &QuestBook, id: &ChapterId) -> Result<(), UiError> {
        if book.chapter(id).is_none() {
            return Err(UiError::UnknownChapter { id: id.clone() });
        }
        self.active = Some(id.clone());
        self.selected = None;
        Ok(())
    }

    /// Select a quest.
    pub fn select(&mut self, quest: &QuestId) {
        self.selected = Some(quest.clone());
    }

    /// The visible nodes of the active chapter.
    pub fn nodes(
        &self,
        book: &QuestBook,
        progress: &Progress,
        engine: &Engine,
    ) -> Vec<QuestNodeView> {
        let Some(id) = &self.active else {
            return Vec::new();
        };
        let Some(chapter) = book.chapter(id) else {
            return Vec::new();
        };
        chapter
            .quests
            .iter()
            .filter(|quest| engine.is_visible(progress, quest))
            .map(|quest| {
                let done_tasks = progress.get(&quest.id).map_or(0, |state| {
                    quest
                        .tasks
                        .iter()
                        .enumerate()
                        .filter(|(index, task)| {
                            state.tasks.get(*index).is_some_and(|progress| {
                                crate::engine::task_satisfied(task, progress, None)
                            })
                        })
                        .count() as u32
                });
                QuestNodeView {
                    id: quest.id.clone(),
                    title: quest.title.clone(),
                    position: quest.position,
                    status: progress.status(&quest.id),
                    done_tasks,
                    total_tasks: quest.tasks.len() as u32,
                }
            })
            .collect()
    }

    /// The prerequisite edges inside the active chapter.
    pub fn edges(&self, book: &QuestBook) -> Vec<(QuestId, QuestId)> {
        let Some(id) = &self.active else {
            return Vec::new();
        };
        let Some(chapter) = book.chapter(id) else {
            return Vec::new();
        };
        let mut edges = Vec::new();
        for quest in &chapter.quests {
            for prerequisite in &quest.requires {
                if book
                    .chapter_of(prerequisite)
                    .is_some_and(|chapter| &chapter.id == id)
                {
                    edges.push((prerequisite.clone(), quest.id.clone()));
                }
            }
        }
        edges
    }

    /// The node under a screen position, if any.
    pub fn hit_test(
        &self,
        book: &QuestBook,
        progress: &Progress,
        engine: &Engine,
        screen: (i32, i32),
    ) -> Option<QuestId> {
        self.nodes(book, progress, engine)
            .into_iter()
            .find(|node| {
                self.camera
                    .world_to_screen(node.position)
                    .is_some_and(|(x, y)| {
                        screen.0 >= x
                            && screen.0 <= x.saturating_add(NODE_SIZE)
                            && screen.1 >= y
                            && screen.1 <= y.saturating_add(NODE_SIZE)
                    })
            })
            .map(|node| node.id)
    }

    /// Answer a choice reward.
    pub fn select_choice(
        &mut self,
        quest: &QuestId,
        index: usize,
        options: usize,
    ) -> Result<(), UiError> {
        if index >= options {
            return Err(UiError::InvalidChoice { index, options });
        }
        self.choices.insert(quest.clone(), index);
        Ok(())
    }

    /// The chosen option for `quest`.
    pub fn choice(&self, quest: &QuestId) -> Option<usize> {
        self.choices.get(quest).copied()
    }

    /// The detail panel for `quest`.
    pub fn detail(
        &self,
        book: &QuestBook,
        progress: &Progress,
        quest_id: &QuestId,
    ) -> Option<DetailView> {
        let quest = book.quest(quest_id)?;
        let state = progress.get(quest_id);
        let tasks = quest
            .tasks
            .iter()
            .enumerate()
            .map(|(index, task)| {
                let task_state = state.and_then(|state| state.tasks.get(index));
                task_view(task, task_state)
            })
            .collect();
        let choice_options = quest
            .rewards
            .iter()
            .find_map(|reward| match reward {
                crate::model::Reward::Choice { options } => {
                    Some(options.iter().map(|stack| stack.item.to_string()).collect())
                }
                _ => None,
            })
            .unwrap_or_default();
        let status = progress.status(quest_id);
        Some(DetailView {
            quest: quest.id.clone(),
            title: quest.title.clone(),
            description: quest.description.clone(),
            status,
            tasks,
            can_claim: status == QuestStatus::Complete,
            choice_options,
            selected_choice: self.choices.get(quest_id).copied(),
        })
    }
}

fn task_view(task: &Task, state: Option<&crate::engine::TaskProgress>) -> TaskView {
    let count = |key: &str| state.map_or(0, |state| state.count(key));
    let done = state.is_some_and(|state| state.done);
    match task {
        Task::Retrieval { items, .. } => {
            let current = items
                .iter()
                .map(|item| count(&item.item.to_string()).min(item.count.get()))
                .sum();
            let required = items.iter().map(|item| item.count.get()).sum();
            TaskView {
                label: format!("Retrieve {}", items.len()),
                current,
                required,
                done: current >= required,
            }
        }
        Task::Tag {
            tag,
            count: required,
            ..
        } => TaskView {
            label: format!("Tag {tag}"),
            current: count(&tag.to_string()),
            required: required.get(),
            done: count(&tag.to_string()) >= required.get(),
        },
        Task::Crafting {
            item,
            count: required,
        } => TaskView {
            label: format!("Craft {item}"),
            current: count(&item.to_string()),
            required: required.get(),
            done: count(&item.to_string()) >= required.get(),
        },
        Task::Kill {
            entity,
            count: required,
        } => TaskView {
            label: format!("Kill {entity}"),
            current: count(&entity.to_string()),
            required: required.get(),
            done: count(&entity.to_string()) >= required.get(),
        },
        Task::Stat {
            kind,
            id,
            count: required,
        } => {
            let key = format!("{kind}|{id}");
            TaskView {
                label: format!("Stat {kind}:{id}"),
                current: count(&key),
                required: required.get(),
                done: count(&key) >= required.get(),
            }
        }
        Task::Advancement { id } => TaskView {
            label: format!("Advancement {id}"),
            current: u32::from(done),
            required: 1,
            done,
        },
        Task::Checkbox { label } => TaskView {
            label: label.clone(),
            current: u32::from(done),
            required: 1,
            done,
        },
        Task::Location { dimension, .. } => TaskView {
            label: format!("Visit {dimension}"),
            current: u32::from(done),
            required: 1,
            done,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ResourceId;
    use crate::model::{Chapter, Quest};
    use std::sync::Arc;

    fn view() -> (Arc<QuestBook>, BookViewModel) {
        let a = Quest::new(QuestId::new("a").unwrap(), "A")
            .at(0, 0)
            .task(Task::Checkbox { label: "ok".into() });
        let b = Quest::new(QuestId::new("b").unwrap(), "B")
            .at(64, 0)
            .task(Task::Checkbox { label: "ok".into() })
            .requires(QuestId::new("a").unwrap());
        let book = Arc::new(
            QuestBook::new([
                Chapter::new(ChapterId::new("one").unwrap(), "One").quest(a),
                Chapter::new(ChapterId::new("two").unwrap(), "Two").quest(b),
            ])
            .unwrap(),
        );
        let view = BookViewModel::new(&book);
        (book, view)
    }

    #[test]
    fn the_camera_pans_and_zooms_within_bounds() {
        let mut camera = Camera::new();
        camera.pan_by(10, -5).unwrap();
        assert_eq!(camera.pan, (10, -5));
        camera.zoom_by(1000);
        assert_eq!(camera.zoom, MAX_ZOOM);
        camera.zoom_by(-1000);
        assert_eq!(camera.zoom, MIN_ZOOM);
        camera.pan = (i32::MAX, 0);
        assert_eq!(camera.pan_by(1, 0), Err(UiError::Overflow));
    }

    #[test]
    fn hit_testing_finds_a_node_and_edges_stay_in_chapter() {
        let (book, mut view) = view();
        let engine = Engine::new(book.clone());
        let mut progress = Progress::new();
        progress.ensure(&book);
        let screen = view
            .camera
            .world_to_screen((0, 0))
            .expect("a small coordinate fits");
        assert_eq!(
            view.hit_test(&book, &progress, &engine, (screen.0 + 1, screen.1 + 1)),
            Some(QuestId::new("a").unwrap())
        );
        assert!(view.edges(&book).is_empty());
        assert_eq!(
            view.select_chapter(&book, &ChapterId::new("two").unwrap()),
            Ok(())
        );
        assert!(view.edges(&book).is_empty());
    }

    #[test]
    fn visibility_hides_what_the_rules_hide() {
        let quest = Quest::new(QuestId::new("a").unwrap(), "A")
            .task(Task::Checkbox { label: "ok".into() })
            .with_visibility(crate::model::Visibility::Hidden);
        let book = Arc::new(
            QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One").quest(quest)])
                .unwrap(),
        );
        let engine = Engine::new(book.clone());
        let progress = Progress::new();
        let view = BookViewModel::new(&book);
        assert!(view.nodes(&book, &progress, &engine).is_empty());
        assert!(ResourceId::new("stone").is_ok());
    }

    #[test]
    fn a_choice_index_out_of_range_is_refused() {
        let (_, mut view) = view();
        let quest = QuestId::new("a").unwrap();
        assert_eq!(
            view.select_choice(&quest, 2, 2),
            Err(UiError::InvalidChoice {
                index: 2,
                options: 2
            })
        );
        assert_eq!(view.select_choice(&quest, 1, 2), Ok(()));
        assert_eq!(view.choice(&quest), Some(1));
    }
}
