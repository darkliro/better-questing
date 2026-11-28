//! A small topological validator for a quest dependency graph.
//!
//! This is deliberately tiny, and MIT like the rest of the crate. `SunnyQuests`
//! remains the reference implementation and is used as a dev-only oracle: the
//! tests below assert that both accept and refuse the same books and produce
//! the same completion order. It is not linked into the shipped mod, because a
//! `.smod` refuses path dependencies and `SunnyQuests` is both unpublished and
//! PolyForm-Shield rather than MIT.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::id::QuestId;

/// Why a set of quests is not a dependency graph.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    /// Two nodes share an id.
    DuplicateQuest {
        /// The repeated id.
        id: QuestId,
    },
    /// One node lists the same dependency twice.
    DuplicateDependency {
        /// The node.
        quest: QuestId,
        /// The repeated dependency.
        dependency: QuestId,
    },
    /// A dependency names a node that is not in the graph.
    UnknownDependency {
        /// The node.
        quest: QuestId,
        /// The missing dependency.
        dependency: QuestId,
    },
    /// The graph contains a cycle.
    Cycle {
        /// The cycle's ids, smallest first.
        quests: Vec<QuestId>,
    },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateQuest { id } => write!(f, "duplicate quest id {id}"),
            Self::DuplicateDependency { quest, dependency } => {
                write!(f, "quest {quest} lists dependency {dependency} twice")
            }
            Self::UnknownDependency { quest, dependency } => {
                write!(f, "quest {quest} depends on unknown quest {dependency}")
            }
            Self::Cycle { quests } => {
                f.write_str("quest dependency cycle:")?;
                for id in quests {
                    write!(f, " {id}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for GraphError {}

/// Order `nodes` so every dependency precedes its dependents.
///
/// Ties go to the smallest id, so the order is deterministic. The walk is
/// iterative, so a GTNH-sized chain of thousands of quests does not recurse.
pub fn order(nodes: &[(QuestId, Vec<QuestId>)]) -> Result<Vec<QuestId>, GraphError> {
    let mut index = BTreeMap::new();
    for (position, (id, _)) in nodes.iter().enumerate() {
        if index.insert(id.clone(), position).is_some() {
            return Err(GraphError::DuplicateQuest { id: id.clone() });
        }
    }

    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (position, (id, dependencies)) in nodes.iter().enumerate() {
        let mut seen = BTreeSet::new();
        for dependency in dependencies {
            if !seen.insert(dependency.clone()) {
                return Err(GraphError::DuplicateDependency {
                    quest: id.clone(),
                    dependency: dependency.clone(),
                });
            }
            let Some(&dependency) = index.get(dependency) else {
                return Err(GraphError::UnknownDependency {
                    quest: id.clone(),
                    dependency: dependency.clone(),
                });
            };
            outgoing[dependency].push(position);
            incoming[position].push(dependency);
        }
    }

    let mut remaining: Vec<usize> = incoming.iter().map(Vec::len).collect();
    let mut ready: BTreeSet<(QuestId, usize)> = remaining
        .iter()
        .enumerate()
        .filter(|(_, count)| **count == 0)
        .map(|(position, _)| (nodes[position].0.clone(), position))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some((_, position)) = ready.pop_first() {
        order.push(nodes[position].0.clone());
        for &dependent in &outgoing[position] {
            remaining[dependent] -= 1;
            if remaining[dependent] == 0 {
                ready.insert((nodes[dependent].0.clone(), dependent));
            }
        }
    }
    if order.len() == nodes.len() {
        return Ok(order);
    }

    // Walk unresolved incoming edges until a node repeats; the repeated stretch
    // is the cycle, not the quests merely downstream of it.
    let mut start = remaining
        .iter()
        .enumerate()
        .filter(|(_, count)| **count != 0)
        .min_by_key(|(position, _)| nodes[*position].0.clone())
        .map(|(position, _)| position)
        .expect("a partial order leaves an unresolved node");
    let mut seen: Vec<Option<usize>> = vec![None; nodes.len()];
    let mut path: Vec<usize> = Vec::new();
    let cycle = loop {
        if let Some(first) = seen[start] {
            break path[first..]
                .iter()
                .map(|&position| nodes[position].0.clone())
                .collect();
        }
        seen[start] = Some(path.len());
        path.push(start);
        start = *incoming[start]
            .iter()
            .find(|&&position| remaining[position] != 0)
            .expect("an unresolved node keeps an unresolved dependency");
    };
    Err(GraphError::Cycle {
        quests: rotate_to_smallest(cycle),
    })
}

fn rotate_to_smallest(mut cycle: Vec<QuestId>) -> Vec<QuestId> {
    if let Some(first) = cycle
        .iter()
        .enumerate()
        .min_by_key(|(_, id)| *id)
        .map(|(position, _)| position)
    {
        cycle.rotate_left(first);
    }
    cycle
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;

    fn id(value: &str) -> QuestId {
        QuestId::new(value).unwrap()
    }

    fn nodes(edges: &[(&str, &[&str])]) -> Vec<(QuestId, Vec<QuestId>)> {
        edges
            .iter()
            .map(|(quest, dependencies)| {
                (
                    id(quest),
                    dependencies
                        .iter()
                        .map(|dependency| id(dependency))
                        .collect(),
                )
            })
            .collect()
    }

    #[test]
    fn dependencies_precede_dependents_with_smallest_id_ties() {
        let order = order(&nodes(&[
            ("c", &["a"]),
            ("b", &["a"]),
            ("a", &[]),
            ("d", &["b", "c"]),
        ]))
        .unwrap();
        assert_eq!(order, vec![id("a"), id("b"), id("c"), id("d")]);
    }

    #[test]
    fn cycles_and_unknown_edges_are_named() {
        assert_eq!(
            order(&nodes(&[("a", &["b"]), ("b", &["a"])])),
            Err(GraphError::Cycle {
                quests: vec![id("a"), id("b")]
            })
        );
        assert_eq!(
            order(&nodes(&[("a", &["z"])])),
            Err(GraphError::UnknownDependency {
                quest: id("a"),
                dependency: id("z")
            })
        );
        assert_eq!(
            order(&nodes(&[("a", &["a"])])),
            Err(GraphError::Cycle {
                quests: vec![id("a")]
            })
        );
    }

    #[test]
    fn a_thousand_quest_chain_does_not_recurse() {
        let chain: Vec<(QuestId, Vec<QuestId>)> = (1..=2_000)
            .map(|value| {
                let quest = id(&format!("q{value}"));
                let dependencies = if value == 1 {
                    Vec::new()
                } else {
                    vec![id(&format!("q{}", value - 1))]
                };
                (quest, dependencies)
            })
            .collect();
        let order = order(&chain).unwrap();
        assert_eq!(order.len(), 2_000);
    }

    /// SunnyQuests is the reference oracle, kept as a dev dependency only.
    #[test]
    fn agrees_with_sunnyquests_on_valid_and_invalid_books() {
        use sunnyquests::{QuestBook, QuestId as GraphId, QuestNode};

        let numeric = |value: &str| {
            GraphId::new(NonZeroU32::new(value.trim_start_matches('q').parse().unwrap()).unwrap())
        };
        let oracle = |edges: &[(&str, &[&str])]| {
            QuestBook::new(edges.iter().map(|(quest, dependencies)| {
                dependencies
                    .iter()
                    .fold(QuestNode::new(numeric(quest)), |node, dependency| {
                        node.depends_on(numeric(dependency))
                    })
            }))
        };
        let mine = |edges: &[(&str, &[&str])]| order(&nodes(edges));

        for edges in [
            &[("q1", &[][..]), ("q2", &["q1"][..])][..],
            &[("q1", &["q2"][..]), ("q2", &["q1"][..])][..],
            &[("q1", &["q3"][..])][..],
            &[("q1", &["q1"][..])][..],
        ] {
            assert_eq!(mine(edges).is_ok(), oracle(edges).is_ok(), "{edges:?}");
        }

        let edges: &[(&str, &[&str])] = &[("q3", &["q1", "q2"]), ("q1", &[]), ("q2", &["q1"])];
        let ours = mine(edges).unwrap();
        let theirs = oracle(edges).unwrap();
        let theirs: Vec<String> = theirs.order().iter().map(|id| format!("q{id}")).collect();
        let ours: Vec<String> = ours.into_iter().map(|id| id.to_string()).collect();
        assert_eq!(ours, theirs);
    }
}
