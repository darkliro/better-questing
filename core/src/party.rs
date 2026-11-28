//! Parties and shared quest completion.
//!
//! A party is a small state machine over player keys. The host supplies the
//! keys; this module owns the invariants: one party per player, one leader,
//! an invite-only join, and a named refusal for every illegal move.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{PlayerId, QuestId};

/// A party's id.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct PartyId(u64);

impl PartyId {
    /// A party id, or `None` for zero (which is never an id).
    pub fn new(value: u64) -> Option<Self> {
        (value != 0).then_some(Self(value))
    }

    /// The number this id carries.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for PartyId {
    type Error = PartyIdError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value).ok_or(PartyIdError)
    }
}

impl From<PartyId> for u64 {
    fn from(value: PartyId) -> Self {
        value.0
    }
}

/// Why a number is not a party id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartyIdError;

impl fmt::Display for PartyIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a party id is nonzero")
    }
}

impl std::error::Error for PartyIdError {}

/// How a party shares rewards.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RewardPolicy {
    /// Every member may claim individually.
    #[default]
    PerPlayer,
    /// The first member to claim takes the reward; the quest is done for all.
    SharedOnce,
}

/// One party.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    /// The id.
    pub id: PartyId,
    /// The leader.
    pub leader: PlayerId,
    /// Every member, leader included.
    pub members: BTreeSet<PlayerId>,
    /// How rewards are shared.
    pub policy: RewardPolicy,
    /// Quests a member completed and that count as done for the party.
    #[serde(default)]
    pub completed: BTreeSet<QuestId>,
    /// Outstanding invites.
    #[serde(default)]
    pub invites: BTreeSet<PlayerId>,
    /// Quests already claimed under [`RewardPolicy::SharedOnce`].
    #[serde(default)]
    pub shared_claimed: BTreeSet<QuestId>,
}

impl Party {
    /// Whether `player` is a member.
    pub fn has(&self, player: &PlayerId) -> bool {
        self.members.contains(player)
    }

    /// Whether `quest` is complete for the party.
    pub fn is_complete(&self, quest: &QuestId) -> bool {
        self.completed.contains(quest)
    }
}

/// Why a party action was refused.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartyError {
    /// The party id names no party.
    UnknownParty {
        /// The id.
        party: PartyId,
    },
    /// The player is in no party.
    NotInParty {
        /// The player.
        player: PlayerId,
    },
    /// The player is already in a party.
    AlreadyInParty {
        /// The player.
        player: PlayerId,
    },
    /// The player is not a member of this party.
    NotMember {
        /// The player.
        player: PlayerId,
    },
    /// Only the leader may do that.
    NotLeader {
        /// The player.
        player: PlayerId,
    },
    /// The target is already a member.
    AlreadyMember {
        /// The player.
        player: PlayerId,
    },
    /// The target was not invited.
    NotInvited {
        /// The player.
        player: PlayerId,
    },
    /// The target was already invited.
    AlreadyInvited {
        /// The player.
        player: PlayerId,
    },
    /// The leader must transfer leadership before leaving.
    LeaderCannotLeave,
    /// The leader cannot kick themselves.
    CannotKickSelf,
    /// A party must keep at least its leader.
    LastMember,
}

impl fmt::Display for PartyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownParty { party } => write!(f, "unknown party {}", party.get()),
            Self::NotInParty { player } => write!(f, "{player} is in no party"),
            Self::AlreadyInParty { player } => write!(f, "{player} is already in a party"),
            Self::NotMember { player } => write!(f, "{player} is not a party member"),
            Self::NotLeader { player } => write!(f, "{player} is not the party leader"),
            Self::AlreadyMember { player } => write!(f, "{player} is already a member"),
            Self::NotInvited { player } => write!(f, "{player} was not invited"),
            Self::AlreadyInvited { player } => write!(f, "{player} was already invited"),
            Self::LeaderCannotLeave => {
                f.write_str("the leader must transfer leadership before leaving")
            }
            Self::CannotKickSelf => f.write_str("the leader cannot kick themselves"),
            Self::LastMember => f.write_str("a party cannot have no member"),
        }
    }
}

