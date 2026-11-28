//! The native `BetterQuesting` adapter: the only file that touches `mod_api`.
//!
//! The core (`model`, `engine`, `net`, `commands`, `ui`, ...) stays host-agnostic and
//! fully testable without a game. This adapter binds it to the Sunrise build pinned in
//! `sunrise-mod.toml`:
//!
//! - the book is imported from a GTNH `DefaultQuests.json` in the world's data (or the
//!   `better_questing/` folder), re-read on every command-tree rebuild (`/reload`);
//! - per-player [`Progress`] lives in a server attachment keyed by the book id;
//! - pickups, crafts, advancements and player kills feed [`Engine::observe`], and
//!   [`Engine::evaluate`] runs each server tick;
//! - `/bq_user` and `/bq_admin` are parsed by [`crate::commands::parse`];
//! - parties live in [`PartyManager`].
//!
//! The interactive book screen is deliberately not built here. Sunrise's mod API does
//! expose the primitive (`ClientHost::mod_screen_open`, `ScreenWidget` and the screen
//! input hooks), but a book needs a scrolling selection list and clipping, which are
//! tracked upstream in sunrise-org/sunrise#5437 and #1173 (G11, see #7115). The screen
//! half is isolated behind [`screen::QuestScreen`] so it can be mounted without touching
//! the core when those widgets land. Until then the mod is fully playable by command.

use std::io::Read;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use mod_api::{
    AttachmentCodec, AttachmentDescriptor, AttachmentError, AttachmentKey, Command,
    CommandArgumentValue, CommandInvocation, Compound, Flow, Holder, Hooks, Identifier,
    ItemCraftedEvent, ItemPickedUpPostEvent, ItemStack, LivingDeathEvent, PackType,
    PlayerAdvancementDoneEvent, PlayerLoggedInEvent, PlayerRef, RegisterCommandsEvent, ServerHost,
    ServerTickEvent, Tag, Text,
};

use crate::commands::{self, AdminCommand, Command as CoreCommand, UserCommand};
use crate::engine::{
    ClaimHost, ClaimOutcome, Engine, EngineError, Position, Progress, QuestEvent, QuestStatus,
};
use crate::id::{PlayerId, QuestId, ResourceId};
use crate::import;
use crate::model::{ItemRequirement, ItemStackSpec, QuestBook};
use crate::net::PartyAction;
use crate::party::{PartyError, PartyId, PartyManager, RewardPolicy};
use crate::storage;

/// The package id, which also names the screen and the attachment namespace.
pub const MOD_ID: &str = "better_questing";

/// The attachment the engine's progress is saved in.
const PROGRESS_ATTACHMENT: &str = "better_questing:progress";

/// The book id persisted beside the state, so a save from another book is refused.
pub const BOOK_ID: &str = "gtnh";

/// Where the book is read from: the world's datapack first, then the world folder.
///
/// Resource locations must be lowercase; the core's constant is the single
/// source of truth and its workspace test parses it. `BOOK_FILE` keeps GTNH's
/// capitalised filename for the on-disk fallback.
const BOOK_RESOURCE: &str = crate::BOOK_RESOURCE;
const BOOK_FILE: &str = "better_questing/DefaultQuests.json";

/// The book loaded at the last command-tree rebuild (`/reload` included).
static BOOK: RwLock<Option<Arc<QuestBook>>> = RwLock::new(None);

/// The live attachment key, issued once during registration.
static PROGRESS_KEY: RwLock<Option<AttachmentKey<Progress>>> = RwLock::new(None);

/// Parties survive for the life of the server process.
static PARTIES: OnceLock<Mutex<PartyManager>> = OnceLock::new();

fn book() -> Option<Arc<QuestBook>> {
    BOOK.read().ok().and_then(|book| book.clone())
}

fn progress_key() -> Option<AttachmentKey<Progress>> {
    PROGRESS_KEY.read().ok().and_then(|key| key.clone())
}

