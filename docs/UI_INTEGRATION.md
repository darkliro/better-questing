# Mounting `QuestScreen` on `core::ui::UiState`

The quest screen is intentionally not in `mod/native.rs`. Everything it needs is
computed by `better_questing_core::ui`, a pure, headless module. When
sunrise-org/sunrise#5437 (scrolling list) and #1173 (clipping) land, `QuestScreen`
becomes a renderer and an input translator; it must not contain quest logic.

## 1. State the screen owns

```rust
use better_questing_core::ui::{Rect, UiEffect, UiIntent, UiState};

// On screen open, with the panel rectangle the screen will paint into:
let mut state = UiState::new(Rect::new(0, 0, width, height));
let effects = state.apply(UiIntent::OpenBook, &book, &progress, &engine);
```

`UiState` holds the active chapter, the selected quest, the viewport, the search
filter, local choice selections, the party panel and the book counters. It never
mutates `QuestBook` or `Progress`.

## 2. Projections to paint

| Method | What it returns | Where it is drawn |
| --- | --- | --- |
| `state.book` / `QuestBookView::build` | chapters, `done/total`, claimable badge | chapter sidebar |
| `state.canvas(&book, &progress, &engine)` | `ChapterCanvasView`: node rects, visual state, icons, precomputed edges | quest graph |
| `state.detail(&book, &progress, position)` | `QuestDetailView`: task rows with `current/required/percent`, Detect/Check flags, reward rows, choice options | detail panel |
| `state.party` | `PartyView`: members, leader, online flags, actionable buttons | party panel |
| `state.filter` / `SearchFilter::apply` | filtered nodes | search field |

Edges are already `(from, to, style, state)`; do not recompute prerequisites in
the renderer. A node's `status` is already one of `Locked`, `Unlocked`,
`InProgress`, `Claimable`, `Completed`, `Repeatable`; map it to a texture and a
border colour.

## 3. Input → intent → effect

Every widget forwards an intent; the screen collects the returned effects and
sends the server requests. Local state (selection, pan, zoom, filter) is
already applied.

```rust
let effects = state.apply(
    UiIntent::ToggleCheckbox { quest: id.clone(), task: 0 },
    &book, &progress, &engine,
);
for effect in effects {
    match effect {
        UiEffect::Check { quest, task } => send(ClientQuestPacket::Check { quest, task }),
        UiEffect::Detect { quest } => send(ClientQuestPacket::Detect { quest }),
        UiEffect::Claim { quest, choice } => send(ClientQuestPacket::Claim { quest, choice }),
        UiEffect::ClaimAll => send(ClientQuestPacket::ClaimAll),
        UiEffect::Party(action) => send(ClientQuestPacket::Party(action)),
        UiEffect::SnapshotRequested => send(ClientQuestPacket::RequestSnapshot),
        UiEffect::ChapterChanged(_)
        | UiEffect::QuestSelected(_)
        | UiEffect::SearchChanged(_)
        | UiEffect::ViewportChanged => { /* local repaint only */ }
    }
}
```

Mouse handling:

```rust
// Pan: drag delta in screen pixels.
state.apply(UiIntent::Pan { dx, dy }, &book, &progress, &engine);
// Zoom: wheel delta in percent (bounded by MIN_ZOOM..=MAX_ZOOM).
state.apply(UiIntent::Zoom { delta }, &book, &progress, &engine);
// Click: cull first, then hit-test the canvas.
let canvas = state.canvas(&book, &progress, &engine).unwrap();
if let Some(quest) = state.viewport.quest_at(&canvas, (mouse_x, mouse_y)) {
    state.apply(UiIntent::SelectQuest(quest), &book, &progress, &engine);
}
```

`CanvasViewport::visible_nodes` / `visible_edges` are the spatial culling calls;
only paint their result. `fit_to_bounds` is called when a chapter opens and by
`UiIntent::FitChapter`.

## 4. Packets

`core::net` defines the versioned contract:

- client: `Hello`, `RequestSnapshot`, `Detect`, `Check`, `Claim`, `ClaimAll`,
  `Party`;
- server: `Welcome`, `Snapshot`, `ProgressDelta`, `ClaimResult`, `PartyState`,
  `Error`.

`encode_client_packet` / `decode_server_packet` wrap JSON in a three-byte
envelope (`kind`, big-endian `PROTOCOL_VERSION`). `encode_*_packet_json` and the
plain `encode_*` functions are available for a JSON transport. On a version or
kind mismatch the decoder returns `ProtocolError::UnsupportedVersion` /
`WrongKind`, never a half-decoded struct.

After a `Subject::ProgressDelta`, refresh `Progress` in the screen and call
`state.apply(UiIntent::RequestSnapshot, …)` only if the delta cannot be applied
locally. `QuestDetailView` and `CanvasNodeView` are recomputed from `Progress`,
so the screen keeps no duplicate counters.

## 5. Where the seam lives

`core::client::ClientQuestState` is the client cache: it keeps the last
`ServerQuestPacket::Snapshot` (the `QuestBook`, the player's `Progress` and the
projected `QuestSnapshotBook`) plus the local `UiState`. `apply(UiIntent)`
validates and applies every local transition there, so the renderer only reads
`chapters()`, `chapter_labels()`, `counters()` and `sync_status()`.

`native::screen` mounts the typed controls (`TextField`, `Button`), forwards
their callbacks as `UiIntent`s, and maps the returned `UiEffect`s to
`ClientQuestPacket`s. `mod/native.rs` registers the two raw payload channels
(`better_questing:c2s` / `:s2c`), sends a snapshot on login, on
`/bq_admin reload`/`import_gtnh` and after every mutation, and answers screen
actions through the same `run_user` path as `/bq_user`.

The graph and the detail frame are two custom `ScreenWidget`s. They translate
pointer events into `UiIntent`s; `DragGesture`, `CanvasViewport::quest_at`,
`detail_layout` / `detail_action_at` and `clamp_tooltip` do the thresholds,
culling, hit-testing and tooltip clamping in `core::ui`, and the widgets only
paint the projected `CanvasNodeView`, `CanvasEdgeView` and `QuestDetailView`
rows. Panel backgrounds draw in `screen_render_background`, so the post pass
only overlays the header and the hover tooltip.

## 6. Vanilla widgets (sunrise#7231 / #7248)

The pinned fork re-exports the vanilla screen widgets at the `mod_api` root, so
the screen mounts them instead of drawing chrome by hand:

| Where | Widget | Data |
| --- | --- | --- |
| chapter sidebar | `SelectionList` (`row_height(20.0)`) | `chapter_labels()`, selection = `active_chapter_index()` |
| filter | `CycleButton` | `FILTER_LABELS`, index = the core filter |
| checkbox tasks | `Checkbox` | `TaskDetailView::done` / `can_check`, click → `UiIntent::ToggleCheckbox` |
| detail content | `ScrollPanel` | `detail_layout().rows`, scrolled by the core's `max_scroll` |
| detail title, badge, party header | `StringWidget` | the projected strings |
| quest description | `MultiLineTextWidget` | `QuestDetailView::description`, capped to the row |

The mounted checkboxes sit over the detail rows and are repositioned and hidden
each tick from `detail_layout`, so scrolling never draws or hit-tests a row
outside the content band. The party page mounts a `SelectionList` of members or
of the received invitations, a `TextField` and the action `Button`s; it rebuilds
on every party snapshot, so an invitation, a join or a kick shows up live.

`Esc` closes one layer at a time: the party page, then the detail panel, then
the screen itself (`screen_key_pressed_pre` cancels only the first two).
