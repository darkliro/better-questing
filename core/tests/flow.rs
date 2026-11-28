//! End-to-end, headless flows over the public API.
//!
//! No GPU, no clock, no `sleep`: every step is an explicit event, evaluation
//! or claim.

use std::num::NonZeroU32;
use std::sync::Arc;

use better_questing_core::engine::testing::FakeHost;
use better_questing_core::{
    Chapter, ChapterId, ClaimHost, Engine, ItemStackSpec, PartyManager, PlayerId, Position,
    Progress, Quest, QuestBook, QuestEvent, QuestId, QuestStatus, RepeatPolicy, RequirementLogic,
    ResourceId, Reward, RewardPolicy, Task, Visibility, decode, encode,
};

fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("test counts are nonzero")
}

fn qid(value: &str) -> QuestId {
    QuestId::new(value).expect("test ids are legal")
}

fn rid(value: &str) -> ResourceId {
    ResourceId::new(value).expect("test resources are legal")
}

fn player(value: &str) -> PlayerId {
    PlayerId::new(value).expect("test players are legal")
}

fn check(label: &str) -> Task {
    Task::Checkbox {
        label: label.to_owned(),
    }
}

fn chapter(quests: impl IntoIterator<Item = Quest>) -> Chapter {
    let mut chapter = Chapter::new(ChapterId::new("one").expect("a legal chapter id"), "One");
    for quest in quests {
        chapter = chapter.quest(quest);
    }
    chapter
}

fn book(quests: impl IntoIterator<Item = Quest>) -> Arc<QuestBook> {
    Arc::new(QuestBook::new([chapter(quests)]).expect("the test book is valid"))
}

fn complete(engine: &Engine, progress: &mut Progress, quest: &str) {
    engine.observe(
        progress,
        &QuestEvent::Checkbox {
            quest: qid(quest),
            task: 0,
        },
    );
    engine.evaluate(progress, None);
}

#[test]
fn a_chain_unlocks_one_quest_at_a_time() {
    let engine = Engine::new(book([
        Quest::new(qid("q1"), "Q1").task(check("a")),
        Quest::new(qid("q2"), "Q2")
            .task(check("b"))
            .requires(qid("q1")),
        Quest::new(qid("q3"), "Q3")
            .task(check("c"))
            .requires(qid("q2")),
    ]));
    let mut progress = Progress::new();

    engine.evaluate(&mut progress, None);
    assert_eq!(progress.status(&qid("q1")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("q2")), QuestStatus::Locked);

    complete(&engine, &mut progress, "q1");
    assert_eq!(progress.status(&qid("q1")), QuestStatus::Complete);
    assert_eq!(progress.status(&qid("q2")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("q3")), QuestStatus::Locked);

    complete(&engine, &mut progress, "q2");
    assert_eq!(progress.status(&qid("q3")), QuestStatus::Unlocked);
}

