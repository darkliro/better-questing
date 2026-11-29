//! Slash-command parsing.
//!
//! Parsing is pure: the native adapter checks the player's permission level
//! before it dispatches an [`AdminCommand`]. A malformed command is refused
//! with a named error, never ignored.

use std::fmt;

use crate::id::{ChapterId, PlayerId, QuestId};
use crate::net::PartyAction;
use crate::party::RewardPolicy;

/// The player-facing command tree.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `/bq_user ...`
    User(UserCommand),
    /// `/bq_admin ...`, operator only.
    Admin(AdminCommand),
}

/// A player command.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserCommand {
    /// Every visible quest, optionally narrowed to a chapter.
    List {
        /// The chapter, or every chapter when absent.
        chapter: Option<ChapterId>,
    },
    /// The chapter list with done / total counts.
    Chapters,
    /// One quest's status, or the player's summary when absent.
    Status {
        /// The quest, or every chapter when absent.
        quest: Option<QuestId>,
    },
    /// Take a completed quest's rewards.
    Claim {
        /// The quest.
        quest: QuestId,
        /// Which choice reward to take, when the quest offers one.
        choice: Option<usize>,
    },
    /// Take every eligible reward.
    ClaimAll,
    /// Scan the inventory for one quest, or every visible quest.
    Detect {
        /// The quest, or all.
        quest: Option<QuestId>,
    },
    /// Tick a checkbox task.
    Check {
        /// The quest.
        quest: QuestId,
        /// The task index, or the first checkbox when absent.
        task: Option<u32>,
    },
    /// Hand in a consuming retrieval or experience task.
    Submit {
        /// The quest.
        quest: QuestId,
        /// The task index.
        task: u32,
    },
    /// Grant the player the item that opens the book.
    Book,
    /// A party action.
    Party(PartyAction),
}

/// An operator command.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminCommand {
    /// Re-read the quest book.
    Reload,
    /// Complete a quest for a player.
    Complete {
        /// The player.
        player: PlayerId,
        /// The quest.
        quest: QuestId,
    },
    /// Reset one quest or every quest of a player.
    Reset {
        /// The player.
        player: PlayerId,
        /// The quest, or all when absent.
        quest: Option<QuestId>,
    },
    /// Allow a claimed quest to be claimed again.
    ClaimReset {
        /// The player.
        player: PlayerId,
        /// The quest.
        quest: QuestId,
    },
    /// Import a GTNH `DefaultQuests.json`.
    ImportGtnh {
        /// The path the server reads.
        path: String,
    },
    /// List every party.
    PartyList,
    /// Write and load the bundled sample book, for a one-command test world.
    Demo,
    /// Turn the in-game node editor on or off; omitted toggles it.
    Edit {
        /// `Some(true)` / `Some(false)` to set, `None` to toggle.
        enabled: Option<bool>,
    },
    /// Print quick book statistics.
    DebugBook,
}

impl Command {
    /// Whether the caller must be an operator.
    pub fn requires_op(&self) -> bool {
        matches!(self, Self::Admin(_))
    }
}

/// Why a command line was refused.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// The line does not start with `/`.
    NotACommand,
    /// The root is neither `bq_user` nor `bq_admin`.
    UnknownRoot {
        /// The root seen.
        root: String,
    },
    /// A known root has no such subcommand.
    UnknownSubcommand {
        /// The subcommand seen.
        name: String,
    },
    /// A required argument is missing.
    MissingArgument {
        /// Its name.
        name: &'static str,
    },
    /// An argument does not parse.
    InvalidArgument {
        /// Its name.
        name: &'static str,
        /// The value seen.
        value: String,
    },
    /// A path argument leaves the server's data directory.
    UnsafePath {
        /// The value seen.
        value: String,
    },
    /// The line has more arguments than the subcommand takes.
    TrailingArguments {
        /// The first extra word.
        value: String,
    },
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotACommand => f.write_str("a command starts with `/`"),
            Self::UnknownRoot { root } => write!(f, "unknown command `{root}`"),
            Self::UnknownSubcommand { name } => write!(f, "unknown subcommand `{name}`"),
            Self::MissingArgument { name } => write!(f, "missing argument `{name}`"),
            Self::InvalidArgument { name, value } => {
                write!(f, "invalid `{name}` value `{value}`")
            }
            Self::UnsafePath { value } => write!(f, "unsafe path `{value}`"),
            Self::TrailingArguments { value } => write!(f, "unexpected argument `{value}`"),
        }
    }
}

impl std::error::Error for CommandError {}

