//! Profile post & follower/following query models and view projections.
//!
//! Inspired by `matrix-rust-sdk`, query state, protocol-neutral filter/sort semantics,
//! and UI count projections live in the SDK core instead of individual frontends.
//! Frontends dispatch query-keyed `PageKind`s and render the projected snapshots.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{Account, Relationship, Status};

/// Filter applied to a profile's Posts tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePostFilter {
    /// All posts, replies, and boosts.
    #[default]
    All,
    /// Top-level posts only (no replies, no boosts).
    PostsOnly,
    /// Replies only.
    RepliesOnly,
    /// Posts (or boosts of posts) with attached media.
    MediaOnly,
    /// Original posts and replies, excluding boosts.
    NoBoosts,
}

impl ProfilePostFilter {
    /// Every filter option in UI order.
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::PostsOnly,
        Self::RepliesOnly,
        Self::MediaOnly,
        Self::NoBoosts,
    ];

    /// Wire / URL spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::PostsOnly => "posts",
            Self::RepliesOnly => "replies",
            Self::MediaOnly => "media",
            Self::NoBoosts => "no_boosts",
        }
    }

    /// Human-readable label for dropdowns.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::PostsOnly => "Posts only",
            Self::RepliesOnly => "Replies only",
            Self::MediaOnly => "Media only",
            Self::NoBoosts => "No boosts",
        }
    }

    /// Parses a query-parameter spelling, falling back to [`Self::All`].
    #[must_use]
    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "posts" => Self::PostsOnly,
            "replies" => Self::RepliesOnly,
            "media" => Self::MediaOnly,
            "no_boosts" => Self::NoBoosts,
            _ => Self::All,
        }
    }

    /// Whether the status satisfies this filter client-side.
    #[must_use]
    pub fn matches(self, status: &Status) -> bool {
        let inner = status.reblog.as_deref().unwrap_or(status);
        match self {
            Self::All => true,
            Self::PostsOnly => status.in_reply_to_id.is_none() && status.reblog.is_none(),
            Self::RepliesOnly => status.in_reply_to_id.is_some(),
            Self::MediaOnly => !inner.media_attachments.is_empty(),
            Self::NoBoosts => status.reblog.is_none(),
        }
    }

    /// Whether the backend `only_media` flag should be set.
    #[must_use]
    pub const fn only_media(self) -> bool {
        matches!(self, Self::MediaOnly)
    }

    /// Whether the backend `exclude_replies` flag should be set.
    #[must_use]
    pub const fn exclude_replies(self) -> bool {
        matches!(self, Self::PostsOnly)
    }

    /// Whether the backend `exclude_reblogs` flag should be set.
    #[must_use]
    pub const fn exclude_reblogs(self) -> bool {
        matches!(self, Self::PostsOnly | Self::NoBoosts)
    }

    /// Whether the backend `only_replies` flag should be set.
    #[must_use]
    pub const fn only_replies(self) -> bool {
        matches!(self, Self::RepliesOnly)
    }
}

/// Sort order applied to a profile's Posts tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePostSort {
    /// Newest first (default keyset pagination order).
    #[default]
    Newest,
    /// Oldest first.
    Oldest,
    /// Highest favourite count first.
    MostLiked,
    /// Highest boost count first.
    MostBoosted,
}

impl ProfilePostSort {
    /// Every sort option in UI order.
    pub const ALL: [Self; 4] = [
        Self::Newest,
        Self::Oldest,
        Self::MostLiked,
        Self::MostBoosted,
    ];

    /// Wire / URL spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Newest => "newest",
            Self::Oldest => "oldest",
            Self::MostLiked => "liked",
            Self::MostBoosted => "boosted",
        }
    }

    /// Human-readable label for dropdowns.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Newest => "Newest",
            Self::Oldest => "Oldest",
            Self::MostLiked => "Most liked",
            Self::MostBoosted => "Most boosted",
        }
    }

    /// Parses a query-parameter spelling, falling back to [`Self::Newest`].
    #[must_use]
    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "oldest" => Self::Oldest,
            "liked" => Self::MostLiked,
            "boosted" => Self::MostBoosted,
            _ => Self::Newest,
        }
    }
}

