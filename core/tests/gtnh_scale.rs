//! GTNH-scale stress test: a synthetic book at the size of GregTech: New Horizons.
//!
//! 2 850 quests over 30 chapters, with chains, cross-chapter prerequisites, several tasks per
//! quest and choice rewards. The test drives what `QuestScreen` drives: the projected book, the
//! canvas culling and hit-testing at several zoom/pan levels, the filter and search over the whole
//! book, and the detail layout. A broad wall-clock guard proves the work stays linear enough for a
//! debug build without ever flaking in CI.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::time::Instant;

use better_questing_core::client::ClientQuestState;
use better_questing_core::net::{QuestSnapshotBook, ServerQuestPacket};
use better_questing_core::ui::SearchFilter;
use better_questing_core::{
    Chapter, ChapterId, ItemRequirement, ItemStackSpec, Progress, Quest, QuestBook, QuestId,
    QuestStatus, Rect, ResourceId, Reward, Task, UiIntent, detail_layout,
};

const CHAPTERS: usize = 40;
const QUESTS_PER_CHAPTER: usize = 88;
const FRAMES: usize = 100;

fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("nonzero")
}

fn qid(chapter: usize, quest: usize) -> QuestId {
    QuestId::new(format!("{chapter:02}-{quest:03}")).expect("a legal quest id")
}

/// A tiny deterministic generator, so the book is dense but the test is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn gtnh_book() -> QuestBook {
    let mut rng = Rng(0x5EED);
    let mut chapters = Vec::with_capacity(CHAPTERS);
    for chapter in 0..CHAPTERS {
        let id = ChapterId::new(format!("ch{chapter:02}")).expect("a legal chapter id");
        let mut built = Chapter::new(id, format!("Chapter {chapter:02}"));
        for quest in 0..QUESTS_PER_CHAPTER {
            let global = chapter * QUESTS_PER_CHAPTER + quest;
            let mut entry = Quest::new(qid(chapter, quest), format!("Quest {global:04}"))
                .at((quest % 10) as i32 * 150, (quest / 10) as i32 * 120)
                .task(Task::Checkbox {
                    label: format!("Confirm step {quest}"),
                })
                .task(Task::Retrieval {
                    items: vec![ItemRequirement::new(
                        ResourceId::new(format!("minecraft:item_{}", global % 97))
                            .expect("a legal item id"),
                        nz(1 + (global % 64) as u32),
                    )],
                    consume: false,
                    ignore_nbt: true,
                    partial_match: false,
                    detect: true,
                })
                .task(Task::Experience {
                    amount: nz(1 + (global % 30) as u32),
                    levels: global.is_multiple_of(2),
                    consume: false,
                })
                .reward(if global.is_multiple_of(4) {
                    Reward::Choice {
                        options: vec![
                            ItemStackSpec::new(
                                ResourceId::new("minecraft:apple").expect("item"),
                                nz(4),
                            ),
                            ItemStackSpec::new(
                                ResourceId::new("minecraft:bread").expect("item"),
                                nz(8),
                            ),
                        ],
                    }
                } else {
                    Reward::Item {
                        items: vec![ItemStackSpec::new(
                            ResourceId::new("minecraft:stone").expect("item"),
                            nz(16),
                        )],
                    }
                });
            // A chain within the chapter, plus two dense cross-chapter prerequisites to an
            // earlier chapter, deduplicated so the book stays valid.
            let mut prerequisites: BTreeSet<QuestId> = BTreeSet::new();
            if quest > 0 {
                prerequisites.insert(qid(chapter, quest - 1));
            }
            if chapter > 0 {
                for _ in 0..2 {
                    let earlier = rng.below(chapter);
                    let target = rng.below(QUESTS_PER_CHAPTER);
                    prerequisites.insert(qid(earlier, target));
                }
            }
            for prerequisite in prerequisites {
                entry = entry.requires(prerequisite);
            }
            built = built.quest(entry);
        }
        chapters.push(built);
    }
    QuestBook::new(chapters).expect("the synthetic GTNH book is valid")
}

fn synced(book: &QuestBook, progress: &Progress) -> ClientQuestState {
    let mut client = ClientQuestState::default();
    client.set_viewport(Rect::new(0, 0, 854, 480));
    client.receive(ServerQuestPacket::Snapshot {
        snapshot: QuestSnapshotBook::build("gtnh", book, progress),
        statuses: book
            .order()
            .iter()
            .map(|id| (id.clone(), progress.status(id)))
            .collect(),
        book: Some(book.clone()),
        progress: Some(progress.clone()),
    });
    client
}