/// Parse a command line.
pub fn parse(input: &str) -> Result<Command, CommandError> {
    let trimmed = input.trim();
    let line = trimmed.strip_prefix('/').ok_or(CommandError::NotACommand)?;
    let mut words = line.split_whitespace();
    let root = words.next().ok_or(CommandError::NotACommand)?;
    match root {
        "bq_user" => parse_user(&mut words),
        "bq_admin" => parse_admin(&mut words),
        other => Err(CommandError::UnknownRoot {
            root: other.to_owned(),
        }),
    }
}

fn parse_user<'a>(words: &mut impl Iterator<Item = &'a str>) -> Result<Command, CommandError> {
    match words.next() {
        Some("party") => Ok(Command::User(UserCommand::Party(parse_party(words)?))),
        Some("list") => {
            let chapter = words.next().map(chapter).transpose()?;
            Ok(Command::User(UserCommand::List { chapter }))
        }
        Some("chapters") => Ok(Command::User(UserCommand::Chapters)),
        Some("status") => Ok(Command::User(UserCommand::Status {
            quest: words.next().map(quest).transpose()?,
        })),
        Some("claim") => {
            let quest = quest_value(words, "quest")?;
            let choice = words
                .next()
                .map(|value| {
                    value
                        .parse::<usize>()
                        .map_err(|_| CommandError::InvalidArgument {
                            name: "choice",
                            value: value.to_owned(),
                        })
                })
                .transpose()?;
            Ok(Command::User(UserCommand::Claim { quest, choice }))
        }
        Some("claimall") => Ok(Command::User(UserCommand::ClaimAll)),
        Some("detect") => Ok(Command::User(UserCommand::Detect {
            quest: words.next().map(quest).transpose()?,
        })),
        Some("book") => Ok(Command::User(UserCommand::Book)),
        Some("check") => {
            let quest = quest_value(words, "quest")?;
            let task = words
                .next()
                .map(|value| {
                    value
                        .parse::<u32>()
                        .map_err(|_| CommandError::InvalidArgument {
                            name: "task",
                            value: value.to_owned(),
                        })
                })
                .transpose()?;
            Ok(Command::User(UserCommand::Check { quest, task }))
        }
        Some("submit") => {
            let quest = quest_value(words, "quest")?;
            let value = words
                .next()
                .ok_or(CommandError::MissingArgument { name: "task" })?;
            let task = value
                .parse::<u32>()
                .map_err(|_| CommandError::InvalidArgument {
                    name: "task",
                    value: value.to_owned(),
                })?;
            Ok(Command::User(UserCommand::Submit { quest, task }))
        }
        Some(other) => Err(CommandError::UnknownSubcommand {
            name: other.to_owned(),
        }),
        None => Err(CommandError::MissingArgument { name: "action" }),
    }
}

fn parse_party<'a>(words: &mut impl Iterator<Item = &'a str>) -> Result<PartyAction, CommandError> {
    match words.next() {
        Some("create") => {
            let policy = match words.next() {
                None | Some("perplayer") => RewardPolicy::PerPlayer,
                Some("sharedonce") => RewardPolicy::SharedOnce,
                Some(other) => {
                    return Err(CommandError::InvalidArgument {
                        name: "policy",
                        value: other.to_owned(),
                    });
                }
            };
            Ok(PartyAction::Create { policy })
        }
        Some("invite") => Ok(PartyAction::Invite {
            player: player(words, "player")?,
        }),
        Some("join") => {
            let value = words
                .next()
                .ok_or(CommandError::MissingArgument { name: "party" })?;
            let party = value.parse().map_err(|_| CommandError::InvalidArgument {
                name: "party",
                value: value.to_owned(),
            })?;
            Ok(PartyAction::Join { party })
        }
        Some("accept") => Ok(PartyAction::Accept),
        Some("decline") => {
            let value = words
                .next()
                .ok_or(CommandError::MissingArgument { name: "party" })?;
            let party = value.parse().map_err(|_| CommandError::InvalidArgument {
                name: "party",
                value: value.to_owned(),
            })?;
            Ok(PartyAction::Decline { party })
        }
        Some("leave") => Ok(PartyAction::Leave),
        Some("kick") => Ok(PartyAction::Kick {
            player: player(words, "player")?,
        }),
        Some("info") => Ok(PartyAction::Info),
        Some("rename") => Ok(PartyAction::Rename {
            name: words.collect::<Vec<_>>().join(" "),
        }),
        Some("transfer") => Ok(PartyAction::Transfer {
            player: player(words, "player")?,
        }),
        Some("disband") => Ok(PartyAction::Disband),
        Some(other) => Err(CommandError::UnknownSubcommand {
            name: other.to_owned(),
        }),
        None => Err(CommandError::MissingArgument { name: "action" }),
    }
}