/// Combined filter and sort request for a profile's Posts tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ProfilePostQuery {
    /// Active post filter.
    pub filter: ProfilePostFilter,
    /// Active post sort order.
    pub sort: ProfilePostSort,
    /// Restrict the page to statuses pinned to the profile.
    #[serde(default)]
    pub pinned: bool,
}

/// Compact data-oriented sort/filter projection for a [`Status`]
/// (inspired by `matrix-sdk-ui::room_list_service::RoomListItem`).
#[expect(
    clippy::struct_excessive_bools,
    reason = "the compact index mirrors independent status attributes"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusIndexEntry<'a> {
    /// Original slice index.
    pub index: usize,
    /// Sort timestamp (RFC3339 string slice).
    pub created_at: &'a str,
    /// Favourite count of the displayed post (or boosted inner post).
    pub favourites_count: u64,
    /// Boost count of the displayed post (or boosted inner post).
    pub reblogs_count: u64,
    /// Whether the status is a reply.
    pub is_reply: bool,
    /// Whether the status is a boost wrapper.
    pub is_boost: bool,
    /// Whether the status carries attached media.
    pub has_media: bool,
    /// Whether the author pinned the status to their profile.
    pub is_pinned: bool,
}

impl<'a> StatusIndexEntry<'a> {
    /// Extracts compact filter/sort keys from `status` without cloning it.
    #[must_use]
    pub fn from_status(index: usize, status: &'a Status) -> Self {
        let inner = status.reblog.as_deref().unwrap_or(status);
        Self {
            index,
            created_at: status.created_at.as_str(),
            favourites_count: inner.favourites_count,
            reblogs_count: inner.reblogs_count,
            is_reply: status.in_reply_to_id.is_some(),
            is_boost: status.reblog.is_some(),
            has_media: !inner.media_attachments.is_empty(),
            is_pinned: status.pinned == Some(true),
        }
    }
}

const FLAG_LOCAL: u8 = 1 << 0;
const FLAG_FOLLOWING: u8 = 1 << 1;
const FLAG_FOLLOWED_BY: u8 = 1 << 2;
const FLAG_MUTUAL: u8 = 1 << 3;

/// Compact data-oriented sort/filter projection for an [`Account`]
/// (inspired by `matrix-sdk-ui::room_list_service::RoomListItem`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountIndexEntry<'a> {
    /// Original slice index.
    pub index: usize,
    /// Followers count for numeric sorting.
    pub followers_count: u64,
    /// Lowercased display name (falling back to handle) for A–Z sorting.
    pub sort_name: String,
    /// Lowercased handle for search matching.
    pub acct_lower: String,
    /// Last status date slice for recency sorting.
    pub last_status_at: Option<&'a str>,
    /// Packed boolean attributes (`FLAG_LOCAL`, `FLAG_FOLLOWING`, `FLAG_FOLLOWED_BY`, `FLAG_MUTUAL`).
    flags: u8,
}

impl<'a> AccountIndexEntry<'a> {
    /// Extracts compact filter/sort keys from `account` without cloning it.
    #[must_use]
    pub fn from_account(
        index: usize,
        account: &'a Account,
        rel: Option<&Relationship>,
        peer_mutual: bool,
        local_host: &str,
    ) -> Self {
        let is_local = match account.acct.trim_start_matches('@').split_once('@') {
            Some((_, host)) => !local_host.is_empty() && host.eq_ignore_ascii_case(local_host),
            None => true,
        };
        let following = rel.is_some_and(|r| r.following);
        let followed_by = rel.is_some_and(|r| r.followed_by);
        let is_mutual = (following && followed_by) || peer_mutual;
        let mut flags = 0_u8;
        if is_local {
            flags |= FLAG_LOCAL;
        }
        if following {
            flags |= FLAG_FOLLOWING;
        }
        if followed_by {
            flags |= FLAG_FOLLOWED_BY;
        }
        if is_mutual {
            flags |= FLAG_MUTUAL;
        }
        let sort_src = if account.display_name.is_empty() {
            account.acct.as_str()
        } else {
            account.display_name.as_str()
        };
        Self {
            index,
            followers_count: account.followers_count,
            sort_name: sort_src.to_ascii_lowercase(),
            acct_lower: account.acct.to_ascii_lowercase(),
            last_status_at: account.last_status_at.as_deref(),
            flags,
        }
    }

