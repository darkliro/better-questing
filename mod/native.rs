//! The native `BetterQuesting` adapter: the only file that touches `mod_api`.
//!
//! The core (`model`, `engine`, `net`, `commands`, `ui`, ...) stays host-agnostic and
//! fully testable without a game. This adapter binds it to the Sunrise build pinned in
//! `sunrise-mod.toml`:
//!
//! - the book is imported from a GTNH `DefaultQuests.json` in the world's data (or the
//!   `better_questing/` folder), re-read on every command-tree rebuild (`/reload`);
//! - per-player [`Progress`] lives in a server attachment keyed by the book id;
//! - pickups, crafts, advancements, kills, block breaks, experience, dimension changes,
//!   entity interactions and (throttled) meetings and locations feed [`Engine`];
//! - `/bq_user` and `/bq_admin` are parsed by [`crate::commands::parse`];
//! - parties live in [`PartyManager`] and are saved atomically beside the world.
//!
//! The interactive book screen is deliberately not built here. Sunrise's mod API does
//! expose the primitive (`ClientHost::mod_screen_open`, `ScreenWidget` and the screen
//! input hooks), but a book needs a scrolling selection list and clipping, which are
//! tracked upstream in sunrise-org/sunrise#5437 and #1173 (G11, see #7115). The screen
//! half is isolated behind [`screen::QuestScreen`]; the full projection layer is
//! `crate::ui::UiState` and `docs/UI_INTEGRATION.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use mod_api::{
    AttachmentCodec, AttachmentDescriptor, AttachmentError, AttachmentKey, BucketEmptyEvent,
    ClientHost, ClientLevelLoadEvent, ClientTickPostEvent, CodecContext, Command,
    CommandArgumentValue, CommandInvocation, Compound, Flow, HandlerThread, Holder, Hooks,
    HostSide, IPayloadContext, IPayloadHandler, Identifier, InteractionResult, ItemCraftedEvent,
    ItemPickedUpPostEvent, ItemStack, KeyRegistration, LivingDeathEvent, PackType, PayloadBytes,
    PayloadDeclaration, PayloadDelivery, PayloadDirection, PayloadHandleError, PayloadId,
    PayloadProtocol, PickupXpEvent, PlayerAdvancementDoneEvent, PlayerChangedDimensionEvent,
    PlayerDestroyedBlockEvent, PlayerInventoryChangedEvent, PlayerLoggedInEvent, PlayerRef,
    PlayerXpLevelChangeEvent,
    RegisterCommandsEvent, RightClickItemEvent, ScreenInitPostEvent, ScreenRenderBackgroundEvent,
    ScreenRenderPostEvent, ServerHost, ServerTickEvent, SoundSource, Tag, Text,
    UseItemOnBlockEvent, UsePhase,
};

use crate::commands::{self, AdminCommand, Command as CoreCommand, UserCommand};
use crate::engine::{
    ClaimHost, ClaimOutcome, Engine, EngineError, Position, Progress, QuestEvent, QuestStatus,
    task_progress, task_satisfied,
};
use crate::id::{PlayerId, QuestId, ResourceId};
use crate::import;
use crate::model::{ItemRequirement, ItemStackSpec, QuestBook, Reward, Task};
use crate::net::{self, ClientQuestPacket, PartyAction, ServerQuestPacket};
use crate::party::{PartyError, PartyId, PartyManager, RewardPolicy};
use crate::storage;
use crate::ui::QuestBookView;

/// The package id, which also names the screen and the attachment namespace.
pub const MOD_ID: &str = "better_questing";

/// The attachment the engine's progress is saved in.
const PROGRESS_ATTACHMENT: &str = "better_questing:progress";

/// The book id persisted beside the state, so a save from another book is refused.
pub const BOOK_ID: &str = "gtnh";

/// Where the book is read from: the world's datapack first, then the world folder.
const BOOK_RESOURCE: &str = crate::BOOK_RESOURCE;
const BOOK_FILE: &str = "better_questing/DefaultQuests.json";
const PARTY_FILE: &str = "better_questing/parties.json";

/// The quest-book channel the client sends actions on.
pub const C2S_CHANNEL: &str = "better_questing:c2s";
/// The quest-book channel the server sends snapshots and deltas on.
pub const S2C_CHANNEL: &str = "better_questing:s2c";
/// The default key that opens the book (rebindable in Sunrise's Controls).
pub const OPEN_BOOK_KEY: &str = "key.keyboard.b";
/// The item that opens the book on a right click, until a real Quest Book item is registered.
pub const BOOK_ITEM: &str = "minecraft:book";

/// The book loaded at the last command-tree rebuild (`/reload` included).
static BOOK: RwLock<Option<Arc<QuestBook>>> = RwLock::new(None);

/// Players whose cached snapshot is stale after a server mutation.
static DIRTY: OnceLock<Mutex<BTreeSet<PlayerId>>> = OnceLock::new();

/// The live attachment key, issued once during registration.
static PROGRESS_KEY: RwLock<Option<AttachmentKey<Progress>>> = RwLock::new(None);

/// Parties survive for the life of the server process and are mirrored to disk.
static PARTIES: OnceLock<Mutex<PartyManager>> = OnceLock::new();

/// A monotonic server-tick counter for throttling.
static TICKS: AtomicU64 = AtomicU64::new(0);

/// Whether an operator turned on node editing for this session.
static EDIT_MODE: AtomicU64 = AtomicU64::new(0);

fn edit_enabled() -> bool {
    EDIT_MODE.load(Ordering::Relaxed) != 0
}

/// Meetings already counted, so a nearby mob is not counted every scan.
type MeetingKey = (String, String, usize, u32);
static SEEN_MEETINGS: OnceLock<Mutex<BTreeSet<MeetingKey>>> = OnceLock::new();

fn book() -> Option<Arc<QuestBook>> {
    BOOK.read().ok().and_then(|book| book.clone())
}

fn progress_key() -> Option<AttachmentKey<Progress>> {
    PROGRESS_KEY.read().ok().and_then(|key| key.clone())
}

fn dirty() -> &'static Mutex<BTreeSet<PlayerId>> {
    DIRTY.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn mark_dirty(host: &mut dyn ServerHost, player: PlayerRef) {
    let Some(identity) = player_identity(host, player) else {
        return;
    };
    if let Ok(mut set) = dirty().lock() {
        set.insert(identity);
    }
}

fn mark_all_dirty(host: &mut dyn ServerHost) {
    for player in host.players().server_players() {
        mark_dirty(host, player);
    }
}

fn parties() -> &'static Mutex<PartyManager> {
    PARTIES.get_or_init(|| Mutex::new(PartyManager::new()))
}

fn c2s_id() -> PayloadId {
    PayloadId(C2S_CHANNEL.to_owned())
}

fn s2c_id() -> PayloadId {
    PayloadId(S2C_CHANNEL.to_owned())
}

fn payload_declaration(id: PayloadId, direction: PayloadDirection) -> PayloadDeclaration {
    PayloadDeclaration::new(
        id,
        format!("{}", net::PROTOCOL_VERSION),
        PayloadProtocol::Play,
        direction,
        true,
        HandlerThread::Main,
        PayloadDelivery::Reliable,
    )
}

/// The server receives one client action and answers with a fresh snapshot.
struct ServerPackets;

