# BetterQuesting for Sunrise (clean-room, MIT)

A BetterQuesting port for [Sunrise](https://playsunrise.net/docs/modding), split
into a **pure, fully tested core** and a **thin native adapter** compiled against
the pinned Sunrise mod SDK. The core is host-agnostic: no game dependency, no
GPU, no clock.

> Status, honestly: the model, importer, engine, parties, storage, protocol,
> commands and view model are complete and pass 53 headless tests. The native
> `mod/` adapter registers attachments, commands and the event hooks and builds
> a real `.smod` against SDK `ba1f24e` (`native-contract 2`). The interactive
> book screen is isolated behind `native::screen::QuestScreen` and waits on
> upstream list/clipping widgets. See
> [What is and is not done](#what-is-and-is-not-done).

## Layout

```text
core/                 MIT crate, the whole tested implementation
  src/id.rs           validated quest/chapter/player/resource ids
  src/graph.rs        small MIT DAG validator (SunnyQuests is the test oracle)
  src/model.rs        chapters, quests, tasks, rewards, whole-book validation
  src/import.rs       GTNH `DefaultQuests.json` reader + ImportReport
  src/engine.rs       Locked→Unlocked→Complete→Claimed, atomic claims
  src/party.rs        parties, invites, leadership, PerPlayer/SharedOnce
  src/storage.rs      versioned state, orphan and task-change tolerance
  src/net.rs          C2S/S2C messages (plain data)
  src/commands.rs     `/bq_user` and `/bq_admin` parsing
  src/ui.rs           BookViewModel, camera, hit-testing, detail panel
  tests/flow.rs       end-to-end headless scenarios
mod/                  manifest, assets and the real `mod_api` adapter
  native.rs           hooks, commands, attachments, claims, screen boundary
  sunrise-mod.toml    package id, version, licence and pinned SDK commit
packaging/            native-project assembler and package validator
```

## Guarantees

- **Validation at construction.** `QuestBook::new` refuses duplicate ids,
  unknown or duplicate prerequisites, cycles, a quest with no task, an empty
  `Item`/`Choice` reward, more than one `Choice` reward, and an `Exact` logic
  larger than the prerequisite list.
- **No raw `String` ids in the API.** `QuestId`, `ChapterId`, `ResourceId` and
  `PlayerId` only exist once validated. `1steel` and `steel-ingot` are legal;
  empty, uppercase, `:` and whitespace are refused.
- **GTNH-sized counts.** Counts are `NonZeroU32`; there is no clamp to 99 or a
  stack. A 10 000-item retrieval imports and validates.
- **Atomic claims.** `Engine::claim` checks the consume set and the reward
  capacity *before* mutating. A full inventory returns `InventoryFull` with the
  hand-in untouched; no duplication and no loss.
- **Named refusals everywhere.** `BookError`, `GraphError`, `EngineError`,
  `PartyError`, `StorageError`, `ProtocolError`, `CommandError`, `IdError`,
  `UiError`. No silent fallback and no stringly errors.
- **Tolerant reload.** A quest removed from the book keeps its saved entry as a
  reported orphan; a changed task list is reset and reported, never replayed.

## Commands

```text
/bq_user list
/bq_user status [quest]
/bq_user claim <quest> [choice]
/bq_user party <create [perplayer|sharedonce]|invite <player>|join <party>|leave|kick <player>|info>
/bq_admin reload
/bq_admin complete <player> <quest>
/bq_admin reset <player> [quest]
/bq_admin import_gtnh <path>
```

`/bq_admin` requires an operator. `import_gtnh` refuses absolute paths and `..`.

## Quest files and GTNH import

A book is a list of chapters:

```json
{"chapters": [{
  "id": "start", "title": "Start", "order": 0,
  "quests": [{
    "id": "1steel", "title": "Steel", "position": [0, 0],
    "tasks": [{"Retrieval": {"items": [{"item": "gt:steel-ingot", "count": 10000}],
                             "consume": true, "ignore_nbt": true}}],
    "rewards": [{"Experience": {"amount": 50, "levels": false}}],
    "requires": []
  }]
}]}
```

`import_default_quests` reads BetterQuesting/GTNH `DefaultQuests.json`
(`questDatabase:9`, `questLines:9`, `properties:10`, `tasks:9`, `rewards:9`,
`preRequisites:11`) and returns the book plus an `ImportReport`. Unknown task or
reward kinds, invalid item ids, unknown prerequisites, duplicate keys and zero
counts are warnings, never silent drops. A quest whose tasks are all unknown
gets an explicit review checkbox so the book stays valid and visible.

## Sunrise primitives used (G11 audit)

| Primitive | Status on `sunrise/main` | Anchor (audited commit) | Use |
| --- | --- | --- | --- |
| HUD layers | DISPONIBLE | `crates/sunrise-mod-vocab/src/client/gui_layers.rs:44` (`GuiLayerRegistrar`) | Toasts/notifications |
| Key mappings | DISPONIBLE | `crates/sunrise-mod-vocab/src/parts/key_mappings.rs:8` | Book keybind |
| Custom payloads | DISPONIBLE | `crates/sunrise-mod-vocab/src/parts/payloads.rs:300` (`PayloadsRegistrar`) | `net.rs` messages |
| Attachments | DISPONIBLE | `crates/sunrise-mod-vocab/src/parts/attachment_types.rs:5` | `Progress` persistence |
| Commands | DISPONIBLE | `crates/sunrise-mod-vocab/src/hooks/register_commands.rs:28` | `/bq_*` |
| Advancements | DISPONIBLE | `crates/sunrise-mod-vocab/src/hooks/player_advancement_progress.rs` | `Task::Advancement` |
| Crafting | DISPONIBLE | `crates/sunrise-mod-vocab/src/hooks/item_crafted.rs` | `Task::Crafting` |
| Kill | DISPONIBLE | `crates/sunrise-mod-vocab/src/hooks/living_death.rs` | `Task::Kill` |
| Inventory pickup | DISPONIBLE | `crates/sunrise-mod-vocab/src/hooks/item_picked_up_post.rs` | `Task::Retrieval` pickups |
| Custom screen + input | DISPONIBLE | `ClientHost::mod_screen_open`, `ScreenOpening::ModScreen`, `ScreenWidget` | The book screen host |
| **Scrolling list + clipping** | **MANQUANT** | sunrise-org/sunrise#5437, #1173 | Chapter/quest selection |

Custom screens, their mouse/key/char/scroll hooks and the `Button`, `TextField`,
`TextEdit` and `ScreenWidget` primitives already exist on `sunrise/main`; the
audit and its evidence are in
[sunrise-org/sunrise#7115](https://github.com/sunrise-org/sunrise/issues/7115).
What a quest book still lacks is a scrolling selection list with clipping
([#5437](https://github.com/sunrise-org/sunrise/issues/5437),
[#1173](https://github.com/sunrise-org/sunrise/issues/1173)), so G11 stays
`PARTIAL`. The pure view model (`ui.rs`) and the `QuestScreen` boundary are ready
to paint once those widgets land; until then the mod is fully playable by
command.

## Build and test

```sh
export CARGO_TARGET_DIR=/srv/build/sunrise-target
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 packaging/build_smod.py
```

The packager materialises `dist/better_questing-0.1.0/` as a native project and
validates package paths, id/version/licence and required files. It strips the
core's `#[cfg(test)]` modules, because a package refuses the path
dev-dependencies (`SunnyQuests`) those tests use. To compile the real package:

```sh
python3 packaging/build_smod.py
cd dist/better_questing-0.1.0
cargo sunrise-mod check      # fetches the pinned SDK into .sunrise/sdk/
cargo sunrise-mod build      # writes target/sunrise-mod/better_questing.smod
```

The tool is the signed `mod-tool` release; the manifest pins SDK commit
`ba1f24e4ad41246b558230aa665539dc768b1287` (`native-contract 2`), the first build
with the typed attachment API.

## Licensing note

The core is MIT. `SunnyQuests` is **PolyForm-Shield-1.0.0** and published only as
source on GitHub. A `.smod` refuses path dependencies, so it is used here as a
dev-only test oracle (`core/src/graph.rs`), pinned by revision in
`core/Cargo.toml`, not linked into the package. `mod_api` stays free of
quest-specific types, per the outcome recorded on
[sunrise-org/sunrise#7171](https://github.com/sunrise-org/sunrise/issues/7171).

## What is and is not done

Done and tested: everything under `core/`, plus the native adapter compiled and
packed into `better_questing.smod` against SDK `ba1f24e`.

Done in `mod/native.rs`:

1. **In-game bindings.** The `Hooks` impl registers the progress attachment,
   loads the book at every command-tree rebuild (`/reload`), feeds pickups,
   crafts, advancements and player kills to the engine, evaluates quests each
   server tick and persists progress per player.
2. **Commands.** `/bq_user` and `/bq_admin` run through the core parser, and
   rewards are handed out through a real inventory/XP `ClaimHost`.
3. **Parties.** The party manager is live behind `/bq_user party`.
4. **A buildable `.smod`.** `cargo sunrise-mod check` and `build` both pass.

Not done, and blocked upstream rather than on design:

1. **The book screen.** Sunrise has custom screens and input, but the scrolling
   list with clipping a quest book needs is tracked in sunrise-org/sunrise#5437
   and #1173. The screen half is isolated behind `native::screen::QuestScreen`
   so it can be mounted without touching the core when those land.
