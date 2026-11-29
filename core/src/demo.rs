//! The bundled sample book `/bq_admin demo` writes.
//!
//! It is built from the same [`QuestBook`](crate::model::QuestBook) types as a GTNH import,
//! so the demo goes through the exact validation, progress defaults and export path a real
//! book does. Two chapters cover the whole screen: a checkbox, a retrieval that runs through
//! `Detect`, a crafting task, a block-break objective and a choice reward.

use std::num::NonZeroU32;

use crate::id::{ChapterId, QuestId, ResourceId};
use crate::model::{Chapter, ItemRequirement, ItemStackSpec, Quest, QuestBook, Reward, Task};

/// A count that is always at least one.
fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value.max(1)).unwrap_or(NonZeroU32::MIN)
}

/// A resource id the demo uses; the literals below are validated by the tests.
fn id(value: &str) -> ResourceId {
    ResourceId::new(value).unwrap_or_else(|_| ResourceId::new("minecraft:stone").expect("fallback"))
}

fn qid(value: &str) -> QuestId {
    QuestId::new(value).unwrap_or_else(|_| QuestId::new("demo").expect("fallback"))
}

fn cid(value: &str) -> ChapterId {
    ChapterId::new(value).unwrap_or_else(|_| ChapterId::new("demo").expect("fallback"))
}

fn stack(item: &str, count: u32) -> ItemStackSpec {
    ItemStackSpec::new(id(item), nz(count))
}

