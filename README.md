# BetterQuesting for Sunrise (clean-room, MIT)

A BetterQuesting port for [Sunrise](https://playsunrise.net/docs/modding), split
into a **pure, fully tested core** and a **thin native adapter** that is not yet
compiled against an SDK. The core is host-agnostic: no game dependency, no GPU,
no clock.

> Status, honestly: the model, importer, engine, parties, storage, protocol,
> commands and view model are complete and pass 52 headless tests. The native
> `mod/` adapter is a scaffold: this environment has no `cargo sunrise-mod` tool
> and no pinned SDK, so the game bindings have not been compiled. See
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
mod/                  `.smod` manifest, assets and the adapter scaffold
packaging/            deterministic `.smod` assembler and path validator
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
| Inventory pickup | PARTIEL | `hooks/inventory_move_item.rs`, `hooks/inventory_tick.rs` | Diff on a throttled tick |
| **Custom screen + mouse** | **MANQUANT** | `client/gui_layers.rs:7` is HUD-only | The book screen itself |

The one genuine gap is a first-class custom **screen** (not a HUD layer) with
mouse input and widgets. That is why G11 is `PARTIAL`. It is far larger than the
"small generic primitive" bar (350 LOC) and is a core rendering/input feature,
not a quest type, so this project does **not** open a Sunrise PR for it. The
view model (`ui.rs`) is ready to paint once such a primitive exists.

## Build and test

```sh
export CARGO_TARGET_DIR=/srv/build/sunrise-target
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 packaging/build_smod.py
```

The packager writes `dist/better_questing-0.1.0.smod` (source package) and
validates package paths, id/version/licence and required files. Building the
native code needs:

```sh
cargo sunrise-mod build   # fetches the pinned SDK into .sunrise/sdk/
cargo sunrise-mod check target/sunrise-mod/better_questing.smod
```

## Licensing note

The core is MIT. `SunnyQuests` is **PolyForm-Shield-1.0.0**, unpublished, and a
`.smod` refuses path dependencies. It is therefore used here as a dev-only test
oracle (`core/src/graph.rs`), not linked into the package. `mod_api` stays free
of quest-specific types, per the outcome recorded on
[sunrise-org/sunrise#7171](https://github.com/sunrise-org/sunrise/issues/7171).

## What is and is not done

Done and tested: everything under `core/`.

Not done, and blocked on the environment rather than on design:

1. **In-game bindings.** No `cargo sunrise-mod` and no pinned SDK here, so
   `mod/native.rs` is an empty, documented `Hooks` impl. The adapter needs the
   SDK to bind hooks, payloads, attachments and commands.
2. **The book screen.** G11 lacks a custom-screen/input primitive; a HUD layer
   cannot host the graph interaction.
3. **A buildable `.smod`.** The archived package is a source package validated
   for structure, not a compiled native module.
