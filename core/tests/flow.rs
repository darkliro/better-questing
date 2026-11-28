//! End-to-end, headless flows over the public API.
//!
//! No GPU, no clock, no `sleep`: every step is an explicit event, evaluation
//! or claim.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;

use better_questing_core::engine::testing::FakeHost;
use better_questing_core::{
    Chapter, ChapterId, ClaimHost, Engine, ItemRequirement, ItemStackSpec, PartyManager, PlayerId,
    Position, Progress, Quest, QuestBook, QuestEvent, QuestId, QuestStatus, RepeatPolicy,
    RequirementLogic, ResourceId, Reward, RewardPolicy, Task, UiIntent, UiState, Visibility,
    decode, encode, export_default_quests, import_default_quests,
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

fn retrieval(item: &str, count: u32, consume: bool) -> Task {
    Task::Retrieval {
        items: vec![ItemRequirement::new(rid(item), nz(count))],
        consume,
        ignore_nbt: true,
        partial_match: false,
        detect: true,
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

fn reach(quest: &str, tasks: Vec<Task>) -> Quest {
    let mut quest = Quest::new(qid(quest), quest);
    quest.tasks = tasks;
    quest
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
fn every_prerequisite_logic_mode_behaves() {
    let engine = Engine::new(book([
        Quest::new(qid("a"), "A").task(check("a")),
        Quest::new(qid("b"), "B").task(check("b")),
        Quest::new(qid("all"), "All")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b")),
        Quest::new(qid("any"), "Any")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Any),
        Quest::new(qid("xor"), "Xor")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Xor),
        Quest::new(qid("nand"), "Nand")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Nand),
        Quest::new(qid("nor"), "Nor")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Nor),
        Quest::new(qid("xnor"), "Xnor")
            .task(check("x"))
            .requires(qid("a"))
            .requires(qid("b"))
            .with_logic(RequirementLogic::Xnor),
    ]));
    let mut progress = Progress::new();
    engine.evaluate(&mut progress, None);
    assert_eq!(progress.status(&qid("all")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("any")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("xor")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("nand")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("nor")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("xnor")), QuestStatus::Unlocked);

    complete(&engine, &mut progress, "a");
    assert_eq!(progress.status(&qid("any")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("all")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("xor")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("nand")), QuestStatus::Unlocked);

    complete(&engine, &mut progress, "b");
    assert_eq!(progress.status(&qid("all")), QuestStatus::Unlocked);
    assert_eq!(progress.status(&qid("xor")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("nand")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("nor")), QuestStatus::Locked);
    assert_eq!(progress.status(&qid("xnor")), QuestStatus::Unlocked);
}

#[test]
fn task_logic_combines_task_completion() {
    let engine = Engine::new(book([
        reach("any", vec![check("a"), check("b")]).with_task_logic(RequirementLogic::Any),
        reach("all", vec![check("a"), check("b")]),
    ]));
    let mut progress = Progress::new();
    engine.observe(
        &mut progress,
        &QuestEvent::Checkbox {
            quest: qid("any"),
            task: 0,
        },
    );
    engine.observe(
        &mut progress,
        &QuestEvent::Checkbox {
            quest: qid("all"),
            task: 0,
        },
    );
    engine.evaluate(&mut progress, None);
    assert_eq!(progress.status(&qid("any")), QuestStatus::Complete);
    assert_eq!(progress.status(&qid("all")), QuestStatus::Unlocked);
}

#[test]
fn detect_keeps_items_and_consume_removes_exactly_them() {
    let item = rid("minecraft:stone");
    let engine = Engine::new(book([
        Quest::new(qid("detect"), "Detect")
            .task(retrieval("minecraft:stone", 5, false))
            .reward(Reward::Experience {
                amount: nz(1),
                levels: false,
            }),
        Quest::new(qid("consume"), "Consume")
            .task(retrieval("minecraft:stone", 5, true))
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
fn detect_scans_the_host_inventory() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A").task(retrieval(
        "minecraft:stone",
        3,
        false,
    ))]));
    let mut progress = Progress::new();
    let mut host = FakeHost::with_capacity(64);
    host.put("minecraft:stone", 3);
    let newly = engine
        .detect(&mut progress, &host, &qid("a"), None, 0)
        .unwrap();
    assert_eq!(newly, vec![qid("a")]);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Complete);
}