    /// Whether the account belongs to the local instance.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        self.flags & FLAG_LOCAL != 0
    }

    /// Whether the viewer follows this account.
    #[must_use]
    pub const fn following(&self) -> bool {
        self.flags & FLAG_FOLLOWING != 0
    }

    /// Whether this account follows the viewer.
    #[must_use]
    pub const fn followed_by(&self) -> bool {
        self.flags & FLAG_FOLLOWED_BY != 0
    }

    /// Whether the account is a mutual follow.
    #[must_use]
    pub const fn is_mutual(&self) -> bool {
        self.flags & FLAG_MUTUAL != 0
    }
}

/// Filters and sorts status indices over compact [`StatusIndexEntry`] records without cloning statuses.
#[must_use]
pub fn project_status_indices(statuses: &[Status], query: ProfilePostQuery) -> Vec<usize> {
    let mut entries: Vec<StatusIndexEntry<'_>> = statuses
        .iter()
        .enumerate()
        .map(|(i, s)| StatusIndexEntry::from_status(i, s))
        .filter(|e| {
            (!query.pinned || e.is_pinned)
                && match query.filter {
                    ProfilePostFilter::All => true,
                    ProfilePostFilter::PostsOnly => !e.is_reply && !e.is_boost,
                    ProfilePostFilter::RepliesOnly => e.is_reply,
                    ProfilePostFilter::MediaOnly => e.has_media,
                    ProfilePostFilter::NoBoosts => !e.is_boost,
                }
        })
        .collect();
    match query.sort {
        ProfilePostSort::Newest => entries.sort_by(|a, b| b.created_at.cmp(a.created_at)),
        ProfilePostSort::Oldest => entries.sort_by(|a, b| a.created_at.cmp(b.created_at)),
        ProfilePostSort::MostLiked => entries.sort_by(|a, b| {
            b.favourites_count
                .cmp(&a.favourites_count)
                .then_with(|| b.created_at.cmp(a.created_at))
        }),
        ProfilePostSort::MostBoosted => entries.sort_by(|a, b| {
            b.reblogs_count
                .cmp(&a.reblogs_count)
                .then_with(|| b.created_at.cmp(a.created_at))
        }),
    }
    entries.into_iter().map(|e| e.index).collect()
}

/// Filters and sorts account indices over compact [`AccountIndexEntry`] records without cloning accounts.
#[must_use]
pub fn project_account_indices(
    accounts: &[Account],
    query: &FollowListQuery,
    relationships: Option<&HashMap<String, Relationship>>,
    peer_ids: &HashSet<String>,
    local_host: &str,
) -> Vec<usize> {
    let q = query.q.trim().to_ascii_lowercase();
    let mut entries: Vec<AccountIndexEntry<'_>> = accounts
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let rel = relationships.and_then(|map| map.get(&a.id));
            AccountIndexEntry::from_account(i, a, rel, peer_ids.contains(&a.id), local_host)
        })
        .filter(|e| {
            if !q.is_empty() && !e.acct_lower.contains(&q) && !e.sort_name.contains(&q) {
                return false;
            }
            match query.filter {
                FollowListFilter::All => true,
                FollowListFilter::Mutuals => e.is_mutual(),
                FollowListFilter::FollowsYou => e.followed_by(),
                FollowListFilter::YouFollow => e.following(),
                FollowListFilter::Local => e.is_local(),
                FollowListFilter::Remote => !e.is_local(),
            }
        })
        .collect();
    match query.sort {
        FollowListSort::Default => {}
        FollowListSort::MostFollowers => {
            entries.sort_by_key(|e| core::cmp::Reverse(e.followers_count));
        }
        FollowListSort::FewestFollowers => {
            entries.sort_by_key(|e| e.followers_count);
        }
        FollowListSort::NameAsc => {
            entries.sort_by(|a, b| a.sort_name.cmp(&b.sort_name));
        }
        FollowListSort::RecentlyActive => {
            entries.sort_by(|a, b| b.last_status_at.cmp(&a.last_status_at));
        }
    }
    entries.into_iter().map(|e| e.index).collect()
}