impl std::error::Error for PartyError {}

/// Every party and the player-to-party index.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyManager {
    next_id: u64,
    /// The parties by id.
    pub parties: BTreeMap<PartyId, Party>,
    /// Player -> party.
    pub by_player: BTreeMap<PlayerId, PartyId>,
}

impl PartyManager {
    /// An empty manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a party led by `leader`.
    pub fn create(
        &mut self,
        leader: &PlayerId,
        policy: RewardPolicy,
    ) -> Result<PartyId, PartyError> {
        if self.by_player.contains_key(leader) {
            return Err(PartyError::AlreadyInParty {
                player: leader.clone(),
            });
        }
        self.next_id = self.next_id.saturating_add(1);
        let id = PartyId::new(self.next_id).expect("ids start at one");
        let mut members = BTreeSet::new();
        members.insert(leader.clone());
        self.parties.insert(
            id,
            Party {
                id,
                leader: leader.clone(),
                members,
                policy,
                completed: BTreeSet::new(),
                invites: BTreeSet::new(),
                shared_claimed: BTreeSet::new(),
            },
        );
        self.by_player.insert(leader.clone(), id);
        Ok(id)
    }

    /// The party `player` belongs to.
    pub fn party_of(&self, player: &PlayerId) -> Option<&Party> {
        self.by_player
            .get(player)
            .and_then(|id| self.parties.get(id))
    }

    /// Invite `target` to the leader's party.
    pub fn invite(&mut self, actor: &PlayerId, target: &PlayerId) -> Result<PartyId, PartyError> {
        let id = self.leader_party(actor)?;
        if self.by_player.contains_key(target) {
            return Err(PartyError::AlreadyMember {
                player: target.clone(),
            });
        }
        let party = self
            .parties
            .get_mut(&id)
            .expect("the index names a live party");
        if !party.invites.insert(target.clone()) {
            return Err(PartyError::AlreadyInvited {
                player: target.clone(),
            });
        }
        Ok(id)
    }

    /// Accept an invite.
    pub fn join(&mut self, player: &PlayerId, party: PartyId) -> Result<(), PartyError> {
        if self.by_player.contains_key(player) {
            return Err(PartyError::AlreadyInParty {
                player: player.clone(),
            });
        }
        let target = self
            .parties
            .get_mut(&party)
            .ok_or(PartyError::UnknownParty { party })?;
        if !target.invites.remove(player) {
            return Err(PartyError::NotInvited {
                player: player.clone(),
            });
        }
        target.members.insert(player.clone());
        self.by_player.insert(player.clone(), party);
        Ok(())
    }

    /// Leave a party. The leader must transfer first.
    pub fn leave(&mut self, player: &PlayerId) -> Result<(), PartyError> {
        let id = self
            .by_player
            .get(player)
            .copied()
            .ok_or_else(|| PartyError::NotInParty {
                player: player.clone(),
            })?;
        let party = self
            .parties
            .get_mut(&id)
            .expect("the index names a live party");
        if &party.leader == player {
            return Err(PartyError::LeaderCannotLeave);
        }
        party.members.remove(player);
        self.by_player.remove(player);
        if party.members.is_empty() {
            self.parties.remove(&id);
        }
        Ok(())
    }

    /// Remove `target` from the leader's party.
    pub fn kick(&mut self, actor: &PlayerId, target: &PlayerId) -> Result<(), PartyError> {
        if actor == target {
            return Err(PartyError::CannotKickSelf);
        }
        let id = self.leader_party(actor)?;
        let party = self
            .parties
            .get_mut(&id)
            .expect("the index names a live party");
        if !party.members.contains(target) {
            return Err(PartyError::NotMember {
                player: target.clone(),
            });
        }
        party.members.remove(target);
        party.invites.remove(target);
        self.by_player.remove(target);
        Ok(())
    }

