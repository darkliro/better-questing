//! Parties and shared quest completion.
//!
//! A party is a small state machine over player keys. The host supplies the
//! keys; this module owns the invariants: one party per player, one leader,
//! an invite-only join, expiring invitations, and a named refusal for every
//! illegal move.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::engine::{Progress, QuestStatus};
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
    /// An optional display name.
    #[serde(default)]
    pub name: Option<String>,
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
    /// Invitation expiry times, in caller-supplied seconds.
    #[serde(default)]
    pub invite_expiry: BTreeMap<PlayerId, u64>,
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

    /// Whether `player` has an outstanding, unexpired invitation at `now`.
    pub fn is_invited(&self, player: &PlayerId, now: u64) -> bool {
        self.invites.contains(player)
            && self
                .invite_expiry
                .get(player)
                .is_none_or(|expiry| now <= *expiry)
    }
}

/// One member as the party UI needs it.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyMemberInfo {
    /// The player.
    pub player: PlayerId,
    /// Whether they are the leader.
    pub leader: bool,
    /// Whether they are online, when the host knows.
    pub online: bool,
}

/// A party as `/bq_user party info` and the party screen need it.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyInfo {
    /// The party id.
    pub id: PartyId,
    /// The display name.
    pub name: Option<String>,
    /// The leader.
    pub leader: PlayerId,
    /// The reward policy.
    pub policy: RewardPolicy,
    /// Members in stable order.
    pub members: Vec<PartyMemberInfo>,
    /// Outstanding invites.
    pub invites: Vec<PlayerId>,
    /// Quests complete for the party.
    pub completed: Vec<QuestId>,
}

/// One invitation a player received, as the party screen lists it.
///
/// It carries the party's identity rather than the full [`PartyInfo`]: an invitee is not a
/// member, so most of the party's state is none of their business until they join.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyInviteInfo {
    /// The inviting party.
    pub party: PartyId,
    /// Its display name, when it has one.
    pub name: Option<String>,
    /// Who leads it.
    pub leader: PlayerId,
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
    /// The target was not invited, or the invitation expired.
    NotInvited {
        /// The player.
        player: PlayerId,
    },
    /// The target was already invited.
    AlreadyInvited {
        /// The player.
        player: PlayerId,
    },
    /// The invitation expired.
    InviteExpired {
        /// The player.
        player: PlayerId,
    },
    /// The leader must transfer leadership before leaving.
    LeaderCannotLeave,
    /// The leader cannot kick themselves.
    CannotKickSelf,
    /// A party must keep at least its leader.
    LastMember,
    /// A party name is empty or too long.
    InvalidName,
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
            Self::InviteExpired { player } => write!(f, "{player}'s invitation expired"),
            Self::LeaderCannotLeave => {
                f.write_str("the leader must transfer leadership before leaving")
            }
            Self::CannotKickSelf => f.write_str("the leader cannot kick themselves"),
            Self::LastMember => f.write_str("a party cannot have no member"),
            Self::InvalidName => f.write_str("a party name must be 1 to 64 characters"),
        }
    }
}

impl std::error::Error for PartyError {}