impl ProfilePostQuery {
    /// The query for the statuses an account pinned to its profile.
    #[must_use]
    pub const fn pinned() -> Self {
        Self {
            filter: ProfilePostFilter::All,
            sort: ProfilePostSort::Newest,
            pinned: true,
        }
    }

    /// True when filter, sort, and pinned are all at their defaults.
    #[must_use]
    pub const fn is_default(self) -> bool {
        matches!(self.filter, ProfilePostFilter::All)
            && matches!(self.sort, ProfilePostSort::Newest)
            && !self.pinned
    }

    /// Applies the filter and sort order locally (used for non-Nodus compatibility).
    #[must_use]
    pub fn apply_local(self, statuses: Vec<Status>) -> Vec<Status> {
        let indices = project_status_indices(&statuses, self);
        let mut slots: Vec<Option<Status>> = statuses.into_iter().map(Some).collect();
        indices
            .into_iter()
            .filter_map(|i| slots[i].take())
            .collect()
    }
}

/// Filter applied to an account's Followers or Following list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowListFilter {
    /// Every account in the list.
    #[default]
    All,
    /// Accounts in a mutual follow relationship.
    Mutuals,
    /// Accounts following the signed-in viewer.
    FollowsYou,
    /// Accounts the signed-in viewer follows.
    YouFollow,
    /// Local-instance accounts.
    Local,
    /// Remote-instance accounts.
    Remote,
}

impl FollowListFilter {
    /// Filter choices appropriate for signed-in vs anonymous readers.
    #[must_use]
    pub fn options(signed_in: bool) -> Vec<Self> {
        if signed_in {
            vec![
                Self::All,
                Self::Mutuals,
                Self::FollowsYou,
                Self::YouFollow,
                Self::Local,
                Self::Remote,
            ]
        } else {
            vec![Self::All, Self::Mutuals, Self::Local, Self::Remote]
        }
    }

    /// Wire / URL spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Mutuals => "mutuals",
            Self::FollowsYou => "follows_you",
            Self::YouFollow => "you_follow",
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    /// Human-readable label for dropdowns.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Mutuals => "Mutuals",
            Self::FollowsYou => "Follows you",
            Self::YouFollow => "You follow",
            Self::Local => "Local",
            Self::Remote => "Remote",
        }
    }

    /// Parses a query-parameter spelling, falling back to [`Self::All`].
    #[must_use]
    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "mutuals" => Self::Mutuals,
            "follows_you" => Self::FollowsYou,
            "you_follow" => Self::YouFollow,
            "local" => Self::Local,
            "remote" => Self::Remote,
            _ => Self::All,
        }
    }
}

/// Sort order applied to an account's Followers or Following list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowListSort {
    /// Follow-edge order (default keyset pagination order).
    #[default]
    Default,
    /// Highest follower count first.
    MostFollowers,
    /// Lowest follower count first.
    FewestFollowers,
    /// Display name (or handle) ascending.
    NameAsc,
    /// Most recently active account first.
    RecentlyActive,
}

impl FollowListSort {
    /// Every sort option in UI order.
    pub const ALL: [Self; 5] = [
        Self::Default,
        Self::MostFollowers,
        Self::FewestFollowers,
        Self::NameAsc,
        Self::RecentlyActive,
    ];

    /// Wire / URL spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::MostFollowers => "followers_desc",
            Self::FewestFollowers => "followers_asc",
            Self::NameAsc => "name",
            Self::RecentlyActive => "recent",
        }
    }

    /// Human-readable label for dropdowns.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default order",
            Self::MostFollowers => "Most followers",
            Self::FewestFollowers => "Fewest followers",
            Self::NameAsc => "Name A–Z",
            Self::RecentlyActive => "Recently active",
        }
    }

    /// Parses a query-parameter spelling, falling back to [`Self::Default`].
    #[must_use]
    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "followers_desc" => Self::MostFollowers,
            "followers_asc" => Self::FewestFollowers,
            "name" => Self::NameAsc,
            "recent" => Self::RecentlyActive,
            _ => Self::Default,
        }
    }
}

