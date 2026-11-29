//! `QuestScreen`: the thin renderer over [`crate::client::ClientQuestState`].
//!
//! The screen owns no quest logic. It mounts typed Sunrise widgets and two custom widgets (the
//! graph canvas and the detail panel), forwards their callbacks as `UiIntent`s to the core cache,
//! and paints the resulting view models. Hit-testing, pan/zoom thresholds, culling and the detail
//! row layout all live in `crate::ui`; networking lives in `native.rs`.
//!
//! The Sunrise fork this package targets (#7248) does not re-export `SelectionList`,
//! `CycleButton`, `Checkbox` or `StringWidget` from `mod_api` yet, so the sidebar is a column of
//! typed `Button`s, the filter cycles the presets itself, and the canvas and the detail rows are
//! custom [`ScreenWidget`]s painted with `DrawContext`.

use std::sync::Mutex;

use mod_api::{
    Button, ClientHost, DrawContext, ScreenInitPostEvent, ScreenRenderPostEvent, ScreenWidget,
    ScreenWidgetId, ScreenWidgets, Text, TextField,
};

use crate::client::{ClientQuestState, FILTER_LABELS};
use crate::id::QuestId;
use crate::net::{ClientQuestPacket, ServerQuestPacket};
use crate::ui::{
    CanvasViewport, DEFAULT_VIEW, DragGesture, DragOutcome, EdgeState, QuestVisualState, Rect,
    UiEffect, UiIntent,
};

use crate::native::{MOD_ID, send_client_packet};

/// Which pane the central area shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The quest graph and the detail panel.
    #[default]
    Quests,
    /// The party state the server sent.
    Party,
}

/// The rectangles of one screen layout, in GUI pixels.
#[derive(Clone, Copy, Debug)]
struct Layout {
    panel: [f32; 4],
    search: [f32; 4],
    filter: [f32; 4],
    fit: [f32; 4],
    party: [f32; 4],
    close: [f32; 4],
    detect: [f32; 4],
    claim_all: [f32; 4],
    header: [f32; 2],
    list: [f32; 4],
    body: [f32; 4],
}

/// The graph and detail rectangles inside the central body.
fn panes(layout: &Layout, show_detail: bool) -> ([f32; 4], [f32; 4]) {
    let body = layout.body;
    if !show_detail || body[2] < 360.0 {
        return (body, [body[0] + body[2], body[1], 0.0, body[3]]);
    }
    let graph_width = (body[2] * 0.56).max(180.0);
    let graph = [body[0], body[1], graph_width, body[3]];
    let detail = [
        body[0] + graph_width + 8.0,
        body[1],
        (body[2] - graph_width - 8.0).max(0.0),
        body[3],
    ];
    (graph, detail)
}

fn layout(width: f32, height: f32) -> Layout {
    let width = width.max(240.0);
    let height = height.max(180.0);
    let panel = [8.0, 8.0, width - 16.0, height - 16.0];
    let top = panel[1] + 8.0;
    let field_width = (panel[2] * 0.26).clamp(80.0, 200.0);
    let row = 20.0;
    let list_width = (panel[2] * 0.32).clamp(150.0, 280.0);
    Layout {
        panel,
        search: [panel[0] + 8.0, top, field_width, row],
        filter: [panel[0] + 16.0 + field_width, top, 96.0, row],
        fit: [panel[0] + 24.0 + field_width + 96.0, top, 52.0, row],
        party: [panel[0] + panel[2] - 176.0, top, 80.0, row],
        close: [panel[0] + panel[2] - 88.0, top, 80.0, row],
        detect: [panel[0] + panel[2] - 344.0, top, 76.0, row],
        claim_all: [panel[0] + panel[2] - 264.0, top, 82.0, row],
        header: [panel[0] + 8.0, top + 28.0],
        list: [panel[0] + 8.0, top + 48.0, list_width, panel[3] - 56.0],
        body: [
            panel[0] + 16.0 + list_width,
            top + 48.0,
            panel[2] - 24.0 - list_width,
            panel[3] - 56.0,
        ],
    }
}