fn parties() -> &'static Mutex<PartyManager> {
    PARTIES.get_or_init(|| Mutex::new(PartyManager::new()))
}

/// Encode the versioned core state into one NBT string.
fn encode_progress(progress: &Progress) -> Result<Compound, AttachmentError> {
    let bytes = storage::encode(BOOK_ID, progress).map_err(|_| AttachmentError::Encode)?;
    let text = String::from_utf8(bytes).map_err(|_| AttachmentError::Encode)?;
    let mut compound = Compound::new();
    compound.insert("state".into(), Tag::String(text.as_str().into()));
    Ok(compound)
}

/// Decode the versioned core state, tolerating edits to the book.
fn decode_progress(compound: &Compound) -> Result<Progress, AttachmentError> {
    let Some(Tag::String(text)) = compound.get(&"state".into()) else {
        return Err(AttachmentError::Decode);
    };
    let book = book().ok_or(AttachmentError::Decode)?;
    let loaded = storage::decode(BOOK_ID, &book, text.to_string_lossy().as_bytes())
        .map_err(|_| AttachmentError::Decode)?;
    Ok(loaded.progress)
}

const PROGRESS_CODEC: AttachmentCodec<Progress> = AttachmentCodec {
    encode: encode_progress,
    decode: decode_progress,
};

/// The one `Hooks` implementation of the package.
#[derive(Default)]
pub struct BetterQuesting;

#[mod_api::sunrise_mod]
impl Hooks for BetterQuesting {
    fn register(&self, registrar: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
        let descriptor =
            AttachmentDescriptor::new(PROGRESS_ATTACHMENT, Progress::new).serialize(PROGRESS_CODEC);
        match registrar.register_attachment_type(descriptor) {
            Ok(key) => {
                if let Ok(mut slot) = PROGRESS_KEY.write() {
                    *slot = Some(key);
                }
            }
            Err(error) => eprintln!("{MOD_ID}: attachment registration refused: {error:?}"),
        }
    }

    fn register_commands(&self, host: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        // The server rebuilds its command tree at world open and on every `/reload`:
        // reading the book here makes reload idempotent and independent of tick state.
        match load_book(host) {
            Ok(report) => println!(
                "{MOD_ID}: loaded {} chapters, {} quests, {} warnings",
                report.chapters, report.quests, report.warnings
            ),
            Err(error) => eprintln!("{MOD_ID}: book not loaded: {error}"),
        }

        event.commands.push(
            Command::new("bq_user [args:text]")
                .executes(|host, _, command| run_command(host, command, false)),
        );
        event.commands.push(
            Command::op("bq_admin [args:text]", 2)
                .executes(|host, _, command| run_command(host, command, true)),
        );
    }

    fn player_logged_in(&self, host: &mut dyn ServerHost, event: &mut PlayerLoggedInEvent<'_>) {
        let Some(book) = book() else {
            return;
        };
        let Some(player) = host.player(event.player) else {
            return;
        };
        let Some(progress) = load_progress(host, player) else {
            return;
        };
        let done = book
            .order()
            .iter()
            .filter(|id| progress.status(id).is_done())
            .count();
        let _ = player.tell(
            host,
            Text::literal(format!(
                "BetterQuesting: {done}/{} quests done. Use /bq_user list.",
                book.order().len()
            )),
        );
    }

    fn item_picked_up_post(
        &self,
        host: &mut dyn ServerHost,
        event: &mut ItemPickedUpPostEvent<'_>,
    ) {
        let remaining = event.remaining.as_ref().map_or(0, ItemStack::count);
        let taken = event.original.count().saturating_sub(remaining);
        if taken == 0 {
            return;
        }
        if let Some(item) = stack_resource(host, event.original) {
            observe(
                host,
                event.player,
                QuestEvent::Pickup { item, count: taken },
            );
        }
    }

    fn item_crafted(&self, host: &mut dyn ServerHost, event: &mut ItemCraftedEvent<'_>) {
        if let Some(item) = stack_resource(host, event.stack) {
            observe(
                host,
                event.player,
                QuestEvent::Craft {
                    item,
                    count: event.stack.count(),
                },
            );
        }
    }