fn parse_admin<'a>(words: &mut impl Iterator<Item = &'a str>) -> Result<Command, CommandError> {
    match words.next() {
        Some("reload") => Ok(Command::Admin(AdminCommand::Reload)),
        Some("complete") => Ok(Command::Admin(AdminCommand::Complete {
            player: player(words, "player")?,
            quest: quest_value(words, "quest")?,
        })),
        Some("reset") => {
            let player = player(words, "player")?;
            let quest = match words.next() {
                None | Some("all") => None,
                Some(value) => Some(quest(value)?),
            };
            Ok(Command::Admin(AdminCommand::Reset { player, quest }))
        }
        Some("claim_reset") => Ok(Command::Admin(AdminCommand::ClaimReset {
            player: player(words, "player")?,
            quest: quest_value(words, "quest")?,
        })),
        Some("import_gtnh") => {
            let path = words
                .next()
                .ok_or(CommandError::MissingArgument { name: "path" })?;
            safe_relative(path)?;
            Ok(Command::Admin(AdminCommand::ImportGtnh {
                path: path.to_owned(),
            }))
        }
        Some("party_list") => Ok(Command::Admin(AdminCommand::PartyList)),
        Some("demo" | "init_demo") => Ok(Command::Admin(AdminCommand::Demo)),
        Some("edit") => {
            let enabled = match words.next() {
                None => None,
                Some("on" | "true" | "1") => Some(true),
                Some("off" | "false" | "0") => Some(false),
                Some(other) => {
                    return Err(CommandError::InvalidArgument {
                        name: "edit",
                        value: other.to_owned(),
                    });
                }
            };
            Ok(Command::Admin(AdminCommand::Edit { enabled }))
        }
        Some("debug_book") => Ok(Command::Admin(AdminCommand::DebugBook)),
        Some(other) => Err(CommandError::UnknownSubcommand {
            name: other.to_owned(),
        }),
        None => Err(CommandError::MissingArgument { name: "action" }),
    }
}

/// Refuse a path that is absolute, escapes, or uses a Windows separator.
pub fn safe_relative(path: &str) -> Result<(), CommandError> {
    let unsafe_path = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|segment| segment == ".." || segment.is_empty())
        || path.starts_with('~');
    if unsafe_path {
        return Err(CommandError::UnsafePath {
            value: path.to_owned(),
        });
    }
    Ok(())
}

fn player<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    name: &'static str,
) -> Result<PlayerId, CommandError> {
    let value = words.next().ok_or(CommandError::MissingArgument { name })?;
    PlayerId::new(value).map_err(|_| CommandError::InvalidArgument {
        name,
        value: value.to_owned(),
    })
}

fn quest_value<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    name: &'static str,
) -> Result<QuestId, CommandError> {
    let value = words.next().ok_or(CommandError::MissingArgument { name })?;
    quest(value)
}

fn quest(value: &str) -> Result<QuestId, CommandError> {
    QuestId::new(value).map_err(|_| CommandError::InvalidArgument {
        name: "quest",
        value: value.to_owned(),
    })
}