/// Every party and the player-to-party index.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyManager {
    /// The next id to issue.
    pub next_id: u64,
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
        let id = PartyId::new(self.next_id).ok_or(PartyError::LastMember)?;
        let mut members = BTreeSet::new();
        members.insert(leader.clone());
        self.parties.insert(
            id,
            Party {
                id,
                name: None,
                leader: leader.clone(),
                members,
                policy,
                completed: BTreeSet::new(),
                invites: BTreeSet::new(),
                invite_expiry: BTreeMap::new(),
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

    /// The party with `id`.
    pub fn party(&self, id: PartyId) -> Option<&Party> {
        self.parties.get(&id)
    }

    /// Invite `target` to the leader's party.
    pub fn invite(&mut self, actor: &PlayerId, target: &PlayerId) -> Result<PartyId, PartyError> {
        self.invite_at(actor, target, 0, None)
    }

    /// Invite `target`, optionally expiring `ttl_seconds` after `now`.
    pub fn invite_at(
        &mut self,
        actor: &PlayerId,
        target: &PlayerId,
        now: u64,
        ttl_seconds: Option<u64>,
    ) -> Result<PartyId, PartyError> {
        let id = self.leader_party(actor)?;
        if self.by_player.contains_key(target) {
            return Err(PartyError::AlreadyMember {
                player: target.clone(),
            });
        }
        let party = self
            .parties
            .get_mut(&id)
            .ok_or(PartyError::UnknownParty { party: id })?;
        if !party.invites.insert(target.clone()) {
            return Err(PartyError::AlreadyInvited {
                player: target.clone(),
            });
        }
        if let Some(ttl) = ttl_seconds {
            party
                .invite_expiry
                .insert(target.clone(), now.saturating_add(ttl));
        } else {
            party.invite_expiry.remove(target);
        }
        Ok(id)
    }

    /// Accept an invite.
    pub fn join(&mut self, player: &PlayerId, party: PartyId) -> Result<(), PartyError> {
        self.join_at(player, party, 0)
    }

    /// Accept an invite at `now`, refusing an expired one.
    pub fn join_at(
        &mut self,
        player: &PlayerId,
        party: PartyId,
        now: u64,
    ) -> Result<(), PartyError> {
        if self.by_player.contains_key(player) {
            return Err(PartyError::AlreadyInParty {
                player: player.clone(),
            });
        }
        let target = self
            .parties
            .get_mut(&party)
            .ok_or(PartyError::UnknownParty { party })?;
        let expired = target
            .invite_expiry
            .get(player)
            .is_some_and(|expiry| now > *expiry);
        if expired {
            target.invites.remove(player);
            target.invite_expiry.remove(player);
            return Err(PartyError::InviteExpired {
                player: player.clone(),
            });
        }
        if !target.invites.remove(player) {
            return Err(PartyError::NotInvited {
                player: player.clone(),
            });
        }
        target.invite_expiry.remove(player);
        target.members.insert(player.clone());
        self.by_player.insert(player.clone(), party);
        Ok(())
    }

    /// Refuse an invite.
    pub fn decline(&mut self, player: &PlayerId, party: PartyId) -> Result<(), PartyError> {
        let target = self
            .parties
            .get_mut(&party)
            .ok_or(PartyError::UnknownParty { party })?;
        if !target.invites.remove(player) {
            return Err(PartyError::NotInvited {
                player: player.clone(),
            });
        }
        target.invite_expiry.remove(player);
        Ok(())
    }

    /// Leave a party. The leader must transfer first, or disband.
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
            .ok_or(PartyError::UnknownParty { party: id })?;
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
            .ok_or(PartyError::UnknownParty { party: id })?;
        if !party.members.contains(target) {
            return Err(PartyError::NotMember {
                player: target.clone(),
            });
        }
        party.members.remove(target);
        party.invites.remove(target);
        party.invite_expiry.remove(target);
        self.by_player.remove(target);
        Ok(())
    }

    /// Make `target` the leader.
    pub fn transfer(&mut self, actor: &PlayerId, target: &PlayerId) -> Result<(), PartyError> {
        let id = self.leader_party(actor)?;
        let party = self
            .parties
            .get_mut(&id)
            .ok_or(PartyError::UnknownParty { party: id })?;
        if !party.members.contains(target) {
            return Err(PartyError::NotMember {
                player: target.clone(),
            });
        }
        party.leader = target.clone();
        Ok(())
    }

    /// Rename the leader's party.
    pub fn rename(&mut self, actor: &PlayerId, name: &str) -> Result<(), PartyError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return Err(PartyError::InvalidName);
        }
        let id = self.leader_party(actor)?;
        let party = self
            .parties
            .get_mut(&id)
            .ok_or(PartyError::UnknownParty { party: id })?;
        party.name = Some(name.to_owned());
        Ok(())
    }

    /// Dissolve the leader's party and clear every member's index.
    pub fn disband(&mut self, actor: &PlayerId) -> Result<PartyId, PartyError> {
        let id = self.leader_party(actor)?;
        let Some(party) = self.parties.remove(&id) else {
            return Err(PartyError::UnknownParty { party: id });
        };
        for member in &party.members {
            self.by_player.remove(member);
        }
        Ok(id)
    }

    /// The party as a stable, serialisable view.
    pub fn info(&self, id: PartyId) -> Option<PartyInfo> {
        let party = self.parties.get(&id)?;
        Some(PartyInfo {
            id,
            name: party.name.clone(),
            leader: party.leader.clone(),
            policy: party.policy,
            members: party
                .members
                .iter()
                .map(|player| PartyMemberInfo {
                    player: player.clone(),
                    leader: &party.leader == player,
                    online: false,
                })
                .collect(),
            invites: party.invites.iter().cloned().collect(),
            completed: party.completed.iter().cloned().collect(),
        })
    }

    /// Every party, in id order.
    pub fn list(&self) -> Vec<PartyInfo> {
        self.parties
            .keys()
            .filter_map(|id| self.info(*id))
            .collect()
    }

    /// The invitations `player` received that have not expired at `now`, in id order.
    pub fn invites_of(&self, player: &PlayerId, now: u64) -> Vec<PartyInviteInfo> {
        self.parties
            .values()
            .filter(|party| party.is_invited(player, now))
            .map(|party| PartyInviteInfo {
                party: party.id,
                name: party.name.clone(),
                leader: party.leader.clone(),
            })
            .collect()
    }

    fn leader_party(&self, actor: &PlayerId) -> Result<PartyId, PartyError> {
        let id = self
            .by_player
            .get(actor)
            .copied()
            .ok_or_else(|| PartyError::NotInParty {
                player: actor.clone(),
            })?;
        let party = self
            .parties
            .get(&id)
            .ok_or(PartyError::UnknownParty { party: id })?;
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

    /// Quests a party completed that `player` has not yet seen.
    pub fn shared_completions(&self, player: &PlayerId) -> Vec<QuestId> {
        let Some(party) = self.party_of(player) else {
            return Vec::new();
        };
        party.completed.iter().cloned().collect()
    }

    /// Apply every shared completion to `progress`, marking the tasks as done.
    ///
    /// Returns the quests that changed. A quest already complete or claimed is
    /// left alone, so a login cannot demote a player's own progress.
    pub fn apply_shared(&self, player: &PlayerId, progress: &mut Progress) -> Vec<QuestId> {
        let shared = self.shared_completions(player);
        let mut applied = Vec::new();
        for quest in shared {
            let Some(state) = progress.quests.get_mut(&quest) else {
                continue;
            };
            if state.status.is_done() {
                continue;
            }
            state.status = QuestStatus::Complete;
            for task in &mut state.tasks {
                task.done = true;
            }
            applied.push(quest);
        }
        applied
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

    /// Whether `player` may claim `quest` when the quest itself asks for a
    /// single party reward, whatever the party's default policy is.
    pub fn take_claim_shared(&mut self, player: &PlayerId, quest: &QuestId) -> bool {
        let Some(id) = self.by_player.get(player).copied() else {
            return true;
        };
        let Some(party) = self.parties.get_mut(&id) else {
            return true;
        };
        if party.shared_claimed.contains(quest) {
            false
        } else {
            party.shared_claimed.insert(quest.clone());
            true
        }
    }

    /// Remove every expired invitation at `now`.
    pub fn expire_invites(&mut self, now: u64) -> usize {
        let mut removed = 0;
        for party in self.parties.values_mut() {
            let expired: Vec<PlayerId> = party
                .invite_expiry
                .iter()
                .filter(|(_, expiry)| now > **expiry)
                .map(|(player, _)| player.clone())
                .collect();
            for player in expired {
                party.invites.remove(&player);
                party.invite_expiry.remove(&player);
                removed += 1;
            }
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Progress;
    use crate::id::{ChapterId, QuestId};
    use crate::model::{Chapter, Quest, Task};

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

    #[test]
    fn invitations_expire_and_can_be_declined() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::PerPlayer).unwrap();
        parties.invite_at(&alice, &bob, 100, Some(10)).unwrap();
        assert_eq!(
            parties.join_at(&bob, id, 200),
            Err(PartyError::InviteExpired {
                player: bob.clone()
            })
        );
        parties.invite_at(&alice, &bob, 300, Some(100)).unwrap();
        assert_eq!(parties.join_at(&bob, id, 350), Ok(()));
        assert_eq!(
            parties.decline(&bob, id),
            Err(PartyError::NotInvited { player: bob })
        );
    }

    #[test]
    fn rename_disband_and_info_are_consistent() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::SharedOnce).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        parties.rename(&alice, "Steel Team").unwrap();
        let info = parties.info(id).unwrap();
        assert_eq!(info.name.as_deref(), Some("Steel Team"));
        assert_eq!(info.members.len(), 2);
        assert!(info.members.iter().any(|member| member.leader));
        parties.disband(&alice).unwrap();
        assert!(parties.party_of(&alice).is_none());
        assert!(parties.party_of(&bob).is_none());
    }

    #[test]
    fn shared_completions_apply_at_login() {
        let mut parties = PartyManager::new();
        let alice = player("alice");
        let bob = player("bob");
        let id = parties.create(&alice, RewardPolicy::PerPlayer).unwrap();
        parties.invite(&alice, &bob).unwrap();
        parties.join(&bob, id).unwrap();
        let quest_id = quest("a");
        parties.record_completion(&alice, &quest_id);

        let book =
            crate::model::QuestBook::new([Chapter::new(ChapterId::new("one").unwrap(), "One")
                .quest(
                    Quest::new(quest_id.clone(), "A").task(Task::Checkbox { label: "ok".into() }),
                )])
            .unwrap();
        let mut progress = Progress::new();
        progress.ensure(&book);
        assert_eq!(
            parties.apply_shared(&bob, &mut progress),
            vec![quest_id.clone()]
        );
        assert_eq!(progress.status(&quest_id), QuestStatus::Complete);
    }
}