/// Combined search, filter, and sort request for a follower/following list.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FollowListQuery {
    /// Case-insensitive search text on display name or handle.
    pub q: String,
    /// Active relationship / origin filter.
    pub filter: FollowListFilter,
    /// Active sort order.
    pub sort: FollowListSort,
}

impl FollowListQuery {
    /// Returns a copy with leading/trailing whitespace trimmed from `q`.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            q: self.q.trim().to_owned(),
            filter: self.filter,
            sort: self.sort,
        }
    }

    /// True when search, filter, and sort are all at their defaults.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.q.trim().is_empty()
            && self.filter == FollowListFilter::All
            && self.sort == FollowListSort::Default
    }

    /// True when a search query or non-default filter narrows the list.
    #[must_use]
    pub fn is_filtered(&self) -> bool {
        !self.q.trim().is_empty() || self.filter != FollowListFilter::All
    }

    /// Applies search, filter, and sort locally (fallback for non-Nodus servers).
    #[must_use]
    pub fn apply_local(
        &self,
        accounts: Vec<Account>,
        relationships: &HashMap<String, Relationship>,
        peer_ids: &HashSet<String>,
        local_host: &str,
    ) -> Vec<Account> {
        let indices =
            project_account_indices(&accounts, self, Some(relationships), peer_ids, local_host);
        let mut slots: Vec<Option<Account>> = accounts.into_iter().map(Some).collect();
        indices
            .into_iter()
            .filter_map(|i| slots[i].take())
            .collect()
    }
}

/// UI-ready snapshot for a profile's Posts tab.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfilePostsView {
    /// Statuses to render in order.
    pub items: Vec<Status>,
    /// Number of statuses currently held in this projection.
    pub loaded: usize,
    /// Account's total reported status count, when known.
    pub total: Option<u64>,
    /// Pagination cursor for the next page, if any.
    pub next_cursor: Option<String>,
    /// Whether a non-default filter is active.
    pub filtered: bool,
}

impl ProfilePostsView {
    /// Projects stored or fetched statuses for display.
    ///
    /// When `server_driven` is true or `query` is default, `items` are preserved as-is
    /// without a redundant O(N log N) re-sort.
    #[must_use]
    pub fn project(
        items: Vec<Status>,
        total: Option<u64>,
        next_cursor: Option<String>,
        query: ProfilePostQuery,
        server_driven: bool,
    ) -> Self {
        let projected = if server_driven || query.is_default() {
            items
        } else {
            query.apply_local(items)
        };
        let loaded = projected.len();
        Self {
            items: projected,
            loaded,
            total,
            next_cursor,
            filtered: query.filter != ProfilePostFilter::All,
        }
    }

    /// Loaded posts and boosts, counted separately for the profile overview.
    #[must_use]
    pub fn post_boost_counts(&self) -> (usize, usize) {
        let boosts = self
            .items
            .iter()
            .filter(|status| status.reblog.is_some())
            .count();
        (self.loaded.saturating_sub(boosts), boosts)
    }

    /// Formats the loaded/total label using the account's actual `statuses_count`,
    /// counting loaded posts and boosts separately.
    #[must_use]
    pub fn count_label(&self) -> String {
        let loaded = self.loaded;
        let (posts, boosts) = self.post_boost_counts();
        let split = format!("{posts} posts · {boosts} boosts");
        if self.filtered {
            match self.total.filter(|total| *total > 0) {
                Some(total) => format!("{loaded} shown ({split}) · {total} total"),
                None => format!("{loaded} shown ({split})"),
            }
        } else {
            match self.total.filter(|total| *total > 0) {
                Some(total) => format!("{split} · {loaded} of {} loaded", total.max(loaded as u64)),
                None => format!("{split} · {loaded} loaded"),
            }
        }
    }
}

