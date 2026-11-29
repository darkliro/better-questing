//! `QuestScreen`: the thin renderer over [`crate::client::ClientQuestState`].
//!
//! The screen owns no quest logic. It mounts typed Sunrise widgets, forwards their callbacks as
//! `UiIntent`s to the core cache, and paints the resulting view models. Hit-testing, pan/zoom
//! thresholds, culling and the detail row layout all live in `crate::ui`; networking lives in
//! `native.rs`.
//!
//! Vanilla widgets carry the chrome the fork re-exports from `mod_api`:
//!
//! - [`SelectionList`] for the chapter sidebar, the party members and the received invitations;
//! - [`CycleButton`] for the `All / Available / Completed` filter;
//! - [`Checkbox`] for the quest's checkbox tasks;
//! - [`ScrollPanel`] for the scrolling detail content, with [`StringWidget`] and
//!   [`MultiLineTextWidget`] for the header, the badges and the wrapped description.
//!
//! The quest graph and the party-free detail frame stay custom [`ScreenWidget`]s: their geometry,
//! culling and hit-testing are core view-model work, not renderer work.

use std::sync::Mutex;

use mod_api::{
    Button, Checkbox, ClientHost, CycleButton, DrawContext, Identifier, MultiLineTextWidget,
    ScreenInitPostEvent, ScreenRenderPostEvent, ScreenWidget, ScreenWidgetId, ScreenWidgets,
    ScrollPanel, SelectionList, StringWidget, Text, TextField,
};

use crate::client::{ClientQuestState, FILTER_LABELS};
use crate::id::{PlayerId, QuestId};
use crate::net::{ClientQuestPacket, PartyAction, ServerQuestPacket};
use crate::party::PartyInviteInfo;
use crate::ui::{
    CanvasViewport, DEFAULT_VIEW, DetailAction, DetailLayout, DetailRowKind, DragGesture,
    DragOutcome, EdgeState, PartyView, QuestDetailView, QuestVisualState, Rect, UiEffect, UiIntent,
    detail_action_at, detail_layout, DETAIL_PAD,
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
    pin: [f32; 4],
    party: [f32; 4],
    close: [f32; 4],
    detect: [f32; 4],
    claim_all: [f32; 4],
    header: [f32; 2],
    list: [f32; 4],
    body: [f32; 4],
}

/// The rectangles of the party page, in GUI pixels.
///
/// Both party modes (in a party, invited to one) share the same skeleton: a field and its primary
/// action on top, a selection list under it, and two more actions at the bottom.
#[derive(Clone, Copy, Debug)]
struct PartyLayout {
    header: [f32; 4],
    status: [f32; 4],
    field: [f32; 4],
    primary: [f32; 4],
    list: [f32; 4],
    secondary: [f32; 4],
    tertiary: [f32; 4],
}

/// The graph and detail rectangles inside the central body.
fn panes(layout: &Layout, show_detail: bool) -> ([f32; 4], [f32; 4]) {
    let body = layout.body;
    if !show_detail {
        return (body, [body[0] + body[2], body[1], 0.0, body[3]]);
    }
    // A detail pane is useful at every window size. Above 240 px the body splits into a
    // graph plus a compact detail column; below it the detail takes the whole body and the
    // pane shows a Back button (the graph is one click away, not unreachable).
    if body[2] >= 240.0 {
        let detail_width = (body[2] * 0.45)
            .clamp(150.0, 240.0)
            .min((body[2] - 80.0).max(0.0));
        let graph_width = (body[2] - detail_width - 8.0).max(0.0);
        let graph = [body[0], body[1], graph_width, body[3]];
        let detail = [
            body[0] + graph_width + 8.0,
            body[1],
            (body[2] - graph_width - 8.0).max(0.0),
            body[3],
        ];
        (graph, detail)
    } else {
        (
            [body[0] + body[2], body[1], 0.0, body[3]],
            body,
        )
    }
}

/// The "← Back" target painted when the detail pane covers the graph.
fn compact_back(layout: &DetailLayout) -> Rect {
    Rect::new(layout.panel.x + DETAIL_PAD, layout.panel.y + 4, 62, 15)
}

/// The gap between two toolbar controls, in GUI pixels.
const BAR_GAP: f32 = 4.0;

/// The strip above the graph that holds the chapter title and its status line.
const GRAPH_HEADER: f32 = 30.0;