impl IPayloadHandler for ServerPackets {
    fn handle(
        &self,
        payload: PayloadBytes,
        context: &mut dyn IPayloadContext,
    ) -> Result<(), PayloadHandleError> {
        let packet = net::decode_client_packet(&payload.0)
            .map_err(|error| PayloadHandleError::Failed(error.to_string()))?;
        let player = context
            .player()
            .map_err(|_| PayloadHandleError::Failed("no player on the payload".to_owned()))?;
        let host = context.server_host().map_err(|_| {
            PayloadHandleError::Failed("the server host is not available here".to_owned())
        })?;
        handle_client_packet(host, player, packet);
        Ok(())
    }
}

/// The client caches every server packet; the screen reads the cache on the next tick.
struct ClientPackets;

impl IPayloadHandler for ClientPackets {
    fn handle(
        &self,
        payload: PayloadBytes,
        _context: &mut dyn IPayloadContext,
    ) -> Result<(), PayloadHandleError> {
        let packet = net::decode_server_packet(&payload.0)
            .map_err(|error| PayloadHandleError::Failed(error.to_string()))?;
        crate::native::screen::receive(packet);
        Ok(())
    }
}

fn install_payloads(registrar: &mut dyn mod_api::Registrar) {
    registrar.add_payload(
        payload_declaration(c2s_id(), PayloadDirection::ToServer),
        Some(std::sync::Arc::new(ServerPackets)),
        None,
    );
    registrar.add_payload(
        payload_declaration(s2c_id(), PayloadDirection::ToClient),
        None,
        Some(std::sync::Arc::new(ClientPackets)),
    );
}

fn send_server_packet(host: &mut dyn ServerHost, player: PlayerRef, packet: &ServerQuestPacket) {
    let Ok(bytes) = net::encode_server_packet(packet) else {
        return;
    };
    let _ = player.send_payload(host, &s2c_id(), PayloadBytes(bytes));
}

pub(crate) fn send_client_packet(host: &mut dyn ClientHost, packet: &ClientQuestPacket) {
    if !host.has_channel(&c2s_id()) {
        return;
    }
    let Ok(bytes) = net::encode_client_packet(packet) else {
        return;
    };
    let _ = host.send_payload_to_server(&c2s_id(), PayloadBytes(bytes));
}

fn send_error(host: &mut dyn ServerHost, player: PlayerRef, code: &str, message: &str) {
    send_server_packet(
        host,
        player,
        &ServerQuestPacket::Error {
            code: code.to_owned(),
            message: message.to_owned(),
        },
    );
}

fn send_snapshot(host: &mut dyn ServerHost, player: PlayerRef) {
    let Some(book) = book() else {
        send_error(
            host,
            player,
            "no-book",
            "the quest book is not loaded on the server",
        );
        return;
    };
    let Some(progress) = load_progress(host, player) else {
        send_error(
            host,
            player,
            "no-progress",
            "the player progress is unavailable",
        );
        return;
    };
    let snapshot = net::QuestSnapshotBook::build(BOOK_ID, &book, &progress);
    let statuses = net::QuestSnapshotBook::statuses(&book, &progress);
    let packet = ServerQuestPacket::Snapshot {
        snapshot,
        statuses,
        book: Some((*book).clone()),
        progress: Some(progress),
    };
    send_server_packet(host, player, &packet);
}

fn send_party(host: &mut dyn ServerHost, player: PlayerRef) {
    let Some(identity) = player_identity(host, player) else {
        return;
    };
    let now = now_seconds(host, player);
    let online: BTreeSet<PlayerId> = host
        .players()
        .server_players()
        .into_iter()
        .filter_map(|other| player_identity(host, other))
        .collect();
    let (info, invites) = parties()
        .lock()
        .map(|manager| {
            let info = manager.party_of(&identity).and_then(|party| {
                let mut info = manager.info(party.id)?;
                for member in &mut info.members {
                    member.online = online.contains(&member.player);
                }
                Some(info)
            });
            (info, manager.invites_of(&identity, now))
        })
        .unwrap_or_else(|_| (None, Vec::new()));
    send_server_packet(
        host,
        player,
        &ServerQuestPacket::PartyState {
            party: info,
            invites,
        },
    );
}

/// Push the party state to every online player.
///
/// A party action changes what at least two players see (the actor, the invitee, the members
/// who gained or lost someone), so the server refreshes them all rather than only the actor.
fn broadcast_party(host: &mut dyn ServerHost) {
    for player in host.players().server_players() {
        send_party(host, player);
    }
}

fn handle_client_packet(host: &mut dyn ServerHost, player: PlayerRef, packet: ClientQuestPacket) {
    match packet {
        ClientQuestPacket::Hello { .. } => {
            send_server_packet(
                host,
                player,
                &ServerQuestPacket::Welcome {
                    protocol: net::PROTOCOL_VERSION,
                    book_id: BOOK_ID.to_owned(),
                },
            );
            send_party(host, player);
            send_snapshot(host, player);
        }
        ClientQuestPacket::RequestSnapshot => {
            send_party(host, player);
            send_snapshot(host, player);
        }
        ClientQuestPacket::Detect { quest } => {
            user_action(host, player, UserCommand::Detect { quest });
        }
        ClientQuestPacket::Check { quest, task } => {
            user_action(
                host,
                player,
                UserCommand::Check {
                    quest,
                    task: Some(task),
                },
            );
        }
        ClientQuestPacket::Submit { quest, task } => {
            user_action(host, player, UserCommand::Submit { quest, task });
        }
        ClientQuestPacket::MoveQuest { quest, x, y } => {
            if let Err(message) = move_quest(host, player, &quest, x, y) {
                send_error(host, player, "move-refused", &message);
            }
        }
        ClientQuestPacket::Claim { quest, choice } => {
            user_action(
                host,
                player,
                UserCommand::Claim {
                    quest,
                    choice: choice.map(|choice| choice as usize),
                },
            );
        }
        ClientQuestPacket::ClaimAll => user_action(host, player, UserCommand::ClaimAll),
        ClientQuestPacket::Party(action) => user_action(host, player, UserCommand::Party(action)),
    }
}

fn user_action(host: &mut dyn ServerHost, player: PlayerRef, command: UserCommand) {
    let accepted = run_user(host, player, CoreCommand::User(command)).is_ok();
    if accepted {
        send_party(host, player);
        send_snapshot(host, player);
    } else {
        send_error(
            host,
            player,
            "refused",
            "the server refused the quest action",
        );
    }
}

/// Persist a node move from the in-game editor and reload the book in place.
fn move_quest(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    quest: &QuestId,
    x: i32,
    y: i32,
) -> Result<(), String> {
    if player.permission_level(host).unwrap_or(0) < 2 {
        return Err("editing quest nodes is operator only".to_owned());
    }
    if !edit_enabled() {
        return Err("edit mode is off; an operator can run /bq_admin edit on".to_owned());
    }
    let Some(book) = book() else {
        return Err("the quest book is not loaded".to_owned());
    };
    let x = x.clamp(-1_000_000, 1_000_000);
    let y = y.clamp(-1_000_000, 1_000_000);
    let updated = book
        .place_quest(quest, x, y)
        .map_err(|error| error.to_string())?;
    let json =
        import::export_default_quests(&updated).map_err(|error| error.to_string())?;
    let Some(dir) = host.world_dir() else {
        return Err("this server has no world folder".to_owned());
    };
    let destination = dir.join(BOOK_FILE);
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = destination.with_extension("json.tmp");
    std::fs::write(&temporary, json.as_bytes()).map_err(|error| error.to_string())?;
    std::fs::rename(&temporary, &destination).map_err(|error| error.to_string())?;
    if let Ok(mut slot) = BOOK.write() {
        *slot = Some(Arc::new(updated));
    }
    mark_all_dirty(host);
    let _ = player.tell(
        host,
        Text::literal(format!("moved {quest} to ({x}, {y})")),
    );
    Ok(())
}