#[test]
fn any_and_all_combine_prerequisites() {
    let engine = Engine::new(book([
        Quest::new(qid("a"), "A").task(check("a")),
        Quest::new(qid("b"), "B").task(check("b")),
        Quest::new(qid("any"), "Any")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Any),
        Quest::new(qid("all"), "All")
            .task(check("y"))
            .requires(qid("a"))
            .requires(qid("b")),
    ]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    assert_eq!(progress.status(&qid("any")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("all")), QuestStatus::Locked);
    complete(&engine, &mut progress, "b");
    assert_eq!(progress.status(&qid("all")), QuestStatus::Unlocked);
}

#[test]
fn detect_keeps_items_and_consume_removes_exactly_them() {
    let item = rid("minecraft:stone");
    let engine = Engine::new(book([
        Quest::new(qid("detect"), "Detect")
            .task(Task::Retrieval {
                items: vec![better_questing_core::ItemRequirement::new(
                    item.clone(),
                    nz(5),
                )],
                consume: false,
                ignore_nbt: true,
            })
            .reward(Reward::Experience {
                amount: nz(1),
                levels: false,
            }),
        Quest::new(qid("consume"), "Consume")
            .task(Task::Retrieval {
                items: vec![better_questing_core::ItemRequirement::new(
                    item.clone(),
                    nz(5),
                )],
                consume: true,
                ignore_nbt: true,
            })
            .reward(Reward::Experience {
                amount: nz(1),
                levels: false,
            }),
    ]));
    let mut progress = Progress::new();
    engine.observe(
        &mut progress,
        &QuestEvent::Pickup {
            item: item.clone(),
            count: 5,
        },
    );
    engine.evaluate(&mut progress, None);

    let mut host = FakeHost::with_capacity(64);
    host.put("minecraft:stone", 5);
    engine
        .claim(&mut progress, &mut host, &qid("detect"), None)
        .expect("detect claims without consuming");
    assert_eq!(host.item_count(&item), 5);
    engine
        .claim(&mut progress, &mut host, &qid("consume"), None)
        .expect("consume claims and takes the items");
    assert_eq!(host.item_count(&item), 0);
}

#[test]
fn advancement_kill_and_stat_are_event_driven() {
    let engine = Engine::new(book([
        Quest::new(qid("adv"), "Adv").task(Task::Advancement {
            id: rid("minecraft:story/mine_stone"),
        }),
        Quest::new(qid("kill"), "Kill").task(Task::Kill {
            entity: rid("minecraft:zombie"),
            count: nz(3),
        }),
        Quest::new(qid("stat"), "Stat").task(Task::Stat {
            kind: rid("minecraft:custom"),
            id: rid("minecraft:jump"),
            count: nz(10),
        }),
    ]));
    let mut progress = Progress::new();
    engine.observe(
        &mut progress,
        &QuestEvent::Advancement {
            id: rid("minecraft:story/mine_stone"),
        },
    );
    engine.observe(
        &mut progress,
        &QuestEvent::Kill {
            entity: rid("minecraft:zombie"),
            count: 3,
        },
    );
    engine.observe(
        &mut progress,
        &QuestEvent::Stat {
            kind: rid("minecraft:custom"),
            id: rid("minecraft:jump"),
            value: 10,
        },
    );
    engine.evaluate(&mut progress, None);
    for quest in ["adv", "kill", "stat"] {
        assert_eq!(progress.status(&qid(quest)), QuestStatus::Complete);
    }
}

#[test]
fn a_location_task_needs_the_host_position() {
    let engine = Engine::new(book([Quest::new(qid("here"), "Here").task(
        Task::Location {
            dimension: rid("minecraft:overworld"),
            biome: None,
            bounds: Some(better_questing_core::Bounds3i::new(
                [0, 0, 0],
                [16, 256, 16],
            )),
        },
    )]));
    let mut progress = Progress::new();
    engine.evaluate(&mut progress, None);
    assert_eq!(progress.status(&qid("here")), QuestStatus::Unlocked);
    let position = Position::new(rid("minecraft:overworld"), [4, 64, 4]);
    engine.evaluate(&mut progress, Some(&position));
    assert_eq!(progress.status(&qid("here")), QuestStatus::Complete);
}

#[test]
fn a_claim_is_idempotent_and_never_duplicates_rewards() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A").task(check("a")).reward(
        Reward::Item {
            items: vec![ItemStackSpec::new(rid("minecraft:stone"), nz(2))],
        },
    )]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    let mut host = FakeHost::with_capacity(64);
    engine
        .claim(&mut progress, &mut host, &qid("a"), None)
        .unwrap();
    assert_eq!(host.item_count(&rid("minecraft:stone")), 2);
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .is_err()
    );
    assert_eq!(host.item_count(&rid("minecraft:stone")), 2);
}

#[test]
fn a_choice_must_be_in_range_and_is_the_only_stack_granted() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A").task(check("a")).reward(
        Reward::Choice {
            options: vec![
                ItemStackSpec::new(rid("minecraft:apple"), nz(1)),
                ItemStackSpec::new(rid("minecraft:bread"), nz(3)),
            ],
        },
    )]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    let mut host = FakeHost::with_capacity(64);
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .is_err()
    );
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), Some(2))
            .is_err()
    );
    engine
        .claim(&mut progress, &mut host, &qid("a"), Some(1))
        .unwrap();
    assert_eq!(host.item_count(&rid("minecraft:apple")), 0);
    assert_eq!(host.item_count(&rid("minecraft:bread")), 3);
}

#[test]
fn a_full_inventory_refuses_without_losing_the_hand_in() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A")
        .task(Task::Retrieval {
            items: vec![better_questing_core::ItemRequirement::new(
                rid("minecraft:stone"),
                nz(2),
            )],
            consume: true,
            ignore_nbt: true,
        })
        .reward(Reward::Item {
            items: vec![ItemStackSpec::new(rid("minecraft:diamond"), nz(1))],
        })]));
    let mut progress = Progress::new();
    engine.observe(
        &mut progress,
        &QuestEvent::Pickup {
            item: rid("minecraft:stone"),
            count: 2,
        },
    );
    engine.evaluate(&mut progress, None);
    let mut host = FakeHost::with_capacity(3);
    host.put("minecraft:stone", 3);
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .is_err()
    );
    assert_eq!(host.used(), 3);
    assert_eq!(host.item_count(&rid("minecraft:stone")), 3);
    assert_eq!(host.item_count(&rid("minecraft:diamond")), 0);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Complete);
}

