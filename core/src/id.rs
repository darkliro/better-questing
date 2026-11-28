//! Validated identifiers.
//!
//! Nothing in this crate accepts a raw `String` where an id belongs: a
//! [`QuestId`], [`ChapterId`] or [`ResourceId`] only exists once it has passed
//! the checks below. That keeps validation at the construction boundary, where
//! a refusal can name the authoring mistake, instead of at render or claim
//! time.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Why a value is not an identifier.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdError {
    /// The value is empty.
    Empty,
    /// The value is longer than the limit for its kind.
    TooLong {
        /// The maximum accepted length.
        max: usize,
    },
    /// The value contains an ASCII uppercase letter.
    Uppercase {
        /// The offending character.
        character: char,
    },
    /// The value contains a character its kind does not allow.
    IllegalCharacter {
        /// The offending character.
        character: char,
    },
    /// A resource location carries more than one `:`.
    MultipleNamespaces,
    /// A resource location has a `:` but no namespace before it.
    EmptyNamespace,
    /// A resource location has a `:` but no path after it.
    EmptyPath,
    /// A resource path has an empty segment (`a//b`, `/a`, `a/`).
    EmptySegment,
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("an identifier must not be empty"),
            Self::TooLong { max } => write!(f, "an identifier is at most {max} characters"),
            Self::Uppercase { character } => {
                write!(f, "an identifier may not contain uppercase `{character}`")
            }
            Self::IllegalCharacter { character } => {
                write!(f, "an identifier may not contain `{character}`")
            }
            Self::MultipleNamespaces => f.write_str("a resource location carries at most one `:`"),
            Self::EmptyNamespace => f.write_str("a resource location needs a namespace"),
            Self::EmptyPath => f.write_str("a resource location needs a path"),
            Self::EmptySegment => f.write_str("a resource path may not contain an empty segment"),
        }
    }
}

impl std::error::Error for IdError {}

/// The longest quest, chapter or player id this crate accepts.
pub const MAX_KEY_LEN: usize = 64;
/// The longest resource path this crate accepts.
pub const MAX_PATH_LEN: usize = 256;
/// The longest namespace this crate accepts.
pub const MAX_NAMESPACE_LEN: usize = 64;

fn check_key(value: &str) -> Result<(), IdError> {
    if value.is_empty() {
        return Err(IdError::Empty);
    }
    if value.len() > MAX_KEY_LEN {
        return Err(IdError::TooLong { max: MAX_KEY_LEN });
    }
    for character in value.chars() {
        if character.is_ascii_uppercase() {
            return Err(IdError::Uppercase { character });
        }
        if !(character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '_' | '-' | '.'))
        {
            return Err(IdError::IllegalCharacter { character });
        }
    }
    Ok(())
}

/// A quest's id inside one book.
///
/// Legal ids include `1steel` and `steel-ingot`: a digit may lead, and `-`,
/// `_` and `.` are separators. Uppercase, `:`, whitespace and an empty string
/// are refused.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct QuestId(String);

impl QuestId {
    /// The quest id `value`, or why it is not one.
    pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
        let value = value.into();
        check_key(&value)?;
        Ok(Self(value))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for QuestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for QuestId {
    type Err = IdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl TryFrom<String> for QuestId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<QuestId> for String {
    fn from(value: QuestId) -> Self {
        value.0
    }
}

/// A chapter's id inside one book.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChapterId(String);

impl ChapterId {
    /// The chapter id `value`, or why it is not one.
    pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
        let value = value.into();
        check_key(&value)?;
        Ok(Self(value))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChapterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ChapterId {
    type Err = IdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl TryFrom<String> for ChapterId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ChapterId> for String {
    fn from(value: ChapterId) -> Self {
        value.0
    }
}

/// A namespaced resource, such as `minecraft:stone` or `gt:steel-ingot`.
///
/// A value without a `:` is read in `minecraft`, matching vanilla. The path
/// may lead with a digit (`1steel`), which GTNH's ids do.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResourceId {
    namespace: String,
    path: String,
}

impl ResourceId {
    /// Parse `value` as `[namespace:]path`.
    pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
        let value = value.into();
        let (namespace, path) = match value.split_once(':') {
            Some((namespace, path)) => {
                if path.contains(':') {
                    return Err(IdError::MultipleNamespaces);
                }
                (namespace, path)
            }
            None => ("minecraft", value.as_str()),
        };
        if namespace.is_empty() {
            return Err(IdError::EmptyNamespace);
        }
        if path.is_empty() {
            return Err(IdError::EmptyPath);
        }
        if namespace.len() > MAX_NAMESPACE_LEN {
            return Err(IdError::TooLong {
                max: MAX_NAMESPACE_LEN,
            });
        }
        if path.len() > MAX_PATH_LEN {
            return Err(IdError::TooLong { max: MAX_PATH_LEN });
        }
        for character in namespace.chars() {
            if character.is_ascii_uppercase() {
                return Err(IdError::Uppercase { character });
            }
            if !(character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-' | '.'))
            {
                return Err(IdError::IllegalCharacter { character });
            }
        }
        for segment in path.split('/') {
            if segment.is_empty() {
                return Err(IdError::EmptySegment);
            }
            for character in segment.chars() {
                if character.is_ascii_uppercase() {
                    return Err(IdError::Uppercase { character });
                }
                if !(character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '_' | '-' | '.'))
                {
                    return Err(IdError::IllegalCharacter { character });
                }
            }
        }
        Ok(Self {
            namespace: namespace.to_owned(),
            path: path.to_owned(),
        })
    }

    /// The namespace (`minecraft` when the value had none).
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// The path after the namespace.
    pub fn path(&self) -> &str {
        &self.path
    }
}

impl fmt::Display for ResourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.namespace, self.path)
    }
}