fn flush_dirty(host: &mut dyn ServerHost) {    if dirty().lock().map_or(true, |set| set.is_empty()) {
        return;
    }
    let pending = dirty().lock().map(|set| set.clone()).unwrap_or_default();
    for player in host.players().server_players() {
        let Some(identity) = player_identity(host, player) else {
            continue;
        };
        if pending.contains(&identity) {
            send_snapshot(host, player);
            send_party(host, player);
            if let Ok(mut set) = dirty().lock() {
                set.remove(&identity);
            }
        }
    }
}

fn open_quest_screen(host: &mut dyn ClientHost) -> bool {
    if host.mod_screen() == Some(MOD_ID) {
        host.mod_screen_close(MOD_ID);
        false
    } else {
        crate::native::screen::open(host);
        true
    }
}

fn stack_is_book(host: &dyn ClientHost, stack: &ItemStack) -> bool {
    let Ok(id) = Identifier::parse(BOOK_ITEM) else {
        return false;
    };
    host.item_key(&id) == Some(stack.item())
}

fn seen_meetings() -> &'static Mutex<BTreeSet<MeetingKey>> {
    SEEN_MEETINGS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Encode the versioned core state into one NBT string.
fn encode_progress(
    progress: &Progress,
    _: &CodecContext,
) -> Result<Option<Compound>, AttachmentError> {
    let bytes = storage::encode(BOOK_ID, progress).map_err(|_| AttachmentError::Encode)?;
    let text = String::from_utf8(bytes).map_err(|_| AttachmentError::Encode)?;
    let mut compound = Compound::new();
    compound.insert("state".into(), Tag::String(text.as_str().into()));
    Ok(Some(compound))
}

/// Decode the versioned core state, tolerating edits to the book.
fn decode_progress(compound: &Compound, _: &CodecContext) -> Result<Progress, AttachmentError> {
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
        install_payloads(registrar);
        registrar.register_key_mapping(
            KeyRegistration::new("open_book", OPEN_BOOK_KEY)
                .label("key.better_questing.open_book")
                .category("key.categories.misc"),
        );
    }

    fn register_commands(&self, host: &mut dyn ServerHost, event: &mut RegisterCommandsEvent<'_>) {
        // The server rebuilds its command tree at world open and on every `/reload`:
        // reading the book here makes reload idempotent and independent of tick state.
        match load_book(host) {
            Ok(report) => println!(
                "{MOD_ID}: loaded {} chapters, {} quests, {} tasks, {} warnings",
                report.chapters, report.quests, report.tasks, report.warnings
            ),
            Err(error) => eprintln!("{MOD_ID}: book not loaded: {error}"),
        }
        load_parties(host);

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
        let Some(mut progress) = load_progress(host, player) else {
            return;
        };
        if let Some(identity) = player_identity(host, player)
            && let Ok(manager) = parties().lock()
        {
            let applied = manager.apply_shared(&identity, &mut progress);
            if !applied.is_empty() {
                save_progress(host, player, progress.clone());
            }
        }
        let done = book
            .order()
            .iter()
            .filter(|id| progress.status(id).is_done())
            .count();
        let claimable = book
            .order()
            .iter()
            .filter(|id| progress.status(id) == QuestStatus::Complete)
            .count();
        let extra = if claimable > 0 {
            format!(" {claimable} reward(s) waiting (/bq_user claimall).")
        } else {
            String::new()
        };
        let _ = player.tell(
            host,
            Text::literal(format!(
                "BetterQuesting: {done}/{} quests done.{extra} Use /bq_user list.",
                book.order().len()
            )),
        );
        send_server_packet(
            host,
            player,
            &ServerQuestPacket::Welcome {
                protocol: net::PROTOCOL_VERSION,
                book_id: BOOK_ID.to_owned(),
            },
        );
        send_snapshot(host, player);
        send_party(host, player);
        send_server_packet(
            host,
            player,
            &ServerQuestPacket::EditMode {
                enabled: edit_enabled(),
            },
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
            observe(
                host,
                event.player,
                QuestEvent::Advancement { id: id.clone() },
            );
            // A trigger task commonly mirrors an advancement id; this is the
            // only server-side source for `Task::Trigger` without a custom hook.
            observe(host, event.player, QuestEvent::Trigger { id });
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

    fn player_destroyed_block(
        &self,
        host: mod_api::HostSide<'_>,
        event: &mut PlayerDestroyedBlockEvent,
    ) {
        let mod_api::HostSide::Server(host) = host else {
            return;
        };
        let Some(player) = host.players().acting_player() else {
            return;
        };
        let Some(block) = host
            .block_state_string(event.state)
            .and_then(|name| ResourceId::new(name).ok())
        else {
            return;
        };
        let uuid = player.uuid();
        observe(host, uuid, QuestEvent::BlockBreak { block, count: 1 });
    }

    fn pickup_xp(&self, host: &mut dyn ServerHost, event: &mut PickupXpEvent<'_>) -> Flow {
        let amount = event.orb.value(host).unwrap_or(0);
        if amount <= 0 {
            return Flow::Continue;
        }
        observe(
            host,
            event.player,
            QuestEvent::Experience {
                amount: amount as u32,
                levels: false,
            },
        );
        Flow::Continue
    }

    fn player_xp_level_change(
        &self,
        host: &mut dyn ServerHost,
        event: &mut PlayerXpLevelChangeEvent<'_>,
    ) -> Flow {
        if event.cancelled || event.levels <= 0 {
            return Flow::Continue;
        }
        observe(
            host,
            event.player,
            QuestEvent::Experience {
                amount: event.levels as u32,
                levels: true,
            },
        );
        Flow::Continue
    }

    fn bucket_empty(
        &self,
        host: &mut dyn ServerHost,
        event: &mut BucketEmptyEvent<'_>,
    ) -> Flow {
        if event.cancelled {
            return Flow::Continue;
        }
        if let Ok(fluid) = ResourceId::new(event.fluid) {
            // A poured bucket is one thousand millibuckets; that is the only fluid
            // volume this SDK reports without an inventory-wide fluid scan.
            observe(
                host,
                event.player,
                QuestEvent::Fluid {
                    fluid,
                    amount: 1000,
                },
            );
        }
        Flow::Continue
    }

    fn use_item_on_block(
        &self,
        host: HostSide<'_>,
        event: &mut UseItemOnBlockEvent<'_>,
    ) -> Flow {
        let HostSide::Server(host) = host else {
            return Flow::Continue;
        };
        // The block phase runs once per click; the item phases can run again after a
        // fallthrough, which would double-count an `interact_item` task.
        if event.phase != UsePhase::Block {
            return Flow::Continue;
        }
        let Some(stack) = event.click.stack else {
            return Flow::Continue;
        };
        if let Some(item) = stack_resource(host, stack) {
            observe(
                host,
                event.click.player,
                QuestEvent::InteractItem { item, count: 1 },
            );
        }
        Flow::Continue
    }

    fn player_inventory_changed(
        &self,
        host: &mut dyn ServerHost,
        event: &mut PlayerInventoryChangedEvent<'_>,
    ) {
        let Some(player) = host.player(event.player) else {
            return;
        };
        let Some(book) = book() else {
            return;
        };
        let Some(mut progress) = load_progress(host, player) else {
            return;
        };
        let engine = Engine::new(book);
        let now = now_seconds(host, player);
        let completed = {
            let reader = InventoryReader::new(host, player);
            engine.detect_all(&mut progress, &reader, None, now)
        };
        if !completed.is_empty() {
            save_progress(host, player, progress.clone());
            notify_completed(host, player, &engine, &completed);
        }
    }

    fn player_changed_dimension(
        &self,
        host: &mut dyn ServerHost,
        event: &mut PlayerChangedDimensionEvent<'_>,
    ) {
        let Some(player) = host.player(event.player) else {
            return;
        };
        let Some(mut progress) = load_progress(host, player) else {
            return;
        };
        let Some(book) = book() else {
            return;
        };
        let engine = Engine::new(book);
        let now = now_seconds(host, player);
        let position = player_position(host, player);
        let completed = engine.evaluate_at(&mut progress, position.as_ref(), now);
        save_progress(host, player, progress.clone());
        if !completed.is_empty() {
            notify_completed(host, player, &engine, &completed);
        }
        let _ = auto_claim(host, player, &mut progress, &engine, &completed, now);
        save_progress(host, player, progress);
    }

    fn entity_interact(
        &self,
        host: mod_api::HostSide<'_>,
        event: &mut mod_api::EntityInteractEvent<'_>,
    ) -> Option<mod_api::InteractionResult> {
        let mod_api::HostSide::Server(host) = host else {
            return None;
        };
        let player = host.players().acting_player()?;
        let uuid = player.uuid();
        if let Ok(entity) = ResourceId::new(event.kind) {
            observe(host, uuid, QuestEvent::InteractEntity { entity, count: 1 });
        }
        if let Some(stack) = event.stack
            && let Some(item) = stack_resource(host, stack)
        {
            observe(host, uuid, QuestEvent::InteractItem { item, count: 1 });
        }
        // TODO(sunrise-sdk): a right-click on a block with an item has no
        // server hook in this build, so `InteractItem` is only observed on an
        // entity interaction. The core event and counter are already ready.
        None
    }

    fn server_tick(&self, host: &mut dyn ServerHost, _: &mut ServerTickEvent<'_>) {
        let tick = TICKS.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let location_due = tick.is_multiple_of(20);
        let meeting_due = tick.is_multiple_of(40);
        if !location_due && !meeting_due {
            return;
        }
        let Some(book) = book() else {
            return;
        };
        let engine = Engine::new(book);
        for player in host.players().server_players() {
            let Some(mut progress) = load_progress(host, player) else {
                continue;
            };
            let before = progress.clone();
            let now = now_seconds(host, player);
            // A party member may have completed a quest since the last tick: apply it before
            // evaluating, so online members unlock dependents in real time instead of at login.
            let shared = player_identity(host, player)
                .and_then(|identity| {
                    parties()
                        .lock()
                        .ok()
                        .map(|manager| manager.apply_shared(&identity, &mut progress))
                })
                .unwrap_or_default();
            if !shared.is_empty() {
                notify_completed(host, player, &engine, &shared);
                mark_dirty(host, player);
            }
            if meeting_due {
                scan_meetings(host, player, &mut progress, &engine);
            }
            let position = if location_due {
                player_position(host, player)
            } else {
                None
            };
            let completed = engine.evaluate_at(&mut progress, position.as_ref(), now);
            let claimed = auto_claim(host, player, &mut progress, &engine, &completed, now);
            // A periodic evaluation usually changes nothing. Saving only a real mutation
            // keeps `revision` (and therefore the screen's widgets and focus) stable.
            if progress != before {
                save_progress(host, player, progress);
            }
            if !completed.is_empty() {
                notify_completed(host, player, &engine, &completed);
            }
            for outcome in claimed {
                tell_claim(host, player, &outcome);
            }
        }
        flush_dirty(host);
    }

    fn client_level_load(&self, host: &mut dyn ClientHost, _: &mut ClientLevelLoadEvent<'_>) {
        crate::native::screen::request_snapshot(host);
    }

    fn client_tick_post(&self, host: &mut dyn ClientHost, _: &mut ClientTickPostEvent) {
        if let Ok(mapping) = host.mod_key_mapping(MOD_ID, "open_book")
            && mapping.consume_click(host).unwrap_or(false)
        {
            let _ = open_quest_screen(host);
        }
        crate::native::screen::on_tick(host);
    }

    fn right_click_item(&self, host: HostSide<'_>, event: &mut RightClickItemEvent<'_>) -> Flow {
        let HostSide::Client(host) = host else {
            return Flow::Continue;
        };
        if !stack_is_book(host, event.click.stack) {
            return Flow::Continue;
        }
        let _ = open_quest_screen(host);
        *event.cancellation_result = InteractionResult::Success;
        Flow::Cancel
    }

    fn screen_init_post(&self, host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
        let _ = host;
        crate::native::screen::on_screen_init(host, event);
    }

    /// `Esc` closes one layer at a time: the party page, then the detail panel, then the screen.
    fn screen_key_pressed_pre(
        &self,
        _host: &mut dyn ClientHost,
        event: &mut mod_api::ScreenKeyPressedPreEvent<'_>,
    ) -> Flow {
        if event.repeat
            || event.screen.mod_screen != Some(MOD_ID)
            || event.key != "key.keyboard.escape"
        {
            return Flow::Continue;
        }
        if crate::native::screen::escape() {
            event.cancelled = true;
            return Flow::Cancel;
        }
        Flow::Continue
    }

    fn screen_render_background(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenRenderBackgroundEvent<'_>,
    ) {
        let _ = host;
        crate::native::screen::on_background(event.draw, event.screen);
    }

    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        let _ = host;
        crate::native::screen::on_render(event);
    }
}