    /// Make `target` the leader.
    pub fn transfer(&mut self, actor: &PlayerId, target: &PlayerId) -> Result<(), PartyError> {
        let id = self.leader_party(actor)?;
        let party = self
            .parties
            .get_mut(&id)
            .expect("the index names a live party");
        if !party.members.contains(target) {
            return Err(PartyError::NotMember {
                player: target.clone(),
            });
        }
        party.leader = target.clone();
        Ok(())
    }

    fn leader_party(&self, actor: &PlayerId) -> Result<PartyId, PartyError> {
        let id = self
            .by_player
            .get(actor)
            .copied()
            .ok_or_else(|| PartyError::NotInParty {
                player: actor.clone(),
            })?;
        let party = self.parties.get(&id).expect("the index names a live party");
        if &party.leader != actor {
            return Err(PartyError::NotLeader {
                player: actor.clone(),
            });
        }
        Ok(id)
    }

    /// Record that `player` completed `quest`; every member sees it as complete.
    pub fn record_completion(&mut self, player: &PlayerId, quest: &QuestId) {
        if let Some(id) = self.by_player.get(player).copied()
            && let Some(party) = self.parties.get_mut(&id)
        {
            party.completed.insert(quest.clone());
        }
    }

    /// Whether `player` may claim `quest` now.
    ///
    /// Under `SharedOnce` only the first member to claim succeeds; the answer
    /// is recorded so a second call refuses.
    pub fn take_claim(&mut self, player: &PlayerId, quest: &QuestId) -> bool {
        let Some(id) = self.by_player.get(player).copied() else {
            return true;
        };
        let Some(party) = self.parties.get_mut(&id) else {
            return true;
        };
        match party.policy {
            RewardPolicy::PerPlayer => true,
            RewardPolicy::SharedOnce => {
                if party.shared_claimed.contains(quest) {
                    false
                } else {
                    party.shared_claimed.insert(quest.clone());
                    true
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(name: &str) -> PlayerId {
        PlayerId::new(name).unwrap()
    }

    fn quest(name: &str) -> QuestId {
        QuestId::new(name).unwrap()
    }

    #[test]
    fn a_party_is_invite_only_and_one_party_per_player() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::PerPlayer).unwrap();
        assert_eq!(
            parties.create(&alice, RewardPolicy::PerPlayer),
            Err(PartyError::AlreadyInParty {
                player: alice.clone()
            })
        );
        assert_eq!(
            parties.join(&bob, id),
            Err(PartyError::NotInvited {
                player: bob.clone()
            })
        );
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        assert_eq!(parties.party_of(&bob).unwrap().members.len(), 2);
    }

    #[test]
    fn leadership_and_membership_are_checked() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::PerPlayer).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();

        assert_eq!(
            parties.kick(&bob, &alice),
            Err(PartyError::NotLeader {
                player: bob.clone()
            })
        );
        assert_eq!(parties.leave(&alice), Err(PartyError::LeaderCannotLeave));
        parties.transfer(&alice, &bob).unwrap();
        assert_eq!(parties.party_of(&bob).unwrap().leader, bob);
        parties.kick(&bob, &alice).unwrap();
        assert!(parties.party_of(&alice).is_none());
    }

    #[test]
    fn shared_once_lets_exactly_one_member_claim() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::SharedOnce).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        let quest = quest("a");
        parties.record_completion(&alice, &quest);
        assert!(parties.party_of(&bob).unwrap().is_complete(&quest));
        assert!(parties.take_claim(&alice, &quest));
        assert!(!parties.take_claim(&bob, &quest));
    }

    #[test]
    fn per_player_lets_every_member_claim() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::PerPlayer).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        let quest = quest("a");
        assert!(parties.take_claim(&alice, &quest));
        assert!(parties.take_claim(&bob, &quest));
    }
}