/// The sidebar rows that fit the list rectangle.
fn visible_rows(layout: &Layout) -> usize {
    (layout.list[3] / 20.0).floor().max(0.0) as usize
}

struct ScreenState {
    client: ClientQuestState,
    tab: Tab,
    layout: Layout,
    graph_rect: [f32; 4],
    detail_rect: [f32; 4],
    chapter_ids: Vec<ScreenWidgetId>,
    graph_id: Option<ScreenWidgetId>,
    detail_id: Option<ScreenWidgetId>,
    filter_id: Option<ScreenWidgetId>,
    shown_revision: u64,
    snapshot_requested: bool,
    detail_scroll: i32,
    detail_for: Option<QuestId>,
    hover: Option<QuestId>,
    tooltip_at: (i32, i32),
    gesture: DragGesture,
}

impl ScreenState {
    fn new() -> Self {
        let layout = layout(DEFAULT_VIEW.w as f32, DEFAULT_VIEW.h as f32);
        let (graph_rect, detail_rect) = panes(&layout, false);
        Self {
            client: ClientQuestState::default(),
            tab: Tab::Quests,
            layout,
            graph_rect,
            detail_rect,
            chapter_ids: Vec::new(),
            graph_id: None,
            detail_id: None,
            filter_id: None,
            shown_revision: 0,
            snapshot_requested: false,
            detail_scroll: 0,
            detail_for: None,
            hover: None,
            tooltip_at: (0, 0),
            gesture: DragGesture::default(),
        }
    }

    /// Recompute the panes and the camera rectangle from the current selection.
    fn relayout(&mut self) {
        let show_detail = self.tab == Tab::Quests && self.client.detail().is_some();
        let (graph, detail) = panes(&self.layout, show_detail);
        self.graph_rect = graph;
        self.detail_rect = detail;
        let view = Rect::new(
            graph[0] as i32,
            graph[1] as i32,
            graph[2].max(0.0) as i32,
            graph[3].max(0.0) as i32,
        );
        self.client.set_viewport(view);
        let selected = self.client.detail().map(|detail| detail.quest);
        if selected != self.detail_for {
            self.detail_for = selected;
            self.detail_scroll = 0;
        }
    }
}

static STATE: Mutex<Option<ScreenState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut ScreenState) -> R) -> Option<R> {
    let mut guard = STATE.lock().ok()?;
    Some(f(guard.get_or_insert_with(ScreenState::new)))
}

/// Receive one decoded server packet into the cache.
pub fn receive(packet: ServerQuestPacket) {
    with_state(|state| {
        state.client.receive(packet);
        state.snapshot_requested = false;
        state.relayout();
    });
}