/// The book loader result the log reports.
struct BookReport {
    chapters: usize,
    quests: usize,
    tasks: usize,
    warnings: usize,
}

/// Read the book, preferring the world's selected data packs over the world folder.
fn load_book(host: &mut dyn ServerHost) -> Result<BookReport, String> {
    let json = read_book_json(host)?;
    let outcome = import::import_default_quests(&json).map_err(|error| error.to_string())?;
    let report = BookReport {
        chapters: outcome.report.chapters,
        quests: outcome.report.quests,
        tasks: outcome.report.tasks,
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

fn load_parties(host: &mut dyn ServerHost) {
    let Some(path) = party_path(host) else {
        return;
    };
    if !path.is_file() {
        return;
    }
    match storage::load_parties(&path) {
        Ok(manager) => {
            if let Ok(mut slot) = parties().lock() {
                *slot = manager;
            }
        }
        Err(error) => eprintln!(
            "{MOD_ID}: parties not loaded from {}: {error}",
            path.display()
        ),
    }
}

fn save_parties(host: &mut dyn ServerHost) {
    let Some(path) = party_path(host) else {
        return;
    };
    let Ok(manager) = parties().lock() else {
        return;
    };
    if let Err(error) = storage::save_parties(&path, &manager) {
        eprintln!("{MOD_ID}: parties not saved to {}: {error}", path.display());
    }
}

fn party_path(host: &mut dyn ServerHost) -> Option<PathBuf> {
    host.world_dir().map(|dir| dir.join(PARTY_FILE))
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
        UserCommand::List { chapter } => {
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
                if chapter
                    .as_ref()
                    .is_some_and(|chapter| book.chapter_of(id).is_none_or(|c| &c.id != chapter))
                {
                    continue;
                }
                if !engine.is_visible(&progress, quest) {
                    hidden += 1;
                    continue;
                }
                let status = progress.status(&quest.id);
                let suffix = if status == QuestStatus::Complete {
                    " [claim]"
                } else if quest.is_repeatable() && status.is_done() {
                    " [repeatable]"
                } else {
                    ""
                };
                lines.push(format!(
                    "{} [{}] {} x{}{suffix}",
                    quest.id,
                    status.label(),
                    quest.title,
                    quest.tasks.len()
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
        UserCommand::Chapters => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let engine = Engine::new(book.clone());
            let Some(progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let view = QuestBookView::build(&book, &progress, &engine);
            let mut lines: Vec<String> = view
                .chapters
                .iter()
                .map(|chapter| {
                    format!(
                        "{}: {}/{} done{}{}",
                        chapter.title,
                        chapter.done,
                        chapter.total,
                        if chapter.claimable > 0 {
                            format!(", {} claimable", chapter.claimable)
                        } else {
                            String::new()
                        },
                        if chapter.total == 0 { " (empty)" } else { "" }
                    )
                })
                .collect();
            lines.push(format!(
                "total: {}/{} done, {} claimable",
                view.done, view.total, view.claimable
            ));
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
                        let mut lines = vec![format!(
                            "{} [{}] {} ({}/{} tasks, {} repeats)",
                            entry.id,
                            progress.status(&id).label(),
                            entry.title,
                            entry
                                .tasks
                                .iter()
                                .enumerate()
                                .filter(|(index, task)| {
                                    state
                                        .and_then(|state| state.tasks.get(*index))
                                        .is_some_and(|state| task_satisfied(task, state, None))
                                })
                                .count(),
                            entry.tasks.len(),
                            state.map_or(0, |state| state.repeats)
                        )];
                        for (index, task) in entry.tasks.iter().enumerate() {
                            let (current, required) = state
                                .and_then(|state| state.tasks.get(index))
                                .map_or((0, 0), |state| task_progress(task, state));
                            let done = state
                                .and_then(|state| state.tasks.get(index))
                                .is_some_and(|state| task_satisfied(task, state, None));
                            lines.push(format!(
                                "  {index}. {} {current}/{required}{}",
                                task.kind(),
                                if done { " [done]" } else { "" }
                            ));
                        }
                        if !entry.rewards.is_empty() {
                            lines.push(format!(
                                "  rewards: {}",
                                entry
                                    .rewards
                                    .iter()
                                    .map(Reward::kind)
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                        }
                        lines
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
            let single = book
                .quest(&quest)
                .is_some_and(|entry| entry.party_single_reward);
            if !party_may_claim(identity.as_ref(), &quest, single) {
                return Err(Box::new(Text::literal(
                    "this party already claimed that quest",
                )));
            }
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let now = now_seconds(host, player);
            let outcome = {
                let mut claim = InventoryClaim::new(host, player);
                engine.claim_at(&mut progress, &mut claim, &quest, choice, now)
            };
            match outcome {
                Ok(outcome) => {
                    save_progress(host, player, progress);
                    run_claim_commands(host, &outcome);
                    tell_claim(host, player, &outcome);
                    Ok(1)
                }
                Err(error) => Err(Box::new(Text::literal(error.to_string()))),
            }
        }
        UserCommand::ClaimAll => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let now = now_seconds(host, player);
            let outcomes = {
                let mut claim = InventoryClaim::new(host, player);
                engine.claim_all(&mut progress, &mut claim, now)
            };
            save_progress(host, player, progress);
            if outcomes.is_empty() {
                return send_lines(
                    host,
                    player,
                    vec!["no reward is ready to claim (choices need /bq_user claim)".to_owned()],
                );
            }
            let mut lines = Vec::new();
            for (quest, outcome) in &outcomes {
                run_claim_commands(host, outcome);
                lines.push(format!(
                    "claimed {quest}: {} stack(s)",
                    outcome.granted.len()
                ));
            }
            send_lines(host, player, lines)
        }
        UserCommand::Book => {
            let identifier = Identifier::parse(BOOK_ITEM)
                .map_err(|_| Box::new(Text::literal("the quest book item id is invalid")))?;
            let key = host
                .item_key(&identifier)
                .ok_or_else(|| Box::new(Text::literal("this build has no minecraft:book item")))?;
            let stack = ItemStack::new(key, 1)
                .ok_or_else(|| Box::new(Text::literal("could not build the quest book stack")))?;
            player
                .give_stack(host, stack)
                .map_err(|_| Box::new(Text::literal("no room for a quest book")))?;
            send_lines(
                host,
                player,
                vec!["gave you a quest book — right-click it, or press B".to_owned()],
            )
        }
        UserCommand::Detect { quest } => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let now = now_seconds(host, player);
            let completed = {
                let reader = InventoryReader::new(host, player);
                match quest {
                    Some(id) => match engine.detect(&mut progress, &reader, &id, None, now) {
                        Ok(completed) => completed,
                        Err(error) => return Err(Box::new(Text::literal(error.to_string()))),
                    },
                    None => engine.detect_all(&mut progress, &reader, None, now),
                }
            };
            save_progress(host, player, progress);
            let lines = if completed.is_empty() {
                vec!["detect: nothing new".to_owned()]
            } else {
                completed
                    .iter()
                    .map(|id| format!("detect: {id} is complete"))
                    .collect()
            };
            send_lines(host, player, lines)
        }
        UserCommand::Check { quest, task } => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let Some(entry) = book.quest(&quest) else {
                return Err(Box::new(Text::literal(format!("unknown quest {quest}"))));
            };
            let index = match task {
                Some(index) => index as usize,
                None => entry
                    .tasks
                    .iter()
                    .position(|task| matches!(task, Task::Checkbox { .. }))
                    .ok_or_else(|| Box::new(Text::literal("this quest has no checkbox")))?,
            };
            if !matches!(entry.tasks.get(index), Some(Task::Checkbox { .. })) {
                return Err(Box::new(Text::literal("that task is not a checkbox")));
            }
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let now = now_seconds(host, player);
            engine.observe_one(
                &mut progress,
                &quest,
                index,
                &QuestEvent::Checkbox {
                    quest: quest.clone(),
                    task: index,
                },
            );
            let position = player_position(host, player);
            let completed = engine.evaluate_at(&mut progress, position.as_ref(), now);
            save_progress(host, player, progress);
            if !completed.is_empty() {
                notify_completed(host, player, &engine, &completed);
            }
            send_lines(host, player, vec![format!("checked {quest} task {index}")])
        }
        UserCommand::Submit { quest, task } => {
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let Some(mut progress) = load_progress(host, player) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let engine = Engine::new(book);
            let now = now_seconds(host, player);
            let outcome = {
                let mut claim = InventoryClaim::new(host, player);
                engine.submit_task(&mut progress, &mut claim, &quest, task as usize, now)
            };
            let outcome = outcome.map_err(|error| Box::new(Text::literal(error.to_string())))?;
            save_progress(host, player, progress.clone());
            if !outcome.completed.is_empty() {
                notify_completed(host, player, &engine, &outcome.completed);
            }
            let _ = auto_claim(
                host,
                player,
                &mut progress,
                &engine,
                &outcome.completed,
                now,
            );
            save_progress(host, player, progress);
            let handed = outcome
                .handed_in
                .iter()
                .map(|item| format!("{} x{}", item.item, item.count))
                .collect::<Vec<_>>()
                .join(", ");
            let line = if handed.is_empty() {
                format!("scanned {quest} task {task}")
            } else if outcome.done {
                format!("handed in {handed}; task {task} is complete")
            } else {
                format!("handed in {handed}; task {task} is partly done")
            };
            send_lines(host, player, vec![line])
        }
        UserCommand::Party(action) => {
            let identity = player_identity(host, player)
                .ok_or_else(|| Box::new(Text::literal("could not identify the player")))?;
            let now = now_seconds(host, player);
            let lines = handle_party(host, &identity, &action, now)
                .map_err(|error| Box::new(Text::literal(party_error(&error))))?;
            save_parties(host);
            // Every action changes someone else's party panel too.
            broadcast_party(host);
            send_lines(host, player, lines)
        }
    }
}

fn party_may_claim(identity: Option<&PlayerId>, quest: &QuestId, single: bool) -> bool {
    let Some(identity) = identity else {
        return true;
    };
    let Ok(mut manager) = parties().lock() else {
        return true;
    };
    let policy_single = manager
        .party_of(identity)
        .is_some_and(|party| party.policy == RewardPolicy::SharedOnce);
    if single || policy_single {
        manager.take_claim_shared(identity, quest)
    } else {
        true
    }
}

fn run_claim_commands(host: &mut dyn ServerHost, outcome: &ClaimOutcome) {
    for command in &outcome.commands {
        let _ = host.commands().run_command(command);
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

fn handle_party(
    _host: &mut dyn ServerHost,
    actor: &PlayerId,
    action: &PartyAction,
    now: u64,
) -> Result<Vec<String>, PartyError> {
    let mut manager = parties().lock().map_err(|_| PartyError::NotInParty {
        player: actor.clone(),
    })?;
    match action {
        PartyAction::Create { policy } => {
            let id = manager.create(actor, *policy)?;
            Ok(vec![format!("party {} created", id.get())])
        }
        PartyAction::Invite { player } => {
            // Five minutes to accept, then the invite disappears.
            let id = manager.invite_at(actor, player, now, Some(300))?;
            Ok(vec![format!("invited {} to party {}", player, id.get())])
        }
        PartyAction::Join { party } => {
            let id = PartyId::new(*party).ok_or(PartyError::NotInParty {
                player: actor.clone(),
            })?;
            manager.join_at(actor, id, now)?;
            Ok(vec![format!("joined party {}", party)])
        }
        PartyAction::Accept => {
            let party = manager
                .parties
                .iter()
                .find(|(_, party)| party.is_invited(actor, now))
                .map(|(id, _)| *id)
                .ok_or_else(|| PartyError::NotInvited {
                    player: actor.clone(),
                })?;
            manager.join_at(actor, party, now)?;
            Ok(vec![format!("joined party {}", party.get())])
        }
        PartyAction::Decline { party } => {
            let id = PartyId::new(*party).ok_or_else(|| PartyError::NotInParty {
                player: actor.clone(),
            })?;
            manager.decline(actor, id)?;
            Ok(vec!["invitation declined".to_owned()])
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
                "party {}{} ({}), leader {}, members: {}",
                party.id.get(),
                party
                    .name
                    .as_ref()
                    .map(|name| format!(" \"{name}\""))
                    .unwrap_or_default(),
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
        PartyAction::Rename { name } => {
            manager.rename(actor, name)?;
            Ok(vec![format!("party renamed to {name}")])
        }
        PartyAction::Transfer { player } => {
            manager.transfer(actor, player)?;
            Ok(vec![format!("leadership transferred to {player}")])
        }
        PartyAction::Disband => {
            let id = manager.disband(actor)?;
            Ok(vec![format!("party {} disbanded", id.get())])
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
                "reloaded {} chapters, {} quests, {} tasks, {} warnings",
                report.chapters, report.quests, report.tasks, report.warnings
            );
            if let Some(player) = source {
                let _ = player.tell(host, Text::literal(line.clone()));
            }
            println!("{MOD_ID}: {line}");
            mark_all_dirty(host);
            Ok(1)
        }
        AdminCommand::Complete { player, quest } => {
            let Some(target) = online_player(host, &player) else {
                return Err(Box::new(Text::literal(format!("{player} is not online"))));
            };
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let engine = Engine::new(book);
            let Some(mut progress) = load_progress(host, target) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            engine
                .force_complete(&mut progress, &quest)
                .map_err(|error| Box::new(Text::literal(error.to_string())))?;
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
            let engine = Engine::new(book);
            let Some(mut progress) = load_progress(host, target) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            match &quest {
                Some(id) => engine.reset_quest(&mut progress, id),
                None => engine.reset_all(&mut progress),
            }
            save_progress(host, target, progress);
            let what = quest.map_or_else(|| "all quests".to_owned(), |id| id.to_string());
            let _ = target.tell(host, Text::literal(format!("reset {what}")));
            Ok(1)
        }
        AdminCommand::ClaimReset { player, quest } => {
            let Some(target) = online_player(host, &player) else {
                return Err(Box::new(Text::literal(format!("{player} is not online"))));
            };
            let Some(book) = book() else {
                return Err(Box::new(Text::literal("the quest book is not loaded")));
            };
            let engine = Engine::new(book);
            let Some(mut progress) = load_progress(host, target) else {
                return Err(Box::new(Text::literal("the book is not loaded")));
            };
            let ok = engine.claim_reset(&mut progress, &quest);
            save_progress(host, target, progress);
            let line = if ok {
                format!("quest {quest} may be claimed again")
            } else {
                format!("quest {quest} was not claimed")
            };
            let _ = target.tell(host, Text::literal(line));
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
                "imported {} chapters, {} quests, {} tasks, {} warnings",
                outcome.report.chapters,
                outcome.report.quests,
                outcome.report.tasks,
                outcome.report.warnings.len()
            );
            let destination = dir.join(BOOK_FILE);
            if let Some(parent) = destination.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if destination.is_file() {
                let backup = destination.with_extension("json.bak");
                let _ = std::fs::copy(&destination, backup);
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
            mark_all_dirty(host);
            Ok(1)
        }
        AdminCommand::Demo => {
            let Some(dir) = host.world_dir() else {
                return Err(Box::new(Text::literal("this server has no world folder")));
            };
            let book = crate::demo::demo_book();
            let json = import::export_default_quests(&book)
                .map_err(|error| Box::new(Text::literal(error.to_string())))?;
            let destination = dir.join(BOOK_FILE);
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    Box::new(Text::literal(format!(
                        "creating {}: {error}",
                        parent.display()
                    )))
                })?;
            }
            if destination.is_file() {
                let backup = destination.with_extension("json.bak");
                let _ = std::fs::copy(&destination, backup);
            }
            std::fs::write(&destination, json.as_bytes()).map_err(|error| {
                Box::new(Text::literal(format!(
                    "writing {}: {error}",
                    destination.display()
                )))
            })?;
            let chapters = book.chapters().len();
            let quests = book.len();
            if let Ok(mut slot) = BOOK.write() {
                *slot = Some(Arc::new(book));
            }
            let line = format!(
                "demo book written to {} ({chapters} chapters, {quests} quests); \
                 press B to open it",
                destination.display()
            );
            if let Some(player) = source {
                let _ = player.tell(host, Text::literal(line.clone()));
                send_snapshot(host, player);
            }
            println!("{MOD_ID}: {line}");
            mark_all_dirty(host);
            Ok(1)
        }
        AdminCommand::Edit { enabled } => {
            let enabled = enabled.unwrap_or(!edit_enabled());
            EDIT_MODE.store(u64::from(enabled), Ordering::Relaxed);
            for player in host.players().server_players() {
                send_server_packet(
                    host,
                    player,
                    &ServerQuestPacket::EditMode { enabled },
                );
            }
            let line = if enabled {
                "edit mode on: drag a quest node to move it; changes are saved to the world book"
            } else {
                "edit mode off"
            };
            if let Some(player) = source {
                send_lines(host, player, vec![line.to_owned()])
            } else {
                println!("{MOD_ID}: {line}");
                Ok(1)
            }
        }
        AdminCommand::PartyList => {
            let manager = parties()
                .lock()
                .map_err(|_| Box::new(Text::literal("the party list is unavailable")))?;
            let lines: Vec<String> = manager
                .list()
                .into_iter()
                .map(|party| {
                    format!(
                        "party {} ({}), leader {}, {} member(s), {} invite(s)",
                        party.id.get(),
                        party.name.unwrap_or_else(|| "unnamed".to_owned()),
                        party.leader,
                        party.members.len(),
                        party.invites.len()
                    )
                })
                .collect();
            if let Some(player) = source {
                send_lines(host, player, lines)
            } else {
                for line in lines {
                    println!("{MOD_ID}: {line}");
                }
                Ok(1)
            }
        }
        AdminCommand::DebugBook => {
            let lines = match book() {
                Some(book) => {
                    let tasks: usize = book.quests_in_order().map(|quest| quest.tasks.len()).sum();
                    let rewards: usize = book
                        .quests_in_order()
                        .map(|quest| quest.rewards.len())
                        .sum();
                    vec![
                        format!("chapters: {}", book.chapters().len()),
                        format!("quests: {}", book.len()),
                        format!("tasks: {tasks}"),
                        format!("rewards: {rewards}"),
                    ]
                }
                None => vec![
                    "the quest book is not loaded".to_owned(),
                    "try /bq_admin demo for a ready-made test book, or \
                     /bq_admin import_gtnh <file> (relative to the world folder)"
                        .to_owned(),
                ],
            };
            if let Some(player) = source {
                send_lines(host, player, lines)
            } else {
                for line in lines {
                    println!("{MOD_ID}: {line}");
                }
                Ok(1)
            }
        }
    }
}

/// Join a server-provided relative path to the world folder, refusing escapes.
fn safe_join(dir: &Path, relative: &str) -> Result<PathBuf, Box<Text>> {
    commands::safe_relative(relative).map_err(|_| Box::new(Text::literal("unsafe path")))?;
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
        let uuid = player.uuid();
        uuid.to_string() == wanted || format!("{uuid:#x}") == wanted
    })
}