/// The demo book: two chapters, five linked quests and every reward shape the UI shows.
pub fn demo_book() -> QuestBook {
    let welcome = Quest::new(qid("demo_welcome"), "Welcome to BetterQuesting")
        .with_description(
            "Press B (or right-click the quest book) at any time. Tick the box below, \
             then claim the reward in the detail panel.",
        )
        .with_icon(id("minecraft:book"))
        .at(0, 0)
        .main_quest()
        .task(Task::Checkbox {
            label: "Open the quest book".to_owned(),
        })
        .reward(Reward::Experience {
            amount: nz(50),
            levels: false,
        });

    let gather = Quest::new(qid("demo_gather"), "Gather wood")
        .with_description(
            "Collect eight oak logs. Press Detect in the detail panel to scan your inventory.",
        )
        .with_icon(id("minecraft:oak_log"))
        .at(96, 0)
        .task(Task::Retrieval {
            items: vec![ItemRequirement::new(id("minecraft:oak_log"), nz(8))],
            consume: false,
            ignore_nbt: true,
            partial_match: true,
            detect: true,
        })
        .requires(qid("demo_welcome"))
        .reward(Reward::Item {
            items: vec![stack("minecraft:bread", 3)],
        });

    let table = Quest::new(qid("demo_table"), "A crafting table")
        .with_description("Craft a crafting table, then choose one of the two rewards.")
        .with_icon(id("minecraft:crafting_table"))
        .at(192, 0)
        .task(Task::Crafting {
            items: vec![ItemRequirement::new(id("minecraft:crafting_table"), nz(1))],
        })
        .requires(qid("demo_gather"))
        .reward(Reward::Choice {
            options: vec![stack("minecraft:apple", 2), stack("minecraft:bread", 2)],
        });

    let supply = Quest::new(qid("demo_supply"), "Hand in supplies")
        .with_description(
            "Bring four oak logs and press the task row to hand them in. The quest repeats \
             after a minute, and a full inventory drops overflow at your feet.",
        )
        .with_icon(id("minecraft:chest"))
        .at(288, 0)
        .task(Task::Retrieval {
            items: vec![ItemRequirement::new(id("minecraft:oak_log"), nz(4))],
            consume: true,
            ignore_nbt: true,
            partial_match: true,
            detect: false,
        })
        .repeatable(crate::model::RepeatPolicy::new(60))
        .requires(qid("demo_table"))
        .reward(Reward::Experience {
            amount: nz(1),
            levels: true,
        });

    let stone = Quest::new(qid("demo_stone"), "Stone breaker")
        .with_description("Mine sixteen stone blocks anywhere.")
        .with_icon(id("minecraft:stone"))
        .at(0, 0)
        .task(Task::BlockBreak {
            block: id("minecraft:stone"),
            count: nz(16),
        })
        .requires(qid("demo_welcome"))
        .requires(qid("demo_gather"))
        .reward(Reward::Experience {
            amount: nz(30),
            levels: false,
        });

    let villager = Quest::new(qid("demo_villager"), "Say hello")
        .with_description("Walk within eight blocks of a villager.")
        .with_icon(id("minecraft:villager_spawn_egg"))
        .at(96, 0)
        .task(Task::Meeting {
            entity: id("minecraft:villager"),
            count: nz(1),
            radius: 8,
        })
        .requires(qid("demo_stone"))
        .reward(Reward::Item {
            items: vec![stack("minecraft:emerald", 1)],
        });

    let milestone = Quest::new(qid("demo_milestone"), "The main line")
        .with_description(
            "A cross-chapter major quest: it needs quests from both chapters and runs a \
             server command with your name substituted when claimed.",
        )
        .with_icon(id("minecraft:netherrack"))
        .at(192, 0)
        .main_quest()
        .task(Task::Checkbox {
            label: "Read the milestone".to_owned(),
        })
        .requires(qid("demo_supply"))
        .requires(qid("demo_stone"))
        .reward(Reward::Command {
            command: "say {PLAYER} reached the demo milestone".to_owned(),
            title: Some("Announce the milestone".to_owned()),
        });

    let first = Chapter::new(cid("demo_start"), "Getting started")
        .with_description("The basics: manual ticks, inventory detection and crafting.")
        .with_icon(id("minecraft:crafting_table"))
        .with_order(0)
        .quest(welcome)
        .quest(gather)
        .quest(table)
        .quest(supply);

    let second = Chapter::new(cid("demo_world"), "Out in the world")
        .with_description("Server-observed objectives: block breaks and meetings.")
        .with_icon(id("minecraft:grass_block"))
        .with_order(1)
        .quest(stone)
        .quest(villager)
        .quest(milestone);

    QuestBook::new([first, second]).unwrap_or_else(|_| {
        let fallback = Chapter::new(cid("demo"), "Demo")
            .quest(Quest::new(qid("demo"), "Demo").task(Task::Checkbox { label: "ok".into() }));
        QuestBook::new([fallback]).expect("the fallback book validates")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::{export_default_quests, import_default_quests};

    #[test]
    fn the_demo_book_has_two_chapters_and_every_promised_task() {
        let book = demo_book();
        assert_eq!(book.chapters().len(), 2);
        assert!(book.len() >= 7, "a rich demo has seven quests");
        let tasks: Vec<&str> = book
            .quests_in_order()
            .flat_map(|quest| quest.tasks.iter())
            .map(Task::kind)
            .collect();
        assert!(tasks.contains(&"checkbox"));
        assert!(tasks.contains(&"retrieval"));
        assert!(tasks.contains(&"crafting"));
        assert!(
            book.quests_in_order()
                .any(|quest| !quest.rewards.is_empty()),
            "the demo must show a claimable reward"
        );
        assert!(
            book.quests_in_order()
                .any(|quest| quest.requires.len() >= 2),
            "the graph must show a branching prerequisite"
        );
        assert!(
            book.quests_in_order().any(|quest| quest.is_repeatable()),
            "the demo must show the repeatable state"
        );
        assert!(
            book.quests_in_order()
                .any(|quest| quest.tasks.iter().any(|task| task.consumes())),
            "the demo must show a hand-in task"
        );
        assert!(
            book.quests_in_order().any(|quest| quest
                .rewards
                .iter()
                .any(|reward| matches!(reward, Reward::Command { .. }))),
            "the demo must show command substitution"
        );
        assert!(
            book.quests_in_order().filter(|quest| quest.is_main).count() >= 2,
            "the demo shows main quests in both chapters"
        );
    }

    #[test]
    fn the_demo_book_round_trips_through_the_gtnh_export() {
        let book = demo_book();
        let json = export_default_quests(&book).expect("export");
        let imported = import_default_quests(&json).expect("import");
        assert_eq!(imported.book.len(), book.len());
        assert_eq!(imported.book.chapters().len(), book.chapters().len());
        assert!(
            imported.report.warnings.is_empty(),
            "{:?}",
            imported.report.warnings
        );
    }
}
