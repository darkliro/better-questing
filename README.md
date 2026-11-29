# BetterQuesting for Sunrise (clean-room, MIT)

A BetterQuesting port for [Sunrise](https://playsunrise.net/docs/modding), split
into a **pure, fully tested core** and a **thin native adapter** compiled against
the pinned Sunrise mod SDK. The core is host-agnostic: no game dependency, no
GPU, no clock.

> Status: `v0.2.1` completes the non-GUI surface — graph logic, every modelled
> `bq_standard` task and reward, GTNH import/export, parties, commands,
> versioned atomic storage, the client/server contract and a UI-ready projection
> layer. The interactive screen itself waits on upstream list/clipping widgets
> ([#5437](https://github.com/sunrise-org/sunrise/issues/5437),
> [#1173](https://github.com/sunrise-org/sunrise/issues/1173)); `QuestScreen`
> only has to paint `core::ui::UiState`.

## Layout

```text
core/                 MIT crate, the whole tested implementation
  src/id.rs           validated quest/chapter/player/resource ids
  src/graph.rs        small MIT DAG validator (SunnyQuests is the test oracle)
  src/model.rs        chapters, quests, tasks, rewards, whole-book validation
  src/import.rs       GTNH DefaultQuests.json reader + exporter + ImportReport
  src/engine.rs       state machine, task counters, deterministic clock, atomic claims
  src/party.rs        invite-only parties, expiry, leadership, shared completion
  src/storage.rs      versioned state, atomic writes, party persistence
  src/net.rs          C2S/S2C messages + versioned quest-book packets
  src/commands.rs     /bq_user and /bq_admin parsing
  src/ui.rs           view models, viewport, filters, UiState/UiIntent/UiEffect
  src/demo.rs         the bundled two-chapter book `/bq_admin demo` writes
  tests/flow.rs       end-to-end headless scenarios
mod/                  manifest, assets and the real mod_api adapter
  native.rs           hooks, commands, attachments, claims, screen seam
  sunrise-mod.toml    package id, version, licence and pinned SDK commit
  page.toml, icon.png release metadata
packaging/            native-project assembler and package validator
docs/UI_INTEGRATION.md how QuestScreen mounts UiState once #5437/#1173 land
```

## Guarantees

- **Validation at construction.** `QuestBook::new` refuses duplicate ids,
  unknown or duplicate prerequisites, cycles, a quest with no task, an empty
  `Item`/`Choice` reward, more than one `Choice` reward, and an `Exact` logic
  larger than its prerequisite or task list.
- **Full requirement logic.** `All/Any/Xor/Nand/Nor/Xnor/Exact` combine both
  prerequisites (`questLogic`) and tasks (`taskLogic`).
- **GTNH-sized counts.** Counts are `NonZeroU32`; there is no clamp to 99 or a
  stack. A 10 000-item retrieval imports and validates.
- **Deterministic time.** `Engine::evaluate_at` and `Engine::claim_at` take
  caller-supplied seconds; `core` never reads the system clock. Repeat
  cooldowns (`repeatTime`, `repeat_relative`, `maxRepeats`) are testable.
- **Atomic claims.** `Engine::claim` checks the consume set, the experience
  spend and the reward capacity *before* mutating. A full inventory or an
  unresolved loot table returns an error with the hand-in untouched.
- **Named refusals everywhere.** `BookError`, `GraphError`, `EngineError`,
  `PartyError`, `StorageError`, `ProtocolError`, `CommandError`, `IdError`,
  `UiError`. No silent fallback and no stringly errors.
- **Tolerant, atomic persistence.** Player state carries `schema_version`,
  keeps removed quests as reported orphans, and resets a changed task list
  instead of replaying stale counters. Party state is written to a temporary
  sibling and renamed, so a crash cannot truncate the last save.

## Tasks and rewards

Tasks: `retrieval` (multi-item, `consume`, `partialMatch`, `ignoreNBT`,
`detect`, tags/oredict), `crafting`, `hunt`/`kill`, `checkbox`, `location`
(dimension, bounds/position, range, biome, structure), `xp`
(levels/points, consume), `block_break`, `meeting`, `fluid`, `advancement`,
`trigger`, `interact_item`, `interact_entity`, and a preserved `Unknown` task
(never a crash; an operator can complete it).

Rewards: `item`, `choice`, `xp`, `command` (safe `VAR_NAME`/`{VAR_NAME}`
substitution, returned to the host for execution), `scoreboard`, `loot`, and
`quest` unlock. Unknown rewards are reported, not guessed.

## Commands

```text
/bq_user list [chapter]
/bq_user chapters
/bq_user status [quest]
/bq_user claim <quest> [choice]
/bq_user claimall
/bq_user detect [quest]
/bq_user check <quest> [task]
/bq_user submit <quest> <task>
/bq_user book
/bq_user party create [perplayer|sharedonce] | invite <player> | join <id>
        | accept | decline <id> | leave | kick <player> | info
        | rename <name> | transfer <player> | disband
/bq_admin reload
/bq_admin complete <player> <quest>
/bq_admin reset <player> [quest|all]
/bq_admin claim_reset <player> <quest>
/bq_admin import_gtnh <relative-path>
/bq_admin demo
/bq_admin edit [on|off]
/bq_admin party_list
/bq_admin debug_book
```

`/bq_admin demo` writes and loads a two-chapter sample book (checkbox, retrieval, hand-in,
crafting, block-break, meeting and repeatable tasks, with item, XP and choice rewards plus a
cross-chapter main quest) straight into `<world>/better_questing/DefaultQuests.json`, so a
fresh world shows the whole screen in one command. `/bq_admin import_gtnh` resolves its
relative path under the same world folder, not under the server's working directory.

`/bq_admin edit on` turns on node editing for operators: drag a quest node on the canvas and
the new position is validated, written atomically to the same `DefaultQuests.json` and pushed
to every client. `/bq_admin edit off` (or a bare `/bq_admin edit` to toggle) ends it.

The detail pane fits at every window size: below 240 px of body width it takes the whole body
and shows a `← Back` button. Consuming tasks show `[hand in]` and are settled by clicking the
row (or `/bq_user submit <quest> <task>`). The `★` in the detail header pins a quest, and the
matching `★` in the sidebar jumps back to the first pinned quest.

`/bq_admin` requires an operator. `import_gtnh` refuses absolute paths, `..`,
empty segments and Windows separators, backs up the previous book, writes the
new one and reloads it immediately.

## Parties

One party per player, invite-only, with expiring invitations and a leader.
`perplayer` lets every member claim; `sharedonce` (and any quest with
`partySingleReward`) lets exactly one member claim. Completion is recorded for
the party and replayed to members at login, including quests completed before
they joined — that is the documented policy, tested in `party.rs`.

## GTNH import / export

`import_default_quests` accepts GTNH's typed NBT shape (`questDatabase:9`,
`properties:10` → `betterquesting:10`, `taskID:8`, `preRequisites:11`, ...) and
the same names without type suffixes. Unknown tasks/rewards, invalid item ids,
unknown prerequisites, duplicate keys and zero counts are `ImportWarning`s,
never silent drops. Any quest whose tasks are all unknown keeps a review task.
`export_default_quests` writes the typed shape and round-trips the whole book
(tested with every task and reward kind).

## Sunrise primitives used

| Primitive | Status | Use |
| --- | --- | --- |
| Attachments | available | `Progress` persistence |
| Commands | available | `/bq_*` |
| `item_picked_up_post` | available | retrieval pickups |
| `item_crafted` | available | crafting |
| `player_advancement_done` | available | advancement + trigger |
| `living_death` | available | hunt |
| `player_destroyed_block` | available | block break |
| `pickup_xp` | available | experience |
| `player_inventory_changed` | available | retrieval detection |
| `player_changed_dimension` | available | location |
| `entity_interact` | available | interact entity/item |
| `server_tick` | available | throttled location + meeting scan |
| Scrolling list + clipping | **upstream** | #5437, #1173 |

## Quick start (dev client)

`packaging/dev_run.sh` builds the package, points `cargo sunrise-mod` at a local checkout of
the pinned Sunrise commit, and launches the game with the mod:

```sh
export SUNRISE_RESOURCES="$HOME/.local/share/sunrise-client/26.3"
export SUNRISE_CHECKOUT="$HOME/sunrise-test"   # checked out at mod/sunrise-mod.toml's pin
python3 packaging/build_smod.py --sdk-dir "$SUNRISE_CHECKOUT" --build  # package only
packaging/dev_run.sh -- --render-distance 4                             # build + play
```

The script exports `CARGO_TARGET_DIR`, `RUSTUP_TOOLCHAIN=1.99.1`, `SUNRISE_SDK_BASE` and
`SUNRISE_SDK_TRUSTED_KEY` (`<sdk-base>/developer-key.pub`), then runs
`cargo sunrise-mod run --resources <client-resources>`. The first run builds the developer SDK
for the pinned commit; later runs reuse it. `SUNRISE_SDK_BASE` and
`SUNRISE_SDK_TRUSTED_KEY` are only needed by an unpublished Sunrise build: when the release
exists, `cargo sunrise-mod build` fetches it normally.

In game, `/bq_admin demo` loads the sample book, `B` opens the screen and `/bq_user book` grants
the right-click item. Import paths are relative to the **world folder**
(`<world>/better_questing/DefaultQuests.json`); `dist/` is cleaned of old versions on every run,
so edits in `core/` and `mod/` always reach the next package.

## Build and test

```sh
export RUSTUP_TOOLCHAIN=1.99.1
export CARGO_TARGET_DIR="$PWD/target"   # any writable directory; /tmp works too
export RUSTC_WRAPPER=sccache
export CARGO_INCREMENTAL=0
flock -x /tmp/sunrise_build.lock cargo fmt --all --check
flock -x /tmp/sunrise_build.lock cargo clippy --workspace --all-targets --locked -- -D warnings
flock -x /tmp/sunrise_build.lock cargo test --workspace --locked
python3 packaging/build_smod.py
cd dist/better_questing-0.2.1
cargo sunrise-mod check
cargo sunrise-mod build
```

The packager materialises `dist/better_questing-0.2.1/` as a native project and
validates package paths, id/version/licence and required files. It strips the
core's `#[cfg(test)]` modules, because a package refuses the path
dev-dependency (`SunnyQuests`).

## Licensing note

The core is MIT. `SunnyQuests` is **PolyForm-Shield-1.0.0** and published only
as source on GitHub. A `.smod` refuses path dependencies, so it is used here as
a dev-only test oracle (`core/src/graph.rs`), pinned by revision in
`core/Cargo.toml`, not linked into the package. `mod_api` stays free of
quest-specific types, per the outcome recorded on
[sunrise-org/sunrise#7171](https://github.com/sunrise-org/sunrise/issues/7171).