    fn player_advancement_done(
        &self,
        host: &mut dyn ServerHost,
        event: &mut PlayerAdvancementDoneEvent<'_>,
    ) {
        if let Ok(id) = ResourceId::new(event.advancement) {
            observe(host, event.player, QuestEvent::Advancement { id });
        }
    }

    fn living_death(&self, host: &mut dyn ServerHost, event: &mut LivingDeathEvent<'_>) -> Flow {
        if event.cancelled || event.source.causing <= 0 {
            return Flow::Continue;
        }
        let Some(killer) = host.entity(event.source.causing as u32) else {
            return Flow::Continue;
        };
        let Some(uuid) = killer.uuid(host) else {
            return Flow::Continue;
        };
        if host.player(uuid).is_none() {
            return Flow::Continue;
        }
        if let Ok(entity) = ResourceId::new(event.kind) {
            observe(host, uuid, QuestEvent::Kill { entity, count: 1 });
        }
        Flow::Continue
    }

    fn server_tick(&self, host: &mut dyn ServerHost, _: &mut ServerTickEvent<'_>) {
        let Some(book) = book() else {
            return;
        };
        let engine = Engine::new(book);
        for player in host.players().server_players() {
            let position = player_position(host, player);
            let Some(mut progress) = load_progress(host, player) else {
                continue;
            };
            let completed = engine.evaluate(&mut progress, position.as_ref());
            save_progress(host, player, progress);
            if !completed.is_empty() {
                notify_completed(host, player, &engine, &completed);
            }
        }
    }
}

/// The book loader result the log reports.
struct BookReport {
    chapters: usize,
    quests: usize,
    warnings: usize,
}

/// Read the book, preferring the world's selected data packs over the world folder.
fn load_book(host: &mut dyn ServerHost) -> Result<BookReport, String> {
    let json = read_book_json(host)?;
    let outcome = import::import_default_quests(&json).map_err(|error| error.to_string())?;
    let report = BookReport {
        chapters: outcome.report.chapters,
        quests: outcome.report.quests,
        warnings: outcome.report.warnings.len(),
    };
    if let Ok(mut slot) = BOOK.write() {
        *slot = Some(Arc::new(outcome.book));
    }
    Ok(report)
}

fn read_book_json(host: &mut dyn ServerHost) -> Result<String, String> {
    let identifier = Identifier::parse(BOOK_RESOURCE).map_err(|error| format!("{error:?}"))?;
    match host.open_resource(PackType::ServerData, &identifier) {
        Ok(Some(mut reader)) => {
            let mut text = String::new();
            reader
                .read_to_string(&mut text)
                .map_err(|error| format!("reading {BOOK_RESOURCE}: {error}"))?;
            return Ok(text);
        }
        Ok(None) => {}
        Err(error) => return Err(format!("opening {BOOK_RESOURCE}: {error:?}")),
    }
    if let Some(dir) = host.world_dir() {
        let path = dir.join(BOOK_FILE);
        if path.is_file() {
            return std::fs::read_to_string(&path)
                .map_err(|error| format!("reading {}: {error}", path.display()));
        }
    }
    Err(format!(
        "no {BOOK_RESOURCE} in the world's data packs and no {BOOK_FILE} in the world folder"
    ))
}

/// Run one `/bq_user` or `/bq_admin` line through the core parser.
fn run_command(
    host: &mut dyn ServerHost,
    command: &CommandInvocation,
    admin: bool,
) -> Result<i32, Box<Text>> {
    let Some(root) = command.literals.first() else {
        return Err(Box::new(Text::literal("missing command root")));
    };
    let args = match command.argument("args") {
        Some(CommandArgumentValue::String(text)) => text.trim().to_owned(),
        Some(_) => return Err(Box::new(Text::literal("unexpected argument"))),
        None => String::new(),
    };
    let line = if args.is_empty() {
        format!("/{root}")
    } else {
        format!("/{root} {args}")
    };
    let parsed =
        commands::parse(&line).map_err(|error| Box::new(Text::literal(error.to_string())))?;
    let player = command.player();

    if admin {
        return run_admin(host, player, parsed);
    }
    let Some(player) = player else {
        return Err(Box::new(Text::literal("/bq_user is for players")));
    };
    run_user(host, player, parsed)
}