/// Ask the server for a full snapshot when the cache has none.
pub fn request_snapshot(host: &mut dyn ClientHost) {
    let unsynced = with_state(|state| {
        if state.client.synced() || state.snapshot_requested {
            false
        } else {
            state.snapshot_requested = true;
            true
        }
    })
    .unwrap_or(false);
    if unsynced {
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

/// Forward the effects the core produced to the server, exactly as `docs/UI_INTEGRATION.md`
/// describes. Local effects (selection, search, viewport) need no packet.
fn send_effects(host: &mut dyn ClientHost, effects: Vec<UiEffect>) {
    for effect in effects {
        match effect {
            UiEffect::SnapshotRequested => {
                send_client_packet(host, &ClientQuestPacket::RequestSnapshot);
            }
            UiEffect::Detect { quest } => {
                send_client_packet(host, &ClientQuestPacket::Detect { quest });
            }
            UiEffect::Check { quest, task } => {
                send_client_packet(host, &ClientQuestPacket::Check { quest, task });
            }
            UiEffect::Claim { quest, choice } => {
                send_client_packet(host, &ClientQuestPacket::Claim { quest, choice });
            }
            UiEffect::ClaimAll => {
                send_client_packet(host, &ClientQuestPacket::ClaimAll);
            }
            UiEffect::Party(action) => {
                send_client_packet(host, &ClientQuestPacket::Party(action));
            }
            UiEffect::ChapterChanged(_)
            | UiEffect::QuestSelected(_)
            | UiEffect::SearchChanged(_)
            | UiEffect::ViewportChanged => {}
        }
    }
}

fn node_colors(state: QuestVisualState) -> (u32, u32) {
    match state {
        QuestVisualState::Locked => (0xFF2A2A30, 0xFF55555F),
        QuestVisualState::Unlocked => (0xFF2E4A6B, 0xFF6FA8DC),
        QuestVisualState::InProgress => (0xFF4A3A1E, 0xFFD8A24A),
        QuestVisualState::Claimable => (0xFF4A3A1E, 0xFFFFD24A),
        QuestVisualState::Completed => (0xFF2E4A2E, 0xFF6FD87A),
        QuestVisualState::Repeatable => (0xFF3A2E4A, 0xFFA98ADC),
    }
}

fn edge_color(state: EdgeState, dashed: bool) -> u32 {
    let color = match state {
        EdgeState::Locked => 0xFF4A4A52,
        EdgeState::Unlocked => 0xFF6FA8DC,
        EdgeState::Completed => 0xFF6FD87A,
    };
    if dashed {
        // A chain-only prerequisite reads lighter than a hard requirement.
        color & 0x60FF_FFFF
    } else {
        color
    }
}

/// One node, already projected to screen space.
struct NodeDraw {
    id: QuestId,
    rect: [f32; 4],
    fill: u32,
    border: u32,
    title: String,
    icon: Option<String>,
    percent: u8,
    selected: bool,
    main: bool,
}

/// One edge, already projected to orthogonal screen segments.
struct EdgeDraw {
    segments: Vec<[f32; 4]>,
    color: u32,
}

/// The projected graph of one frame.
type GraphFrame = (Rect, Vec<NodeDraw>, Vec<EdgeDraw>, Option<QuestId>);

/// Project the visible graph for one frame. Everything here reads core view models.
fn graph_frame() -> Option<GraphFrame> {
    with_state(|state| {
        if state.tab != Tab::Quests {
            return None;
        }
        let canvas = state.client.canvas()?;
        let viewport: &CanvasViewport = state.client.viewport();
        let selected = state.client.ui.selected.clone();
        let mut positions = Vec::new();
        let mut nodes = Vec::new();
        for node in viewport.visible_nodes(&canvas) {
            let Some(rect) = viewport.world_rect_to_screen(&node.rect) else {
                continue;
            };
            let (fill, border) = node_colors(node.status);
            positions.push((node.id.clone(), rect));
            nodes.push(NodeDraw {
                id: node.id.clone(),
                rect: [rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32],
                fill,
                border,
                title: node.title.clone(),
                icon: node.icon.as_ref().map(ToString::to_string),
                percent: node.percent,
                selected: selected.as_ref() == Some(&node.id),
                main: node.is_main,
            });
        }
        let mut edges = Vec::new();
        for edge in viewport.visible_edges(&canvas) {
            let from = positions.iter().find(|(id, _)| id == &edge.from);
            let to = positions.iter().find(|(id, _)| id == &edge.to);
            let (Some((_, from)), Some((_, to))) = (from, to) else {
                continue;
            };
            let (sx, sy) = (from.x + from.w, from.y + from.h / 2);
            let (tx, ty) = (to.x, to.y + to.h / 2);
            let mid = (sx + tx) / 2;
            let segments = vec![
                [sx as f32, (sy - 1) as f32, (mid - sx).max(0) as f32, 2.0],
                [
                    (mid - 1) as f32,
                    sy.min(ty) as f32,
                    2.0,
                    (ty - sy).unsigned_abs() as f32,
                ],
                [mid as f32, (ty - 1) as f32, (tx - mid).max(0) as f32, 2.0],
            ];
            edges.push(EdgeDraw {
                segments,
                color: edge_color(edge.state, edge.style == crate::ui::EdgeStyle::Dashed),
            });
        }
        let hover = state
            .hover
            .clone()
            .filter(|id| positions.iter().any(|(node, _)| node == id));
        Some((viewport.view, nodes, edges, hover))
    })
    .flatten()
}

/// Shorten `text` to fit `width` GUI pixels at the default font's ~6px per glyph.
fn short_title(text: &str, width: f32) -> String {
    let max = ((width / 6.0) as usize).max(1);
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn paint_graph(draw: &mut dyn DrawContext, view: Rect, nodes: &[NodeDraw], edges: &[EdgeDraw]) {
    draw.draw_menu_background_with_piping(
        [view.x as f32, view.y as f32, view.w as f32, view.h as f32],
        false,
        true,
    );
    let clip = [view.x as f32, view.y as f32, view.w as f32, view.h as f32];
    let _ = draw.with_scissor(clip, &mut |scoped| {
        for edge in edges {
            for segment in &edge.segments {
                scoped.fill(*segment, edge.color);
            }
        }
        for node in nodes {
            let [x, y, w, h] = node.rect;
            scoped.fill(node.rect, node.fill);
            let border = if node.selected {
                0xFFFF_FFFF
            } else {
                node.border
            };
            scoped.fill([x, y, w, 1.0], border);
            scoped.fill([x, y + h - 1.0, w, 1.0], border);
            scoped.fill([x, y, 1.0, h], border);
            scoped.fill([x + w - 1.0, y, 1.0, h], border);
            if let Some(icon) = &node.icon {
                let _ = scoped.sprite_inscribed(
                    icon,
                    [x + 4.0, y + 4.0, (w - 8.0).max(1.0), (h - 12.0).max(1.0)],
                );
            }
            let title = short_title(&node.title, w - 4.0);
            let width = scoped.text_width(&title);
            scoped.text(
                &title,
                [x + ((w - width) / 2.0).max(2.0), y + h - 10.0],
                0xFFF0_F0F0,
                false,
            );
            if node.percent > 0 {
                scoped.fill(
                    [
                        x + 1.0,
                        y + h - 3.0,
                        (w - 2.0) * f32::from(node.percent) / 100.0,
                        2.0,
                    ],
                    0xFF8FD18F,
                );
            }
            if node.main {
                scoped.fill([x + w - 6.0, y + 2.0, 4.0, 4.0], 0xFFFFD24A);
            }
        }
    });
}

/// The graph canvas: pan, zoom, node selection and hover.
struct GraphWidget;

impl ScreenWidget for GraphWidget {
    fn bounds(&self) -> [f32; 4] {
        with_state(|state| state.graph_rect).unwrap_or([
            0.0,
            0.0,
            DEFAULT_VIEW.w as f32,
            DEFAULT_VIEW.h as f32,
        ])
    }

    fn visible(&self) -> bool {
        with_state(|state| state.tab == Tab::Quests).unwrap_or(false)
    }

    fn render(
        &mut self,
        _host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        mouse: [f32; 2],
        _hovered: bool,
        _focused: bool,
        _partial_tick: f32,
    ) {
        let Some((view, nodes, edges, _)) = graph_frame() else {
            return;
        };
        paint_graph(draw, view, &nodes, &edges);
        let point = (mouse[0] as i32, mouse[1] as i32);
        let hover = with_state(|state| {
            let canvas = state.client.canvas()?;
            let in_view = view.contains(point) && !state.gesture.is_dragging();
            let node = in_view
                .then(|| state.client.viewport().quest_at(&canvas, point))
                .flatten();
            state.tooltip_at = point;
            state.hover = node.clone();
            node
        })
        .flatten();
        if let Some(id) = hover
            && let Some(node) = nodes.iter().find(|node| node.id == id)
        {
            // Draw an outline over the hovered node so it reads even under the tooltip.
            draw.fill(
                [
                    node.rect[0] - 1.0,
                    node.rect[1] - 1.0,
                    node.rect[2] + 2.0,
                    1.0,
                ],
                0xFFFF_FFFF,
            );
        }
    }

    fn mouse_clicked(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        button: i32,
        _modifiers: u32,
        _double_click: bool,
    ) -> bool {
        let inside = with_state(|state| {
            let point = (mouse[0] as i32, mouse[1] as i32);
            let view = Rect::new(
                state.graph_rect[0] as i32,
                state.graph_rect[1] as i32,
                state.graph_rect[2] as i32,
                state.graph_rect[3] as i32,
            );
            if view.contains(point) {
                state.gesture.begin(point);
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        inside && (button == 0 || button == 1)
    }

    fn mouse_dragged(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        _button: i32,
        _delta: [f32; 2],
        _modifiers: u32,
    ) -> bool {
        let pan = with_state(|state| {
            let point = (mouse[0] as i32, mouse[1] as i32);
            let zoom = i64::from(state.client.viewport().zoom).max(1);
            state.gesture.drag(point).map(|(dx, dy)| {
                (
                    i32::try_from(-i64::from(dx) * 100 / zoom).unwrap_or(0),
                    i32::try_from(-i64::from(dy) * 100 / zoom).unwrap_or(0),
                )
            })
        })
        .flatten();
        if let Some((dx, dy)) = pan {
            with_state(|state| {
                state.client.apply(UiIntent::Pan { dx, dy });
            });
            true
        } else {
            with_state(|state| state.gesture.is_dragging()).unwrap_or(false)
        }
    }

    fn mouse_released(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        _button: i32,
        _modifiers: u32,
    ) -> bool {
        let outcome = with_state(|state| {
            let point = (mouse[0] as i32, mouse[1] as i32);
            state.gesture.end(point)
        });
        match outcome {
            Some(DragOutcome::Click { at }) => {
                with_state(|state| {
                    let selected = state
                        .client
                        .canvas()
                        .and_then(|canvas| state.client.viewport().quest_at(&canvas, at));
                    let intent = match selected {
                        Some(id) => UiIntent::SelectQuest(id),
                        None => UiIntent::ClearSelection,
                    };
                    state.client.apply(intent);
                    state.relayout();
                });
                true
            }
            Some(DragOutcome::Dragged) => true,
            None => false,
        }
    }

    fn mouse_scrolled(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        scroll: [f64; 2],
        _modifiers: u32,
    ) -> bool {
        let inside = with_state(|state| {
            let point = (mouse[0] as i32, mouse[1] as i32);
            Rect::new(
                state.graph_rect[0] as i32,
                state.graph_rect[1] as i32,
                state.graph_rect[2] as i32,
                state.graph_rect[3] as i32,
            )
            .contains(point)
        })
        .unwrap_or(false);
        if !inside {
            return false;
        }
        let delta = if scroll[1] > 0.0 { 10 } else { -10 };
        with_state(|state| {
            state.client.apply(UiIntent::Zoom { delta });
        });
        true
    }
}

/// Mount the sidebar's chapter buttons; the caller owns the widget list lifetime.
fn mount_chapters(
    widgets: &mut dyn ScreenWidgets,
    layout: &Layout,
    labels: &[String],
) -> Vec<ScreenWidgetId> {
    let rows = visible_rows(layout);
    labels
        .iter()
        .take(rows)
        .enumerate()
        .map(|(index, label)| {
            let rect = [
                layout.list[0],
                layout.list[1] + index as f32 * 20.0,
                layout.list[2] - 8.0,
                20.0,
            ];
            widgets.add_button(Button::new(
                rect,
                Text::literal(label.clone()),
                move |state, _host| {
                    let _ = with_state(|screen| {
                        screen.client.select_chapter(index);
                        screen.shown_revision = screen.client.revision;
                        screen.relayout();
                    });
                    state.label_text_color = Some(0xFFFF_FFFF);
                },
            ))
        })
        .collect()
}

/// Mount the screen's widgets. Called from `screen_init_post` for this mod's own screen and on
/// every rebuilding resize; the cache and the local `UiState` survive.
pub fn on_screen_init(host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
    if event.screen.mod_screen != Some(MOD_ID) {
        return;
    }
    let [_, _, width, height] = event.screen.rect;
    let layout = layout(width, height);
    let _ = host;

    let Some((search_text, filter, labels)) = with_state(|state| {
        state.layout = layout;
        state.relayout();
        state.chapter_ids.clear();
        (
            state.client.ui.filter.text.clone(),
            state.client.filter_index(),
            state.client.chapter_labels(),
        )
    }) else {
        return;
    };

    let search = TextField::new(layout.search, 64)
        .value(search_text)
        .hint(Text::literal("Search quests"))
        .on_change(|value, _host| {
            with_state(|state| {
                state.client.set_search(value);
                state.shown_revision = state.client.revision;
            });
        });
    event.widgets.add_text_field(search);

    let filter_button = Button::new(
        layout.filter,
        Text::literal(FILTER_LABELS[filter.min(FILTER_LABELS.len() - 1)]),
        |state, _host| {
            let index = with_state(|screen| {
                let index = (screen.client.filter_index() + 1) % FILTER_LABELS.len();
                screen.client.set_filter(index);
                screen.shown_revision = screen.client.revision;
                index
            })
            .unwrap_or(0);
            state.message = Text::literal(FILTER_LABELS[index.min(FILTER_LABELS.len() - 1)]);
        },
    );
    let filter_id = event.widgets.add_button(filter_button);

    event.widgets.add_button(Button::new(
        layout.fit,
        Text::literal("Fit"),
        |_button, _host| {
            with_state(|state| {
                state.client.apply(UiIntent::FitChapter);
            });
        },
    ));
    event.widgets.add_button(Button::new(
        layout.detect,
        Text::literal("Detect"),
        |_button, host| {
            let effects =
                with_state(|state| state.client.apply(UiIntent::RequestDetect { quest: None }))
                    .unwrap_or_default();
            send_effects(host, effects);
        },
    ));
    event.widgets.add_button(Button::new(
        layout.claim_all,
        Text::literal("Claim all"),
        |_button, host| {
            let effects =
                with_state(|state| state.client.apply(UiIntent::ClaimAll)).unwrap_or_default();
            send_effects(host, effects);
        },
    ));
    event.widgets.add_button(Button::new(
        layout.party,
        Text::literal("Party"),
        |_button, _host| {
            with_state(|state| {
                state.tab = match state.tab {
                    Tab::Quests => Tab::Party,
                    Tab::Party => Tab::Quests,
                };
                state.relayout();
            });
        },
    ));
    event.widgets.add_button(Button::new(
        layout.close,
        Text::literal("Close"),
        |_button, host| {
            host.mod_screen_close(MOD_ID);
        },
    ));

    let chapter_ids = mount_chapters(event.widgets, &layout, &labels);
    let graph_id = event.widgets.add_widget(Box::new(GraphWidget));
    with_state(|state| {
        state.chapter_ids = chapter_ids;
        state.filter_id = Some(filter_id);
        state.graph_id = Some(graph_id);
        state.shown_revision = state.client.revision;
    });
}

/// Paint the panel background. This runs before the widgets, so it never covers them.
pub fn on_background(draw: &mut dyn DrawContext, screen: &mod_api::ScreenView<'_>) {
    if screen.mod_screen != Some(MOD_ID) {
        return;
    }
    let [_, _, width, height] = screen.rect;
    let layout = layout(width, height);
    draw.draw_menu_background_with_piping(layout.panel, false, true);
    draw.draw_menu_background_with_piping(layout.list, false, true);
}

/// Draw the header, the waiting state, the party page and the graph tooltip.
pub fn on_render(event: &mut ScreenRenderPostEvent<'_>) {
    if event.screen.mod_screen != Some(MOD_ID) {
        return;
    }
    let [_, _, width, height] = event.screen.rect;
    let screen_layout = layout(width, height);

    let Some(paint) = with_state(|state| {
        state.layout = screen_layout;
        state.relayout();
        Paint {
            synced: state.client.synced(),
            title: state.client.active_chapter_title().to_owned(),
            status: state.client.sync_status(),
            tab: state.tab,
            party: state
                .client
                .party
                .as_ref()
                .map(|party| {
                    format!(
                        "{} · leader {} · {} member(s) · {} completed",
                        party.name.as_deref().unwrap_or("Party"),
                        party.leader,
                        party.members.len(),
                        party.completed.len()
                    )
                })
                .unwrap_or_else(|| "no party".to_owned()),
            error: state
                .client
                .error
                .as_ref()
                .map(|(code, message)| format!("{code}: {message}")),
            tooltip: state.hover.clone().and_then(|id| {
                state.client.canvas().and_then(|canvas| {
                    canvas.node(&id).map(|node| {
                        (
                            node.title.clone(),
                            node.status.label().to_owned(),
                            node.done_tasks,
                            node.total_tasks,
                        )
                    })
                })
            }),
            tooltip_at: state.tooltip_at,
            body: state.graph_rect,
        }
    }) else {
        return;
    };

    let draw = &mut event.draw;
    let [x, y] = screen_layout.header;
    draw.text(
        match paint.tab {
            Tab::Quests => "Quest Book",
            Tab::Party => "Quest Book — Party",
        },
        [x, y],
        0xFFFF_FFFF,
        true,
    );

    if !paint.synced {
        draw.text(
            "The quest book is not synchronized yet — waiting for the server snapshot…",
            [paint.body[0] + 8.0, paint.body[1] + 8.0],
            0xFFFF_E0A0,
            true,
        );
    } else {
        draw.text(
            &paint.title,
            [paint.body[0] + 4.0, paint.body[1] + 4.0],
            0xFFFF_FFFF,
            true,
        );
        draw.text(
            &paint.status,
            [paint.body[0] + 4.0, paint.body[1] + 16.0],
            0xFFA0_A0A0,
            false,
        );
    }

    if paint.tab == Tab::Party {
        draw.text(
            &paint.party,
            [paint.body[0] + 8.0, paint.body[1] + 32.0],
            0xFFFF_FFFF,
            true,
        );
        draw.text(
            "Party controls are read-only in Run 1.",
            [paint.body[0] + 8.0, paint.body[1] + 48.0],
            0xFFA0_A0A0,
            false,
        );
    }
    if let Some(error) = &paint.error {
        draw.text(
            error,
            [paint.body[0] + 8.0, paint.body[1] + 64.0],
            0xFFFF_8080,
            false,
        );
    }

    if let Some((title, status, done, total)) = &paint.tooltip {
        let first = format!("{title}  [{status}]");
        let second = format!("{done}/{total} tasks");
        let width = draw.text_width(&first).max(draw.text_width(&second));
        let size = (width as i32 + 12, 32);
        let [screen_w, screen_h] = draw.size();
        let screen = Rect::new(0, 0, screen_w as i32, screen_h as i32);
        let desired = (
            paint.tooltip_at.0 + 10,
            paint.tooltip_at.1.saturating_sub(size.1 + 6),
        );
        let (tx, ty) = crate::ui::clamp_tooltip(desired, size, screen);
        let lines = [Text::literal(first), Text::literal(second)];
        let _ = draw.gui_tooltip(&lines, [tx as f32, ty as f32]);
    }
}

struct Paint {
    synced: bool,
    title: String,
    status: String,
    tab: Tab,
    party: String,
    error: Option<String>,
    tooltip: Option<(String, String, u32, u32)>,
    tooltip_at: (i32, i32),
    body: [f32; 4],
}

/// Per-tick work: request a missing snapshot, and rebuild the sidebar and the panes when a packet
/// landed or the selection changed while the screen is open.
pub fn on_tick(host: &mut dyn ClientHost) {
    if host.mod_screen() != Some(MOD_ID) {
        return;
    }
    request_snapshot(host);

    let Some((layout, labels, revision, graph, detail)) = with_state(|state| {
        state.relayout();
        if state.shown_revision == state.client.revision {
            return None;
        }
        Some((
            state.layout,
            state.client.chapter_labels(),
            state.client.revision,
            state.graph_rect,
            state.detail_rect,
        ))
    })
    .flatten() else {
        return;
    };

    let Some(widgets) = host.screen_widgets() else {
        return;
    };
    let previous = with_state(|state| std::mem::take(&mut state.chapter_ids)).unwrap_or_default();
    for id in previous {
        widgets.remove(id);
    }
    let chapter_ids = mount_chapters(widgets, &layout, &labels);
    let (graph_id, detail_id) =
        with_state(|state| (state.graph_id, state.detail_id)).unwrap_or((None, None));
    if let Some(id) = graph_id {
        widgets.set_bounds(id, graph);
    }
    if let Some(id) = detail_id {
        widgets.set_bounds(id, detail);
    }
    with_state(|state| {
        state.chapter_ids = chapter_ids;
        state.shown_revision = revision;
    });
}