impl FromStr for ResourceId {
    type Err = IdError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl TryFrom<String> for ResourceId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ResourceId> for String {
    fn from(value: ResourceId) -> Self {
        value.to_string()
    }
}

/// A player key in a party or a saved state.
///
/// It accepts a Minecraft name or a UUID string; it is deliberately not
/// normalised further, because the host owns the mapping to its account type.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PlayerId(String);

impl PlayerId {
    /// The player key `value`, or why it is not one.
    pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
        let value = value.into();
        if value.is_empty() {
            return Err(IdError::Empty);
        }
        if value.len() > 128 {
            return Err(IdError::TooLong { max: 128 });
        }
        for character in value.chars() {
            if !(character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.' | '@')) {
                return Err(IdError::IllegalCharacter { character });
            }
        }
        Ok(Self(value))
    }

    /// The key as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PlayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for PlayerId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PlayerId> for String {
    fn from(value: PlayerId) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quest_ids_accept_gtnh_shapes_and_refuse_bad_ones() {
        assert!(QuestId::new("1steel").is_ok());
        assert!(QuestId::new("steel-ingot").is_ok());
        assert!(QuestId::new("a.b_c-1").is_ok());
        assert_eq!(QuestId::new(""), Err(IdError::Empty));
        assert_eq!(
            QuestId::new("Steel"),
            Err(IdError::Uppercase { character: 'S' })
        );
        assert_eq!(
            QuestId::new("a b"),
            Err(IdError::IllegalCharacter { character: ' ' })
        );
        assert_eq!(
            QuestId::new("a:b"),
            Err(IdError::IllegalCharacter { character: ':' })
        );
    }

    #[test]
    fn resource_ids_default_the_namespace_and_keep_digits() {
        let id = ResourceId::new("steel-ingot").unwrap();
        assert_eq!(id.namespace(), "minecraft");
        assert_eq!(id.path(), "steel-ingot");
        assert_eq!(id.to_string(), "minecraft:steel-ingot");

        let id = ResourceId::new("gt:1steel").unwrap();
        assert_eq!(id.namespace(), "gt");
        assert_eq!(id.path(), "1steel");
        assert!(ResourceId::new("gt:block/steel").is_ok());
    }

    #[test]
    fn resource_ids_refuse_malformed_locations() {
        assert_eq!(ResourceId::new(""), Err(IdError::EmptyPath));
        assert_eq!(ResourceId::new(":"), Err(IdError::EmptyNamespace));
        assert_eq!(ResourceId::new("gt:"), Err(IdError::EmptyPath));
        assert_eq!(ResourceId::new("gt:a:b"), Err(IdError::MultipleNamespaces));
        assert_eq!(ResourceId::new("gt:a//b"), Err(IdError::EmptySegment));
        assert_eq!(
            ResourceId::new("GT:stone"),
            Err(IdError::Uppercase { character: 'G' })
        );
    }

    #[test]
    fn keys_round_trip_through_serde_and_stay_validated() {
        let id = QuestId::new("1steel").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"1steel\"");
        assert_eq!(serde_json::from_str::<QuestId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<QuestId>("\"Bad\"").is_err());
        assert!(serde_json::from_str::<PlayerId>("\"\"").is_err());
    }
}