fn run_user(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    parsed: CoreCommand,
) -> Result<i32, Box<Text>> {
    let CoreCommand::User(user) = parsed else {
        return Err(Box::new(Text::literal("this is an operator command")));
    };
    match user {
        UserCommand::List => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let engine = Engine::new(book.clone());
            let Some(progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let mut lines = Vec::new();
            let mut hidden = 0usize;
            for id in book.order() {
                let Some(quest) = book.quest(id) else {
                    continue;
                };
                if !engine.is_visible(&progress, quest) {
                    hidden += 1;
                    continue;
                }
                lines.push(format!(
                    "{} [{}] {}",
                    quest.id,
                    status_label(progress.status(&quest.id)),
                    quest.title
                ));
                if lines.len() == 20 {
                    break;
                }
            }
            if lines.is_empty() {
                lines.push("no quests are visible yet".to_owned());
            } else if lines.len() == 20 {
                lines.push("... use /bq_user status <quest> for more".to_owned());
            }
            if hidden > 0 {
                lines.push(format!("({hidden} still hidden)"));
            }
            send_lines(host, player, lines)
        }
        UserCommand::Status { quest } => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let engine = Engine::new(book.clone());
            let Some(progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let lines = match quest {
                Some(id) => match book.quest(&id) {
                    Some(entry) => {
                        let state = progress.get(&id);
                        let done = state.map_or(0, |state| {
                            entry
                                .tasks
                                .iter()
                                .enumerate()
                                .filter(|(index, _)| {
                                    state.tasks.get(*index).is_some_and(|task| task.done)
                                })
                                .count()
                        });
                        vec![format!(
                            "{} [{}] {} ({done}/{} tasks, {} repeats)",
                            entry.id,
                            status_label(progress.status(&id)),
                            entry.title,
                            entry.tasks.len(),
                            state.map_or(0, |state| state.repeats)
                        )]
                    }
                    None => vec![format!("unknown quest {id}")],
                },
                None => {
                    let mut counts = [0usize; 4];
                    for id in book.order() {
                        if let Some(entry) = book.quest(id)
                            && engine.is_visible(&progress, entry)
                        {
                            counts[status_index(progress.status(id))] += 1;
                        }
                    }
                    vec![format!(
                        "locked {} / unlocked {} / complete {} / claimed {}",
                        counts[0], counts[1], counts[2], counts[3]
                    )]
                }
            };
            send_lines(host, player, lines)
        }
        UserCommand::Claim { quest, choice } => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let identity = player_identity(host, player);
            if !parties()
                .lock()
                .map(|mut parties| parties.take_claim(&identity, &quest))
                .unwrap_or(true)
            {
                return Err(Box::new(Text::literal(
                    "this party already claimed that quest",
                )));
            }
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let outcome = {
                let mut claim = InventoryClaim::new(host, player);
                engine.claim(&mut progress, &mut claim, &quest, choice)
            };
            match outcome {
                Ok(outcome) => {
                    save_progress(host, player, progress);
                    tell_claim(host, player, &outcome);
                    Ok(1)
                }
                Err(error) => Err(Box::new(Text::literal(error.to_string()))),
            }
        }
        UserCommand::Party(action) => {
            let identity = player_identity(host, player);
            let lines = handle_party(&identity, &action)
                .map_err(|error| Box::new(Text::literal(party_error(&error))))?;
            send_lines(host, player, lines)
        }
    }
}

fn send_lines(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    lines: Vec<String>,
) -> Result<i32, Box<Text>> {
    for line in lines {
        player
            .tell(host, Text::literal(line))
            .map_err(|_| Box::new(Text::literal("could not send the message")))?;
    }
    Ok(1)
}