/// UI-ready snapshot for a profile's Followers or Following list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FollowListView {
    /// Accounts to render in order.
    pub items: Vec<Account>,
    /// Number of accounts currently held in this projection.
    pub loaded: usize,
    /// Account's total reported follower/following count, when known.
    pub total: Option<u64>,
    /// Pagination cursor for the next page, if any.
    pub next_cursor: Option<String>,
    /// Whether a search string or non-default filter is active.
    pub filtered: bool,
}

impl FollowListView {
    /// Projects stored or fetched accounts for display, qualifying bare handles with
    /// `qualify_host` when provided.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "projection takes the SDK state inputs directly without a wrapper struct"
    )]
    pub fn project(
        items: Vec<Account>,
        total: Option<u64>,
        next_cursor: Option<String>,
        query: &FollowListQuery,
        server_driven: bool,
        relationships: &HashMap<String, Relationship>,
        peer_ids: &HashSet<String>,
        local_host: &str,
        qualify_host: &str,
    ) -> Self {
        let normalized: Vec<Account> = if qualify_host.is_empty() {
            items
        } else {
            items
                .into_iter()
                .map(|mut account| {
                    let acct = account.acct.trim_start_matches('@').to_owned();
                    if !acct.contains('@') {
                        account.acct = format!("{acct}@{qualify_host}");
                    }
                    account
                })
                .collect()
        };
        let projected = if server_driven {
            normalized
        } else {
            query.apply_local(normalized, relationships, peer_ids, local_host)
        };
        let loaded = projected.len();
        Self {
            items: projected,
            loaded,
            total,
            next_cursor,
            filtered: query.is_filtered(),
        }
    }

    /// Formats the loaded/total label using the account's actual follower/following count.
    #[must_use]
    pub fn count_label(&self) -> String {
        let loaded = self.loaded;
        if self.filtered {
            match self.total.filter(|total| *total > 0) {
                Some(total) => format!("{loaded} shown · {total} total"),
                None => format!("{loaded} shown"),
            }
        } else {
            match self.total.filter(|total| *total > 0) {
                Some(total) => format!("{loaded} of {} loaded", total.max(loaded as u64)),
                None if self.next_cursor.is_some() => format!("{loaded}+ loaded"),
                None => format!("{loaded} loaded"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LocalId, Visibility};

    fn acct(id: &str, name: &str, acct: &str, followers: u64) -> Account {
        Account {
            id: id.to_owned(),
            acct: acct.to_owned(),
            display_name: name.to_owned(),
            note: String::new(),
            avatar: String::new(),
            avatar_meta: None,
            created_at: None,
            language: None,
            location: None,
            birthday: None,
            avatar_blurhash: None,
            banner_blurhash: None,
            header: String::new(),
            header_meta: None,
            bot: false,
            locked: false,
            followers_count: followers,
            following_count: 0,
            statuses_count: 0,
            last_status_at: None,
            discoverable: None,
            indexable: None,
            noindex: None,
            moved_to: None,
            also_known_as: Vec::new(),
            fields: Vec::new(),
            emojis: Vec::new(),
            roles: Vec::new(),
            avatar_decorations: Vec::new(),
            is_cat: false,
            online_status: None,
            followers_visibility: None,
            following_visibility: None,
        }
    }

    fn status(id: &str, likes: u64, boosts: u64, reply: bool, created: &str) -> Status {
        Status {
            id: id.to_owned(),
            created_at: created.to_owned(),
            content: String::new(),
            visibility: Visibility::Public,
            account: acct("u1", "Ada", "ada", 10),
            favourites_count: likes,
            reblogs_count: boosts,
            replies_count: 0,
            favourited: false,
            reblogged: false,
            bookmarked: false,
            reblog: None,
            quote: None,
            in_reply_to_id: reply.then(|| "parent".to_owned()),
            group_id: None,
            emojis: Vec::new(),
            url: None,
            sensitive: false,
            spoiler_text: String::new(),
            language: None,
            content_format: None,
            content_source: None,
            media_attachments: Vec::new(),
            mentions: Vec::new(),
            tags: Vec::new(),
            poll: None,
            edited_at: None,
            pinned: None,
            card: None,
            reactions: Vec::new(),
            viewer_reaction: None,
            place: None,
            event: None,
        }
    }

    #[test]
    fn profile_posts_count_label_uses_account_total() {
        let items: Vec<Status> = (0..20)
            .map(|i| status(&i.to_string(), i, 0, false, "2026-01-01T00:00:00Z"))
            .collect();
        let view = ProfilePostsView::project(
            items.clone(),
            Some(3000),
            Some("c1".to_owned()),
            ProfilePostQuery::default(),
            true,
        );
        assert_eq!(
            view.count_label(),
            "20 posts · 0 boosts · 20 of 3000 loaded"
        );

        let filtered = ProfilePostsView::project(
            items.into_iter().take(12).collect(),
            Some(3000),
            None,
            ProfilePostQuery {
                filter: ProfilePostFilter::MediaOnly,
                sort: ProfilePostSort::Newest,
                pinned: false,
            },
            true,
        );
        assert_eq!(
            filtered.count_label(),
            "12 shown (12 posts · 0 boosts) · 3000 total"
        );

        let clamped = ProfilePostsView::project(
            (0..25)
                .map(|i| status(&i.to_string(), 0, 0, false, "2026-01-01T00:00:00Z"))
                .collect(),
            Some(20),
            None,
            ProfilePostQuery::default(),
            true,
        );
        assert_eq!(
            clamped.count_label(),
            "25 posts · 0 boosts · 25 of 25 loaded"
        );
    }

    #[test]
    fn pinned_query_filters_to_pinned_statuses_and_is_not_default() {
        let mut pinned = status("p1", 0, 0, false, "2026-01-03T00:00:00Z");
        pinned.pinned = Some(true);
        let items = vec![status("plain", 0, 0, false, "2026-01-01T00:00:00Z"), pinned];

        let query = ProfilePostQuery::pinned();
        assert!(!query.is_default());
        let ids: Vec<String> = query.apply_local(items).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["p1"]);
    }

    #[test]
    fn profile_posts_local_filter_and_sort() {
        let items = vec![
            status("1", 2, 10, false, "2026-01-01T00:00:00Z"),
            status("2", 50, 1, true, "2026-01-02T00:00:00Z"),
            status("3", 10, 5, false, "2026-01-03T00:00:00Z"),
        ];
        let query = ProfilePostQuery {
            filter: ProfilePostFilter::PostsOnly,
            sort: ProfilePostSort::MostLiked,
            pinned: false,
        };
        let ids: Vec<String> = query.apply_local(items).into_iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["3", "1"]);
    }

    #[test]
    fn follow_list_view_count_label_and_local_filter() {
        let accounts = vec![
            acct("a", "Alice", "alice@local.test", 5),
            acct("b", "Bob", "bob@remote.test", 200),
        ];
        let mut rels = HashMap::new();
        rels.insert(
            "b".to_owned(),
            Relationship {
                id: LocalId("b".to_owned()),
                following: true,
                requested: false,
                followed_by: true,
                blocking: false,
                blocked_by: false,
                muting: false,
                muting_notifications: false,
                domain_blocking: false,
                endorsed: false,
            },
        );
        let peers = HashSet::new();
        let unfiltered = FollowListView::project(
            accounts.clone(),
            Some(2246),
            Some("c1".to_owned()),
            &FollowListQuery::default(),
            true,
            &rels,
            &peers,
            "local.test",
            "",
        );
        assert_eq!(unfiltered.count_label(), "2 of 2246 loaded");

        let mutuals = FollowListQuery {
            q: String::new(),
            filter: FollowListFilter::Mutuals,
            sort: FollowListSort::MostFollowers,
        };
        let view = FollowListView::project(
            accounts,
            Some(2246),
            None,
            &mutuals,
            false,
            &rels,
            &peers,
            "local.test",
            "",
        );
        assert_eq!(view.items.len(), 1);
        assert_eq!(view.items[0].id, "b");
        assert_eq!(view.count_label(), "1 shown · 2246 total");
    }
}
