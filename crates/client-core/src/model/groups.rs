//! Groups: membership, roles, channels and channel messages.
//!
//! A group is a space on one instance with its own members, posts and channels. The wire
//! shapes here mirror the `/api/v1/groups` contract: the group itself, the member rows,
//! the channels and the messages posted inside them.

use serde::{Deserialize, Serialize};

use super::Account;

/// Who may see a group and its posts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupVisibility {
    /// Anyone on the instance can find and read the group.
    #[default]
    Public,
    /// Only members can read the group.
    Private,
}

impl GroupVisibility {
    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }

    /// Parses a wire spelling, returning `None` when it is not one this client knows.
    #[must_use]
    pub fn from_wire(spelling: &str) -> Option<Self> {
        match spelling {
            "public" => Some(Self::Public),
            "private" => Some(Self::Private),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for GroupVisibility {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Option::<String>::deserialize(deserializer)?;
        Ok(value
            .as_deref()
            .and_then(Self::from_wire)
            .unwrap_or(Self::Public))
    }
}

/// The role an account holds in a group.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupRole {
    /// The account that created the group.
    Owner,
    /// A moderator who may manage members and channels.
    Admin,
    /// A regular member.
    #[default]
    Member,
}

impl GroupRole {
    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    /// Parses a wire spelling, returning `None` when it is not one this client knows.
    #[must_use]
    pub fn from_wire(spelling: &str) -> Option<Self> {
        match spelling {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for GroupRole {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Option::<String>::deserialize(deserializer)?;
        Ok(value
            .as_deref()
            .and_then(Self::from_wire)
            .unwrap_or(Self::Member))
    }
}

/// One group, as `GET /api/v1/groups` and `GET /api/v1/groups/{id}` answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupDto {
    /// Instance-local id.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Address-safe slug.
    #[serde(default)]
    pub slug: String,
    /// Description, plain text.
    #[serde(default)]
    pub description: String,
    /// Who may see the group.
    #[serde(default)]
    pub visibility: GroupVisibility,
    /// The account that created the group.
    #[serde(default)]
    pub owner_id: String,
    /// Number of members, when the instance reports it.
    #[serde(default)]
    pub member_count: u64,
    /// The signed-in account's role, when it is a member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_role: Option<GroupRole>,
}

/// A group the signed-in account is creating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupDraft {
    /// Display name.
    pub name: String,
    /// Description, plain text.
    #[serde(default)]
    pub description: String,
    /// Who may see the group.
    #[serde(default)]
    pub visibility: GroupVisibility,
    /// Optional initial channel created atomically with the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

/// A partial update to a group.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPatch {
    /// Replacement display name, when changing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replacement description, when changing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Replacement visibility, when changing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<GroupVisibility>,
}

/// One member of a group.
// Partial equality only: an [`Account`] carries a float picture aspect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMember {
    /// The member account.
    pub account: Account,
    /// Their role in the group.
    #[serde(default)]
    pub role: GroupRole,
    /// When they joined, RFC 3339.
    #[serde(default)]
    pub joined_at: String,
}

/// One channel inside a group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChannel {
    /// Instance-local id.
    pub id: String,
    /// The group this channel belongs to.
    #[serde(default)]
    pub group_id: String,
    /// Channel name.
    #[serde(default)]
    pub name: String,
    /// Channel description, plain text.
    #[serde(default)]
    pub description: String,
    /// When the channel was created, RFC 3339.
    #[serde(default)]
    pub created_at: String,
}

/// A channel the signed-in account is creating.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDraft {
    /// Channel name.
    pub name: String,
    /// Channel description, plain text.
    #[serde(default)]
    pub description: String,
}

/// One message posted in a group channel.
// Partial equality only: an [`Account`] carries a float picture aspect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupChannelMessage {
    /// Instance-local id.
    pub id: String,
    /// The channel this message belongs to.
    #[serde(default)]
    pub channel_id: String,
    /// The account that sent it.
    pub account: Account,
    /// Message body, plain text.
    #[serde(default)]
    pub content: String,
    /// When it was sent, RFC 3339.
    #[serde(default)]
    pub created_at: String,
}
