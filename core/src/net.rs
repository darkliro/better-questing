//! The client/server protocol, as plain data.
//!
//! This module is the wire contract only. The native adapter maps it onto
//! Sunrise's payload primitives; tests exercise it without a game. The
//! quest-book packets carry a protocol version in a three-byte envelope so a
//! client and a server can refuse each other by name instead of misreading a
//! struct.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::engine::{Progress, QuestStatus};
use crate::id::{ChapterId, PlayerId, QuestId, ResourceId};
use crate::model::{ItemStackSpec, QuestBook};
use crate::party::{PartyInfo, PartyInviteInfo, RewardPolicy};
use crate::ui::QuestDetailView;

/// The largest message this protocol accepts.
///
/// A full quest book travels in one `Snapshot`, so the cap is vanilla's custom-payload body
/// limit (1 MiB) rather than a screen-sized frame.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// The quest-book packet version.
pub const PROTOCOL_VERSION: u16 = 1;

/// A party command a client sends.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartyAction {
    /// Create a party.
    Create {
        /// How rewards are shared.
        #[serde(default)]
        policy: RewardPolicy,
    },
    /// Invite a player.
    Invite {
        /// The player.
        player: PlayerId,
    },
    /// Join a party by id.
    Join {
        /// The party id.
        party: u64,
    },
    /// Accept the most recent invitation.
    Accept,
    /// Refuse an invitation.
    Decline {
        /// The party id.
        party: u64,
    },
    /// Leave the current party.
    Leave,
    /// Remove a member.
    Kick {
        /// The player.
        player: PlayerId,
    },
    /// Show the current party.
    Info,
    /// Rename the leader's party.
    Rename {
        /// The new name.
        name: String,
    },
    /// Transfer leadership.
    Transfer {
        /// The new leader.
        player: PlayerId,
    },
    /// Dissolve the party (leader only).
    Disband,
}

/// Client to server.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMessage {
    /// The player used the book item or keybind.
    OpenBook,
    /// Hand in a retrieval task.
    SubmitRetrieval {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Tick or untick a checkbox task.
    ToggleCheckbox {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Claim rewards, answering a choice reward when the quest has one.
    ClaimReward {
        /// The quest.
        quest: QuestId,
        /// The chosen option.
        #[serde(default)]
        choice: Option<u32>,
    },
    /// A party command.
    Party(PartyAction),
}

/// Why an unlock or completion notice was sent.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotificationKind {
    /// The quest became available.
    Unlocked,
    /// Every task is done.
    Completed,
}

/// One chapter in the summary a client caches.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterSummary {
    /// The chapter id.
    pub id: ChapterId,
    /// The title.
    pub title: String,
    /// How many quests it has.
    pub quests: u32,
}

/// Server to client.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    /// The book's table of contents.
    SyncBookSummary {
        /// The book id.
        book_id: String,
        /// Its chapters.
        chapters: Vec<ChapterSummary>,
    },
    /// The player's quest states.
    SyncPlayerProgress {
        /// One status per quest.
        quests: BTreeMap<QuestId, QuestStatus>,
    },
    /// A toast-worthy change.
    QuestNotification {
        /// What happened.
        kind: NotificationKind,
        /// The quest.
        quest: QuestId,
    },
}

// ---------------------------------------------------------------------------
// Quest-book UI packets (the `QuestScreen` contract).

/// One task row in a snapshot.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    /// The task kind.
    pub kind: String,
    /// The label the screen shows.
    pub label: String,
    /// Current progress.
    pub current: u32,
    /// Required progress (1 for one-shot tasks).
    pub required: u32,
    /// Whether it is satisfied.
    pub done: bool,
    /// Whether Detect applies.
    pub can_detect: bool,
    /// Whether Check applies.
    pub can_check: bool,
}

/// One reward row in a snapshot.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewardSnapshot {
    /// The reward kind.
    pub kind: String,
    /// The label the screen shows.
    pub label: String,
    /// Whether it was granted.
    pub claimed: bool,
    /// The choice options for a `Choice` reward.
    #[serde(default)]
    pub options: Vec<String>,
}

/// One quest in a chapter snapshot.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestSnapshot {
    /// The quest id.
    pub id: QuestId,
    /// The title.
    pub title: String,
    /// The body.
    pub description: String,
    /// The icon.
    pub icon: Option<ResourceId>,
    /// The node position.
    pub position: (i32, i32),
    /// The node size.
    pub size: (i32, i32),
    /// The status.
    pub status: QuestStatus,
    /// Whether it is a main quest.
    pub is_main: bool,
    /// Whether it repeats.
    pub repeatable: bool,
    /// Task rows.
    pub tasks: Vec<TaskSnapshot>,
    /// Reward rows.
    pub rewards: Vec<RewardSnapshot>,
}

