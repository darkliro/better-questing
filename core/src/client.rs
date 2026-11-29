//! The client-side quest-book cache: the last server snapshot plus the local [`UiState`].
//!
//! A native client keeps no quest logic. It receives [`ServerQuestPacket`] values, hands them to
//! this cache, and asks the cache to apply [`UiIntent`] values from the screen. Every transition
//! (chapter selection, search, filter, counters) is computed here, on the same `QuestBook`,
//! `Progress` and `Engine` the server runs, so the renderer only paints the result.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::engine::{Engine, Progress, QuestStatus};
use crate::id::{PlayerId, QuestId};
use crate::model::QuestBook;
use crate::net::{PROTOCOL_VERSION, QuestSnapshotBook, ServerQuestPacket};
use crate::party::{PartyInfo, PartyInviteInfo};
use crate::ui::{
    CanvasViewport, ChapterCanvasView, ChapterListView, PartyView, QuestDetailView, Rect, UiEffect,
    UiIntent, UiState,
};

/// The counters the screen shows for the active chapter.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChapterCounters {
    /// How many chapters the snapshot has.
    pub chapters: usize,
    /// How many quests the snapshot has.
    pub quests: usize,
    /// How many quests the active chapter has.
    pub chapter_quests: usize,
    /// How many of them the search filter keeps.
    pub visible: usize,
}

impl ChapterCounters {
    /// Whether the search filter hides any quest of the chapter.
    pub const fn filtered(&self) -> bool {
        self.visible != self.chapter_quests
    }
}

/// The client's last snapshot and the local screen state.
pub struct ClientQuestState {
    /// The local chapter, selection, search and filter state.
    pub ui: UiState,
    /// The validated book the server sent.
    pub book: Option<Arc<QuestBook>>,
    /// The player's progress from the same snapshot.
    pub progress: Option<Progress>,
    /// The engine built over `book`, kept for visibility and canvas projection.
    pub engine: Option<Engine>,
    /// The last projected snapshot, kept for chapter counts and the render cache.
    pub snapshot: Option<QuestSnapshotBook>,
    /// The last status map, updated by `ProgressDelta`.
    pub statuses: BTreeMap<QuestId, QuestStatus>,
    /// The last party state the server sent.
    pub party: Option<PartyInfo>,
    /// The party projection for the local player, when both are known.
    pub party_view: Option<PartyView>,
    /// The invitations the local player received, whatever their party status.
    pub party_invites: Vec<PartyInviteInfo>,
    /// The local player, when the client host can name it.
    pub viewer: Option<PlayerId>,
    /// The protocol and book id from `Welcome`.
    pub welcome: Option<(u16, String)>,
    /// The last refusal the server sent.
    pub error: Option<(String, String)>,
    /// The last claim summary the server sent.
    pub last_claim: Option<String>,
    /// Whether an operator turned on node editing for this book.
    pub edit_mode: bool,
    /// Bumped on every received snapshot or delta so a renderer knows to rebuild rows.
    pub revision: u64,
}

/// The filter choices the screen's cycle button shows.
pub const FILTER_LABELS: [&str; 3] = ["All", "Available", "Completed"];

impl ClientQuestState {
    /// An empty cache whose viewport covers `view`.
    pub fn new(view: Rect) -> Self {
        Self {
            ui: UiState::new(view),
            book: None,
            progress: None,
            engine: None,
            snapshot: None,
            statuses: BTreeMap::new(),
            party: None,
            party_view: None,
            party_invites: Vec::new(),
            viewer: None,
            welcome: None,
            error: None,
            last_claim: None,
            edit_mode: false,
            revision: 0,
        }
    }

    /// Whether a `Snapshot` has arrived and the screen can show chapters.
    pub fn synced(&self) -> bool {
        self.book.is_some() && self.progress.is_some() && self.engine.is_some()
    }

    /// The local player identity, used to project the party panel.
    pub fn set_viewer(&mut self, viewer: PlayerId) {
        self.viewer = Some(viewer);
        self.rebuild_party_view();
    }

