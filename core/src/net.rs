//! The client/server protocol, as plain data.
//!
//! This module is the wire contract only. The native adapter maps it onto
//! Sunrise's payload primitives; tests exercise it without a game.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::engine::QuestStatus;
use crate::id::{ChapterId, PlayerId, QuestId};
use crate::party::RewardPolicy;

/// The largest message this protocol accepts.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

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
    /// Leave the current party.
    Leave,
    /// Remove a member.
    Kick {
        /// The player.
        player: PlayerId,
    },
    /// Show the current party.
    Info,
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
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes } => write!(f, "message is {bytes} bytes, over the cap"),
            Self::Malformed { reason } => write!(f, "malformed message: {reason}"),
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
}
