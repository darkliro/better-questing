//! The Run 1 screen module: the client cache and the opening seam.
//!
//! Phase 2 mounts the typed controls and paints the view model; this commit keeps the data
//! path (snapshot request, packet cache) so the keybind and the book item already open the
//! screen and receive the server snapshot.

use std::sync::Mutex;

use mod_api::ClientHost;

use crate::client::ClientQuestState;
use crate::native::{MOD_ID, send_client_packet};
use crate::net::{ClientQuestPacket, ServerQuestPacket};

static CLIENT: Mutex<Option<ClientQuestState>> = Mutex::new(None);
static REQUESTED: Mutex<bool> = Mutex::new(false);

fn with_client<R>(f: impl FnOnce(&mut ClientQuestState) -> R) -> Option<R> {
    let mut guard = CLIENT.lock().ok()?;
    Some(f(guard.get_or_insert_with(ClientQuestState::default)))
}

/// Receive one decoded server packet into the cache.
pub fn receive(packet: ServerQuestPacket) {
    with_client(|client| {
        client.receive(packet);
    });
}

/// Ask the server for a full snapshot when the cache has none.
pub fn request_snapshot(host: &mut dyn ClientHost) {
    let unsynced = with_client(|client| client.synced()).is_some_and(|synced| !synced);
    let requested = REQUESTED.lock().map(|mut requested| {
        let fresh = !*requested;
        *requested = true;
        fresh
    });
    if unsynced && requested.unwrap_or(false) {
        send_client_packet(
            host,
            &ClientQuestPacket::Hello {
                protocol: crate::net::PROTOCOL_VERSION,
            },
        );
        send_client_packet(host, &ClientQuestPacket::RequestSnapshot);
    }
}

/// Open the book screen, requesting a snapshot first when nothing is cached.
pub fn open(host: &mut dyn ClientHost) {
    if host.mod_screen() == Some(MOD_ID) {
        return;
    }
    request_snapshot(host);
    let _ = host.mod_screen_open(MOD_ID);
}

/// Per-tick work: retry the snapshot request until one arrives.
pub fn on_tick(host: &mut dyn ClientHost) {
    request_snapshot(host);
}