    /// Apply one server packet, updating the cache. Returns the requests the client should send
    /// next (none today: the server answers `Hello` and every action with a fresh snapshot).
    pub fn receive(&mut self, packet: ServerQuestPacket) -> Vec<UiEffect> {
        match packet {
            ServerQuestPacket::Welcome { protocol, book_id } => {
                self.welcome = Some((protocol, book_id));
                if protocol != PROTOCOL_VERSION {
                    self.error = Some((
                        "unsupported-version".to_owned(),
                        format!(
                            "the server speaks protocol {protocol}, this client {PROTOCOL_VERSION}"
                        ),
                    ));
                }
            }
            ServerQuestPacket::Snapshot {
                snapshot,
                statuses,
                book,
                progress,
            } => {
                // Identical snapshots are common (a party sync or a periodic save often
                // carries the same state). Installing them would bump `revision` and force
                // the screen to re-create every widget, which steals focus from a text field.
                let unchanged = self.synced()
                    && self.snapshot.as_ref() == Some(&snapshot)
                    && self.statuses == statuses
                    && match (book.as_ref(), self.book.as_deref()) {
                        (Some(incoming), Some(current)) => incoming == current,
                        (None, _) => false,
                        (Some(_), None) => false,
                    };
                if unchanged {
                    self.error = None;
                    return Vec::new();
                }
                self.snapshot = Some(snapshot);
                self.statuses = statuses;
                if let (Some(book), Some(mut progress)) = (book, progress) {
                    progress.ensure(&book);
                    let book = Arc::new(book);
                    let engine = Engine::new(book.clone());
                    self.book = Some(book);
                    self.progress = Some(progress);
                    self.engine = Some(engine);
                    // A fresh state is authoritative: the refusal that explained why the
                    // book was missing (for example `no-book` before `/bq_admin import_gtnh`)
                    // must not outlive it, or the screen keeps showing a stale error.
                    self.error = None;
                    let previous_chapter = self.ui.active_chapter.clone();
                    let keep = previous_chapter
                        .clone()
                        .filter(|id| self.book.as_ref().is_some_and(|b| b.chapter(id).is_some()));
                    self.refresh_ui();
                    self.ui.active_chapter = keep.or_else(|| {
                        self.ui
                            .book
                            .chapters
                            .first()
                            .map(|chapter| chapter.id.clone())
                    });
                    if self.ui.active_chapter != previous_chapter
                        && let Some(canvas) = self.canvas()
                    {
                        // Frame the chapter on the first snapshot and on every chapter switch,
                        // so a lone node at (0, 0) sits in the middle instead of a corner.
                        let _ = self.ui.viewport.fit_to_bounds(&canvas.bounds);
                    }
                    self.revision = self.revision.wrapping_add(1);
                }
            }
            ServerQuestPacket::ProgressDelta {
                quest,
                status,
                tasks: _,
            } => {
                let changed = self.statuses.get(&quest) != Some(&status);
                self.statuses.insert(quest.clone(), status);
                if let Some(progress) = self.progress.as_mut()
                    && let Some(entry) = progress.get_mut(&quest)
                {
                    entry.status = status;
                }
                // The delta proves the server accepted the last action, so a transient
                // refusal from it is no longer the current state.
                self.error = None;
                if changed {
                    self.refresh_ui();
                    self.revision = self.revision.wrapping_add(1);
                }
            }
            ServerQuestPacket::ClaimResult { message, .. } => {
                let changed = self.last_claim.as_deref() != Some(message.as_str());
                self.last_claim = Some(message);
                if changed {
                    self.revision = self.revision.wrapping_add(1);
                }
            }
            ServerQuestPacket::PartyState { party, invites } => {
                if self.party == party && self.party_invites == invites {
                    return Vec::new();
                }
                self.party = party;
                self.party_invites = invites;
                self.rebuild_party_view();
                self.revision = self.revision.wrapping_add(1);
            }
            ServerQuestPacket::EditMode { enabled } => {
                if self.edit_mode == enabled {
                    return Vec::new();
                }
                self.edit_mode = enabled;
                self.revision = self.revision.wrapping_add(1);
            }
            ServerQuestPacket::Error { code, message } => {
                self.error = Some((code, message));
            }
        }
        Vec::new()
    }

