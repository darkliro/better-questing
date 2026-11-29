//! A clean-room BetterQuesting port for Sunrise, split into a pure core and a
//! thin native adapter.
//!
//! The core is host-agnostic and has no game dependency:
//!
//! - [`id`]: validated quest, chapter, player and resource ids;
//! - [`model`]: chapters, quests, tasks, rewards, and whole-book validation;
//! - [`import`]: a reader and writer for GTNH's `DefaultQuests.json`;
//! - [`engine`]: the per-player state machine and atomic reward claims;
//! - [`party`]: parties and shared completion;
//! - [`storage`]: versioned, tolerant, atomically written saved state;
//! - [`net`]: the client/server wire contract;
//! - [`commands`]: `/bq_user` and `/bq_admin` parsing;
//! - [`ui`]: the UI-ready view models, viewport and intent machine.
//!
//! The dependency graph is not re-implemented here: [`model::QuestBook`] is
//! built on [`graph`], a small MIT validator; `SunnyQuests` is the reference
//! oracle in tests only. Sunrise's `mod_api` stays free of quest-specific types
//! (the outcome recorded on sunrise-org/sunrise#7171).

#![deny(unsafe_code)]

pub mod client;
pub mod commands;
pub mod demo;
pub mod engine;
pub mod graph;
pub mod id;
pub mod import;
pub mod model;
pub mod net;
pub mod party;
pub mod storage;
pub mod ui;

pub use client::{ChapterCounters, ClientQuestState};
pub use demo::demo_book;
pub use engine::{
    ClaimHost, ClaimOutcome, Engine, EngineError, Position, Progress, QuestEvent, QuestProgress,
    QuestStatus, TaskProgress, substitute_command, task_percent, task_progress, task_satisfied,
};
pub use id::{ChapterId, IdError, PlayerId, QuestId, ResourceId};
pub use import::{
    ImportError, ImportOutcome, ImportReport, ImportWarning, export_default_quests,
    import_default_quests,
};
pub use model::{
    BookError, Bounds3i, Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, RepeatPolicy,
    RequirementLogic, Reward, Task, Visibility,
};
pub use party::{
    Party, PartyError, PartyId, PartyInfo, PartyInviteInfo, PartyManager, RewardPolicy,
};
pub use storage::{
    LoadedProgress, PARTY_VERSION, STATE_VERSION, StorageError, decode, decode_parties, encode,
    encode_parties, load_parties, load_progress, read_file, save_parties, save_progress,
    write_atomic,
};
pub use ui::{
    CanvasEdgeView, CanvasNodeView, CanvasViewport, ChapterCanvasView, ChapterListView,
    DetailAction, DetailHit, DetailLayout, DetailRow, DetailRowKind, EdgeState, EdgeStyle,
    PartyView, QuestBookView, QuestDetailView, QuestVisualState, Rect, RewardDetailView,
    SearchFilter, TaskDetailView, UiEffect, UiError, UiIntent, UiState, book_view, canvas_view,
    detail_action_at, detail_layout,
};

/// The book's resource location in the world's server data.
///
/// Resource locations are lowercase: an uppercase path makes
/// `Identifier::parse` fail before the world-folder fallback is reached, so
/// this stays lowercase while the on-disk GTNH name keeps its capitals.
pub const BOOK_RESOURCE: &str = "better_questing:default_quests.json";

/// The core's version, from Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::ResourceId;

    #[test]
    fn book_resource_is_a_legal_lowercase_location() {
        assert_eq!(
            ResourceId::new(BOOK_RESOURCE)
                .map(|id| id.to_string())
                .as_deref(),
            Ok(BOOK_RESOURCE)
        );
        assert!(
            !BOOK_RESOURCE.chars().any(|c| c.is_ascii_uppercase()),
            "a resource location may not contain uppercase letters: {BOOK_RESOURCE}"
        );
        assert!(
            BOOK_RESOURCE.contains(':'),
            "a resource location needs a namespace"
        );
    }
}