#[test]
fn advancement_kill_stat_and_new_events_are_event_driven() {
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
        Quest::new(qid("break"), "Break").task(Task::BlockBreak {
            block: rid("minecraft:stone"),
            count: nz(2),
        }),
        Quest::new(qid("use"), "Use").task(Task::InteractItem {
            item: rid("minecraft:lever"),
            count: nz(1),
        }),
        Quest::new(qid("meet"), "Meet").task(Task::Meeting {
            entity: rid("minecraft:cow"),
            count: nz(2),
            radius: 4,
        }),
        Quest::new(qid("fluid"), "Fluid").task(Task::Fluid {
            fluid: rid("minecraft:water"),
            amount: nz(1000),
            consume: false,
        }),
        Quest::new(qid("xp"), "Xp").task(Task::Experience {
            amount: nz(30),
            levels: false,
            consume: false,
        }),
        Quest::new(qid("trigger"), "Trigger").task(Task::Trigger {
            id: rid("minecraft:custom"),
        }),
    ]));
    let mut progress = Progress::new();
    let events = [
        QuestEvent::Advancement {
            id: rid("minecraft:story/mine_stone"),
        },
        QuestEvent::Kill {
            entity: rid("minecraft:zombie"),
            count: 3,
        },
        QuestEvent::Stat {
            kind: rid("minecraft:custom"),
            id: rid("minecraft:jump"),
            value: 10,
        },
        QuestEvent::BlockBreak {
            block: rid("minecraft:stone"),
            count: 2,
        },
        QuestEvent::InteractItem {
            item: rid("minecraft:lever"),
            count: 1,
        },
        QuestEvent::Meet {
            entity: rid("minecraft:cow"),
            count: 2,
        },
        QuestEvent::Fluid {
            fluid: rid("minecraft:water"),
            amount: 1000,
        },
        QuestEvent::Experience {
            amount: 30,
            levels: false,
        },
        QuestEvent::Trigger {
            id: rid("minecraft:custom"),
        },
    ];
    for event in events {
        engine.observe(&mut progress, &event);
    }
    engine.evaluate(&mut progress, None);
    for quest in [
        "adv", "kill", "stat", "break", "use", "meet", "fluid", "xp", "trigger",
    ] {
        assert_eq!(
            progress.status(&qid(quest)),
            QuestStatus::Complete,
            "{quest}"
        );
    }
}

#[test]
fn a_location_task_needs_the_host_position_biome_and_structure() {
    let engine = Engine::new(book([Quest::new(qid("here"), "Here").task(
        Task::Location {
            dimension: rid("minecraft:overworld"),
            biome: Some(rid("minecraft:plains")),
            bounds: Some(better_questing_core::Bounds3i::new(
                [0, 0, 0],
                [16, 256, 16],
            )),
            range: Some(2),
            structure: None,
        },
    )]));
    let mut progress = Progress::new();
    engine.evaluate(&mut progress, None);
    assert_eq!(progress.status(&qid("here")), QuestStatus::Unlocked);
    let out =
        Position::new(rid("minecraft:overworld"), [64, 64, 64]).with_biome(rid("minecraft:plains"));
    engine.evaluate(&mut progress, Some(&out));
    assert_eq!(progress.status(&qid("here")), QuestStatus::Unlocked);
    let inside =
        Position::new(rid("minecraft:overworld"), [4, 64, 4]).with_biome(rid("minecraft:plains"));
    engine.evaluate(&mut progress, Some(&inside));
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
        .task(retrieval("minecraft:stone", 2, true))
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
fn a_repeat_cooldown_uses_the_injected_clock() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A")
        .task(check("a"))
        .repeatable(RepeatPolicy::new(100))]));
    let mut progress = Progress::new();
    let mut host = FakeHost::with_capacity(8);
    complete(&engine, &mut progress, "a");
    engine
        .claim_at(&mut progress, &mut host, &qid("a"), None, 1_000)
        .unwrap();
    assert_eq!(progress.status(&qid("a")), QuestStatus::Claimed);
    engine.evaluate_at(&mut progress, None, 1_050);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Claimed);
    engine.evaluate_at(&mut progress, None, 1_100);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Unlocked);
}