    /// Apply one screen intent. Before the first snapshot only search, close and snapshot
    /// requests are meaningful; everything else is ignored until the book arrives.
    pub fn apply(&mut self, intent: UiIntent) -> Vec<UiEffect> {
        if self.synced() {
            let Self {
                ui,
                book,
                progress,
                engine,
                ..
            } = self;
            if let (Some(book), Some(progress), Some(engine)) =
                (book.as_ref(), progress.as_ref(), engine.as_ref())
            {
                return ui.apply(intent, book, progress, engine);
            }
        }
        match intent {
            UiIntent::OpenBook | UiIntent::RequestSnapshot => {
                vec![UiEffect::SnapshotRequested]
            }
            UiIntent::Close => {
                self.ui.selected = None;
                Vec::new()
            }
            UiIntent::Search(text) => {
                self.ui.filter.text = text.clone();
                vec![UiEffect::SearchChanged(text)]
            }
            UiIntent::ToggleStatus(status) => {
                if !self.ui.filter.statuses.insert(status) {
                    self.ui.filter.statuses.remove(&status);
                }
                vec![UiEffect::SearchChanged(self.ui.filter.text.clone())]
            }
            _ => Vec::new(),
        }
    }

    /// The index of the active filter preset.
    pub fn filter_index(&self) -> usize {
        let statuses = &self.ui.filter.statuses;
        if statuses.is_empty() {
            0
        } else if statuses.contains(&crate::ui::QuestVisualState::Completed)
            || statuses.contains(&crate::ui::QuestVisualState::Claimable)
        {
            2
        } else {
            1
        }
    }

    /// Select filter preset `index`: All, Available or Completed.
    pub fn set_filter(&mut self, index: usize) -> Vec<UiEffect> {
        use crate::ui::QuestVisualState;
        let mut statuses = BTreeSet::new();
        match index {
            1 => {
                statuses.insert(QuestVisualState::Unlocked);
                statuses.insert(QuestVisualState::InProgress);
                statuses.insert(QuestVisualState::Repeatable);
            }
            2 => {
                statuses.insert(QuestVisualState::Claimable);
                statuses.insert(QuestVisualState::Completed);
            }
            _ => {}
        }
        self.ui.filter.statuses = statuses;
        vec![UiEffect::SearchChanged(self.ui.filter.text.clone())]
    }

    /// Replace the search text.
    pub fn set_search(&mut self, text: impl Into<String>) -> Vec<UiEffect> {
        self.apply(UiIntent::Search(text.into()))
    }

    /// The chapter rows the sidebar paints.
    pub fn chapters(&self) -> &[ChapterListView] {
        &self.ui.book.chapters
    }

    /// One row label per chapter, with its done and total counts.
    ///
    /// While a text search is active, a chapter row also shows how many quests match in
    /// *that* chapter, so the search is global even though the canvas shows one chapter.
    pub fn chapter_labels(&self) -> Vec<String> {
        let matches = self.chapter_match_counts();
        let searching = !self.ui.filter.text.is_empty();
        self.chapters()
            .iter()
            .enumerate()
            .map(|(index, chapter)| {
                let base = if chapter.claimable > 0 {
                    format!(
                        "{}  {}/{}  (+{})",
                        chapter.title, chapter.done, chapter.total, chapter.claimable
                    )
                } else {
                    format!("{}  {}/{}", chapter.title, chapter.done, chapter.total)
                };
                match (searching, matches.get(index).copied()) {
                    (true, Some(hits)) => format!("{base}  [{hits}]"),
                    _ => base,
                }
            })
            .collect()
    }

    /// How many quests of each chapter pass the current filter.
    ///
    /// The index matches [`chapters`](Self::chapters). An unsynced client reports zeros.
    pub fn chapter_match_counts(&self) -> Vec<usize> {
        let (Some(book), Some(progress), Some(engine)) = (
            self.book.as_ref(),
            self.progress.as_ref(),
            self.engine.as_ref(),
        ) else {
            return vec![0; self.chapters().len()];
        };
        book.chapters()
            .iter()
            .map(|chapter| {
                let canvas = crate::ui::ChapterCanvasView::build(book, chapter, progress, engine);
                self.ui.filter.apply(&canvas).len()
            })
            .collect()
    }