fn handle_party(actor: &PlayerId, action: &PartyAction) -> Result<Vec<String>, PartyError> {
    let mut manager = parties().lock().map_err(|_| PartyError::NotInParty {
        player: actor.clone(),
    })?;
    match action {
        PartyAction::Create { policy } => {
            let id = manager.create(actor, *policy)?;
            Ok(vec![format!("party {} created", id.get())])
        }
        PartyAction::Invite { player } => {
            let id = manager.invite(actor, player)?;
            Ok(vec![format!("invited {} to party {}", player, id.get())])
        }
        PartyAction::Join { party } => {
            let id = PartyId::new(*party).ok_or(PartyError::NotInParty {
                player: actor.clone(),
            })?;
            manager.join(actor, id)?;
            Ok(vec![format!("joined party {}", party)])
        }
        PartyAction::Leave => {
            manager.leave(actor)?;
            Ok(vec!["left the party".to_owned()])
        }
        PartyAction::Kick { player } => {
            manager.kick(actor, player)?;
            Ok(vec![format!("removed {} from the party", player)])
        }
        PartyAction::Info => {
            let Some(party) = manager.party_of(actor) else {
                return Ok(vec!["you are not in a party".to_owned()]);
            };
            let policy = match party.policy {
                RewardPolicy::PerPlayer => "per-player",
                RewardPolicy::SharedOnce => "shared-once",
            };
            Ok(vec![format!(
                "party {} ({}), leader {}, members: {}",
                party.id.get(),
                policy,
                party.leader,
                party
                    .members
                    .iter()
                    .map(PlayerId::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )])
        }
    }
}

fn run_admin(
    host: &mut dyn ServerHost,
    source: Option<PlayerRef>,
    parsed: CoreCommand,
) -> Result<i32, Box<Text>> {
    let CoreCommand::Admin(admin) = parsed else {
        return Err(Box::new(Text::literal("this is a player command")));
    };
    match admin {
        AdminCommand::Reload => {
            let report = load_book(host).map_err(|text| Box::new(Text::literal(text)))?;
            let line = format!(
                "reloaded {} chapters, {} quests, {} warnings",
                report.chapters, report.quests, report.warnings
            );
            if let Some(player) = source {
                let _ = player.tell(host, Text::literal(line.clone()));
            }
            println!("{MOD_ID}: {line}");
            Ok(1)
        }
        AdminCommand::Complete { player, quest } => {
            let Some(target) = online_player(host, &player) else {
                return Err(Box::new(Text::literal(format!("{player} is not online"))));
            };
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            if book.quest(&quest).is_none() {
                return Err(Box::new(Text::literal(format!("unknown quest {quest}"))));
            }
            let Some(mut progress) = load_progress(host, target) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            progress.ensure(&book);
            if let Some(state) = progress.quests.get_mut(&quest) {
                state.status = QuestStatus::Complete;
                for task in &mut state.tasks {
                    task.done = true;
                }
            }
            save_progress(host, target, progress);
            let _ = target.tell(
                host,
                Text::literal(format!("quest {quest} marked complete")),
            );
            Ok(1)
        }
        AdminCommand::Reset { player, quest } => {
            let Some(target) = online_player(host, &player) else {
                return Err(Box::new(Text::literal(format!("{player} is not online"))));
            };
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let Some(mut progress) = load_progress(host, target) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            match &quest {
                Some(id) => {
                    progress.quests.remove(id);
                }
                None => progress = Progress::new(),
            }
            progress.ensure(&book);
            save_progress(host, target, progress);
            let what = quest.map_or_else(|| "all quests".to_owned(), |id| id.to_string());
            let _ = target.tell(host, Text::literal(format!("reset {what}")));
            Ok(1)
        }
        AdminCommand::ImportGtnh { path } => {
            let Some(dir) = host.world_dir() else {
                return Err(Box::new(Text::literal("this server has no world folder")));
            };
            let source_path = safe_join(&dir, &path)?;
            let json = std::fs::read_to_string(&source_path).map_err(|error| {
                Box::new(Text::literal(format!(
                    "reading {}: {error}",
                    source_path.display()
                )))
            })?;
            let outcome = import::import_default_quests(&json)
                .map_err(|error| Box::new(Text::literal(error.to_string())))?;
            let report = format!(
                "imported {} chapters, {} quests, {} warnings",
                outcome.report.chapters,
                outcome.report.quests,
                outcome.report.warnings.len()
            );
            let destination = dir.join(BOOK_FILE);
            if let Some(parent) = destination.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&destination, json.as_bytes()).is_ok() {
                match load_book(host) {
                    Ok(_) => {}
                    Err(error) => eprintln!("{MOD_ID}: imported book not reloaded: {error}"),
                }
            } else if let Ok(mut slot) = BOOK.write() {
                *slot = Some(Arc::new(outcome.book));
            }
            if let Some(player) = source {
                let _ = player.tell(host, Text::literal(report.clone()));
            }
            println!("{MOD_ID}: {report}");
            Ok(1)
        }
    }
}