#[test]
fn command_scoreboard_and_loot_rewards_are_separated_from_state() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A")
        .task(check("a"))
        .reward(Reward::Command {
            command: "give PLAYER diamond 1".into(),
            title: None,
        })
        .reward(Reward::Scoreboard {
            objective: "quests".into(),
            score: 1,
        })
        .reward(Reward::Loot {
            table: rid("minecraft:chests/simple_dungeon"),
            rolls: nz(1),
        })]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    let mut host = FakeHost::with_capacity(64);
    host.variables
        .insert("PLAYER".to_owned(), "alice".to_owned());
    host.loot.insert(
        "minecraft:chests/simple_dungeon".to_owned(),
        vec![ItemStackSpec::new(rid("minecraft:bone"), nz(2))],
    );
    let outcome = engine
        .claim(&mut progress, &mut host, &qid("a"), None)
        .unwrap();
    assert_eq!(outcome.commands, vec!["give alice diamond 1"]);
    assert_eq!(host.scoreboard.get("quests"), Some(&1));
    assert_eq!(host.item_count(&rid("minecraft:bone")), 2);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Claimed);
}

#[test]
fn an_unresolved_loot_table_aborts_the_whole_claim() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A")
        .task(retrieval("minecraft:stone", 1, true))
        .reward(Reward::Loot {
            table: rid("minecraft:chests/missing"),
            rolls: nz(1),
        })]));
    let mut progress = Progress::new();
    engine.observe(
        &mut progress,
        &QuestEvent::Pickup {
            item: rid("minecraft:stone"),
            count: 1,
        },
    );
    engine.evaluate(&mut progress, None);
    let mut host = FakeHost::with_capacity(8);
    host.put("minecraft:stone", 1);
    assert!(
        engine
            .claim(&mut progress, &mut host, &qid("a"), None)
            .is_err()
    );
    assert_eq!(host.item_count(&rid("minecraft:stone")), 1);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Complete);
}

#[test]
fn claim_all_skips_choices_and_pays_the_rest() {
    let engine = Engine::new(book([
        Quest::new(qid("a"), "A")
            .task(check("a"))
            .reward(Reward::Item {
                items: vec![ItemStackSpec::new(rid("minecraft:stone"), nz(1))],
            }),
        Quest::new(qid("b"), "B")
            .task(check("b"))
            .reward(Reward::Choice {
                options: vec![ItemStackSpec::new(rid("minecraft:apple"), nz(1))],
            }),
    ]));
    let mut progress = Progress::new();
    complete(&engine, &mut progress, "a");
    complete(&engine, &mut progress, "b");
    let mut host = FakeHost::with_capacity(16);
    let outcomes = engine.claim_all(&mut progress, &mut host, 0);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(progress.status(&qid("a")), QuestStatus::Claimed);
    assert_eq!(progress.status(&qid("b")), QuestStatus::Complete);
}