/// One chapter in a snapshot.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterSnapshot {
    /// The chapter id.
    pub id: ChapterId,
    /// The title.
    pub title: String,
    /// The description.
    pub description: String,
    /// The icon.
    pub icon: Option<ResourceId>,
    /// Sort order.
    pub order: i32,
    /// Its quests.
    pub quests: Vec<QuestSnapshot>,
}

/// A full book plus one player's progress.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestSnapshotBook {
    /// The book id.
    pub book_id: String,
    /// The chapters.
    pub chapters: Vec<ChapterSnapshot>,
}

impl QuestSnapshotBook {
    /// Project every visible chapter, quest, task and reward for one player.
    ///
    /// The client runs the real [`crate::ui::UiState`] on the `QuestBook` and `Progress` sent
    /// beside this projection; this snapshot is the small, stable read model a client can cache
    /// and render without rebuilding the book.
    pub fn build(book_id: &str, book: &QuestBook, progress: &Progress) -> Self {
        let chapters = book
            .chapters()
            .iter()
            .map(|chapter| ChapterSnapshot {
                id: chapter.id.clone(),
                title: chapter.title.clone(),
                description: chapter.description.clone(),
                icon: chapter.icon.clone(),
                order: chapter.order,
                quests: chapter
                    .quests
                    .iter()
                    .filter_map(|quest| {
                        let detail = QuestDetailView::build(book, progress, &quest.id, None, None)?;
                        Some(QuestSnapshot {
                            id: quest.id.clone(),
                            title: quest.title.clone(),
                            description: quest.description.clone(),
                            icon: quest.icon.clone(),
                            position: quest.position,
                            size: quest.size,
                            status: detail.status,
                            is_main: quest.is_main,
                            repeatable: quest.repeatable.is_some(),
                            tasks: detail
                                .tasks
                                .iter()
                                .map(|task| TaskSnapshot {
                                    kind: task.kind.clone(),
                                    label: task.label.clone(),
                                    current: task.current,
                                    required: task.required,
                                    done: task.done,
                                    can_detect: task.can_detect,
                                    can_check: task.can_check,
                                })
                                .collect(),
                            rewards: detail
                                .rewards
                                .iter()
                                .map(|reward| RewardSnapshot {
                                    kind: reward.kind.clone(),
                                    label: reward.label.clone(),
                                    claimed: reward.claimed,
                                    options: reward.options.clone(),
                                })
                                .collect(),
                        })
                    })
                    .collect(),
            })
            .collect();
        Self {
            book_id: book_id.to_owned(),
            chapters,
        }
    }

    /// Every quest's status in one map, the side table of a `Snapshot`.
    pub fn statuses(book: &QuestBook, progress: &Progress) -> BTreeMap<QuestId, QuestStatus> {
        book.order()
            .iter()
            .map(|id| (id.clone(), progress.status(id)))
            .collect()
    }
}

/// A client request over the quest-book channel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientQuestPacket {
    /// The protocol the client speaks.
    Hello {
        /// The version.
        protocol: u16,
    },
    /// Ask for a full snapshot.
    RequestSnapshot,
    /// Scan the inventory for one quest, or every visible quest.
    Detect {
        /// The quest, or all.
        quest: Option<QuestId>,
    },
    /// Hand in what the player has of one consuming retrieval or experience task.
    Submit {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Move a quest node while an operator has edit mode on.
    MoveQuest {
        /// The quest.
        quest: QuestId,
        /// Its new graph position.
        x: i32,
        /// Its new graph position.
        y: i32,
    },
    /// Tick a checkbox task.
    Check {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Claim one quest.
    Claim {
        /// The quest.
        quest: QuestId,
        /// The chosen option.
        choice: Option<u32>,
    },
    /// Claim every non-choice reward.
    ClaimAll,
    /// A party command.
    Party(PartyAction),
}

/// A server answer over the quest-book channel.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerQuestPacket {
    /// The protocol the server speaks.
    Welcome {
        /// The version.
        protocol: u16,
        /// The book id.
        book_id: String,
    },
    /// A full snapshot.
    Snapshot {
        /// The book and the player's progress, already projected.
        snapshot: QuestSnapshotBook,
        /// One status per quest.
        statuses: BTreeMap<QuestId, QuestStatus>,
        /// The validated book itself, so the client can run the same `UiState` as the server.
        #[serde(default)]
        book: Option<QuestBook>,
        /// The player's full progress, paired with `book`.
        #[serde(default)]
        progress: Option<Progress>,
    },
    /// One quest's progress changed.
    ProgressDelta {
        /// The quest.
        quest: QuestId,
        /// Its new status.
        status: QuestStatus,
        /// Its task rows.
        tasks: Vec<TaskSnapshot>,
    },
    /// A claim succeeded.
    ClaimResult {
        /// The quest.
        quest: QuestId,
        /// The stacks granted.
        granted: Vec<ItemStackSpec>,
        /// Experience granted, points or levels.
        experience: Option<(NonZeroU32, bool)>,
        /// Commands the server ran.
        commands: Vec<String>,
        /// A human-readable summary.
        message: String,
    },
    /// The party state.
    PartyState {
        /// The party, or none.
        party: Option<PartyInfo>,
        /// The invitations this player received, even while they are in no party.
        #[serde(default)]
        invites: Vec<PartyInviteInfo>,
    },
    /// Whether this player's book is in node-editing mode.
    EditMode {
        /// The mode.
        enabled: bool,
    },
    /// A refused request.
    Error {
        /// A stable code.
        code: String,
        /// A human-readable message.
        message: String,
    },
}

