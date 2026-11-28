//! A clean-room BetterQuesting port for Sunrise, split into a pure core and a
//! thin native adapter.
//!
//! The core is host-agnostic and has no game dependency:
//!
//! - [`id`]: validated quest, chapter, player and resource ids;
//! - [`model`]: chapters, quests, tasks, rewards, and whole-book validation;
//! - [`import`]: a reader for GTNH's `DefaultQuests.json`;
//! - [`engine`]: the per-player state machine and atomic reward claims;
//! - [`party`]: parties and shared completion;
//! - [`storage`]: versioned, tolerant saved state;
//! - [`net`]: the client/server wire contract;
//! - [`commands`]: `/bq_user` and `/bq_admin` parsing;
//! - [`ui`]: the book's view model, camera and hit-testing.
//!
//! The dependency graph is not re-implemented here: [`model::QuestBook`] is
//! built on [`graph`], a small MIT validator; `SunnyQuests` is the reference
//! oracle in tests only. Sunrise's `mod_api` stays free of quest-specific types
//! (the outcome recorded on sunrise-org/sunrise#7171).

#![forbid(unsafe_code)]

pub mod commands;
pub mod engine;
pub mod graph;
pub mod id;
pub mod import;
pub mod model;
pub mod net;
pub mod party;
pub mod storage;
pub mod ui;

pub use engine::{
    ClaimHost, ClaimOutcome, Engine, EngineError, Position, Progress, QuestEvent, QuestStatus,
};
pub use id::{ChapterId, IdError, PlayerId, QuestId, ResourceId};
pub use import::{ImportError, ImportOutcome, ImportReport, ImportWarning, import_default_quests};
pub use model::{
    BookError, Bounds3i, Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, RepeatPolicy,
    RequirementLogic, Reward, Task, Visibility,
};
pub use party::{Party, PartyError, PartyId, PartyManager, RewardPolicy};
pub use storage::{LoadedProgress, STATE_VERSION, StorageError, decode, encode};

/// The core's version, from Cargo.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