    /// The index of the active chapter in the sidebar.
    pub fn active_chapter_index(&self) -> Option<usize> {
        let active = self.ui.active_chapter.as_ref()?;
        self.chapters()
            .iter()
            .position(|chapter| &chapter.id == active)
    }

    /// Select the chapter at sidebar row `index`.
    pub fn select_chapter(&mut self, index: usize) -> Vec<UiEffect> {
        let Some(id) = self.chapters().get(index).map(|chapter| chapter.id.clone()) else {
            return Vec::new();
        };
        self.apply(UiIntent::SelectChapter(id))
    }

    /// The counters of the active chapter under the current search filter.
    pub fn counters(&self) -> ChapterCounters {
        let mut counters = ChapterCounters {
            chapters: self.chapters().len(),
            quests: self.statuses.len(),
            ..ChapterCounters::default()
        };
        let (Some(book), Some(progress), Some(engine)) = (
            self.book.as_ref(),
            self.progress.as_ref(),
            self.engine.as_ref(),
        ) else {
            return counters;
        };
        let Some(canvas) = self.ui.canvas(book, progress, engine) else {
            return counters;
        };
        counters.chapter_quests = canvas.nodes.len();
        counters.visible = self.ui.filter.apply(&canvas).len();
        counters
    }

    /// The line the central placeholder shows under the chapter title.
    pub fn chapter_status_line(&self) -> String {
        let counters = self.counters();
        let filtered = if counters.filtered() {
            format!(
                "{} filtered / {} visible in this chapter",
                counters.chapter_quests.saturating_sub(counters.visible),
                counters.visible
            )
        } else {
            format!("{} visible in this chapter", counters.visible)
        };
        format!(
            "{} chapters · {} quests · {}",
            counters.chapters, counters.quests, filtered
        )
    }

    /// A status line for the whole screen, including the unsynced waiting state.
    pub fn sync_status(&self) -> String {
        if let Some((code, message)) = &self.error {
            return format!("{code}: {message}");
        }
        if !self.synced() {
            return "waiting for the server snapshot…".to_owned();
        }
        if let Some(claim) = &self.last_claim {
            return claim.clone();
        }
        self.chapter_status_line()
    }

    /// The active chapter's title, or the waiting placeholder.
    pub fn active_chapter_title(&self) -> &str {
        self.active_chapter_index()
            .and_then(|index| self.chapters().get(index))
            .map_or("Quest Book", |chapter| chapter.title.as_str())
    }

    /// Whether the filter currently hides anything.
    pub fn filtered(&self) -> bool {
        !self.ui.filter.text.is_empty() || !self.ui.filter.statuses.is_empty()
    }

    /// The active chapter's projected canvas, once a snapshot has arrived.
    pub fn canvas(&self) -> Option<ChapterCanvasView> {
        let (Some(book), Some(progress), Some(engine)) = (
            self.book.as_ref(),
            self.progress.as_ref(),
            self.engine.as_ref(),
        ) else {
            return None;
        };
        self.ui.canvas(book, progress, engine)
    }

    /// The selected quest's projected detail panel.
    pub fn detail(&self) -> Option<QuestDetailView> {
        let (Some(book), Some(progress)) = (self.book.as_ref(), self.progress.as_ref()) else {
            return None;
        };
        self.ui.detail(book, progress, None)
    }

    /// The current camera.
    pub fn viewport(&self) -> &CanvasViewport {
        &self.ui.viewport
    }

    /// Resize the camera's screen rectangle without moving the graph.
    pub fn set_viewport(&mut self, view: Rect) {
        self.ui.viewport.view = view;
    }

    /// Consume a pending cross-chapter focus, so the screen does not re-fit over it.
    pub fn take_pending_focus(&mut self) -> bool {
        std::mem::take(&mut self.ui.pending_focus)
    }

    fn refresh_ui(&mut self) {
        if let (Some(book), Some(progress), Some(engine)) = (
            self.book.as_ref(),
            self.progress.as_ref(),
            self.engine.as_ref(),
        ) {
            self.ui.refresh(book, progress, engine);
        }
    }