fn layout(width: f32, height: f32) -> Layout {
    let width = width.max(240.0);
    let height = height.max(180.0);
    let panel = [8.0, 8.0, width - 16.0, height - 16.0];
    let top = panel[1] + 8.0;
    let row = 20.0;
    let left = panel[0] + 8.0;
    let right = panel[0] + panel[2] - 8.0;
    // The right-hand cluster is anchored to the panel's right edge. Its buttons shrink with the
    // window so the left-hand search/filter/Fit group always gets a real share of the row.
    let compact = ((width - 40.0) / 480.0).clamp(0.4, 1.0);
    let button = (40.0 + 18.0 * compact).clamp(36.0, 58.0);
    let close = [right - button, top, button, row];
    let party = [close[0] - BAR_GAP - button, top, button, row];
    let detect = [party[0] - BAR_GAP - button, top, button, row];
    let claim_width = (button + 8.0).clamp(44.0, 66.0);
    let claim_all = [detect[0] - BAR_GAP - claim_width, top, claim_width, row];

    // Left cluster: Search, the filter cycle button and Fit share what the right cluster left.
    // `Fit` is dropped first, then the search field and the filter split the remainder, so no
    // control is ever drawn over another and nothing is clipped at the panel edge.
    let available = (claim_all[0] - BAR_GAP - left).max(0.0);
    let wanted_search = 96.0;
    let wanted_filter = 76.0;
    let fit_width = 28.0;
    let (search_width, filter_width, fit_width) =
        if available >= wanted_search + BAR_GAP + wanted_filter + BAR_GAP + fit_width {
            let rest = available - fit_width - BAR_GAP;
            (
                (rest - BAR_GAP - wanted_filter).clamp(0.0, 200.0),
                wanted_filter,
                fit_width,
            )
        } else if available >= wanted_search + BAR_GAP + wanted_filter {
            (
                (available - BAR_GAP - wanted_filter).clamp(0.0, 200.0),
                wanted_filter,
                0.0,
            )
        } else if available > BAR_GAP {
            let rest = available - BAR_GAP;
            let search = (rest * 0.45).max(0.0);
            (search, (rest - search).max(0.0), 0.0)
        } else {
            (available.max(0.0), 0.0, 0.0)
        };
    let search = [left, top, search_width, row];
    let filter = [left + search_width + BAR_GAP, top, filter_width, row];
    let fit = [filter[0] + filter_width + BAR_GAP, top, fit_width, row];

    let list_width = (panel[2] * 0.32).clamp(150.0, 280.0);
    // The pin quick-jump lives in the sidebar's title row, where it never competes with the
    // toolbar budget, and is reachable at every supported width.
    let pin = [panel[0] + 16.0 + list_width - 22.0, top + 28.0, 20.0, 14.0];
    Layout {
        panel,
        search,
        filter,
        fit,
        pin,
        party,
        close,
        detect,
        claim_all,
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

/// Whether a toolbar rectangle is actually mounted and drawn.
fn visible(rect: [f32; 4]) -> bool {
    rect[2] > 0.5 && rect[3] > 0.5
}

fn party_layout(layout: &Layout) -> PartyLayout {
    let [x, y, w, h] = layout.body;
    let pad = 8.0;
    let inner = (w - pad * 2.0).max(40.0);
    let top = y + 34.0;
    let field_w = (inner * 0.42).clamp(80.0, 220.0);
    let bottom = (y + h - 22.0).max(top + 44.0);
    PartyLayout {
        header: [x + pad, y + 2.0, inner, 12.0],
        status: [x + pad, y + 16.0, inner, 12.0],
        field: [x + pad, top, field_w, 20.0],
        primary: [x + pad + field_w + 6.0, top, 76.0, 20.0],
        list: [
            x + pad,
            top + 24.0,
            inner,
            (bottom - 6.0 - (top + 24.0)).max(24.0),
        ],
        secondary: [x + pad, bottom, 76.0, 20.0],
        tertiary: [x + pad + 82.0, bottom, 76.0, 20.0],
    }
}

/// The row height of the chapter sidebar and the party lists, in GUI pixels.
const LIST_ROW: f32 = 20.0;

/// A node being dragged in edit mode: its id, original graph position, press point.
type DragNode = (QuestId, (i32, i32), (i32, i32));

/// The widgets the screen mounts and unmounts as one batch.
#[derive(Default)]
struct Mounted {
    /// Everything to remove on the next remount, search field and top-bar buttons included.
    owned: Vec<ScreenWidgetId>,
    /// The filter cycle button, kept so its index can be synced without a remount.
    filter: Option<ScreenWidgetId>,
    /// One checkbox per task, `None` for the tasks that are not checkboxes.
    tasks: Vec<Option<ScreenWidgetId>>,
}

/// A read-only snapshot of everything the widget tree is built from.
///
/// Building widgets under the global state lock would deadlock: the callbacks they own take the
/// lock again. So the state is copied out once, the lock released, and the tree built from the copy.
struct MountData {
    tab: Tab,
    layout: Layout,
    party: PartyLayout,
    search: String,
    filter: usize,
    labels: Vec<String>,
    active_chapter: Option<usize>,
    detail: Option<QuestDetailView>,
    detail_rows: Vec<(usize, [f32; 4])>,
    detail_content: [f32; 4],
    party_view: Option<PartyView>,
    invites: Vec<PartyInviteInfo>,
    party_name: String,
    party_player: String,
    member_sel: Option<usize>,
    invite_sel: Option<usize>,
}

struct ScreenState {
    client: ClientQuestState,
    tab: Tab,
    layout: Layout,
    graph_rect: [f32; 4],
    detail_rect: [f32; 4],
    mounted: Mounted,
    shown_revision: u64,
    /// The chapter whose camera was last framed automatically.
    fitted_chapter: Option<crate::id::ChapterId>,
    /// Bumped whenever the mounted tree is stale (tab switch, `Esc`, resize).
    epoch: u64,
    mounted_epoch: u64,
    snapshot_requested: bool,
    detail_scroll: i32,
    detail_for: Option<QuestId>,
    hover: Option<QuestId>,
    tooltip_at: (i32, i32),
    gesture: DragGesture,
    /// While edit mode is on, the quest under a press, its original position and the press.
    drag_node: Option<DragNode>,
    /// The live position of the node being dragged in edit mode.
    edit_preview: Option<(QuestId, (i32, i32))>,
    party_name: String,
    party_player: String,
    member_sel: Option<usize>,
    invite_sel: Option<usize>,
    viewer_checked: bool,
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
            mounted: Mounted::default(),
            shown_revision: 0,
            fitted_chapter: None,
            epoch: 0,
            mounted_epoch: 0,
            snapshot_requested: false,
            detail_scroll: 0,
            detail_for: None,
            hover: None,
            tooltip_at: (0, 0),
            gesture: DragGesture::default(),
            drag_node: None,
            edit_preview: None,
            party_name: String::new(),
            party_player: String::new(),
            member_sel: None,
            invite_sel: None,
            viewer_checked: false,
        }
    }

    /// Recompute the panes and the camera rectangle from the current selection.
    fn relayout(&mut self) {
        let show_detail = self.tab == Tab::Quests && self.client.detail().is_some();
        let (graph, detail) = panes(&self.layout, show_detail);
        // The chapter title and status line live above the canvas, never over a node.
        let graph = [
            graph[0],
            graph[1] + GRAPH_HEADER,
            graph[2],
            (graph[3] - GRAPH_HEADER).max(0.0),
        ];
        self.graph_rect = graph;
        self.detail_rect = detail;
        let view = Rect::new(
            graph[0] as i32,
            graph[1] as i32,
            graph[2].max(0.0) as i32,
            graph[3].max(0.0) as i32,
        );
        self.client.set_viewport(view);
        // Frame the chapter the first time it is shown, and on every chapter switch. A manual
        // pan or zoom on the same chapter survives later snapshots.
        if self.client.synced() && self.fitted_chapter != self.client.ui.active_chapter {
            // A cross-chapter jump already centred its target node; keep that camera instead
            // of fitting the whole chapter over it.
            if !self.client.take_pending_focus() {
                self.client.apply(UiIntent::FitChapter);
            }
            self.fitted_chapter = self.client.ui.active_chapter.clone();
        }
        let selected = self.client.detail().map(|detail| detail.quest);
        if selected != self.detail_for {
            self.detail_for = selected;
            self.detail_scroll = 0;
        }
    }

    /// Ask for a remount on the next tick.
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Switch the central pane, keeping the camera, the chapter and the selection.
    fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.detail_scroll = 0;
        self.relayout();
        self.invalidate();
    }

    /// One `Esc` press: close the innermost open layer. Returns whether it was consumed.
    fn escape(&mut self) -> bool {
        if self.tab == Tab::Party {
            self.set_tab(Tab::Quests);
            return true;
        }
        if self.client.detail().is_some() {
            self.client.apply(UiIntent::ClearSelection);
            self.relayout();
            self.invalidate();
            return true;
        }
        false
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

/// Learn the local player's identity once so the core can project the party panel.
fn sync_viewer(host: &mut dyn ClientHost) {
    let done = with_state(|state| std::mem::replace(&mut state.viewer_checked, true));
    if done != Some(false) {
        return;
    }
    let Some(player) = host.local_player() else {
        // Not in a world yet: try again on the next tick.
        with_state(|state| state.viewer_checked = false);
        return;
    };
    let name = player
        .entity()
        .name(host)
        .unwrap_or_else(|| player.uuid().to_string());
    let identity = PlayerId::new(name)
        .or_else(|_| PlayerId::new(player.uuid().to_string()))
        .ok();
    if let Some(identity) = identity {
        with_state(|state| state.client.set_viewer(identity));
    }
}

/// Open the book screen, requesting a snapshot first when nothing is cached.
pub fn open(host: &mut dyn ClientHost) {
    if host.mod_screen() == Some(MOD_ID) {
        return;
    }
    sync_viewer(host);
    request_snapshot(host);
    let _ = host.mod_screen_open(MOD_ID);
}

/// One `Esc` press over the book screen. Returns `true` when the screen took it.
pub fn escape() -> bool {
    with_state(ScreenState::escape).unwrap_or(false)
}

/// The packet one core effect becomes, or `None` for a purely local effect.
fn packet_for(effect: UiEffect) -> Option<ClientQuestPacket> {
    match effect {
        UiEffect::SnapshotRequested => Some(ClientQuestPacket::RequestSnapshot),
        UiEffect::Detect { quest } => Some(ClientQuestPacket::Detect { quest }),
        UiEffect::Check { quest, task } => Some(ClientQuestPacket::Check { quest, task }),
        UiEffect::Submit { quest, task } => Some(ClientQuestPacket::Submit { quest, task }),
        UiEffect::Claim { quest, choice } => Some(ClientQuestPacket::Claim { quest, choice }),
        UiEffect::ClaimAll => Some(ClientQuestPacket::ClaimAll),
        UiEffect::Party(action) => Some(ClientQuestPacket::Party(action)),
        UiEffect::ChapterChanged(_)
        | UiEffect::QuestSelected(_)
        | UiEffect::SearchChanged(_)
        | UiEffect::ViewportChanged => None,
    }
}

/// Forward the effects the core produced to the server, exactly as `docs/UI_INTEGRATION.md`
/// describes. Local effects (selection, search, viewport) need no packet.
fn send_effects(host: &mut dyn ClientHost, effects: Vec<UiEffect>) {
    for effect in effects {
        if let Some(packet) = packet_for(effect) {
            send_client_packet(host, &packet);
        }
    }
}

/// Apply one party action and forward its packet.
fn party_action(host: &mut dyn ClientHost, action: PartyAction) {
    let effects =
        with_state(|state| state.client.apply(UiIntent::PartyAction(action))).unwrap_or_default();
    send_effects(host, effects);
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

/// The fallback mark painted in a node that has no item icon.
fn status_glyph(state: QuestVisualState) -> (&'static str, u32) {
    match state {
        QuestVisualState::Locked => ("?", 0xFF9A9AA8),
        QuestVisualState::Unlocked => ("!", 0xFFCFE4FF),
        QuestVisualState::InProgress => ("…", 0xFFFFD24A),
        QuestVisualState::Claimable => ("!", 0xFFFFF08A),
        QuestVisualState::Completed => ("✓", 0xFF9AF0A4),
        QuestVisualState::Repeatable => ("↻", 0xFFD6C0FF),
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
    icon: Option<String>,
    percent: u8,
    status: QuestVisualState,
    selected: bool,
    matched: bool,
    main: bool,
}

/// One edge, already projected to orthogonal screen segments.
struct EdgeDraw {
    segments: Vec<[f32; 4]>,
    color: u32,
    /// Arrow tip at the dependent node and the direction the edge arrives from.
    tip: (f32, f32, i32, i32),
}

/// A horizontal 2-pixel segment between two x coordinates.
fn hseg(x1: i32, x2: i32, y: i32) -> [f32; 4] {
    let (a, b) = if x1 <= x2 { (x1, x2) } else { (x2, x1) };
    [a as f32, (y - 1) as f32, (b - a) as f32, 2.0]
}

/// A vertical 2-pixel segment between two y coordinates.
fn vseg(x: i32, y1: i32, y2: i32) -> [f32; 4] {
    let (a, b) = if y1 <= y2 { (y1, y2) } else { (y2, y1) };
    [(x - 1) as f32, a as f32, 2.0, (b - a) as f32]
}

/// Orthogonal routing between two projected node rectangles.
///
/// The edge leaves the side that faces its target, so right-to-left and bottom-to-top
/// prerequisites keep their direction instead of collapsing into a zero-length segment.
fn edge_segments(from: &Rect, to: &Rect) -> Vec<[f32; 4]> {
    let (fcx, fcy) = from.center();
    let (tcx, tcy) = to.center();
    if (tcx - fcx).abs() >= (tcy - fcy).abs() {
        let (sx, tx) = if tcx >= fcx {
            (from.x + from.w, to.x)
        } else {
            (from.x, to.x + to.w)
        };
        let mid = (sx + tx) / 2;
        vec![hseg(sx, mid, fcy), vseg(mid, fcy, tcy), hseg(mid, tx, tcy)]
    } else {
        let (sy, ty) = if tcy >= fcy {
            (from.y + from.h, to.y)
        } else {
            (from.y, to.y + to.h)
        };
        let mid = (sy + ty) / 2;
        vec![vseg(fcx, sy, mid), hseg(fcx, tcx, mid), vseg(tcx, mid, ty)]
    }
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
        let filter = state.client.ui.filter.clone();
        let preview = state.edit_preview.clone();
        let filtering = !filter.text.is_empty() || !filter.statuses.is_empty();
        let mut positions = Vec::new();
        let mut nodes = Vec::new();
        for node in viewport
            .visible_nodes(&canvas)
            .into_iter()
            .filter(|node| filter.matches(node))
        {
            let source = match &preview {
                Some((id, (x, y))) if id == &node.id => {
                    crate::ui::Rect::new(*x, *y, node.rect.w, node.rect.h)
                }
                _ => node.rect,
            };
            let Some(rect) = viewport.world_rect_to_screen(&source) else {
                continue;
            };
            let (fill, border) = node_colors(node.status);
            positions.push((node.id.clone(), rect));
            nodes.push(NodeDraw {
                id: node.id.clone(),
                rect: [rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32],
                fill,
                border,
                icon: node.icon.as_ref().map(ToString::to_string),
                percent: node.percent,
                status: node.status,
                selected: selected.as_ref() == Some(&node.id),
                matched: filtering,
                main: node.is_main,
            });
        }
        let mut edges = Vec::new();
        for edge in viewport.visible_edges(&canvas) {
            let Some((_, from)) = positions.iter().find(|(id, _)| id == &edge.from) else {
                continue;
            };
            let Some((_, to)) = positions.iter().find(|(id, _)| id == &edge.to) else {
                continue;
            };
            let segments = edge_segments(from, to);
            let (fcx, fcy) = from.center();
            let (tcx, tcy) = to.center();
            let tip = if tcx > fcx {
                (to.x as f32, tcy as f32, 1, 0)
            } else if tcx < fcx {
                ((to.x + to.w) as f32, tcy as f32, -1, 0)
            } else if tcy > fcy {
                (tcx as f32, to.y as f32, 0, 1)
            } else {
                (tcx as f32, (to.y + to.h) as f32, 0, -1)
            };
            edges.push(EdgeDraw {
                segments,
                color: edge_color(edge.state, edge.style == crate::ui::EdgeStyle::Dashed),
                tip,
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

fn paint_graph(
    host: &dyn ClientHost,
    draw: &mut dyn DrawContext,
    view: Rect,
    nodes: &[NodeDraw],
    edges: &[EdgeDraw],
) {
    draw.draw_menu_background_with_piping(
        [view.x as f32, view.y as f32, view.w as f32, view.h as f32],
        false,
        true,
    );
    let clip = [view.x as f32, view.y as f32, view.w as f32, view.h as f32];
    let _ = draw.with_scissor(clip, &mut |scoped| {
        // A faint grid gives the camera a sense of motion without competing with the nodes.
        let grid = 32.0;
        let mut gx = view.x as f32;
        while gx < view.x as f32 + view.w as f32 {
            scoped.fill([gx, view.y as f32, 1.0, view.h as f32], 0x10FF_FFFF);
            gx += grid;
        }
        let mut gy = view.y as f32;
        while gy < view.y as f32 + view.h as f32 {
            scoped.fill([view.x as f32, gy, view.w as f32, 1.0], 0x10FF_FFFF);
            gy += grid;
        }
        for edge in edges {
            for segment in &edge.segments {
                scoped.fill(*segment, edge.color);
            }
            // A small chevron marks the dependent end, so direction survives orthogonal routing.
            let (tx, ty, dx, _dy) = edge.tip;
            if dx != 0 {
                scoped.fill([tx - 4.0, ty - 3.0, 2.0, 6.0], edge.color);
                scoped.fill([tx - 6.0, ty - 1.0, 2.0, 2.0], edge.color);
            } else {
                scoped.fill([tx - 3.0, ty - 4.0, 6.0, 2.0], edge.color);
                scoped.fill([tx - 1.0, ty - 6.0, 2.0, 2.0], edge.color);
            }
        }
        for node in nodes {
            let [x, y, w, h] = node.rect;
            // A one-pixel drop shadow lifts the node off the grid; the inner top line reads
            // as a highlight, which keeps the six states distinct even at 24x24.
            scoped.fill([x + 1.0, y + 2.0, w, h], 0x5000_0000);
            if node.selected {
                scoped.fill([x - 2.0, y - 2.0, w + 4.0, 2.0], 0x60FF_D24A);
                scoped.fill([x - 2.0, y + h, w + 4.0, 2.0], 0x60FF_D24A);
                scoped.fill([x - 2.0, y - 2.0, 2.0, h + 4.0], 0x60FF_D24A);
                scoped.fill([x + w, y - 2.0, 2.0, h + 4.0], 0x60FF_D24A);
            }
            scoped.fill(node.rect, node.fill);
            scoped.fill([x + 1.0, y + 1.0, (w - 2.0).max(1.0), 1.0], 0x30FF_FFFF);
            let border = if node.selected {
                0xFFFF_FFFF
            } else {
                node.border
            };
            scoped.fill([x, y, w, 1.0], border);
            scoped.fill([x, y + h - 1.0, w, 1.0], border);
            scoped.fill([x, y, 1.0, h], border);
            scoped.fill([x + w - 1.0, y, 1.0, h], border);
            // A search or filter match gets a gold top edge so the remaining nodes stand out.
            if node.matched {
                scoped.fill([x + 1.0, y + 1.0, (w - 2.0).max(1.0), 2.0], 0xFFFF_D24A);
            }
            // The node is too small for a readable title: paint the quest's item icon, or a
            // status mark when it has none. The full title and task counts are in the tooltip.
            let inner = [x + 3.0, y + 3.0, (w - 6.0).max(1.0), (h - 8.0).max(1.0)];
            let item = node
                .icon
                .as_deref()
                .and_then(|icon| Identifier::parse(icon).ok())
                .and_then(|id| host.item_key(&id));
            let painted = item.is_some_and(|key| {
                let side = inner[2].min(inner[3]);
                scoped.item(
                    key,
                    [
                        inner[0] + (inner[2] - side) / 2.0,
                        inner[1] + (inner[3] - side) / 2.0,
                    ],
                    side,
                )
            });
            if !painted {
                let (glyph, colour) = status_glyph(node.status);
                let width = scoped.text_width(glyph);
                scoped.text(
                    glyph,
                    [
                        x + ((w - width) / 2.0).max(1.0),
                        y + (h - 10.0).max(1.0) / 2.0,
                    ],
                    colour,
                    true,
                );
            }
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
                // `isMain` quests get a doubled gold frame, matching BetterQuesting's
                // emphasised major-quest nodes without changing their silhouette.
                scoped.fill([x + 1.0, y + 1.0, (w - 2.0).max(1.0), 1.0], 0xFFFF_D24A);
                scoped.fill(
                    [x + 1.0, y + h - 2.0, (w - 2.0).max(1.0), 1.0],
                    0xFFFF_D24A,
                );
                scoped.fill([x + 1.0, y + 1.0, 1.0, (h - 2.0).max(1.0)], 0xFFFF_D24A);
                scoped.fill(
                    [x + w - 2.0, y + 1.0, 1.0, (h - 2.0).max(1.0)],
                    0xFFFF_D24A,
                );
            }
        }
        if with_state(|state| state.client.edit_mode).unwrap_or(false) {
            scoped.fill(
                [view.x as f32, view.y as f32, view.w as f32, 16.0],
                0xE020_3040,
            );
            scoped.text(
                "EDIT MODE — drag a node to move it",
                [view.x as f32 + 6.0, view.y as f32 + 4.0],
                0xFFFF_D24A,
                true,
            );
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
        host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        mouse: [f32; 2],
        _hovered: bool,
        _focused: bool,
        _partial_tick: f32,
    ) {
        let Some((view, nodes, edges, _)) = graph_frame() else {
            return;
        };
        paint_graph(host, draw, view, &nodes, &edges);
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
                if state.client.edit_mode {
                    let hit = state
                        .client
                        .canvas()
                        .and_then(|canvas| state.client.viewport().quest_at(&canvas, point));
                    if let Some(id) = hit
                        && let Some(canvas) = state.client.canvas()
                        && let Some(node) = canvas.node(&id)
                    {
                        state.drag_node = Some((id, (node.rect.x, node.rect.y), point));
                        state.edit_preview = None;
                    }
                }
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
        let moving = with_state(|state| {
            if !state.client.edit_mode {
                return false;
            }
            let Some((id, original, start)) = state.drag_node.clone() else {
                return false;
            };
            let point = (mouse[0] as i32, mouse[1] as i32);
            if state.gesture.drag(point).is_none() {
                return false;
            }
            let zoom = i64::from(state.client.viewport().zoom).max(1);
            let world_dx =
                i32::try_from(i64::from(point.0 - start.0) * 100 / zoom).unwrap_or(0);
            let world_dy =
                i32::try_from(i64::from(point.1 - start.1) * 100 / zoom).unwrap_or(0);
            state.edit_preview = Some((
                id,
                (
                    original.0.saturating_add(world_dx),
                    original.1.saturating_add(world_dy),
                ),
            ));
            true
        })
        .unwrap_or(false);
        if moving {
            return true;
        }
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
        host: &mut dyn ClientHost,
        mouse: [f32; 2],
        _button: i32,
        _modifiers: u32,
    ) -> bool {
        let point = (mouse[0] as i32, mouse[1] as i32);
        let (outcome, preview) = match with_state(|state| {
            let outcome = state.gesture.end(point);
            let preview = state.edit_preview.take();
            state.drag_node = None;
            (outcome, preview)
        }) {
            Some(pair) => pair,
            None => return false,
        };
        if let Some((quest, (x, y))) = preview {
            send_client_packet(host, &ClientQuestPacket::MoveQuest { quest, x, y });
            return true;
        }
        match outcome {
            DragOutcome::Click { at } => {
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
                    state.invalidate();
                });
                true
            }
            DragOutcome::Dragged => true,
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

/// The `UiIntent` one detail-panel click asks for.
fn intent_for(action: DetailAction) -> UiIntent {
    match action {
        DetailAction::Close => UiIntent::ClearSelection,
        DetailAction::Detect { quest } => UiIntent::RequestDetect { quest: Some(quest) },
        DetailAction::Claim { quest, choice } => UiIntent::ClaimReward { quest, choice },
        DetailAction::CheckTask { quest, task } => UiIntent::ToggleCheckbox { quest, task },
        DetailAction::SubmitTask { quest, task } => UiIntent::SubmitTask { quest, task },
        DetailAction::Back => UiIntent::HistoryBack,
        DetailAction::Forward => UiIntent::HistoryForward,
        DetailAction::TogglePin { quest } => UiIntent::TogglePin { quest },
        DetailAction::Choice { quest, choice } => UiIntent::SelectChoice { quest, choice },
        DetailAction::OpenQuest { quest } => UiIntent::SelectQuest(quest),
    }
}

fn frect(rect: &Rect) -> [f32; 4] {
    [rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32]
}

fn rect_of(rect: [f32; 4]) -> Rect {
    Rect::new(
        rect[0] as i32,
        rect[1] as i32,
        rect[2] as i32,
        rect[3] as i32,
    )
}

fn button_face(draw: &mut dyn DrawContext, rect: [f32; 4], label: &str, enabled: bool) {
    let fill = if enabled { 0xFF3A6B3A } else { 0xFF3A3A3A };
    let border = if enabled { 0xFF6FD87A } else { 0xFF5A5A5A };
    let [x, y, w, h] = rect;
    draw.fill(rect, fill);
    draw.fill([x, y, w, 1.0], border);
    draw.fill([x, y + h - 1.0, w, 1.0], border);
    draw.fill([x, y, 1.0, h], border);
    draw.fill([x + w - 1.0, y, 1.0, h], border);
    let width = draw.text_width(label);
    draw.text(
        label,
        [x + ((w - width) / 2.0).max(2.0), y + (h - 8.0) / 2.0],
        if enabled { 0xFFFF_FFFF } else { 0xFF9A_9A9A },
        false,
    );
}

/// Paint one detail panel frame: the panel, its header and the scrolling content.
///
/// The content is drawn through a `ScrollPanel`, so the vanilla scrollbar, the clip and the
/// scroll offset come from the widget while the row geometry still comes from `crate::ui`.
fn paint_detail(
    host: &dyn ClientHost,
    draw: &mut dyn DrawContext,
    detail: &QuestDetailView,
    layout: &DetailLayout,
    scroll: i32,
    back_to_graph: bool,
    mouse: [f32; 2],
) {
    let panel = frect(&layout.panel);
    draw.draw_menu_background_with_piping(panel, false, true);

    let header = frect(&layout.header);
    if back_to_graph {
        // The pane covers the graph at very small sizes: an explicit way back beats
        // expecting the player to discover that Escape clears the selection.
        let back = frect(&compact_back(layout));
        draw.fill(back, 0xFF3A4A6A);
        draw.text("← Back", [back[0] + 5.0, back[1] + 4.0], 0xFFFF_FFFF, true);
    } else {
        let title = short_title(&detail.title, header[2]);
        let mut title_widget = StringWidget::new(header, Text::literal(title));
        title_widget.render(host, draw, [0.0; 2], false, false, 0.0);

        let badge_text = detail.visual.label();
        let badge_x = header[0] + draw.text_width(&short_title(&detail.title, header[2])) + 6.0;
        let badge = [badge_x, header[1] + 2.0, (header[2] - 100.0).max(1.0), 9.0];
        let mut badge_widget =
            StringWidget::new(badge, Text::literal(badge_text)).color(0xFFA0_C0E0);
        badge_widget.render(host, draw, [0.0; 2], false, false, 0.0);
    }

    let close = frect(&layout.close);
    draw.fill(close, 0xFF7A2E2E);
    let close_w = draw.text_width("x");
    draw.text(
        "x",
        [close[0] + (close[2] - close_w) / 2.0, close[1] + 5.0],
        0xFFFF_FFFF,
        false,
    );
    for (rect, glyph, enabled, mark_colour) in [
        (layout.pin, "★", true, if detail.pinned { 0xFFFF_D24A } else { 0xFF8A8A96 }),
        (layout.back, "<", detail.can_go_back, 0xFFFF_FFFF),
        (layout.forward, ">", detail.can_go_forward, 0xFFFF_FFFF),
    ] {
        let [x, y, w, h] = frect(&rect);
        draw.fill(
            [x, y, w, h],
            if enabled { 0xFF3A4A6A } else { 0xFF2E2E36 },
        );
        let glyph_w = draw.text_width(glyph);
        draw.text(
            glyph,
            [x + (w - glyph_w) / 2.0, y + 5.0],
            if enabled { mark_colour } else { 0xFF6A6A70 },
            false,
        );
    }

    let content = frect(&layout.content);
    let rows = layout.rows.clone();
    let detail_text = detail.clone();
    let content_height = (layout.max_scroll as f32 + content[3]).max(content[3]);
    let mut scroll_panel = ScrollPanel::new(content, content_height).content(
        move |scoped: &mut dyn DrawContext, _viewport: [f32; 4]| {
            let detail = &detail_text;
            let pointer = (mouse[0] as i32, mouse[1] as i32);
            for row in &rows {
                let x = row.rect.x as f32 + 4.0;
                let y = row.rect.y as f32 + 3.0;
                let interactive = match row.kind {
                    DetailRowKind::Prerequisite(_) | DetailRowKind::Choice { .. } => true,
                    DetailRowKind::Task(index) => detail
                        .tasks
                        .get(index)
                        .is_some_and(|task| task.can_submit || task.can_check),
                    DetailRowKind::Detect => detail.can_detect,
                    DetailRowKind::Claim => detail.can_claim,
                    _ => false,
                };
                if interactive && row.rect.contains(pointer) {
                    scoped.fill(
                        [
                            row.rect.x as f32,
                            row.rect.y as f32,
                            row.rect.w as f32,
                            row.rect.h as f32,
                        ],
                        0x20FF_FFFF,
                    );
                }
                match row.kind {
                    DetailRowKind::Description => {
                        // Painted after the panel, where the borrowed host is in reach.
                    }
                    DetailRowKind::PrerequisitesHeader => {
                        scoped.text("Prerequisites", [x, y], 0xFFFF_D24A, true);
                        scoped.fill(
                            [x, y + 11.0, (row.rect.w as f32 - 8.0).max(1.0), 1.0],
                            0x604A_4A52,
                        );
                    }
                    DetailRowKind::Prerequisite(index) => {
                        let Some(quest) = detail.prerequisites.get(index) else {
                            continue;
                        };
                        scoped.text(
                            &short_title(&format!("-> {quest}"), row.rect.w as f32 - 8.0),
                            [x, y],
                            0xFF9F_C8FF,
                            false,
                        );
                    }
                    DetailRowKind::TasksHeader => {
                        scoped.text("Tasks", [x, y], 0xFFFF_D24A, true);
                        scoped.fill(
                            [x, y + 11.0, (row.rect.w as f32 - 8.0).max(1.0), 1.0],
                            0x604A_4A52,
                        );
                    }
                    DetailRowKind::Task(index) => {
                        let Some(task) = detail.tasks.get(index) else {
                            continue;
                        };
                        if task.can_check {
                            // The mounted `Checkbox` paints the box and its label.
                            continue;
                        }
                        let mut label =
                            format!("{}  {}/{}", task.label, task.current, task.required);
                        if task.can_submit {
                            label.push_str("  [hand in]");
                        }
                        scoped.text(
                            &short_title(&label, row.rect.w as f32 - 8.0),
                            [x, y],
                            if task.done {
                                0xFF8FD18F
                            } else if task.can_submit {
                                0xFFFF_D24A
                            } else {
                                0xFFE0_E0E0
                            },
                            false,
                        );
                        if !task.done && task.required > 0 {
                            scoped.fill(
                                [x, y + 10.0, (row.rect.w as f32 - 10.0).max(1.0), 2.0],
                                0xFF2A2A32,
                            );
                            scoped.fill(
                                [
                                    x,
                                    y + 10.0,
                                    ((row.rect.w as f32 - 10.0) * f32::from(task.percent) / 100.0)
                                        .max(1.0),
                                    2.0,
                                ],
                                0xFFD8A24A,
                            );
                        }
                    }
                    DetailRowKind::RewardsHeader => {
                        scoped.text("Rewards", [x, y], 0xFFFF_D24A, true);
                        scoped.fill(
                            [x, y + 11.0, (row.rect.w as f32 - 8.0).max(1.0), 1.0],
                            0x604A_4A52,
                        );
                    }
                    DetailRowKind::Reward(index) => {
                        let Some(reward) = detail.rewards.get(index) else {
                            continue;
                        };
                        let suffix = if reward.claimed { " (claimed)" } else { "" };
                        let label = format!("- {}{suffix}", reward.label);
                        scoped.text(
                            &short_title(&label, row.rect.w as f32 - 8.0),
                            [x, y],
                            if reward.claimed {
                                0xFF9A9A9A
                            } else {
                                0xFFE0_E0E0
                            },
                            false,
                        );
                    }
                    DetailRowKind::Choice { reward, option } => {
                        let Some(entry) = detail.rewards.get(reward) else {
                            continue;
                        };
                        let Some(label) = entry.options.get(option) else {
                            continue;
                        };
                        let mark = if detail.selected_choice == Some(option) {
                            "(o)"
                        } else {
                            "( )"
                        };
                        scoped.text(&format!("{mark} {label}"), [x, y], 0xFFE0_E0E0, false);
                    }
                    DetailRowKind::Detect => {
                        button_face(scoped, frect(&row.rect), "Detect", detail.can_detect);
                    }
                    DetailRowKind::Claim => {
                        button_face(scoped, frect(&row.rect), "Claim", detail.can_claim);
                    }
                }
            }
        },
    );
    scroll_panel.set_scroll(scroll as f32);
    scroll_panel.render(host, draw, [0.0; 2], false, false, 0.0);

    // The wrapped description is a `MultiLineTextWidget`, drawn over the panel's clip with the
    // host in reach. Its row's height decides how many lines are kept.
    if let Some(row) = layout
        .rows
        .iter()
        .find(|row| row.kind == DetailRowKind::Description)
    {
        let rect = frect(&row.rect);
        if row.rect.intersects(&layout.content) {
            let max_rows = (row.rect.h / 10).max(1) as usize;
            let mut widget =
                MultiLineTextWidget::new(rect, Text::literal(detail.description.clone()))
                    .color(0xFFD0_D0D0)
                    .max_rows(max_rows);
            let _ = draw.with_scissor(content, &mut |scoped| {
                widget.render(host, scoped, [0.0; 2], false, false, 0.0);
            });
        }
    }
}

/// The selected quest's detail panel: description, tasks, rewards and actions.
struct DetailWidget;

impl ScreenWidget for DetailWidget {
    fn bounds(&self) -> [f32; 4] {
        with_state(|state| state.detail_rect).unwrap_or([0.0; 4])
    }

    fn visible(&self) -> bool {
        with_state(|state| {
            state.tab == Tab::Quests
                && state.client.detail().is_some()
                && state.detail_rect[2] > 80.0
        })
        .unwrap_or(false)
    }

    fn render(
        &mut self,
        host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        _mouse: [f32; 2],
        _hovered: bool,
        _focused: bool,
        _partial_tick: f32,
    ) {
        let _ = with_state(|state| {
            let Some(detail) = state.client.detail() else {
                return;
            };
            let panel = rect_of(state.detail_rect);
            let layout = detail_layout(&detail, panel, state.detail_scroll);
            state.detail_scroll = layout.scroll;
            let back_to_graph = state.graph_rect[2] <= 0.5;
            paint_detail(
                host,
                draw,
                &detail,
                &layout,
                state.detail_scroll,
                back_to_graph,
                [state.tooltip_at.0 as f32, state.tooltip_at.1 as f32],
            );
        });
    }

    fn mouse_clicked(
        &mut self,
        host: &mut dyn ClientHost,
        mouse: [f32; 2],
        button: i32,
        _modifiers: u32,
        _double_click: bool,
    ) -> bool {
        if button != 0 {
            return false;
        }
        let point = (mouse[0] as i32, mouse[1] as i32);
        let effects = with_state(|state| {
            if state.tab != Tab::Quests {
                return None;
            }
            let panel = rect_of(state.detail_rect);
            if !panel.contains(point) {
                return None;
            }
            let detail = state.client.detail()?;
            let layout = detail_layout(&detail, panel, state.detail_scroll);
            if state.graph_rect[2] <= 0.5 && compact_back(&layout).contains(point) {
                state.client.apply(UiIntent::ClearSelection);
                state.relayout();
                state.invalidate();
                return Some(Vec::new());
            }
            let action = detail_action_at(&layout, point)?;
            // A completed checkbox task is disabled; the click belongs to nothing.
            if let DetailAction::CheckTask { task, .. } = &action
                && detail
                    .tasks
                    .get(*task as usize)
                    .is_some_and(|task| task.done)
            {
                return Some(Vec::new());
            }
            let effects = state.client.apply(intent_for(action));
            state.relayout();
            Some(effects)
        })
        .flatten();
        if let Some(effects) = effects {
            send_effects(host, effects);
            true
        } else {
            with_state(|state| rect_of(state.detail_rect).contains(point)).unwrap_or(false)
        }
    }

    fn mouse_scrolled(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        scroll: [f64; 2],
        _modifiers: u32,
    ) -> bool {
        let point = (mouse[0] as i32, mouse[1] as i32);
        with_state(|state| {
            if state.tab != Tab::Quests || !rect_of(state.detail_rect).contains(point) {
                return false;
            }
            let Some(detail) = state.client.detail() else {
                return false;
            };
            let panel = rect_of(state.detail_rect);
            let layout = detail_layout(&detail, panel, state.detail_scroll);
            let delta = (scroll[1] * 20.0) as i32;
            state.detail_scroll = (state.detail_scroll - delta).clamp(0, layout.max_scroll);
            true
        })
        .unwrap_or(false)
    }
}

/// A checkbox task's screen row, as the mounted checkbox needs it.
fn task_row(data: &MountedRows, index: usize) -> Option<[f32; 4]> {
    data.rows
        .iter()
        .find(|(task, _)| *task == index)
        .map(|(_, rect)| *rect)
}

/// The task rows of one detail frame, clipped to the content band.
struct MountedRows {
    rows: Vec<(usize, [f32; 4])>,
    content: [f32; 4],
}

impl MountedRows {
    fn visible(&self, rect: [f32; 4]) -> bool {
        let row = Rect::new(
            rect[0] as i32,
            rect[1] as i32,
            rect[2].max(1.0) as i32,
            rect[3].max(1.0) as i32,
        );
        row.intersects(&rect_of(self.content))
    }
}

/// The task rows of `detail` after scrolling, for the mounted checkboxes.
fn task_rows(detail: &QuestDetailView, panel: Rect, scroll: i32) -> MountedRows {
    let layout = detail_layout(detail, panel, scroll);
    let mut rows = Vec::new();
    for row in &layout.rows {
        if let DetailRowKind::Task(index) = row.kind {
            rows.push((index, frect(&row.rect)));
        }
    }
    MountedRows {
        rows,
        content: frect(&layout.content),
    }
}

/// Build the widget tree for one `MountData` snapshot.
fn mount(widgets: &mut dyn ScreenWidgets, data: &MountData) -> Mounted {
    let mut mounted = Mounted::default();
    let layout = &data.layout;

    let top = |widgets: &mut dyn ScreenWidgets, mounted: &mut Mounted| {
        if data.tab == Tab::Quests {
            if visible(layout.pin) {
                let pin = Button::new(layout.pin, Text::literal("★"), |_button, host| {
                    let effects = with_state(|state| {
                        match state.client.ui.selected.clone() {
                            Some(quest) => state.client.apply(UiIntent::TogglePin { quest }),
                            None => {
                                let effects = state.client.apply(UiIntent::JumpToPin);
                                state.relayout();
                                state.invalidate();
                                effects
                            }
                        }
                    })
                    .unwrap_or_default();
                    send_effects(host, effects);
                });
                mounted.owned.push(widgets.add_button(pin));
            }
            if visible(layout.search) {
                let search = TextField::new(layout.search, 64)
                    .value(data.search.clone())
                    .hint(Text::literal("Search quests"))
                    .on_change(|value, _host| {
                        with_state(|state| {
                            state.client.set_search(value);
                        });
                    });
                mounted.owned.push(widgets.add_text_field(search));
            }

            if visible(layout.filter) {
                let values = FILTER_LABELS
                    .iter()
                    .map(|label| Text::literal(*label))
                    .collect::<Vec<_>>();
                let mut filter =
                    CycleButton::new(layout.filter, values).on_change(|index, _host| {
                        with_state(|state| {
                            state.client.set_filter(index);
                            // The sidebar shows per-chapter match counts; a preset click
                            // may relabel rows, and clicking a button cannot lose focus.
                            state.invalidate();
                        });
                    });
                filter.set_index(data.filter.min(FILTER_LABELS.len() - 1));
                let id = widgets.add_widget(Box::new(filter));
                mounted.owned.push(id);
                mounted.filter = Some(id);
            }

            if visible(layout.fit) {
                mounted.owned.push(widgets.add_button(Button::new(
                    layout.fit,
                    Text::literal("Fit"),
                    |_button, _host| {
                        with_state(|state| {
                            state.client.apply(UiIntent::FitChapter);
                        });
                    },
                )));
            }
            if visible(layout.detect) {
                mounted.owned.push(widgets.add_button(Button::new(
                    layout.detect,
                    Text::literal("Detect"),
                    |_button, host| {
                        let effects = with_state(|state| {
                            state.client.apply(UiIntent::RequestDetect { quest: None })
                        })
                        .unwrap_or_default();
                        send_effects(host, effects);
                    },
                )));
            }
            if visible(layout.claim_all) {
                mounted.owned.push(widgets.add_button(Button::new(
                    layout.claim_all,
                    Text::literal("Claim all"),
                    |_button, host| {
                        let effects = with_state(|state| state.client.apply(UiIntent::ClaimAll))
                            .unwrap_or_default();
                        send_effects(host, effects);
                    },
                )));
            }
        }

        mounted.owned.push(widgets.add_button(Button::new(
            layout.party,
            Text::literal(match data.tab {
                Tab::Quests => "Party",
                Tab::Party => "Quests",
            }),
            |_button, _host| {
                with_state(|state| {
                    let tab = match state.tab {
                        Tab::Quests => Tab::Party,
                        Tab::Party => Tab::Quests,
                    };
                    state.set_tab(tab);
                });
            },
        )));
        mounted.owned.push(widgets.add_button(Button::new(
            layout.close,
            Text::literal("Close"),
            |_button, host| {
                host.mod_screen_close(MOD_ID);
            },
        )));
    };
    top(widgets, &mut mounted);

    if data.tab == Tab::Party {
        mount_party(widgets, data, &mut mounted);
        return mounted;
    }

    // The canvas and the detail frame come first: the checkboxes below draw on top of them.
    mounted
        .owned
        .push(widgets.add_widget(Box::new(GraphWidget)));
    mounted
        .owned
        .push(widgets.add_widget(Box::new(DetailWidget)));

    // The chapter sidebar: a real vanilla selection list with its own wheel, drag and keys.
    if data.labels.is_empty() {
        // Nothing to list; the empty state is painted by `on_render`.
    } else {
        let entries = data
            .labels
            .iter()
            .map(|label| Text::literal(short_title(label, layout.list[2] - 12.0)))
            .collect::<Vec<_>>();
        let mut list = SelectionList::new(layout.list, entries, LIST_ROW).row_height(LIST_ROW);
        if let Some(active) = data.active_chapter {
            list.set_selected(Some(active));
        }
        let list = list.on_select(|index, _host| {
            with_state(|state| {
                state.client.select_chapter(index);
                state.relayout();
            });
        });
        mounted.owned.push(widgets.add_widget(Box::new(list)));
    }

    // The task checkboxes sit over the detail panel's rows, on top of the custom frame.
    mounted.tasks = vec![None; data.detail.as_ref().map_or(0, |detail| detail.tasks.len())];
    if let Some(detail) = &data.detail {
        for (index, task) in detail.tasks.iter().enumerate() {
            if !task.can_check {
                continue;
            }
            let Some(rect) = task_row(
                &MountedRows {
                    rows: data.detail_rows.clone(),
                    content: data.detail_content,
                },
                index,
            ) else {
                continue;
            };
            let quest = detail.quest.clone();
            let task_index = task.index;
            let done = task.done;
            let label = format!("{}  {}/{}", task.label, task.current, task.required);
            let checkbox = Checkbox::new(rect, Text::literal(label), done)
                .active(!done)
                .on_change(move |_checked, host| {
                    let effects = with_state(|state| {
                        state.client.apply(UiIntent::ToggleCheckbox {
                            quest: quest.clone(),
                            task: task_index,
                        })
                    })
                    .unwrap_or_default();
                    send_effects(host, effects);
                });
            mounted.tasks[index] = Some(widgets.add_widget(Box::new(checkbox)));
        }
    }

    mounted
}

/// Mount the party page for one snapshot.
fn mount_party(widgets: &mut dyn ScreenWidgets, data: &MountData, mounted: &mut Mounted) {
    let layout = &data.party;

    let header = match &data.party_view {
        Some(party) => {
            let name = party
                .name
                .clone()
                .unwrap_or_else(|| format!("Party {}", party.id));
            format!(
                "{} — {} of {}",
                short_title(&name, layout.header[2] - 4.0),
                if party.is_leader { "leader" } else { "member" },
                party.members.len()
            )
        }
        None => "Not in a party".to_owned(),
    };
    mounted
        .owned
        .push(widgets.add_widget(Box::new(StringWidget::new(
            layout.header,
            Text::literal(header),
        ))));

    let status = match &data.party_view {
        Some(party) => format!(
            "{} invited · {} quest(s) shared complete",
            party.invites.len(),
            party.completed.len()
        ),
        None if data.invites.is_empty() => "Create a party, or wait for an invitation.".to_owned(),
        None => format!(
            "{} invitation(s) waiting — select one and accept it.",
            data.invites.len()
        ),
    };
    mounted.owned.push(
        widgets.add_widget(Box::new(
            StringWidget::new(
                layout.status,
                Text::literal(short_title(&status, layout.status[2] - 4.0)),
            )
            .color(0xFFA0_A0A0),
        )),
    );

    if let Some(party) = &data.party_view {
        let entries = party
            .members
            .iter()
            .map(|member| {
                Text::literal(short_title(
                    &format!(
                        "{}{}{}",
                        if member.leader { "* " } else { "" },
                        member.player,
                        if member.online { "" } else { " (offline)" }
                    ),
                    layout.list[2] - 12.0,
                ))
            })
            .collect::<Vec<_>>();
        let mut list = SelectionList::new(layout.list, entries, LIST_ROW).row_height(LIST_ROW);
        list.set_selected(data.member_sel.filter(|index| *index < party.members.len()));
        let list = list.on_select(|index, _host| {
            with_state(|state| state.member_sel = Some(index));
        });
        mounted.owned.push(widgets.add_widget(Box::new(list)));

        let target = TextField::new(layout.field, 32)
            .value(data.party_player.clone())
            .hint(Text::literal("Player name"))
            .on_change(|value, _host| {
                with_state(|state| state.party_player = value.to_owned());
            });
        mounted.owned.push(widgets.add_text_field(target));

        let invite = widgets.add_button(Button::new(
            layout.primary,
            Text::literal("Invite"),
            |_button, host| {
                let player =
                    with_state(|state| state.party_player.trim().to_owned()).unwrap_or_default();
                if player.is_empty() {
                    return;
                }
                if let Ok(player) = PlayerId::new(player) {
                    party_action(host, PartyAction::Invite { player });
                    with_state(|state| state.party_player.clear());
                }
            },
        ));
        widgets.set_active(invite, party.is_leader);
        mounted.owned.push(invite);

        mounted.owned.push(widgets.add_button(Button::new(
            layout.secondary,
            Text::literal("Leave"),
            |_button, host| {
                party_action(host, PartyAction::Leave);
            },
        )));

        let can_kick = data
            .member_sel
            .and_then(|index| party.members.get(index))
            .is_some_and(|member| member.can_kick);
        let kick = widgets.add_button(Button::new(
            layout.tertiary,
            Text::literal("Kick"),
            |_button, host| {
                let member = with_state(|state| {
                    let index = state.member_sel?;
                    state
                        .client
                        .party_view
                        .as_ref()?
                        .members
                        .get(index)
                        .map(|member| member.player.clone())
                })
                .flatten();
                if let Some(player) = member {
                    party_action(host, PartyAction::Kick { player });
                }
            },
        ));
        widgets.set_active(kick, can_kick);
        mounted.owned.push(kick);
        return;
    }

    // No party: create one, or answer the invitations received.
    let name = TextField::new(layout.field, 32)
        .value(data.party_name.clone())
        .hint(Text::literal("Group name"))
        .on_change(|value, _host| {
            with_state(|state| state.party_name = value.to_owned());
        });
    mounted.owned.push(widgets.add_text_field(name));

    mounted.owned.push(widgets.add_button(Button::new(
        layout.primary,
        Text::literal("Create"),
        |_button, host| {
            let name = with_state(|state| state.party_name.trim().to_owned()).unwrap_or_default();
            party_action(
                host,
                PartyAction::Create {
                    policy: crate::party::RewardPolicy::PerPlayer,
                },
            );
            // The protocol creates unnamed parties; the field renames it in the same breath.
            if !name.is_empty() {
                party_action(host, PartyAction::Rename { name });
            }
            with_state(|state| state.party_name.clear());
        },
    )));

    if data.invites.is_empty() {
        return;
    }

    let entries = data
        .invites
        .iter()
        .map(|invite| {
            Text::literal(short_title(
                &match &invite.name {
                    Some(name) => format!("{name} — leader {}", invite.leader),
                    None => format!("Party {} — leader {}", invite.party.get(), invite.leader),
                },
                layout.list[2] - 12.0,
            ))
        })
        .collect::<Vec<_>>();
    let mut list = SelectionList::new(layout.list, entries, LIST_ROW).row_height(LIST_ROW);
    list.set_selected(
        data.invite_sel
            .filter(|index| *index < data.invites.len())
            .or(Some(0)),
    );
    let list = list.on_select(|index, _host| {
        with_state(|state| state.invite_sel = Some(index));
    });
    mounted.owned.push(widgets.add_widget(Box::new(list)));

    mounted.owned.push(widgets.add_button(Button::new(
        layout.secondary,
        Text::literal("Accept"),
        |_button, host| {
            // A row picked in the list joins that party; the default accepts the newest invite.
            let picked =
                with_state(|state| (selected_invite_party(state), state.invite_sel.is_some()))
                    .unwrap_or((None, false));
            match picked {
                (Some(party), true) => party_action(host, PartyAction::Join { party }),
                _ => party_action(host, PartyAction::Accept),
            }
        },
    )));
    mounted.owned.push(widgets.add_button(Button::new(
        layout.tertiary,
        Text::literal("Decline"),
        |_button, host| {
            let party = with_state(selected_invite_party).flatten();
            if let Some(party) = party {
                party_action(host, PartyAction::Decline { party });
            }
        },
    )));
}

/// The party id of the invitation the party page has selected.
fn selected_invite_party(state: &mut ScreenState) -> Option<u64> {
    let index = state.invite_sel.or(Some(0))?;
    state
        .client
        .party_invites
        .get(index)
        .map(|invite| invite.party.get())
}

/// Remove every widget the previous mount owned, and mount the current tree.
fn remount(host: &mut dyn ClientHost) {
    let Some(data) = with_state(|state| {
        state.relayout();
        let rows = state
            .client
            .detail()
            .map(|detail| task_rows(&detail, rect_of(state.detail_rect), state.detail_scroll))
            .unwrap_or(MountedRows {
                rows: Vec::new(),
                content: [0.0; 4],
            });
        MountData {
            tab: state.tab,
            layout: state.layout,
            party: party_layout(&state.layout),
            search: state.client.ui.filter.text.clone(),
            filter: state.client.filter_index(),
            labels: state.client.chapter_labels(),
            active_chapter: state.client.active_chapter_index(),
            detail: state.client.detail(),
            detail_rows: rows.rows,
            detail_content: rows.content,
            party_view: state.client.party_view.clone(),
            invites: state.client.party_invites.clone(),
            party_name: state.party_name.clone(),
            party_player: state.party_player.clone(),
            member_sel: state.member_sel,
            invite_sel: state.invite_sel,
        }
    }) else {
        return;
    };

    let Some(widgets) = host.screen_widgets() else {
        return;
    };
    let previous = with_state(|state| std::mem::take(&mut state.mounted)).unwrap_or_default();
    for id in previous.owned {
        widgets.remove(id);
    }
    let mounted = mount(widgets, &data);
    let epoch = with_state(|state| {
        state.shown_revision = state.client.revision;
        state.mounted = mounted;
        state.mounted_epoch = state.epoch;
    });
    let _ = epoch;
}

/// Move and hide the task checkboxes so they follow the scrolled detail rows.
fn sync_task_rows(host: &mut dyn ClientHost) {
    let Some((tasks, rows)) = with_state(|state| {
        if state.tab != Tab::Quests || state.mounted.tasks.is_empty() {
            return None;
        }
        let detail = state.client.detail()?;
        let rows = task_rows(&detail, rect_of(state.detail_rect), state.detail_scroll);
        Some((state.mounted.tasks.clone(), rows))
    })
    .flatten() else {
        return;
    };
    let Some(widgets) = host.screen_widgets() else {
        return;
    };
    for (index, id) in tasks.iter().enumerate() {
        let Some(id) = id else { continue };
        match task_row(&rows, index).filter(|rect| rows.visible(*rect)) {
            Some(rect) => {
                widgets.set_bounds(*id, rect);
                widgets.set_visible(*id, true);
            }
            None => {
                widgets.set_visible(*id, false);
            }
        }
    }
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

    let Some(data) = with_state(|state| {
        state.layout = layout;
        state.relayout();
        let rows = state
            .client
            .detail()
            .map(|detail| task_rows(&detail, rect_of(state.detail_rect), state.detail_scroll))
            .unwrap_or(MountedRows {
                rows: Vec::new(),
                content: [0.0; 4],
            });
        MountData {
            tab: state.tab,
            layout,
            party: party_layout(&layout),
            search: state.client.ui.filter.text.clone(),
            filter: state.client.filter_index(),
            labels: state.client.chapter_labels(),
            active_chapter: state.client.active_chapter_index(),
            detail: state.client.detail(),
            detail_rows: rows.rows,
            detail_content: rows.content,
            party_view: state.client.party_view.clone(),
            invites: state.client.party_invites.clone(),
            party_name: state.party_name.clone(),
            party_player: state.party_player.clone(),
            member_sel: state.member_sel,
            invite_sel: state.invite_sel,
        }
    }) else {
        return;
    };

    let mounted = mount(event.widgets, &data);
    with_state(|state| {
        state.mounted = mounted;
        state.shown_revision = state.client.revision;
        state.mounted_epoch = state.epoch;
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
    let tab = with_state(|state| state.tab).unwrap_or_default();
    if tab == Tab::Quests {
        draw.draw_menu_background_with_piping(layout.list, false, true);
    }
}

struct Paint {
    synced: bool,
    title: String,
    status: String,
    tab: Tab,
    error: Option<String>,
    tooltip: Option<(String, String, u32, u32)>,
    tooltip_at: (i32, i32),
    body: [f32; 4],
    graph: [f32; 4],
    list: [f32; 4],
    empty: Option<String>,
}

/// Draw the header, the waiting state, the empty states and the graph tooltip.
pub fn on_render(event: &mut ScreenRenderPostEvent<'_>) {
    if event.screen.mod_screen != Some(MOD_ID) {
        return;
    }
    let [_, _, width, height] = event.screen.rect;
    let screen_layout = layout(width, height);

    let Some(paint) = with_state(|state| {
        state.layout = screen_layout;
        state.relayout();
        let error = state
            .client
            .error
            .as_ref()
            .map(|(code, message)| format!("{code}: {message}"));
        Paint {
            synced: state.client.synced(),
            title: state.client.active_chapter_title().to_owned(),
            // A server error is painted once, in its own red line; the grey status line keeps
            // the counters instead of repeating the same string.
            status: if error.is_some() {
                String::new()
            } else {
                state.client.sync_status()
            },
            tab: state.tab,
            error,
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
            body: state.layout.body,
            graph: state.graph_rect,
            list: state.layout.list,
            empty: if state.tab != Tab::Quests || !state.client.synced() {
                None
            } else if state.client.chapters().is_empty() {
                Some("This quest book has no chapters.".to_owned())
            } else if state
                .client
                .chapters()
                .iter()
                .all(|chapter| chapter.total == 0)
            {
                Some("This quest book has no quests.".to_owned())
            } else if state
                .client
                .canvas()
                .is_some_and(|canvas| state.client.ui.filter.apply(&canvas).is_empty())
            {
                Some(if state.client.filtered() {
                    "No quest matches the filter or the search.".to_owned()
                } else {
                    "This chapter has no quests.".to_owned()
                })
            } else {
                None
            },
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

    if paint.tab == Tab::Quests {
        // The header strip sits above `graph_rect`, so no node is ever painted over the text.
        if paint.synced {
            draw.text(
                &paint.title,
                [paint.body[0] + 4.0, paint.body[1] + 4.0],
                0xFFFF_FFFF,
                true,
            );
        }
        if let Some(error) = &paint.error {
            draw.text(
                error,
                [
                    paint.body[0] + 4.0,
                    paint.body[1] + if paint.synced { 16.0 } else { 4.0 },
                ],
                0xFFFF_8080,
                true,
            );
        } else if !paint.synced {
            draw.text(
                "Waiting for the server snapshot… (/bq_admin demo or /bq_admin import_gtnh <file>)",
                [paint.body[0] + 4.0, paint.body[1] + 4.0],
                0xFFFF_E0A0,
                true,
            );
        } else {
            draw.text(
                &paint.status,
                [paint.body[0] + 4.0, paint.body[1] + 16.0],
                0xFFA0_A0A0,
                false,
            );
        }
        if let Some(empty) = &paint.empty {
            draw.text(
                empty,
                [paint.graph[0] + 8.0, paint.graph[1] + 4.0],
                0xFFFF_E0A0,
                true,
            );
        }
    } else if paint.synced {
        // The party page's own labels are mounted `StringWidget`s; this is the hint line only.
        let hint = "Party actions use the same rules as /bq_user party.";
        draw.text(
            short_title(hint, paint.body[2] - 8.0).as_str(),
            [paint.body[0] + 8.0, paint.body[1] + paint.body[3] - 12.0],
            0xFF808080,
            false,
        );
    }
    let _ = paint.list;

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

/// Per-tick work: request a missing snapshot, learn the viewer, and rebuild the widget tree when
/// a packet landed, the tab changed or the screen resized.
pub fn on_tick(host: &mut dyn ClientHost) {
    if host.mod_screen() != Some(MOD_ID) {
        return;
    }
    sync_viewer(host);
    request_snapshot(host);

    let stale = with_state(|state| {
        state.relayout();
        state.mounted_epoch != state.epoch
            || state.shown_revision != state.client.revision
    })
    .unwrap_or(false);
    if stale {
        remount(host);
    }
    sync_task_rows(host);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Progress, QuestStatus};
    use crate::id::ChapterId;
    use crate::model::{Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, Reward, Task};
    use crate::net::QuestSnapshotBook;
    use crate::party::{PartyId, PartyInfo, PartyMemberInfo, RewardPolicy};
    use std::collections::BTreeSet;
    use std::num::NonZeroU32;

    fn qid(value: &str) -> QuestId {
        QuestId::new(value).expect("test quest id")
    }

    fn crate_book() -> QuestBook {
        let stack = |item: &str| {
            ItemStackSpec::new(
                crate::id::ResourceId::new(item).expect("test item"),
                NonZeroU32::new(1).expect("nonzero"),
            )
        };
        let a = Quest::new(qid("a"), "Alpha")
            .at(0, 0)
            .task(Task::Checkbox {
                label: "Confirm".into(),
            })
            .reward(Reward::Item {
                items: vec![stack("minecraft:stone")],
            });
        let b = Quest::new(qid("b"), "Beta")
            .at(120, 0)
            .task(Task::Retrieval {
                items: vec![ItemRequirement::new(
                    crate::id::ResourceId::new("minecraft:iron_ingot").expect("test item"),
                    NonZeroU32::new(4).expect("nonzero"),
                )],
                consume: false,
                ignore_nbt: true,
                partial_match: false,
                detect: true,
            })
            .requires(qid("a"))
            .reward(Reward::Choice {
                options: vec![stack("minecraft:apple"), stack("minecraft:bread")],
            });
        QuestBook::new([
            Chapter::new(ChapterId::new("one").expect("test chapter"), "One")
                .quest(a)
                .quest(b),
        ])
        .expect("valid book")
    }

    fn snapshot(book: &QuestBook, progress: &Progress) -> ServerQuestPacket {
        ServerQuestPacket::Snapshot {
            snapshot: QuestSnapshotBook::build("test", book, progress),
            statuses: progress
                .quests
                .iter()
                .map(|(id, entry)| (id.clone(), entry.status))
                .collect(),
            book: Some(book.clone()),
            progress: Some(progress.clone()),
        }
    }

    fn synced_client() -> ClientQuestState {
        let book = crate_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        progress.get_mut(&qid("b")).expect("b").status = QuestStatus::Complete;
        let mut client = ClientQuestState::default();
        client.set_viewport(Rect::new(10, 20, 400, 300));
        client.receive(snapshot(&book, &progress));
        client
    }

    fn state_with(client: ClientQuestState) -> ScreenState {
        let mut state = ScreenState::new();
        state.layout = layout(854.0, 480.0);
        state.client = client;
        state.relayout();
        state
    }

    fn member(name: &str, leader: bool) -> PartyMemberInfo {
        PartyMemberInfo {
            player: PlayerId::new(name).expect("player"),
            leader,
            online: true,
        }
    }

    fn party_info() -> PartyInfo {
        PartyInfo {
            id: PartyId::new(7).expect("party"),
            name: Some("The Guild".to_owned()),
            leader: PlayerId::new("ana").expect("player"),
            policy: RewardPolicy::PerPlayer,
            members: vec![member("ana", true), member("bob", false)],
            invites: Vec::new(),
            completed: Vec::new(),
        }
    }

    #[test]
    fn detail_actions_map_to_the_screen_intents() {
        let quest = qid("a");
        assert_eq!(intent_for(DetailAction::Close), UiIntent::ClearSelection);
        assert_eq!(
            intent_for(DetailAction::CheckTask {
                quest: quest.clone(),
                task: 2
            }),
            UiIntent::ToggleCheckbox {
                quest: quest.clone(),
                task: 2
            }
        );
        assert_eq!(
            intent_for(DetailAction::Detect {
                quest: quest.clone()
            }),
            UiIntent::RequestDetect {
                quest: Some(quest.clone())
            }
        );
        assert_eq!(
            intent_for(DetailAction::Choice {
                quest: quest.clone(),
                choice: 1
            }),
            UiIntent::SelectChoice {
                quest: quest.clone(),
                choice: 1
            }
        );
        assert_eq!(
            intent_for(DetailAction::Claim {
                quest: quest.clone(),
                choice: Some(1)
            }),
            UiIntent::ClaimReward {
                quest: quest.clone(),
                choice: Some(1)
            }
        );
        assert_eq!(
            intent_for(DetailAction::OpenQuest {
                quest: quest.clone()
            }),
            UiIntent::SelectQuest(quest.clone())
        );
        assert_eq!(
            intent_for(DetailAction::SubmitTask {
                quest: quest.clone(),
                task: 1
            }),
            UiIntent::SubmitTask {
                quest: quest.clone(),
                task: 1
            }
        );
        assert_eq!(intent_for(DetailAction::Back), UiIntent::HistoryBack);
        assert_eq!(intent_for(DetailAction::Forward), UiIntent::HistoryForward);
    }

    #[test]
    fn a_submit_effect_becomes_a_submit_packet() {
        let quest = qid("a");
        assert_eq!(
            packet_for(UiEffect::Submit {
                quest: quest.clone(),
                task: 2
            }),
            Some(ClientQuestPacket::Submit { quest, task: 2 })
        );
    }

    #[test]
    fn a_checkbox_click_sends_a_check_packet() {
        let mut client = synced_client();
        let quest = qid("a");
        let effects = client.apply(intent_for(DetailAction::CheckTask {
            quest: quest.clone(),
            task: 0,
        }));
        assert_eq!(
            effects,
            vec![UiEffect::Check {
                quest: quest.clone(),
                task: 0
            }]
        );
        assert_eq!(
            packet_for(effects[0].clone()),
            Some(ClientQuestPacket::Check { quest, task: 0 })
        );
    }

    #[test]
    fn a_detect_click_sends_a_detect_packet() {
        let mut client = synced_client();
        let quest = qid("b");
        let effects = client.apply(intent_for(DetailAction::Detect {
            quest: quest.clone(),
        }));
        assert_eq!(
            packet_for(effects[0].clone()),
            Some(ClientQuestPacket::Detect { quest: Some(quest) })
        );
    }

    #[test]
    fn a_choice_then_claim_sends_the_selected_option() {
        let mut client = synced_client();
        let quest = qid("b");
        client.apply(UiIntent::SelectQuest(quest.clone()));
        client.apply(intent_for(DetailAction::Choice {
            quest: quest.clone(),
            choice: 1,
        }));
        let detail = client.detail().expect("detail");
        assert_eq!(detail.selected_choice, Some(1));
        assert!(detail.can_claim);
        let effects = client.apply(intent_for(DetailAction::Claim {
            quest: quest.clone(),
            choice: detail.selected_choice.map(|choice| choice as u32),
        }));
        assert_eq!(
            packet_for(effects[0].clone()),
            Some(ClientQuestPacket::Claim {
                quest,
                choice: Some(1)
            })
        );
    }

    #[test]
    fn a_live_snapshot_keeps_the_selection_and_the_camera() {
        let book = crate_book();
        let mut progress = Progress::new();
        progress.ensure(&book);
        let mut client = synced_client();
        client.apply(UiIntent::SelectChapter(
            ChapterId::new("one").expect("chapter"),
        ));
        client.apply(UiIntent::SelectQuest(qid("a")));
        client.apply(UiIntent::Pan { dx: -40, dy: 25 });
        client.apply(UiIntent::Zoom { delta: 20 });
        let pan = client.viewport().pan;
        let zoom = client.viewport().zoom;
        assert!(client.detail().is_some());

        progress.get_mut(&qid("b")).expect("b").status = QuestStatus::Complete;
        progress.get_mut(&qid("a")).expect("a").status = QuestStatus::Claimed;
        client.receive(snapshot(&book, &progress));

        assert_eq!(client.ui.selected, Some(qid("a")));
        assert_eq!(client.viewport().pan, pan);
        assert_eq!(client.viewport().zoom, zoom);
        let detail = client.detail().expect("detail survives the snapshot");
        assert_eq!(detail.quest, qid("a"));
    }

    #[test]
    fn the_filter_cycle_button_covers_every_preset() {
        let values = FILTER_LABELS
            .iter()
            .map(|label| Text::literal(*label))
            .collect::<Vec<_>>();
        let mut button = CycleButton::new([0.0, 0.0, 96.0, 20.0], values);
        for (index, label) in FILTER_LABELS.iter().enumerate() {
            if index > 0 {
                assert!(button.set_index(index));
            }
            assert_eq!(button.index(), index);
            assert_eq!(button.value(), Some(&Text::literal(*label)));
        }
        // An out-of-range index is refused, so the button can never show a missing preset.
        assert!(!button.set_index(FILTER_LABELS.len()));
        assert_eq!(button.index(), FILTER_LABELS.len() - 1);
    }

    #[test]
    fn the_chapter_selection_list_tracks_the_active_chapter() {
        let labels = ["One".to_owned(), "Two".to_owned()];
        let entries = labels
            .iter()
            .map(|label| Text::literal(label.clone()))
            .collect::<Vec<_>>();
        let mut list =
            SelectionList::new([0.0, 0.0, 200.0, 120.0], entries, LIST_ROW).row_height(LIST_ROW);
        assert_eq!(list.row_height_value(), LIST_ROW);
        assert!(list.set_selected(Some(1)));
        assert_eq!(list.selected(), Some(1));
        // A row past the list's own length clears the selection instead of panicking.
        list.set_selected(Some(9));
        assert_eq!(list.selected(), None);
    }

    #[test]
    fn escape_closes_the_detail_then_the_party_page() {
        let mut state = state_with(synced_client());
        state.client.apply(UiIntent::SelectQuest(qid("a")));
        state.relayout();
        assert!(state.client.detail().is_some());

        state.set_tab(Tab::Party);
        let epoch = state.epoch;
        assert!(state.escape());
        assert_eq!(state.tab, Tab::Quests);
        assert!(state.epoch > epoch, "the switch asks for a remount");
        // The camera and the selection survive the round trip.
        assert!(state.client.detail().is_some());
        let pan = state.client.viewport().pan;

        assert!(state.escape());
        assert!(state.client.detail().is_none());
        assert_eq!(state.client.viewport().pan, pan);
        // A third press has nothing left to close: the screen itself closes.
        assert!(!state.escape());
    }

    #[test]
    fn the_detail_pane_is_reachable_at_small_and_standard_widths() {
        // A 1040x700 window at GUI scale 2 is 520x350 GUI pixels: the detail pane used to
        // be dropped below 360 px, so clicking a node did nothing.
        let standard = layout(520.0, 350.0);
        let (graph, detail) = panes(&standard, true);
        assert!(detail[2] >= 150.0, "detail is usable at 520: {detail:?}");
        assert!(graph[2] > 80.0, "graph keeps room at 520: {graph:?}");
        assert!(graph[2] + 8.0 + detail[2] <= standard.body[2] + 0.01);

        // Below 240 px of body the detail takes over and the graph is hidden, not clipped
        // to nothing behind an unreachable pane.
        let narrow = layout(360.0, 300.0);
        let (graph, detail) = panes(&narrow, true);
        assert!(detail[2] > 0.0, "detail remains reachable at 360: {detail:?}");
        assert_eq!(graph[2], 0.0, "the graph yields to the detail pane");
        assert!((detail[0] - narrow.body[0]).abs() < 0.01);
        assert!((detail[2] - narrow.body[2]).abs() < 0.01);
    }

    #[test]
    fn the_layout_fits_small_and_large_screens() {
        for (width, height) in [(640.0, 360.0), (1920.0, 1080.0)] {
            let l = layout(width, height);
            let panel = Rect::new(
                l.panel[0] as i32,
                l.panel[1] as i32,
                l.panel[2] as i32,
                l.panel[3] as i32,
            );
            let inside = |rect: [f32; 4]| {
                let r = Rect::new(
                    rect[0].round() as i32,
                    rect[1].round() as i32,
                    rect[2].round() as i32,
                    rect[3].round() as i32,
                );
                r.x >= panel.x && r.y >= panel.y && r.x + r.w <= panel.x + panel.w
            };
            for rect in [
                l.pin,
                l.search,
                l.filter,
                l.fit,
                l.detect,
                l.claim_all,
                l.party,
                l.close,
                l.list,
                l.body,
            ] {
                assert!(
                    inside(rect),
                    "{rect:?} escapes the panel at {width}x{height}"
                );
            }
            // The top-bar controls never overlap at either size.
            let mut bar = [
                l.search,
                l.filter,
                l.fit,
                l.detect,
                l.claim_all,
                l.party,
                l.close,
            ];
            bar.sort_by(|a, b| a[0].total_cmp(&b[0]));
            for pair in bar.windows(2) {
                assert!(
                    pair[0][0] + pair[0][2] <= pair[1][0] + 0.01,
                    "{:?} overlaps {:?} at {width}x{height}",
                    pair[0],
                    pair[1]
                );
            }
            // The party page stays inside the body and lists keep a usable height.
            let p = party_layout(&l);
            let body = Rect::new(
                l.body[0] as i32,
                l.body[1] as i32,
                l.body[2] as i32,
                l.body[3] as i32,
            );
            let list = Rect::new(
                p.list[0] as i32,
                p.list[1] as i32,
                p.list[2] as i32,
                p.list[3] as i32,
            );
            assert!(list.h >= 24 && list.w > 0);
            assert!(body.contains((list.x, list.y)));
            for rect in [p.field, p.primary, p.secondary, p.tertiary] {
                let r = Rect::new(
                    rect[0] as i32,
                    rect[1] as i32,
                    rect[2] as i32,
                    rect[3] as i32,
                );
                assert!(body.contains((r.x, r.y)));
                assert!(r.x + r.w <= body.x + body.w + 1);
            }
        }
    }

    #[test]
    fn the_toolbar_never_overlaps_from_360_to_1280_gui_pixels() {
        for width in [360.0, 480.0, 520.0, 800.0, 1280.0] {
            let l = layout(width, 350.0);
            let panel = Rect::new(
                l.panel[0] as i32,
                l.panel[1] as i32,
                l.panel[2] as i32,
                l.panel[3] as i32,
            );
            let mut bar = [
                l.search,
                l.filter,
                l.fit,
                l.claim_all,
                l.detect,
                l.party,
                l.close,
            ]
            .into_iter()
            .filter(|rect| visible(*rect))
            .collect::<Vec<_>>();
            bar.sort_by(|a, b| a[0].total_cmp(&b[0]));
            for rect in &bar {
                assert!(
                    rect[0] >= l.panel[0]
                        && rect[1] >= l.panel[1]
                        && rect[0] + rect[2] <= l.panel[0] + l.panel[2] + 0.01
                        && rect[1] + rect[3] <= l.panel[1] + l.panel[3] + 0.01,
                    "{rect:?} escapes the panel at {width}"
                );
            }
            for pair in bar.windows(2) {
                assert!(
                    pair[0][0] + pair[0][2] <= pair[1][0] + 0.01,
                    "{:?} overlaps {:?} at {width}",
                    pair[0],
                    pair[1]
                );
            }
            let _ = panel;
        }
        // The reported 520x350 view (1040x700 at GUI scale 2) keeps every control usable.
        let l = layout(520.0, 350.0);
        for (name, rect) in [
            ("search", l.search),
            ("filter", l.filter),
            ("fit", l.fit),
            ("claim_all", l.claim_all),
            ("detect", l.detect),
            ("party", l.party),
            ("close", l.close),
        ] {
            assert!(rect[2] >= 28.0, "{name} collapsed to {} px", rect[2]);
        }
        // At 360 the search field and filter still exist; Fit is the one that gives way.
        let small = layout(360.0, 350.0);
        assert!(visible(small.search) && visible(small.filter));
        assert!(!visible(small.fit));
    }

    #[test]
    fn the_chapter_header_is_reserved_above_the_graph() {
        let state = state_with(synced_client());
        let body = state.layout.body;
        assert!(
            state.graph_rect[1] >= body[1] + GRAPH_HEADER,
            "the graph starts below the title strip"
        );
        assert!(state.graph_rect[1] + state.graph_rect[3] <= body[1] + body[3] + 0.01);
        let canvas = state.client.canvas().expect("canvas");
        let centre = state
            .client
            .viewport()
            .world_to_screen(canvas.bounds.center())
            .expect("projected chapter bounds");
        let graph_centre = (
            state.graph_rect[0] as i32 + state.graph_rect[2] as i32 / 2,
            state.graph_rect[1] as i32 + state.graph_rect[3] as i32 / 2,
        );
        assert!(
            (centre.0 - graph_centre.0).abs() <= 3 && (centre.1 - graph_centre.1).abs() <= 3,
            "the first snapshot centres the chapter: bounds {centre:?}, graph {graph_centre:?}"
        );
    }

    #[test]
    fn the_task_rows_follow_the_detail_scroll() {
        let client = synced_client();
        let detail = {
            let mut client = client;
            client.apply(UiIntent::SelectQuest(qid("a")));
            client.detail().expect("detail")
        };
        let panel = Rect::new(600, 40, 240, 60);
        let top = task_rows(&detail, panel, 0);
        let scrolled = task_rows(&detail, panel, 30);
        let first = top.rows.first().expect("a task row").1;
        let later = scrolled.rows.first().expect("a task row").1;
        assert_eq!(later[1], first[1] - 30.0);
        // Off-viewport rows stop being visible rather than drawing over the panel edge.
        let far = task_rows(&detail, panel, 10_000);
        assert!(
            far.rows
                .iter()
                .all(|(_, rect)| !far.visible(*rect) || rect[1] >= far.content[1])
        );
    }

    #[test]
    fn the_party_snapshot_drives_the_view_and_the_invites() {
        let mut client = synced_client();
        client.set_viewer(PlayerId::new("bob").expect("player"));
        client.receive(ServerQuestPacket::PartyState {
            party: Some(party_info()),
            invites: Vec::new(),
        });
        let view = client.party_view.as_ref().expect("party view");
        assert_eq!(view.members.len(), 2);
        assert!(!view.is_leader);
        assert!(view.members.iter().any(|member| member.leader));
        assert!(view.members.iter().all(|member| !member.can_kick));

        // Being invited while in no party still reaches the screen.
        let mut invitee = synced_client();
        invitee.set_viewer(PlayerId::new("eve").expect("player"));
        invitee.receive(ServerQuestPacket::PartyState {
            party: None,
            invites: vec![PartyInviteInfo {
                party: PartyId::new(7).expect("party"),
                name: Some("The Guild".to_owned()),
                leader: PlayerId::new("ana").expect("player"),
            }],
        });
        assert!(invitee.party_view.is_none());
        assert_eq!(invitee.party_invites.len(), 1);
        assert_eq!(
            selected_invite_party(&mut state_with(invitee)),
            Some(7),
            "the first invitation is selected by default"
        );
    }

    #[test]
    fn every_party_button_asks_the_core_for_its_action() {
        let mut client = synced_client();
        client.set_viewer(PlayerId::new("ana").expect("player"));
        client.receive(ServerQuestPacket::PartyState {
            party: Some(party_info()),
            invites: Vec::new(),
        });
        let actions = [
            PartyAction::Invite {
                player: PlayerId::new("bob").expect("player"),
            },
            PartyAction::Join { party: 7 },
            PartyAction::Accept,
            PartyAction::Decline { party: 7 },
            PartyAction::Leave,
            PartyAction::Kick {
                player: PlayerId::new("bob").expect("player"),
            },
        ];
        for action in actions {
            let effects = client.apply(UiIntent::PartyAction(action.clone()));
            assert_eq!(effects, vec![UiEffect::Party(action)]);
        }
        assert_eq!(
            packet_for(UiEffect::Party(PartyAction::Leave)),
            Some(ClientQuestPacket::Party(PartyAction::Leave))
        );
    }

    #[test]
    fn a_shared_party_view_marks_the_leader_and_the_invites() {
        let info = PartyInfo {
            id: PartyId::new(9).expect("party"),
            name: None,
            leader: PlayerId::new("ana").expect("player"),
            policy: RewardPolicy::SharedOnce,
            members: vec![member("ana", true)],
            invites: vec![PlayerId::new("bob").expect("player")],
            completed: Vec::new(),
        };
        let view = PartyView::build(
            &info,
            &PlayerId::new("ana").expect("player"),
            &BTreeSet::new(),
        );
        assert!(view.is_leader);
        assert!(view.members[0].leader);
        assert_eq!(view.invites.len(), 1);
    }
}