/// Join a server-provided relative path to the world folder, refusing escapes.
fn safe_join(dir: &Path, relative: &str) -> Result<PathBuf, Box<Text>> {
    if relative.is_empty() || relative.starts_with('/') || relative.contains('\\') {
        return Err(Box::new(Text::literal("unsafe path")));
    }
    let joined = dir.join(relative);
    let normalized = joined
        .components()
        .fold(PathBuf::new(), |mut path, component| {
            match component {
                std::path::Component::ParentDir => {
                    path.pop();
                }
                std::path::Component::CurDir => {}
                other => path.push(other.as_os_str()),
            }
            path
        });
    if normalized.starts_with(dir) {
        Ok(normalized)
    } else {
        Err(Box::new(Text::literal("unsafe path")))
    }
}

fn online_player(host: &mut dyn ServerHost, id: &PlayerId) -> Option<PlayerRef> {
    let wanted = id.as_str();
    if let Some(player) = host.players().player_by_name(wanted) {
        return Some(player);
    }
    host.players().server_players().into_iter().find(|player| {
        player.uuid().to_string() == wanted || format!("{:#x}", player.uuid()) == wanted
    })
}

fn player_identity(host: &mut dyn ServerHost, player: PlayerRef) -> PlayerId {
    let name = player
        .entity()
        .name(host)
        .unwrap_or_else(|| player.uuid().to_string());
    PlayerId::new(name).unwrap_or_else(|_| PlayerId::new("unknown").expect("non-empty name"))
}

/// Read a player's saved progress, inserting the book's defaults.
fn load_progress(host: &mut dyn ServerHost, player: PlayerRef) -> Option<Progress> {
    let book = book()?;
    let key = progress_key()?;
    let holder = Holder::Player(player.uuid());
    let mut progress = key.get(host, holder, |progress| progress.clone()).ok()?;
    progress.ensure(&book);
    Some(progress)
}

fn save_progress(host: &mut dyn ServerHost, player: PlayerRef, progress: Progress) {
    if let Some(key) = progress_key() {
        let _ = key.set(host, Holder::Player(player.uuid()), progress);
    }
}

fn player_position(host: &dyn ServerHost, player: PlayerRef) -> Option<Position> {
    let block = player.entity().block_position(host)?;
    let level = player.entity().level(host)?;
    Some(Position::new(
        ResourceId::new(level.dimension_id()).ok()?,
        block,
    ))
}

fn observe(host: &mut dyn ServerHost, uuid: u128, event: QuestEvent) {
    let Some(player) = host.player(uuid) else {
        return;
    };
    let Some(book) = book() else {
        return;
    };
    let position = player_position(host, player);
    let engine = Engine::new(book);
    let Some(mut progress) = load_progress(host, player) else {
        return;
    };
    engine.observe(&mut progress, &event);
    let completed = engine.evaluate(&mut progress, position.as_ref());
    save_progress(host, player, progress);
    if !completed.is_empty() {
        notify_completed(host, player, &engine, &completed);
    }
}

