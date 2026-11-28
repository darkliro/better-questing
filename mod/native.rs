# The native adapter (scaffold)
#
# This file is the only part of the package that touches `mod_api`. It is
# assembled into `src/native.rs` by `packaging/build_smod.py` and is **not**
# compiled by the core's test gate: the SDK is fetched per pinned build by
# `cargo sunrise-mod`, which is not installed in this environment.
#
# The core (`model`, `engine`, `net`, `commands`, `ui`, ...) is complete and
# fully tested. This adapter's job is only to:
#
#   1. read/write `Progress` through a Sunrise attachment;
#   2. map Sunrise hooks to `QuestEvent`s and call `Engine::observe/evaluate`;
#   3. map payloads to `net::ClientMessage`/`ServerMessage`;
#   4. register `/bq_user` and `/bq_admin` from `commands::parse`;
#   5. paint `BookViewModel` on the HUD layer.
#
# Exact hook names to bind (verified in `sunrise-mod-vocab/src/hooks/`):
#
#   register_commands, player_advancement_done, player_advancement_progress,
#   item_crafted, inventory_move_item, inventory_tick, living_death,
#   server_tick, client_gui_state, gui_layer_pre, register_key_mapping,
#   add_payload, add_client_payload_handler, register_attachment_type.
#
# The missing engine primitive is a first-class custom **screen** with mouse
# input (not a HUD layer): G11 is PARTIAL for exactly this reason. Until that
# exists, the screen half of this adapter cannot be written against public API;
# `ui::BookViewModel` is ready for it.

use mod_api::{self, Hooks};

#[derive(Default)]
pub struct BetterQuesting;

#[mod_api::sunrise_mod]
impl Hooks for BetterQuesting {
    // Bindings are added here once the package is built against a pinned SDK.
    // An empty impl is intentional: it keeps the package honest about what has
    // been verified (the core) and what has not (the game bindings).
}