/// Why bytes are not a protocol message.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    /// The payload is larger than [`MAX_MESSAGE_BYTES`].
    TooLarge {
        /// Its size.
        bytes: usize,
    },
    /// The bytes do not decode.
    Malformed {
        /// What the decoder saw.
        reason: String,
    },
    /// The packet is for another protocol version.
    UnsupportedVersion {
        /// The version found.
        found: u16,
    },
    /// The envelope names another packet kind.
    WrongKind,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes } => write!(f, "message is {bytes} bytes, over the cap"),
            Self::Malformed { reason } => write!(f, "malformed message: {reason}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "protocol version {found} is not supported")
            }
            Self::WrongKind => f.write_str("the packet envelope names another direction"),
        }
    }
}

impl std::error::Error for ProtocolError {}

fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, ProtocolError> {
    let bytes = serde_json::to_vec(value).map_err(|error| ProtocolError::Malformed {
        reason: error.to_string(),
    })?;
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::TooLarge { bytes: bytes.len() });
    }
    Ok(bytes)
}

fn decode<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, ProtocolError> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::TooLarge { bytes: bytes.len() });
    }
    serde_json::from_slice(bytes).map_err(|error| ProtocolError::Malformed {
        reason: error.to_string(),
    })
}

/// Encode a client message.
pub fn encode_client(message: &ClientMessage) -> Result<Vec<u8>, ProtocolError> {
    encode(message)
}

/// Decode a client message.
pub fn decode_client(bytes: &[u8]) -> Result<ClientMessage, ProtocolError> {
    decode(bytes)
}

/// Encode a server message.
pub fn encode_server(message: &ServerMessage) -> Result<Vec<u8>, ProtocolError> {
    encode(message)
}

/// Decode a server message.
pub fn decode_server(bytes: &[u8]) -> Result<ServerMessage, ProtocolError> {
    decode(bytes)
}

const CLIENT_KIND: u8 = b'C';
const SERVER_KIND: u8 = b'S';

fn envelope(kind: u8, bytes: Vec<u8>) -> Result<Vec<u8>, ProtocolError> {
    let total = bytes.len().saturating_add(3);
    if total > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::TooLarge { bytes: total });
    }
    let mut out = Vec::with_capacity(total);
    out.push(kind);
    out.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
    out.extend_from_slice(&bytes);
    Ok(out)
}

fn open_envelope(bytes: &[u8], kind: u8) -> Result<Vec<u8>, ProtocolError> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::TooLarge { bytes: bytes.len() });
    }
    if bytes.len() < 3 {
        return Err(ProtocolError::Malformed {
            reason: "packet is shorter than its envelope".to_owned(),
        });
    }
    if bytes[0] != kind {
        return Err(ProtocolError::WrongKind);
    }
    let found = u16::from_be_bytes([bytes[1], bytes[2]]);
    if found != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion { found });
    }
    Ok(bytes[3..].to_vec())
}

/// Encode a client quest packet with its version envelope.
pub fn encode_client_packet(packet: &ClientQuestPacket) -> Result<Vec<u8>, ProtocolError> {
    envelope(CLIENT_KIND, encode(packet)?)
}

/// Decode a client quest packet, refusing another protocol version.
pub fn decode_client_packet(bytes: &[u8]) -> Result<ClientQuestPacket, ProtocolError> {
    decode(&open_envelope(bytes, CLIENT_KIND)?)
}

/// Encode a server quest packet with its version envelope.
pub fn encode_server_packet(packet: &ServerQuestPacket) -> Result<Vec<u8>, ProtocolError> {
    envelope(SERVER_KIND, encode(packet)?)
}

/// Decode a server quest packet, refusing another protocol version.
pub fn decode_server_packet(bytes: &[u8]) -> Result<ServerQuestPacket, ProtocolError> {
    decode(&open_envelope(bytes, SERVER_KIND)?)
}