fn notify_completed(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    engine: &Engine,
    completed: &[QuestId],
) {
    let identity = player_identity(host, player);
    if let Ok(mut parties) = parties().lock() {
        for quest in completed {
            parties.record_completion(&identity, quest);
        }
    }
    for quest in completed {
        let title = engine
            .book()
            .quest(quest)
            .map_or_else(|| quest.to_string(), |entry| entry.title.clone());
        let _ = player.tell(
            host,
            Text::literal(format!(
                "Quest complete: {title}. Claim with /bq_user claim {quest}"
            )),
        );
    }
}

fn tell_claim(host: &mut dyn ServerHost, player: PlayerRef, outcome: &ClaimOutcome) {
    let mut parts = Vec::new();
    if !outcome.granted.is_empty() {
        parts.push(format!("{} reward stacks", outcome.granted.len()));
    }
    if !outcome.consumed.is_empty() {
        parts.push(format!("{} consumed", outcome.consumed.len()));
    }
    if outcome.experience.is_some() {
        parts.push("experience".to_owned());
    }
    if outcome.repeated {
        parts.push("quest repeats".to_owned());
    }
    let summary = if parts.is_empty() {
        "claim recorded".to_owned()
    } else {
        parts.join(", ")
    };
    let _ = player.tell(host, Text::literal(format!("Claimed: {summary}.")));
}

fn status_index(status: QuestStatus) -> usize {
    match status {
        QuestStatus::Locked => 0,
        QuestStatus::Unlocked => 1,
        QuestStatus::Complete => 2,
        QuestStatus::Claimed => 3,
    }
}

fn status_label(status: QuestStatus) -> &'static str {
    match status {
        QuestStatus::Locked => "locked",
        QuestStatus::Unlocked => "unlocked",
        QuestStatus::Complete => "complete",
        QuestStatus::Claimed => "claimed",
    }
}

fn party_error(error: &PartyError) -> String {
    error.to_string()
}

/// Resolve an item stack's registry id through vanilla's item JSON.
fn stack_resource(host: &dyn ServerHost, stack: &ItemStack) -> Option<ResourceId> {
    let json = host.item_to_json(Some(stack)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&json).ok()?;
    ResourceId::new(value.get("id")?.as_str()?).ok()
}

/// A [`ClaimHost`] over one player's inventory and experience.
struct InventoryClaim<'a> {
    host: &'a mut dyn ServerHost,
    player: PlayerRef,
}

impl<'a> InventoryClaim<'a> {
    fn new(host: &'a mut dyn ServerHost, player: PlayerRef) -> Self {
        Self { host, player }
    }

    fn key(&self, item: &ResourceId) -> Option<mod_api::ItemKey> {
        let identifier = Identifier::parse(&item.to_string()).ok()?;
        self.host.item_key(&identifier)
    }
}

