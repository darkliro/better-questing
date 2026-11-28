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

## 5. What remains outside the core

Only the painter and the input adapter. Upstream still owes a scrolling list
with clipping (#5437, #1173); `native::screen::QuestScreen` is the seam to
implement then. Nothing in `core` needs to change.
