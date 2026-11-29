//! `QuestScreen`: the thin renderer over [`crate::client::ClientQuestState`].
//!
//! The screen owns no quest logic. It mounts typed Sunrise widgets, forwards their callbacks as
//! `UiIntent`s to the core cache, and paints the resulting view model. Networking lives in
//! `native.rs`; this module only receives the decoded packets and asks for a snapshot when the
//! cache has none.
//!
//! The Sunrise fork this package targets (#7248) does not re-export `SelectionList`,
//! `CycleButton` or `StringWidget` from `mod_api` yet, so the sidebar is a column of typed
//! `Button`s and the filter button cycles the presets itself. Both stay dumb: every decision is
//! made by `ClientQuestState`.

use std::sync::Mutex;

use mod_api::{
    Button, ClientHost, ScreenInitPostEvent, ScreenRenderPostEvent, ScreenWidgetId, ScreenWidgets,
    Text, TextField,
};

use crate::client::{ClientQuestState, FILTER_LABELS};
use crate::net::{ClientQuestPacket, ServerQuestPacket};
use crate::ui::{DEFAULT_VIEW, Rect, UiEffect, UiIntent};

use crate::native::{MOD_ID, send_client_packet};

/// Which pane the central area shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    /// The chapter placeholder and counters.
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
    party: [f32; 4],
    close: [f32; 4],
    detect: [f32; 4],
    claim_all: [f32; 4],
    header: [f32; 2],
    list: [f32; 4],
    body: [f32; 4],
}

fn layout(width: f32, height: f32) -> Layout {
    let width = width.max(240.0);
    let height = height.max(180.0);
    let panel = [8.0, 8.0, width - 16.0, height - 16.0];
    let top = panel[1] + 8.0;
    let field_width = (panel[2] * 0.32).clamp(80.0, 220.0);
    let row = 20.0;
    let list_width = (panel[2] * 0.36).clamp(150.0, 280.0);
    Layout {
        panel,
        search: [panel[0] + 8.0, top, field_width, row],
        filter: [panel[0] + 16.0 + field_width, top, 110.0, row],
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
    chapter_ids: Vec<ScreenWidgetId>,
    filter_id: Option<ScreenWidgetId>,
    shown_revision: u64,
    snapshot_requested: bool,
}

impl ScreenState {
    fn new() -> Self {
        Self {
            client: ClientQuestState::default(),
            tab: Tab::Quests,
            layout: layout(DEFAULT_VIEW.w as f32, DEFAULT_VIEW.h as f32),
            chapter_ids: Vec::new(),
            filter_id: None,
            shown_revision: 0,
            snapshot_requested: false,
        }
    }

    fn sync_viewport(&mut self) {
        self.client.ui.viewport.view = Rect::new(
            self.layout.body[0] as i32,
            self.layout.body[1] as i32,
            self.layout.body[2].max(0.0) as i32,
            self.layout.body[3].max(0.0) as i32,
        );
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
        state.sync_viewport();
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
    with_state(|state| {
        state.chapter_ids = chapter_ids;
        state.filter_id = Some(filter_id);
        state.shown_revision = state.client.revision;
    });
}

struct Paint {
    synced: bool,
    title: String,
    status: String,
    counters: String,
    filtered: bool,
    tab: Tab,
    party: String,
    error: Option<String>,
    active: Option<usize>,
    layout: Layout,
}

/// Draw the placeholder panes and the counters over the mounted controls.
pub fn on_render(event: &mut ScreenRenderPostEvent<'_>) {
    if event.screen.mod_screen != Some(MOD_ID) {
        return;
    }
    let [_, _, width, height] = event.screen.rect;
    let layout = layout(width, height);
    let Some(paint) = with_state(|state| {
        state.layout = layout;
        state.sync_viewport();
        Paint {
            synced: state.client.synced(),
            title: state.client.active_chapter_title().to_owned(),
            status: state.client.sync_status(),
            counters: state.client.chapter_status_line(),
            filtered: state.client.filtered(),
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
            active: state.client.active_chapter_index(),
            layout,
        }
    }) else {
        return;
    };

    let draw = &mut event.draw;
    draw.draw_menu_background_with_piping(layout.panel, false, true);
    draw.draw_menu_background_with_piping(layout.list, false, true);
    draw.fill(layout.body, 0x6010_1010);

    if let Some(index) = paint.active
        && index < visible_rows(&paint.layout)
    {
        draw.fill(
            [
                layout.list[0],
                layout.list[1] + index as f32 * 20.0,
                layout.list[2] - 8.0,
                20.0,
            ],
            0x30FF_FF80,
        );
    }

    let [x, y] = layout.header;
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
            "The quest book is not synchronized yet.",
            [layout.body[0] + 8.0, layout.body[1] + 8.0],
            0xFFFF_E0A0,
            true,
        );
        draw.text(
            "Waiting for the server snapshot…",
            [layout.body[0] + 8.0, layout.body[1] + 22.0],
            0xFFA0_A0A0,
            false,
        );
        if let Some(error) = &paint.error {
            draw.text(
                error,
                [layout.body[0] + 8.0, layout.body[1] + 36.0],
                0xFFFF_8080,
                false,
            );
        }
        return;
    }

    match paint.tab {
        Tab::Quests => {
            draw.text(
                &paint.title,
                [layout.body[0] + 8.0, layout.body[1] + 8.0],
                0xFFFF_FFFF,
                true,
            );
            draw.text(
                &paint.counters,
                [layout.body[0] + 8.0, layout.body[1] + 24.0],
                0xFFC0_C0C0,
                false,
            );
            draw.text(
                if paint.filtered {
                    "filter active — the sidebar counts the visible quests"
                } else {
                    "Run 1 placeholder: the quest graph arrives in Run 2"
                },
                [layout.body[0] + 8.0, layout.body[1] + 38.0],
                0xFFA0_A0A0,
                false,
            );
            draw.text(
                &paint.status,
                [layout.body[0] + 8.0, layout.body[1] + 56.0],
                0xFFE0_E0E0,
                false,
            );
        }
        Tab::Party => {
            draw.text(
                &paint.party,
                [layout.body[0] + 8.0, layout.body[1] + 8.0],
                0xFFFF_FFFF,
                true,
            );
            draw.text(
                "Party controls are read-only in Run 1.",
                [layout.body[0] + 8.0, layout.body[1] + 24.0],
                0xFFA0_A0A0,
                false,
            );
        }
    }
    if let Some(error) = &paint.error {
        draw.text(
            error,
            [layout.body[0] + 8.0, layout.body[1] + 74.0],
            0xFFFF_8080,
            false,
        );
    }
}

/// Per-tick work: request a missing snapshot, and rebuild the sidebar when a packet landed while
/// the screen is open (a resize also rebuilds through `screen_init_post`).
pub fn on_tick(host: &mut dyn ClientHost) {
    if host.mod_screen() != Some(MOD_ID) {
        return;
    }
    request_snapshot(host);

    let Some((layout, labels, revision)) = with_state(|state| {
        if state.shown_revision == state.client.revision {
            return None;
        }
        Some((
            state.layout,
            state.client.chapter_labels(),
            state.client.revision,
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
    with_state(|state| {
        state.chapter_ids = chapter_ids;
        state.shown_revision = revision;
    });
}