impl ClaimHost for InventoryClaim<'_> {
    fn item_count(&self, item: &ResourceId) -> u32 {
        let Some(key) = self.key(item) else {
            return 0;
        };
        self.player
            .with_inventory(self.host, |inventory| {
                inventory
                    .iter()
                    .filter(|(_, stack)| stack.item() == key)
                    .map(|(_, stack)| stack.count())
                    .fold(0u32, u32::saturating_add)
            })
            .unwrap_or(0)
    }

    fn can_accept(&self, stack: &ItemStackSpec) -> bool {
        let Some(key) = self.key(&stack.item) else {
            return false;
        };
        if stack.nbt.is_some() {
            return false;
        }
        let max = self.host.max_stack_size(key).unwrap_or(64).max(1);
        self.player
            .with_inventory(self.host, |inventory| {
                let mut matching_room = 0u32;
                let mut occupied = 0u32;
                for (_, view) in inventory.iter() {
                    occupied += 1;
                    if view.item() == key {
                        matching_room =
                            matching_room.saturating_add(max.saturating_sub(view.count()));
                    }
                }
                let empty = 36u32.saturating_sub(occupied);
                matching_room.saturating_add(empty.saturating_mul(max)) >= stack.count.get()
            })
            .unwrap_or(false)
    }

    fn take_many(&mut self, items: &[ItemRequirement]) -> Result<(), EngineError> {
        let mut plan: Vec<(u32, u32)> = Vec::new();
        for requirement in items {
            let Some(key) = self.key(&requirement.item) else {
                return Err(EngineError::InsufficientItems);
            };
            let mut left = requirement.count.get();
            let taken = self
                .player
                .with_inventory(self.host, |inventory| {
                    let mut taken = Vec::new();
                    for (slot, view) in inventory.iter() {
                        if left == 0 {
                            break;
                        }
                        if view.item() != key || view.damage() != 0 {
                            continue;
                        }
                        let amount = view.count().min(left);
                        left -= amount;
                        taken.push((slot, view.count() - amount));
                    }
                    taken
                })
                .ok_or(EngineError::HostRefused {
                    operation: "read inventory",
                })?;
            if left != 0 {
                return Err(EngineError::InsufficientItems);
            }
            plan.extend(taken);
        }
        for (slot, remaining) in plan {
            let stack = if remaining == 0 {
                None
            } else {
                self.player
                    .with_inventory(self.host, |inventory| {
                        inventory.get(slot).map(|view| (view.item(), view.count()))
                    })
                    .flatten()
                    .and_then(|(key, _)| ItemStack::new(key, remaining))
            };
            let _ = self.player.set_inventory_slot(self.host, slot, stack);
        }
        Ok(())
    }

    fn give_all(&mut self, stacks: &[ItemStackSpec]) -> Result<(), EngineError> {
        for spec in stacks {
            let Some(key) = self.key(&spec.item) else {
                return Err(EngineError::HostRefused {
                    operation: "resolve reward item",
                });
            };
            let max = self.host.max_stack_size(key).unwrap_or(64).max(1);
            let mut left = spec.count.get();
            while left > 0 {
                let amount = left.min(max);
                let Some(stack) = ItemStack::new(key, amount) else {
                    return Err(EngineError::HostRefused {
                        operation: "build reward stack",
                    });
                };
                left -= amount;
                if self.player.give_stack(self.host, stack).is_err() {
                    return Err(EngineError::HostRefused {
                        operation: "give reward",
                    });
                }
            }
        }
        Ok(())
    }

    fn add_experience(&mut self, amount: NonZeroU32, levels: bool) {
        let amount = i32::try_from(amount.get()).unwrap_or(i32::MAX);
        if levels {
            if let Some(current) = self.player.experience(self.host) {
                let _ = self
                    .player
                    .set_experience_levels(self.host, current.level.saturating_add(amount));
            }
        } else {
            let _ = self.player.give_experience_points(self.host, amount);
        }
    }

    fn unlock_quest(&mut self, _quest: &QuestId) {
        // The core derives unlocks from prerequisites; a direct unlock is not a
        // status the current `Progress` model stores. Tracked with the screen work.
    }
}

/// The interactive-screen boundary.
///
/// Sunrise already offers `ClientHost::mod_screen_open` and `ScreenWidget`, but a quest
/// book is a scrolling selection list with clipping; those widgets are open upstream in
/// sunrise-org/sunrise#5437 and #1173 (G11, #7115). This module keeps the isolation
/// explicit: `BookViewModel` is ready, and only a mount implementation is missing.
pub mod screen {
    use crate::ui::BookViewModel;

    /// A screen host a future adapter can drive from `screen_init_post`.
    pub trait QuestScreen {
        /// The pure view model the screen is built from.
        fn view(&self) -> &BookViewModel;

        /// The quest the player selected, if any.
        fn selected(&self) -> Option<&crate::id::QuestId>;
    }
}