fn player_identity(host: &mut dyn ServerHost, player: PlayerRef) -> Option<PlayerId> {
    let name = player
        .entity()
        .name(host)
        .unwrap_or_else(|| player.uuid().to_string());
    PlayerId::new(name)
        .or_else(|_| PlayerId::new(player.uuid().to_string()))
        .ok()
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
    mark_dirty(host, player);
}

fn now_seconds(host: &mut dyn ServerHost, player: PlayerRef) -> u64 {
    player
        .entity()
        .level(host)
        .and_then(|level| level.game_time(host))
        .map_or_else(
            || TICKS.load(Ordering::Relaxed) / 20,
            |ticks| u64::try_from(ticks.max(0) / 20).unwrap_or(0),
        )
}

fn player_position(host: &dyn ServerHost, player: PlayerRef) -> Option<Position> {
    let block = player.entity().block_position(host)?;
    let level = player.entity().level(host)?;
    // TODO(sunrise-sdk): no player biome or structure lookup is exposed on
    // this build; those location filters stay unmatched until it is. The core
    // model and matching already support both.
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
    let engine = Engine::new(book);
    let Some(mut progress) = load_progress(host, player) else {
        return;
    };
    let now = now_seconds(host, player);
    engine.observe(&mut progress, &event);
    let position = player_position(host, player);
    let completed = engine.evaluate_at(&mut progress, position.as_ref(), now);
    let claimed = auto_claim(host, player, &mut progress, &engine, &completed, now);
    save_progress(host, player, progress);
    if !completed.is_empty() {
        notify_completed(host, player, &engine, &completed);
    }
    for outcome in claimed {
        tell_claim(host, player, &outcome);
    }
}