#[test]
fn operator_helpers_complete_reset_and_reopen_a_claim() {
    let engine = Engine::new(book([Quest::new(qid("a"), "A").task(check("a"))]));
    let mut progress = Progress::new();
    engine.force_complete(&mut progress, &qid("a")).unwrap();
    assert_eq!(progress.status(&qid("a")), QuestStatus::Complete);
    let mut host = FakeHost::with_capacity(8);
    engine
        .claim(&mut progress, &mut host, &qid("a"), None)
        .unwrap();
    assert!(engine.claim_reset(&mut progress, &qid("a")));
    assert_eq!(progress.status(&qid("a")), QuestStatus::Complete);
    engine.reset_quest(&mut progress, &qid("a"));
    assert_eq!(progress.status(&qid("a")), QuestStatus::Locked);
    engine.reset_all(&mut progress);
    assert_eq!(progress.quests.len(), 1);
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
fn the_ui_state_navigates_filters_and_hit_tests() {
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
    let mut state = UiState::new(better_questing_core::Rect::new(0, 0, 640, 480));
    state.apply(UiIntent::OpenBook, &book, &progress, &engine);
    let canvas = state.canvas(&book, &progress, &engine).unwrap();
    assert_eq!(canvas.nodes.len(), 1);
    let screen = state
        .viewport
        .world_to_screen((2, 2))
        .expect("a small coordinate fits");
    assert_eq!(state.viewport.quest_at(&canvas, screen), Some(qid("a")));

    state.apply(UiIntent::SelectQuest(qid("a")), &book, &progress, &engine);
    complete(&engine, &mut progress, "a");
    state.refresh(&book, &progress, &engine);
    let detail = state.detail(&book, &progress, None).unwrap();
    assert!(detail.can_claim);
    assert_eq!(state.book.done, 1);
    assert_eq!(state.book.claimable, 1);

    state.apply(UiIntent::Search("b".into()), &book, &progress, &engine);
    let canvas = state.canvas(&book, &progress, &engine).unwrap();
    assert_eq!(state.filter.apply(&canvas).len(), 1);
    state.apply(
        UiIntent::SelectChapter(ChapterId::new("two").unwrap()),
        &book,
        &progress,
        &engine,
    );
    assert!(
        state
            .canvas(&book, &progress, &engine)
            .unwrap()
            .nodes
            .is_empty()
    );
}

#[test]
fn import_and_export_round_trip_a_real_book() {
    let json = r#"{
      "questDatabase:9": {
        "0:10": {"questID:3": 0, "properties:10": {"betterquesting:10": {"id:8": "a", "name:8": "A"}},
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:checkbox", "properties:10": {"label:8": "ok"}}}},
        "1:10": {"questID:3": 1, "properties:10": {"betterquesting:10": {"id:8": "b", "name:8": "B"}},
          "preRequisites:11": [0],
          "tasks:9": {"0:10": {"taskID:8": "bq_standard:retrieval",
            "properties:10": {"items:9": {"0:10": {"id:8": "minecraft:stone", "Count:3": 3}}}}},
          "rewards:9": {"0:10": {"rewardID:8": "bq_standard:xp",
            "properties:10": {"amount:3": 5, "levels:1": 1}}}}
      },
      "questLines:9": {"0:10": {"properties:10": {"betterquesting:10": {"id:8": "start", "name:8": "Start"}},
        "quests:9": [0, 1]}}
    }"#;
    let first = import_default_quests(json).unwrap();
    let exported = export_default_quests(&first.book).unwrap();
    let second = import_default_quests(&exported).unwrap();
    assert_eq!(second.book, first.book);
    assert_eq!(second.book.len(), 2);
    let mut protocol = BTreeMap::new();
    protocol.insert(qid("a"), QuestStatus::Unlocked);
    assert!(
        better_questing_core::net::encode_server(
            &better_questing_core::net::ServerMessage::SyncPlayerProgress { quests: protocol }
        )
        .is_ok()
    );
}

#[test]
fn invalid_rewards_are_refused_when_the_book_is_built_not_when_clicked() {
    let empty_choice = QuestBook::new([chapter([Quest::new(qid("a"), "A")
        .task(check("a"))
        .reward(Reward::Choice { options: vec![] })])]);
    assert!(empty_choice.is_err());
}