fn chapter(value: &str) -> Result<ChapterId, CommandError> {
    ChapterId::new(value).map_err(|_| CommandError::InvalidArgument {
        name: "chapter",
        value: value.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_party_commands_parse() {
        assert_eq!(
            parse("/bq_user party create sharedonce").unwrap(),
            Command::User(UserCommand::Party(PartyAction::Create {
                policy: RewardPolicy::SharedOnce
            }))
        );
        assert_eq!(
            parse("/bq_user party invite bob").unwrap(),
            Command::User(UserCommand::Party(PartyAction::Invite {
                player: PlayerId::new("bob").unwrap()
            }))
        );
        assert_eq!(
            parse("/bq_user party rename Steel Team").unwrap(),
            Command::User(UserCommand::Party(PartyAction::Rename {
                name: "Steel Team".to_owned()
            }))
        );
        assert!(!parse("/bq_user party info").unwrap().requires_op());
    }

    #[test]
    fn user_list_status_and_claim_parse() {
        assert_eq!(
            parse("/bq_user list").unwrap(),
            Command::User(UserCommand::List { chapter: None })
        );
        assert_eq!(
            parse("/bq_user list start").unwrap(),
            Command::User(UserCommand::List {
                chapter: Some(ChapterId::new("start").unwrap())
            })
        );
        assert_eq!(
            parse("/bq_user chapters").unwrap(),
            Command::User(UserCommand::Chapters)
        );
        assert_eq!(
            parse("/bq_user status 1steel").unwrap(),
            Command::User(UserCommand::Status {
                quest: Some(QuestId::new("1steel").unwrap())
            })
        );
        assert_eq!(
            parse("/bq_user claim 1steel 2").unwrap(),
            Command::User(UserCommand::Claim {
                quest: QuestId::new("1steel").unwrap(),
                choice: Some(2)
            })
        );
        assert_eq!(
            parse("/bq_user claimall").unwrap(),
            Command::User(UserCommand::ClaimAll)
        );
        assert_eq!(
            parse("/bq_user detect").unwrap(),
            Command::User(UserCommand::Detect { quest: None })
        );
        assert_eq!(
            parse("/bq_user check a 1").unwrap(),
            Command::User(UserCommand::Check {
                quest: QuestId::new("a").unwrap(),
                task: Some(1)
            })
        );
        assert_eq!(
            parse("/bq_user book").unwrap(),
            Command::User(UserCommand::Book)
        );
        assert!(matches!(
            parse("/bq_user claim 1steel many"),
            Err(CommandError::InvalidArgument { name: "choice", .. })
        ));
    }

    #[test]
    fn admin_commands_require_op_and_parse_arguments() {
        let command = parse("/bq_admin complete alice 1steel").unwrap();
        assert!(command.requires_op());
        assert_eq!(
            command,
            Command::Admin(AdminCommand::Complete {
                player: PlayerId::new("alice").unwrap(),
                quest: QuestId::new("1steel").unwrap()
            })
        );
        assert_eq!(
            parse("/bq_admin reset alice all").unwrap(),
            Command::Admin(AdminCommand::Reset {
                player: PlayerId::new("alice").unwrap(),
                quest: None
            })
        );
        assert_eq!(
            parse("/bq_admin claim_reset alice 1steel").unwrap(),
            Command::Admin(AdminCommand::ClaimReset {
                player: PlayerId::new("alice").unwrap(),
                quest: QuestId::new("1steel").unwrap()
            })
        );
        assert_eq!(
            parse("/bq_admin debug_book").unwrap(),
            Command::Admin(AdminCommand::DebugBook)
        );
        assert_eq!(
            parse("/bq_admin demo").unwrap(),
            Command::Admin(AdminCommand::Demo)
        );
        assert_eq!(
            parse("/bq_admin init_demo").unwrap(),
            Command::Admin(AdminCommand::Demo)
        );
    }

    #[test]
    fn malformed_and_unsafe_input_is_refused_by_name() {
        assert_eq!(parse("bq_user party info"), Err(CommandError::NotACommand));
        assert_eq!(
            parse("/nope"),
            Err(CommandError::UnknownRoot {
                root: "nope".into()
            })
        );
        assert_eq!(
            parse("/bq_admin complete alice"),
            Err(CommandError::MissingArgument { name: "quest" })
        );
        assert!(matches!(
            parse("/bq_admin import_gtnh ../secrets"),
            Err(CommandError::UnsafePath { .. })
        ));
        assert!(matches!(
            parse("/bq_admin import_gtnh /etc/passwd"),
            Err(CommandError::UnsafePath { .. })
        ));
        assert!(safe_relative("sub/dir/DefaultQuests.json").is_ok());
        assert!(safe_relative("a//b").is_err());
    }

    #[test]
    fn submit_and_edit_parse_with_explicit_arguments() {
        assert_eq!(
            parse("/bq_user submit a 2").unwrap(),
            Command::User(UserCommand::Submit {
                quest: QuestId::new("a").unwrap(),
                task: 2
            })
        );
        assert_eq!(
            parse("/bq_admin edit").unwrap(),
            Command::Admin(AdminCommand::Edit { enabled: None })
        );
        assert_eq!(
            parse("/bq_admin edit on").unwrap(),
            Command::Admin(AdminCommand::Edit {
                enabled: Some(true)
            })
        );
        assert_eq!(
            parse("/bq_admin edit off").unwrap(),
            Command::Admin(AdminCommand::Edit {
                enabled: Some(false)
            })
        );
        assert!(matches!(
            parse("/bq_admin edit maybe"),
            Err(CommandError::InvalidArgument { name: "edit", .. })
        ));
        assert!(parse("/bq_admin edit on").unwrap().requires_op());
    }
}