/// Encode a quest packet as JSON without the envelope (for a JSON transport).
pub fn encode_client_packet_json(packet: &ClientQuestPacket) -> Result<String, ProtocolError> {
    serde_json::to_string(packet).map_err(|error| ProtocolError::Malformed {
        reason: error.to_string(),
    })
}

/// Decode a quest packet from JSON without the envelope.
pub fn decode_client_packet_json(text: &str) -> Result<ClientQuestPacket, ProtocolError> {
    serde_json::from_str(text).map_err(|error| ProtocolError::Malformed {
        reason: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_client_message_round_trips() {
        let messages = [
            ClientMessage::OpenBook,
            ClientMessage::SubmitRetrieval {
                quest: QuestId::new("1steel").unwrap(),
                task: 2,
            },
            ClientMessage::ToggleCheckbox {
                quest: QuestId::new("a").unwrap(),
                task: 0,
            },
            ClientMessage::ClaimReward {
                quest: QuestId::new("a").unwrap(),
                choice: Some(1),
            },
            ClientMessage::Party(PartyAction::Invite {
                player: PlayerId::new("bob").unwrap(),
            }),
        ];
        for message in messages {
            let bytes = encode_client(&message).unwrap();
            assert_eq!(decode_client(&bytes).unwrap(), message);
        }
    }

    #[test]
    fn a_server_message_round_trips_and_a_bad_one_is_named() {
        let message = ServerMessage::SyncPlayerProgress {
            quests: BTreeMap::from([(QuestId::new("a").unwrap(), QuestStatus::Complete)]),
        };
        let bytes = encode_server(&message).unwrap();
        assert_eq!(decode_server(&bytes).unwrap(), message);
        assert!(matches!(
            decode_server(b"not json"),
            Err(ProtocolError::Malformed { .. })
        ));
    }

    #[test]
    fn an_oversized_payload_is_refused_before_decoding() {
        let big = vec![b' '; MAX_MESSAGE_BYTES + 1];
        assert_eq!(
            decode_client(&big),
            Err(ProtocolError::TooLarge {
                bytes: MAX_MESSAGE_BYTES + 1
            })
        );
    }

    #[test]
    fn quest_packets_round_trip_over_the_binary_envelope_and_json() {
        let packets = [
            ClientQuestPacket::Hello {
                protocol: PROTOCOL_VERSION,
            },
            ClientQuestPacket::RequestSnapshot,
            ClientQuestPacket::Detect { quest: None },
            ClientQuestPacket::Submit {
                quest: QuestId::new("a").unwrap(),
                task: 1,
            },
            ClientQuestPacket::MoveQuest {
                quest: QuestId::new("a").unwrap(),
                x: -30,
                y: 240,
            },
            ClientQuestPacket::Check {
                quest: QuestId::new("a").unwrap(),
                task: 0,
            },
            ClientQuestPacket::Claim {
                quest: QuestId::new("a").unwrap(),
                choice: Some(0),
            },
            ClientQuestPacket::ClaimAll,
            ClientQuestPacket::Party(PartyAction::Rename {
                name: "Steel".to_owned(),
            }),
        ];
        for packet in packets {
            let bytes = encode_client_packet(&packet).unwrap();
            assert_eq!(decode_client_packet(&bytes).unwrap(), packet);
            let json = encode_client_packet_json(&packet).unwrap();
            assert_eq!(decode_client_packet_json(&json).unwrap(), packet);
        }
    }

    #[test]
    fn a_wrong_envelope_or_version_is_refused_by_name() {
        let bytes = encode_client_packet(&ClientQuestPacket::RequestSnapshot).unwrap();
        assert_eq!(decode_server_packet(&bytes), Err(ProtocolError::WrongKind));
        let mut other = bytes.clone();
        other[1] = 0;
        other[2] = 99;
        assert_eq!(
            decode_client_packet(&other),
            Err(ProtocolError::UnsupportedVersion { found: 99 })
        );
    }

    #[test]
    fn a_server_snapshot_round_trips() {
        let packet = ServerQuestPacket::Snapshot {
            snapshot: QuestSnapshotBook {
                book_id: "gtnh".to_owned(),
                chapters: vec![ChapterSnapshot {
                    id: ChapterId::new("start").unwrap(),
                    title: "Start".to_owned(),
                    description: String::new(),
                    icon: None,
                    order: 0,
                    quests: Vec::new(),
                }],
            },
            statuses: BTreeMap::new(),
            book: None,
            progress: None,
        };
        let bytes = encode_server_packet(&packet).unwrap();
        assert_eq!(decode_server_packet(&bytes).unwrap(), packet);
    }
}