    fn rebuild_party_view(&mut self) {
        let (Some(party), Some(viewer)) = (self.party.as_ref(), self.viewer.as_ref()) else {
            self.party_view = None;
            return;
        };
        let online: BTreeSet<PlayerId> = party
            .members
            .iter()
            .filter(|member| member.online)
            .map(|member| member.player.clone())
            .collect();
        self.party_view = Some(PartyView::build(party, viewer, &online));
    }
}

impl Default for ClientQuestState {
    fn default() -> Self {
        Self::new(crate::ui::DEFAULT_VIEW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::QuestStatus;
    use crate::id::ChapterId;
    use crate::model::{Chapter, Quest, Reward, Task, Visibility};
    use crate::net::{decode_server_packet, encode_server_packet};
    use crate::ui::QuestVisualState;
    use std::num::NonZeroU32;

    fn book() -> QuestBook {
        let first = Quest::new(QuestId::new("start").unwrap(), "First")
            .task(Task::Checkbox {
                label: "look".into(),
            })
            .reward(Reward::Experience {
                amount: NonZeroU32::new(10).unwrap(),
                levels: false,
            });
        let second = Quest::new(QuestId::new("second").unwrap(), "Second")
            .task(Task::Checkbox {
                label: "walk".into(),
            })
            .requires(QuestId::new("start").unwrap())
            .with_visibility(Visibility::Normal);
        let chapter = Chapter::new(ChapterId::new("intro").unwrap(), "Intro")
            .quest(second)
            .quest(first);
        QuestBook::new([chapter]).unwrap()
    }

    fn snapshot_packet(book: &QuestBook, progress: &Progress) -> ServerQuestPacket {
        ServerQuestPacket::Snapshot {
            snapshot: QuestSnapshotBook::build("gtnh", book, progress),
            statuses: QuestSnapshotBook::statuses(book, progress),
            book: Some(book.clone()),
            progress: Some(progress.clone()),
        }
    }

    #[test]
    fn a_snapshot_round_trips_and_fills_the_cache() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let packet = snapshot_packet(&book, &progress);
        let bytes = encode_server_packet(&packet).unwrap();
        let decoded = decode_server_packet(&bytes).unwrap();

        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        assert!(!client.synced());
        assert_eq!(client.sync_status(), "waiting for the server snapshot…");

        client.receive(decoded);
        assert!(client.synced());
        assert_eq!(client.chapters().len(), 1);
        assert_eq!(client.chapters()[0].total, 1, "the second quest is locked");
        assert_eq!(client.active_chapter_index(), Some(0));
        assert_eq!(client.chapter_labels()[0], "Intro  0/1");
        assert_eq!(client.counters().chapters, 1);
        assert_eq!(client.counters().quests, 2);
    }

    #[test]
    fn chapter_search_and_filter_intents_update_the_view() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));

        assert_eq!(client.counters().chapter_quests, 1);
        assert_eq!(client.counters().visible, 1);
        assert!(!client.counters().filtered());

        let effects = client.apply(UiIntent::Search("zzz".to_owned()));
        assert_eq!(effects, vec![UiEffect::SearchChanged("zzz".to_owned())]);
        assert_eq!(client.counters().visible, 0);
        assert!(client.counters().filtered());

        client.apply(UiIntent::Search(String::new()));
        assert_eq!(client.counters().visible, 1);

        let effects = client.apply(UiIntent::ToggleStatus(QuestVisualState::Claimable));
        assert!(matches!(effects.as_slice(), [UiEffect::SearchChanged(_)]));
        assert!(
            client
                .ui
                .filter
                .statuses
                .contains(&QuestVisualState::Claimable)
        );
        assert_eq!(client.counters().visible, 0);

        client.apply(UiIntent::ToggleStatus(QuestVisualState::Claimable));
        assert_eq!(client.counters().visible, 1);
    }

    #[test]
    fn a_live_snapshot_replaces_the_rows_without_losing_the_search() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.apply(UiIntent::Search("sec".to_owned()));
        let first_revision = client.revision;

        let mut unlocked = progress;
        unlocked
            .get_mut(&QuestId::new("start").unwrap())
            .unwrap()
            .status = QuestStatus::Complete;
        unlocked
            .get_mut(&QuestId::new("second").unwrap())
            .unwrap()
            .status = QuestStatus::Unlocked;
        client.receive(snapshot_packet(&book, &unlocked));

        assert!(client.revision > first_revision);
        assert_eq!(client.ui.filter.text, "sec");
        assert_eq!(client.chapters()[0].total, 2);
        assert_eq!(
            client.counters().visible,
            1,
            "the second quest is now visible"
        );
    }

    #[test]
    fn an_unsynced_screen_only_asks_for_a_snapshot() {
        let mut client = ClientQuestState::new(Rect::new(0, 0, 800, 600));
        assert_eq!(
            client.apply(UiIntent::OpenBook),
            vec![UiEffect::SnapshotRequested]
        );
        assert_eq!(
            client.apply(UiIntent::SelectChapter(ChapterId::new("intro").unwrap())),
            Vec::<UiEffect>::new()
        );
        assert!(client.chapters().is_empty());
    }

    #[test]
    fn a_progress_delta_updates_statuses_and_the_chapter_counts() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.receive(ServerQuestPacket::ProgressDelta {
            quest: QuestId::new("start").unwrap(),
            status: QuestStatus::Complete,
            tasks: Vec::new(),
        });
        assert_eq!(
            client.statuses.get(&QuestId::new("start").unwrap()),
            Some(&QuestStatus::Complete)
        );
        assert_eq!(client.chapters()[0].total, 1);
        assert_eq!(client.chapters()[0].claimable, 1);
    }

    #[test]
    fn a_snapshot_clears_the_stale_refusal_that_explained_the_missing_book() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(ServerQuestPacket::Error {
            code: "no-book".to_owned(),
            message: "the quest book is not loaded on the server".to_owned(),
        });
        assert_eq!(
            client.sync_status(),
            "no-book: the quest book is not loaded on the server"
        );

        client.receive(snapshot_packet(&book, &progress));
        assert!(client.error.is_none());
        assert!(!client.sync_status().contains("no-book"));
        assert!(client.synced());
    }

    #[test]
    fn the_first_snapshot_centres_the_chapter_in_the_viewport() {
        let book = book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));

        let canvas = client.canvas().expect("canvas");
        let node = client
            .viewport()
            .world_rect_to_screen(&canvas.nodes[0].rect)
            .expect("projected node");
        let centre = (node.x + node.w / 2, node.y + node.h / 2);
        assert!((centre.0 - 320).abs() <= 2, "x {centre:?}");
        assert!((centre.1 - 240).abs() <= 2, "y {centre:?}");
    }

    #[test]
    fn hidden_quests_are_not_counted() {
        let mut quest =
            Quest::new(QuestId::new("secret").unwrap(), "Secret").task(Task::Checkbox {
                label: "look".into(),
            });
        quest = quest.with_visibility(Visibility::Hidden);
        let chapter = Chapter::new(ChapterId::new("intro").unwrap(), "Intro").quest(quest);
        let book = QuestBook::new([chapter]).unwrap();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        assert_eq!(client.chapters()[0].total, 0);
    }

    fn cross_chapter_book() -> QuestBook {
        let first = Quest::new(QuestId::new("a1").unwrap(), "Alpha")
            .at(0, 0)
            .task(Task::Checkbox { label: "a".into() });
        let second = Quest::new(QuestId::new("b1").unwrap(), "Beta")
            .at(900, 900)
            .task(Task::Checkbox { label: "b".into() })
            .requires(QuestId::new("a1").unwrap());
        QuestBook::new([
            Chapter::new(ChapterId::new("a").unwrap(), "A").quest(first),
            Chapter::new(ChapterId::new("b").unwrap(), "B").quest(second),
        ])
        .unwrap()
    }

    #[test]
    fn a_prerequisite_in_another_chapter_switches_chapter_and_centres_the_node() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.apply(UiIntent::SelectQuest(QuestId::new("a1").unwrap()));

        let effects = client.apply(UiIntent::SelectQuest(QuestId::new("b1").unwrap()));
        assert!(effects.contains(&UiEffect::ChapterChanged(ChapterId::new("b").unwrap())));
        assert_eq!(client.active_chapter_index(), Some(1));
        let canvas = client.canvas().expect("chapter b");
        let node = canvas.node(&QuestId::new("b1").unwrap()).expect("b1");
        let projected = client
            .viewport()
            .world_rect_to_screen(&node.rect)
            .expect("projected");
        let centre = (projected.x + projected.w / 2, projected.y + projected.h / 2);
        assert!(
            (centre.0 - 320).abs() <= 2 && (centre.1 - 240).abs() <= 2,
            "the jump centres b1: {centre:?}"
        );
        assert!(
            client.take_pending_focus(),
            "the jump asked the screen to keep its camera"
        );
        assert!(!client.take_pending_focus());
    }

    #[test]
    fn back_and_forward_walk_the_selection_history() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.apply(UiIntent::SelectQuest(QuestId::new("a1").unwrap()));
        client.apply(UiIntent::SelectQuest(QuestId::new("b1").unwrap()));
        assert!(client.detail().unwrap().can_go_back);

        client.apply(UiIntent::HistoryBack);
        assert_eq!(client.ui.selected, Some(QuestId::new("a1").unwrap()));
        assert_eq!(client.active_chapter_index(), Some(0));
        assert!(client.detail().unwrap().can_go_forward);

        client.apply(UiIntent::HistoryForward);
        assert_eq!(client.ui.selected, Some(QuestId::new("b1").unwrap()));
        assert!(!client.detail().unwrap().can_go_forward);
    }

    #[test]
    fn a_search_reports_matches_per_chapter_in_the_sidebar() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.set_search("eta");
        assert_eq!(client.chapter_match_counts(), vec![0, 1]);
        assert!(client.chapter_labels()[1].ends_with("[1]"));
        // Beta is locked and Normal by default, so only Alpha is visible until it unlocks.
        client.set_search("Alpha");
        assert_eq!(client.chapter_match_counts(), vec![1, 0]);
    }

    #[test]
    fn an_edit_mode_packet_reaches_the_cache() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        assert!(!client.edit_mode);
        client.receive(ServerQuestPacket::EditMode { enabled: true });
        assert!(client.edit_mode);
        assert!(client.revision >= 2);
    }

    #[test]
    fn identical_snapshots_and_party_states_do_not_bump_the_revision() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        let revision = client.revision;

        // A periodic server save resends the same projection: the screen must not remount,
        // or a focused EditBox loses its cursor.
        client.receive(snapshot_packet(&book, &progress));
        assert_eq!(client.revision, revision);

        let party = crate::party::PartyInfo {
            id: crate::party::PartyId::new(7).expect("party id"),
            name: Some("Steel".to_owned()),
            leader: PlayerId::new("alice").unwrap(),
            policy: crate::party::RewardPolicy::PerPlayer,
            members: Vec::new(),
            invites: Vec::new(),
            completed: Vec::new(),
        };
        let packet = ServerQuestPacket::PartyState {
            party: Some(party.clone()),
            invites: Vec::new(),
        };
        client.receive(packet.clone());
        assert!(client.revision > revision);
        let after_party = client.revision;
        client.receive(packet);
        assert_eq!(client.revision, after_party);
    }

    #[test]
    fn pinning_is_client_side_and_jumps_to_the_pinned_quest() {
        let book = cross_chapter_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = ClientQuestState::new(Rect::new(0, 0, 640, 480));
        client.receive(snapshot_packet(&book, &progress));
        client.apply(UiIntent::SelectQuest(QuestId::new("a1").unwrap()));
        client.apply(UiIntent::TogglePin {
            quest: QuestId::new("a1").unwrap(),
        });
        assert!(client.detail().unwrap().pinned);
        client.apply(UiIntent::SelectChapter(ChapterId::new("b").unwrap()));
        client.apply(UiIntent::JumpToPin);
        assert_eq!(client.ui.selected, Some(QuestId::new("a1").unwrap()));
        assert_eq!(client.active_chapter_index(), Some(0));
        client.apply(UiIntent::TogglePin {
            quest: QuestId::new("a1").unwrap(),
        });
        assert!(client.ui.pinned.is_empty());
    }
}