#[test]
fn a_gtnh_sized_book_projects_culls_and_hit_tests_in_bounded_time() {
    let started = Instant::now();

    let book = gtnh_book();
    let total = CHAPTERS * QUESTS_PER_CHAPTER;
    assert_eq!(total, 3_520, "the fixture is GTNH-sized: {total} quests");
    assert_eq!(book.order().len(), total);

    let mut progress = Progress::new();
    progress.ensure(&book);
    for (index, id) in book.order().iter().enumerate() {
        if index.is_multiple_of(7) {
            progress.get_mut(id).expect("entry").status = QuestStatus::Complete;
        } else if index.is_multiple_of(11) {
            progress.get_mut(id).expect("entry").status = QuestStatus::Claimed;
        }
    }

    let mut client = synced(&book, &progress);
    assert!(client.synced());
    assert_eq!(client.chapters().len(), CHAPTERS);
    assert_eq!(client.counters().quests, total);

    // Culling and hit-testing at several zoom levels and pans, over 100 frames per zoom.
    let mut tested = 0usize;
    for chapter in 0..CHAPTERS {
        client.select_chapter(chapter);
        let canvas = client.canvas().expect("a canvas per chapter");
        assert_eq!(canvas.nodes.len(), QUESTS_PER_CHAPTER);
        for (step, zoom) in [50, 100, 200, 400].into_iter().enumerate() {
            client.apply(UiIntent::Zoom {
                delta: zoom - i32::from(client.viewport().zoom),
            });
            client.apply(UiIntent::Pan { dx: -17, dy: 11 });
            for frame in 0..FRAMES {
                let visible = client.viewport().visible_nodes(&canvas);
                // Culling is a cull: never more than the chapter, and never a panic.
                assert!(visible.len() <= QUESTS_PER_CHAPTER);
                let point = (
                    client.viewport().view.x + (frame as i32 % 400),
                    client.viewport().view.y + (frame as i32 % 300),
                );
                let _ = client.viewport().quest_at(&canvas, point);
                if frame == 0 {
                    for node in &visible {
                        let rect = client
                            .viewport()
                            .world_rect_to_screen(&node.rect)
                            .expect("a projected rect");
                        let centre = (rect.x + rect.w / 2, rect.y + rect.h / 2);
                        let hit = client.viewport().quest_at(&canvas, centre);
                        assert_eq!(hit.as_ref(), Some(&node.id), "hit-testing a visible node");
                        tested += 1;
                    }
                }
            }
            let _ = step;
        }
        // A pan far outside the chapter culls everything instead of overflowing.
        client.apply(UiIntent::Pan {
            dx: -1_000_000,
            dy: -1_000_000,
        });
        assert!(client.viewport().visible_nodes(&canvas).is_empty());
        client.apply(UiIntent::FitChapter);
    }
    assert!(tested >= total / 4, "hit-tested {tested} projected nodes");

    // Filtering and searching over the whole book, through the core's own filter object.
    let count = |client: &mut ClientQuestState, filter: &SearchFilter| -> usize {
        (0..CHAPTERS)
            .map(|chapter| {
                client.select_chapter(chapter);
                client
                    .canvas()
                    .map_or(0, |canvas| filter.apply(&canvas).len())
            })
            .sum()
    };
    assert_eq!(count(&mut client, &SearchFilter::default()), total);

    client.set_search("Quest 1234");
    let search = client.ui.filter.clone();
    assert_eq!(count(&mut client, &search), 1);
    client.set_search("Quest 12");
    let search = client.ui.filter.clone();
    let prefix = count(&mut client, &search);
    assert!(prefix > 1 && prefix < total, "a prefix narrows the book");

    client.set_search("no-such-quest-anywhere");
    let search = client.ui.filter.clone();
    assert_eq!(count(&mut client, &search), 0);

    client.set_search("");
    let mut statuses = SearchFilter::default();
    statuses
        .statuses
        .insert(better_questing_core::QuestVisualState::Completed);
    let completed = count(&mut client, &statuses);
    assert!(
        completed > 0 && completed < total,
        "the status filter narrows the book"
    );

    // The screen's preset cycle never loses or duplicates a preset.
    for filter in 0..3 {
        client.set_filter(filter);
        assert_eq!(client.filter_index(), filter);
    }
    client.set_filter(0);

    // The detail panel for a sample of quests, at a small and a large panel, at every scroll stop.
    for index in (0..total).step_by(97) {
        let id = book.order()[index].clone();
        client.apply(UiIntent::SelectQuest(id.clone()));
        let detail = client.detail().expect("a detail for every quest");
        assert_eq!(detail.quest, id);
        assert!(detail.tasks.len() >= 3);
        for panel in [Rect::new(600, 40, 240, 120), Rect::new(1200, 60, 480, 600)] {
            let layout = detail_layout(&detail, panel, 0);
            assert!(!layout.rows.is_empty());
            let bottom = detail_layout(&detail, panel, layout.max_scroll);
            assert_eq!(bottom.scroll, layout.max_scroll);
            assert!(bottom.max_scroll >= 0);
        }
    }
    client.apply(UiIntent::ClearSelection);
    assert!(client.detail().is_none());

    // One UI query — project a chapter, then apply the filter — must stay interactive even
    // in a debug build. 5 ms per query is the budget a 3 500-quest book is designed for.
    client.select_chapter(0);
    let query_started = Instant::now();
    let queries = 40usize;
    for _ in 0..queries {
        let canvas = client.canvas().expect("a canvas");
        let _ = client.ui.filter.apply(&canvas);
    }
    let per_query = query_started.elapsed() / queries as u32;
    eprintln!("gtnh_scale: {per_query:?} per chapter projection + filter query");
    assert!(
        per_query < std::time::Duration::from_millis(5),
        "one UI query took {per_query:?}"
    );

    // The sidebar search counts cover every chapter, not just the open one.
    client.set_search("Quest 2000");
    let counts = client.chapter_match_counts();
    assert_eq!(counts.len(), CHAPTERS);
    assert_eq!(counts.iter().sum::<usize>(), 1);
    client.set_search("");

    // A broad guard: a debug build does this in a couple of seconds, so 60 s only catches a
    // quadratic regression rather than a slow machine.
    let elapsed = started.elapsed();
    eprintln!(
        "gtnh_scale: {total} quests / {CHAPTERS} chapters, {} frames, {tested} hit-tests, {} ms",
        CHAPTERS * FRAMES * 4,
        elapsed.as_millis()
    );
    assert!(
        elapsed.as_secs() < 60,
        "the scale pass took {elapsed:?}, which suggests a quadratic regression"
    );
}