/// Pay rewards on quests that ask for it, without a claim.
fn auto_claim(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    progress: &mut Progress,
    engine: &Engine,
    completed: &[QuestId],
    now: u64,
) -> Vec<ClaimOutcome> {
    let mut outcomes = Vec::new();
    for quest in completed {
        let Some(entry) = engine.book().quest(quest) else {
            continue;
        };
        if !entry.auto_claim || entry.choice_options().is_some() {
            continue;
        }
        let identity = player_identity(host, player);
        if !party_may_claim(identity.as_ref(), quest, entry.party_single_reward) {
            continue;
        }
        let outcome = {
            let mut claim = InventoryClaim::new(host, player);
            engine.claim_at(progress, &mut claim, quest, None, now)
        };
        if let Ok(outcome) = outcome {
            run_claim_commands(host, &outcome);
            outcomes.push(outcome);
        }
    }
    outcomes
}

fn notify_completed(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    engine: &Engine,
    completed: &[QuestId],
) {
    let identity = player_identity(host, player);
    if let Some(identity) = identity.as_ref()
        && let Ok(mut parties) = parties().lock()
    {
        for quest in completed {
            parties.record_completion(identity, quest);
        }
    }
    for quest in completed {
        let Some(entry) = engine.book().quest(quest) else {
            continue;
        };
        if entry.is_silent {
            continue;
        }
        let _ = player.tell(
            host,
            Text::literal(format!(
                "Quest complete: {}. Claim with /bq_user claim {quest}",
                entry.title
            )),
        );
        // A short action-bar line plus the level-up chime makes a completion noticeable
        // without taking over the chat, matching BetterQuesting's completion feel.
        let _ = player.action_bar(
            host,
            Text::literal(format!("✔ {}", entry.title)),
        );
        let _ = player.play_sound(
            host,
            "minecraft:entity.player.levelup",
            SoundSource::Master,
            0.7,
            1.35,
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
    if !outcome.commands.is_empty() {
        parts.push(format!("{} command(s)", outcome.commands.len()));
    }
    if outcome.repeated {
        parts.push("quest repeats".to_owned());
    }
    if !outcome.dropped.is_empty() {
        parts.push(format!(
            "{} stack(s) dropped at your feet (full inventory)",
            outcome.dropped.len()
        ));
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

fn party_error(error: &PartyError) -> String {
    error.to_string()
}

/// Resolve an item stack's registry id through vanilla's item JSON.
fn stack_resource(host: &dyn ServerHost, stack: &ItemStack) -> Option<ResourceId> {
    let json = host.item_to_json(Some(stack)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&json).ok()?;
    ResourceId::new(value.get("id")?.as_str()?).ok()
}

/// Scan nearby entities for meeting tasks, counting each entity once.
fn scan_meetings(
    host: &mut dyn ServerHost,
    player: PlayerRef,
    progress: &mut Progress,
    engine: &Engine,
) {
    let Some(level) = player.entity().level(host) else {
        return;
    };
    let Some(position) = player.entity().position(host) else {
        return;
    };
    let radius = engine
        .book()
        .quests_in_order()
        .flat_map(|quest| quest.tasks.iter())
        .filter_map(|task| match task {
            Task::Meeting { radius, .. } => Some(*radius),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    if radius == 0 {
        return;
    }
    let radius = radius.min(32) as f64;
    let min = [
        position[0] - radius,
        position[1] - radius,
        position[2] - radius,
    ];
    let max = [
        position[0] + radius,
        position[1] + radius,
        position[2] + radius,
    ];
    let mut found: Vec<(u32, String, f64)> = Vec::new();
    let _ = level.visit_entities_in(host, min, max, &mut |entity| {
        if let Some(kind) = entity.kind(host).and_then(|kind| kind.id(host))
            && let Some(distance) = entity.distance_to_sqr(host, position)
        {
            found.push((entity.id(), kind.as_str().to_owned(), distance));
        }
        std::ops::ControlFlow::Continue(())
    });
    if found.is_empty() {
        return;
    }
    let Some(identity) = player_identity(host, player) else {
        return;
    };
    let Ok(mut seen) = seen_meetings().lock() else {
        return;
    };
    for quest in engine.book().quests_in_order() {
        for (index, task) in quest.tasks.iter().enumerate() {
            let Task::Meeting { entity, radius, .. } = task else {
                continue;
            };
            let limit = f64::from(*radius).powi(2);
            for (id, kind, distance) in &found {
                if kind != &entity.to_string() || *distance > limit {
                    continue;
                }
                let key = (
                    identity.as_str().to_owned(),
                    quest.id.to_string(),
                    index,
                    *id,
                );
                if !seen.insert(key) {
                    continue;
                }
                engine.observe_one(
                    progress,
                    &quest.id,
                    index,
                    &QuestEvent::Meet {
                        entity: entity.clone(),
                        count: 1,
                    },
                );
            }
        }
    }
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
                match self.player.give_stack(self.host, stack) {
                    Ok(None) => {}
                    Ok(Some(leftover)) => {
                        // The inventory filled between the check and the give: place the
                        // remainder at the player's feet instead of dropping it on the floor.
                        let Some(position) = self.player.entity().position(self.host) else {
                            return Err(EngineError::HostRefused {
                                operation: "place an overflowing reward",
                            });
                        };
                        let Some(level) = self.player.entity().level(self.host) else {
                            return Err(EngineError::HostRefused {
                                operation: "place an overflowing reward",
                            });
                        };
                        if level
                            .spawn_item(
                                self.host,
                                position[0],
                                position[1] + 0.5,
                                position[2],
                                leftover,
                                10,
                            )
                            .is_err()
                        {
                            return Err(EngineError::HostRefused {
                                operation: "place an overflowing reward",
                            });
                        }
                    }
                    Err(_) => {
                        return Err(EngineError::HostRefused {
                            operation: "give reward",
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn can_drop(&self) -> bool {
        true
    }

    fn drop_stack(&mut self, spec: &ItemStackSpec) -> bool {
        let Some(key) = self.key(&spec.item) else {
            return false;
        };
        // A component/NBT reward cannot be rebuilt from this SDK yet; refuse instead of
        // handing out a different stack.
        if spec.nbt.is_some() {
            return false;
        }
        let max = self.host.max_stack_size(key).unwrap_or(64).max(1);
        let Some(position) = self.player.entity().position(self.host) else {
            return false;
        };
        let Some(level) = self.player.entity().level(self.host) else {
            return false;
        };
        let mut left = spec.count.get();
        while left > 0 {
            let amount = left.min(max);
            let Some(stack) = ItemStack::new(key, amount) else {
                return false;
            };
            left -= amount;
            if level
                .spawn_item(
                    self.host,
                    position[0],
                    position[1] + 0.5,
                    position[2],
                    stack,
                    10,
                )
                .is_err()
            {
                return false;
            }
        }
        true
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
        // TODO(sunrise-sdk): `Progress` has no direct-unlock flag yet; the core
        // derives unlocks from prerequisites. Tracked with the screen work.
    }

    fn experience(&self) -> (u32, u32) {
        self.player
            .experience(self.host)
            .map_or((0, 0), |experience| {
                (
                    u32::try_from(experience.total.max(0)).unwrap_or(0),
                    u32::try_from(experience.level.max(0)).unwrap_or(0),
                )
            })
    }

    fn take_experience(&mut self, amount: NonZeroU32, levels: bool) -> Result<(), EngineError> {
        let Some(current) = self.player.experience(self.host) else {
            return Err(EngineError::InsufficientExperience);
        };
        let amount = i32::try_from(amount.get()).unwrap_or(i32::MAX);
        if levels {
            if current.level < amount {
                return Err(EngineError::InsufficientExperience);
            }
            let _ = self
                .player
                .set_experience_levels(self.host, current.level - amount);
        } else {
            if current.total < amount {
                return Err(EngineError::InsufficientExperience);
            }
            let _ = self
                .player
                .set_experience_points(self.host, current.total - amount);
        }
        Ok(())
    }

    fn resolve_loot(&self, _table: &ResourceId, _rolls: NonZeroU32) -> Option<Vec<ItemStackSpec>> {
        // TODO(sunrise-sdk): no loot-table resolver is exposed yet. The core
        // refuses the claim with `UnresolvedLoot` rather than paying nothing.
        None
    }

    fn set_scoreboard(&mut self, _objective: &str, _score: i32) {
        // TODO(sunrise-sdk): the scoreboard host exposes objectives but not a
        // one-line score write in this build; the command reward path can be
        // used instead (`scoreboard players set`).
    }

    fn command_variables(&self) -> BTreeMap<String, String> {
        let mut variables = BTreeMap::new();
        if let Some(name) = self.player.entity().name(self.host) {
            // `{PLAYER}` / `PLAYER` are this mod's names; `VAR_NAME` / `VAR_UUID` are the
            // placeholders GTNH command rewards ship with.
            variables.insert("VAR_NAME".to_owned(), name.clone());
            variables.insert("PLAYER".to_owned(), name);
        }
        let uuid = self.player.uuid().to_string();
        variables.insert("VAR_UUID".to_owned(), uuid.clone());
        variables.insert("PLAYER_UUID".to_owned(), uuid);
        variables
    }
}

/// A read-only [`ClaimHost`] over one player, for detection without mutation.
struct InventoryReader<'a> {
    host: &'a dyn ServerHost,
    player: PlayerRef,
}

impl<'a> InventoryReader<'a> {
    fn new(host: &'a dyn ServerHost, player: PlayerRef) -> Self {
        Self { host, player }
    }

    fn key(&self, item: &ResourceId) -> Option<mod_api::ItemKey> {
        let identifier = Identifier::parse(&item.to_string()).ok()?;
        self.host.item_key(&identifier)
    }
}

impl ClaimHost for InventoryReader<'_> {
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

    fn can_accept(&self, _stack: &ItemStackSpec) -> bool {
        false
    }

    fn take_many(&mut self, _items: &[ItemRequirement]) -> Result<(), EngineError> {
        Err(EngineError::HostRefused {
            operation: "read-only detection",
        })
    }

    fn give_all(&mut self, _stacks: &[ItemStackSpec]) -> Result<(), EngineError> {
        Err(EngineError::HostRefused {
            operation: "read-only detection",
        })
    }

    fn add_experience(&mut self, _amount: NonZeroU32, _levels: bool) {}

    fn unlock_quest(&mut self, _quest: &QuestId) {}

    fn experience(&self) -> (u32, u32) {
        self.player
            .experience(self.host)
            .map_or((0, 0), |experience| {
                (
                    u32::try_from(experience.total.max(0)).unwrap_or(0),
                    u32::try_from(experience.level.max(0)).unwrap_or(0),
                )
            })
    }
}

/// The interactive screen: a thin renderer over `crate::client::ClientQuestState`.
#[path = "screen.rs"]
pub mod screen;