#[test]
fn a_repeatable_quest_resets_tasks_and_then_honours_its_cap() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A")
        .task(check("a"))
        .reward(Reward::Experience {
            amount: nz(5),
            levels: false,
        })
        .repeatable(RepeatPolicy::new(0).with_cap(nz(2)))]));
    let mut progress = Progress::new();
    let mut host = FakeHost::with_capacity(8);

    for expected in 1..=2 {
        complete(&engine, &mut progress, "a");
        let outcome = engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .unwrap();
        assert_eq!(outcome.repeated, expected < 2);
        assert_eq!(host.experience, 5 * expected);
    }
    assert_eq!(progress.status(&qid("a")), QuestStatus::Claimed);
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .is_err()
    );
}

#[test]
fn a_party_shares_completion_and_its_policy_decides_claims() {
    let mut parties = PartyManager::new();
    let alice = player("alice");
    let bob = player("bob");
    let id = parties
        .create(&alice, RewardPolicy::SharedOnce)
        .expect("alice starts a party");
    parties.invite(&alice, &bob).unwrap();
    parties.join(&bob, id).unwrap();
    let quest = qid("q1");
    parties.record_completion(&alice, &quest);
    assert!(parties.party_of(&bob).unwrap().is_complete(&quest));
    assert!(parties.take_claim(&alice, &quest));
    assert!(!parties.take_claim(&bob, &quest));

    let carol = player("carol");
    let dave = player("dave");
    let per_player = parties.create(&carol, RewardPolicy::PerPlayer).unwrap();
    parties.invite(&carol, &dave).unwrap();
    parties.join(&dave, per_player).unwrap();
    assert!(parties.take_claim(&carol, &quest));
    assert!(parties.take_claim(&dave, &quest));
}

#[test]
fn reload_tolerates_a_quest_removed_from_the_book() {
    let engine = Engine::new(book([
        Quest::new(qid("a"), "A").task(check("a")),
        Quest::new(qid("b"), "B").task(check("b")),
    ]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    progress.quests.insert(
        qid("removed"),
        better_questing_core::engine::QuestProgress::new(
            &Quest::new(qid("removed"), "R").task(check("r")),
        ),
    );
    let bytes = encode("book", &progress).unwrap();

    let reloaded_book = book([Quest::new(qid("a"), "A").task(check("a"))]);
    let loaded = decode("book", &reloaded_book, &bytes).unwrap();
    assert_eq!(loaded.orphans, vec![qid("b"), qid("removed")]);
    assert_eq!(loaded.progress.status(&qid("a")), QuestStatus::Complete);
}

#[test]
fn the_view_model_navigates_hides_and_hit_tests() {
    use better_questing_core::ui::BookViewModel;

    let book = Arc::new(
        QuestBook::new([
            chapter([
                Quest::new(qid("a"), "A").at(0, 0).task(check("a")),
                Quest::new(qid("b"), "B")
                    .at(64, 0)
                    .task(check("b"))
                    .requires(qid("a"))
                    .with_visibility(Visibility::Chain),
            ]),
            Chapter::new(ChapterId::new("two").expect("a legal id"), "Two"),
        ])
        .unwrap(),
    );
    let engine = Engine::new(book.clone());
    let mut progress = Progress::new();
    let mut view = BookViewModel::new(&book);

    assert_eq!(view.nodes(&book, &progress, &engine).len(), 1);
    assert_eq!(view.edges(&book), vec![(qid("a"), qid("b"))]);

    let screen = view.camera.world_to_screen((0, 0)).unwrap();
    assert_eq!(
        view.hit_test(&book, &progress, &engine, (screen.0 + 2, screen.1 + 2)),
        Some(qid("a"))
    );

    complete(&engine, &mut progress, "a");
    assert_eq!(view.nodes(&book, &progress, &engine).len(), 2);
    let detail = view.detail(&book, &progress, &qid("a")).unwrap();
    assert!(detail.can_claim);

    view.select_chapter(&book, &ChapterId::new("two").unwrap())
        .unwrap();
    assert!(view.nodes(&book, &progress, &engine).is_empty());
}

#[test]
fn invalid_rewards_are_refused_when_the_book_is_built_not_when_clicked() {
    let empty_choice = QuestBook::new([chapter([Quest::new(qid("a"), "A")
        .task(check("a"))
        .reward(Reward::Choice { options: vec![] })])]);
    assert!(empty_choice.is_err());
}
