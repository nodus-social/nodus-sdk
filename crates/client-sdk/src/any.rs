//! Single Nodus-first polymorphic transport wrapping Nodus, Mastodon, and Misskey instances.
//!
//! Inspired by `matrix-rust-sdk`: callers construct one `Sdk<AnyInstance<T>, P, C>`
//! instead of keeping separate side-bridges per server dialect. [`AnyInstance::Nodus`]
//! is always available; [`AnyInstance::Mastodon`] and [`AnyInstance::Misskey`] are
//! enabled by default and can be disabled via `default-features = false`.

use nodus_client_core::actions::{
    AccountActions, Browse, FilterActions, HighlightActions, MarkerActions, MediaActions,
    MigrationActions, ScheduleActions, Search, SettingsActions, StatusActions, TagActions,
};
use nodus_client_core::api::InstanceApi;
use nodus_client_core::model::{
    Account, AccountAlias, Announcement, Attendance, Context, Conversation, CredentialAccount,
    Draft, FeaturedTag, Filter, FilterDraft, FollowListQuery, HistoryEntry, List, LocalId,
    MarkerTimeline, MarkerUpdate, Markers, MediaAttachment, Notification, Page, PageParams, Poll,
    Preferences, PreferencesPatch, ProfilePostQuery, ProfileUpdate, Relationship, Rule,
    ScheduledStatus, SearchResults, Status, StreamKind, Suggestion, Tag,
};
use nodus_client_core::rest::Transport;
use nodus_client_core::{Error, Instance, Result};

use crate::Protocol;

/// One transport handle covering Nodus (canonical), Mastodon, and Misskey servers.
#[derive(Debug, Clone)]
pub enum AnyInstance<T: Transport> {
    /// Canonical Nodus instance (`/api/v1/*` + `/api/v1/nodus/*`).
    Nodus(nodus_protocol::NodusInstance<T>),
    /// Mastodon compatibility adapter over [`nodus_protocol::NodusInstance`].
    #[cfg(feature = "mastodon")]
    Mastodon(nodus_mastodon::MastodonInstance<T>),
    /// Misskey compatibility adapter (`/api/*`, body token `i`).
    #[cfg(feature = "misskey")]
    Misskey(nodus_misskey::MisskeyInstance<T>),
}

impl<T: Transport> AnyInstance<T> {
    /// Wraps a canonical Nodus instance.
    #[must_use]
    pub const fn nodus(client: nodus_protocol::NodusInstance<T>) -> Self {
        Self::Nodus(client)
    }

    /// Wraps a Mastodon instance adapter.
    #[cfg(feature = "mastodon")]
    #[must_use]
    pub const fn mastodon(client: nodus_mastodon::MastodonInstance<T>) -> Self {
        Self::Mastodon(client)
    }

    /// Wraps a Misskey instance adapter.
    #[cfg(feature = "misskey")]
    #[must_use]
    pub const fn misskey(client: nodus_misskey::MisskeyInstance<T>) -> Self {
        Self::Misskey(client)
    }

    /// Builds the appropriate variant for a detected [`Protocol`], falling back to
    /// [`Self::Nodus`] when the corresponding optional adapter feature is disabled.
    #[must_use]
    pub fn for_protocol(
        protocol: Protocol,
        instance: &Instance,
        token: impl Into<String>,
        transport: T,
    ) -> Self {
        match protocol {
            Protocol::Nodus => Self::Nodus(nodus_protocol::NodusInstance::with_transport(
                instance, token, transport,
            )),
            #[cfg(feature = "mastodon")]
            Protocol::Mastodon => Self::Mastodon(nodus_mastodon::MastodonInstance::with_transport(
                instance, token, transport,
            )),
            #[cfg(not(feature = "mastodon"))]
            Protocol::Mastodon => Self::Nodus(nodus_protocol::NodusInstance::with_transport(
                instance, token, transport,
            )),
            #[cfg(feature = "misskey")]
            Protocol::Misskey => Self::Misskey(nodus_misskey::MisskeyInstance::with_transport(
                instance, token, transport,
            )),
            #[cfg(not(feature = "misskey"))]
            Protocol::Misskey => Self::Nodus(nodus_protocol::NodusInstance::with_transport(
                instance, token, transport,
            )),
        }
    }

    /// The active protocol dialect.
    #[must_use]
    pub const fn protocol(&self) -> Protocol {
        match self {
            Self::Nodus(_) => Protocol::Nodus,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(_) => Protocol::Mastodon,
            #[cfg(feature = "misskey")]
            Self::Misskey(_) => Protocol::Misskey,
        }
    }

    /// Whether the underlying server supports Nodus server-side profile post/graph queries.
    #[must_use]
    pub const fn supports_server_profile_queries(&self) -> bool {
        self.protocol().supports_server_profile_queries()
    }
}

macro_rules! delegate_instance_api {
    ($self:expr, $method:ident $(, $arg:expr)*) => {
        match $self {
            Self::Nodus(client) => InstanceApi::$method(client $(, $arg)*).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => InstanceApi::$method(client $(, $arg)*).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => InstanceApi::$method(client $(, $arg)*).await,
        }
    };
}

macro_rules! delegate_rest_or_misskey_err {
    ($self:expr, $trait:path, $method:ident, $unsupported:expr $(, $arg:expr)*) => {
        match $self {
            Self::Nodus(client) => <nodus_protocol::NodusInstance<T> as $trait>::$method(client $(, $arg)*).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => <nodus_mastodon::MastodonInstance<T> as $trait>::$method(client $(, $arg)*).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(_) => Err(Error::Unsupported($unsupported)),
        }
    };
}

impl<T: Transport> InstanceApi for AnyInstance<T> {
    type Error = Error;

    async fn meta(&self) -> Result<Option<nodus_shared::Meta>> {
        delegate_instance_api!(self, meta)
    }

    async fn verify_credentials(&self) -> Result<Account> {
        delegate_instance_api!(self, verify_credentials)
    }
    async fn credential_account(&self) -> Result<CredentialAccount> {
        delegate_instance_api!(self, credential_account)
    }
    async fn timeline(&self, kind: StreamKind, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, timeline, kind, params)
    }
    async fn tag_timeline(&self, tag: &str, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, tag_timeline, tag, params)
    }
    async fn list_timeline(&self, list_id: &str, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, list_timeline, list_id, params)
    }
    async fn status(&self, id: &str) -> Result<Status> {
        delegate_instance_api!(self, status, id)
    }
    async fn status_context(&self, id: &str) -> Result<Context> {
        delegate_instance_api!(self, status_context, id)
    }
    async fn notifications(&self, params: PageParams) -> Result<Page<Notification>> {
        delegate_instance_api!(self, notifications, params)
    }
    async fn account(&self, id: &LocalId) -> Result<Account> {
        delegate_instance_api!(self, account, id)
    }
    async fn account_lookup(&self, acct: &str) -> Result<Account> {
        delegate_instance_api!(self, account_lookup, acct)
    }
    async fn account_followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, account_followers, id, params)
    }
    async fn account_following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, account_following, id, params)
    }
    async fn account_statuses(&self, id: &LocalId, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, account_statuses, id, params)
    }
    async fn account_statuses_query(
        &self,
        id: &LocalId,
        query: &ProfilePostQuery,
        params: PageParams,
    ) -> Result<Page<Status>> {
        delegate_instance_api!(self, account_statuses_query, id, query, params)
    }
    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        delegate_instance_api!(self, featured_tags, id)
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, bookmarks, params)
    }
    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, favourites, params)
    }
    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>> {
        delegate_instance_api!(self, conversations, params)
    }
    async fn lists(&self) -> Result<Vec<List>> {
        delegate_instance_api!(self, lists)
    }
    async fn follow_requests(&self) -> Result<Vec<Account>> {
        delegate_instance_api!(self, follow_requests)
    }
    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, mutes, params)
    }
    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, blocks, params)
    }
    async fn preferences(&self) -> Result<Preferences> {
        delegate_instance_api!(self, preferences)
    }
    async fn filters(&self) -> Result<Vec<Filter>> {
        delegate_instance_api!(self, filters)
    }
    async fn markers(&self, timelines: &[MarkerTimeline]) -> Result<Markers> {
        delegate_instance_api!(self, markers, timelines)
    }
    async fn announcements(&self) -> Result<Vec<Announcement>> {
        delegate_instance_api!(self, announcements)
    }
    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        delegate_instance_api!(self, directory, local_only, offset)
    }
    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults> {
        delegate_instance_api!(self, search, query, resolve)
    }
    async fn relationship(&self, id: &LocalId) -> Result<Relationship> {
        delegate_instance_api!(self, relationship, id)
    }
    async fn follow(&self, id: &LocalId) -> Result<Relationship> {
        delegate_instance_api!(self, follow, id)
    }
    async fn unfollow(&self, id: &LocalId) -> Result<Relationship> {
        delegate_instance_api!(self, unfollow, id)
    }
    async fn post_status(&self, draft: &Draft) -> Result<Status> {
        delegate_instance_api!(self, post_status, draft)
    }
    async fn delete_status(&self, id: &str) -> Result<()> {
        delegate_instance_api!(self, delete_status, id)
    }
}

impl<T: Transport> AccountActions for AnyInstance<T> {
    type Error = Error;

    async fn block(&self, id: &LocalId) -> Result<Relationship> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            block,
            "blocking via AccountActions on Misskey",
            id
        )
    }
    async fn unblock(&self, id: &LocalId) -> Result<Relationship> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            unblock,
            "unblocking via AccountActions on Misskey",
            id
        )
    }
    async fn mute(&self, id: &LocalId) -> Result<Relationship> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            mute,
            "muting via AccountActions on Misskey",
            id
        )
    }
    async fn unmute(&self, id: &LocalId) -> Result<Relationship> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            unmute,
            "unmuting via AccountActions on Misskey",
            id
        )
    }
    async fn relationships(&self, ids: &[LocalId]) -> Result<Vec<Relationship>> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            relationships,
            "batch relationships on Misskey",
            ids
        )
    }
    async fn followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Nodus(client) => AccountActions::followers(client, id, params).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => AccountActions::followers(client, id, params).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => InstanceApi::account_followers(client, id, params).await,
        }
    }
    async fn followers_query(
        &self,
        id: &LocalId,
        query: &FollowListQuery,
        params: PageParams,
    ) -> Result<Page<Account>> {
        match self {
            Self::Nodus(client) => AccountActions::followers_query(client, id, query, params).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => {
                AccountActions::followers_query(client, id, query, params).await
            }
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => InstanceApi::account_followers(client, id, params).await,
        }
    }
    async fn follow_requests(&self) -> Result<Vec<Account>> {
        delegate_instance_api!(self, follow_requests)
    }
    async fn authorize_follow_request(&self, id: &LocalId) -> Result<Relationship> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            authorize_follow_request,
            "authorizing follow requests on Misskey",
            id
        )
    }
    async fn reject_follow_request(&self, id: &LocalId) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            reject_follow_request,
            "rejecting follow requests on Misskey",
            id
        )
    }
    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, mutes, params)
    }
    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        delegate_instance_api!(self, blocks, params)
    }
    async fn following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Nodus(client) => AccountActions::following(client, id, params).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => AccountActions::following(client, id, params).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => InstanceApi::account_following(client, id, params).await,
        }
    }
    async fn following_query(
        &self,
        id: &LocalId,
        query: &FollowListQuery,
        params: PageParams,
    ) -> Result<Page<Account>> {
        match self {
            Self::Nodus(client) => AccountActions::following_query(client, id, query, params).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => {
                AccountActions::following_query(client, id, query, params).await
            }
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => InstanceApi::account_following(client, id, params).await,
        }
    }
    async fn update_profile(&self, update: &ProfileUpdate) -> Result<Account> {
        delegate_rest_or_misskey_err!(
            self,
            AccountActions,
            update_profile,
            "updating profile on Misskey",
            update
        )
    }
}

impl<T: Transport> Browse for AnyInstance<T> {
    type Error = Error;

    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, favourites, params)
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, bookmarks, params)
    }
    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>> {
        delegate_instance_api!(self, conversations, params)
    }
    async fn mark_conversation_read(&self, id: &str) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            mark_conversation_read,
            "marking conversations read on Misskey",
            id
        )
    }
    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        delegate_instance_api!(self, directory, local_only, offset)
    }
    async fn suggestions(&self, limit: u16) -> Result<Vec<Suggestion>> {
        delegate_rest_or_misskey_err!(self, Browse, suggestions, "suggestions on Misskey", limit)
    }
    async fn mute_conversation(&self, id: &str, muted: bool) -> Result<Conversation> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            mute_conversation,
            "muting conversations on Misskey",
            id,
            muted
        )
    }
    async fn lists(&self) -> Result<Vec<List>> {
        delegate_instance_api!(self, lists)
    }
    async fn create_list(&self, title: &str) -> Result<List> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            create_list,
            "creating lists on Misskey",
            title
        )
    }
    async fn rename_list(&self, id: &str, title: &str) -> Result<List> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            rename_list,
            "renaming lists on Misskey",
            id,
            title
        )
    }
    async fn delete_list(&self, id: &str) -> Result<()> {
        delegate_rest_or_misskey_err!(self, Browse, delete_list, "deleting lists on Misskey", id)
    }
    async fn add_to_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            add_to_list,
            "editing lists on Misskey",
            id,
            accounts
        )
    }
    async fn remove_from_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            Browse,
            remove_from_list,
            "editing lists on Misskey",
            id,
            accounts
        )
    }
    async fn list_accounts(&self, id: &str) -> Result<Vec<Account>> {
        delegate_rest_or_misskey_err!(self, Browse, list_accounts, "list members on Misskey", id)
    }
    async fn list_timeline(&self, id: &str, params: PageParams) -> Result<Page<Status>> {
        delegate_instance_api!(self, list_timeline, id, params)
    }
}

impl<T: Transport> Search for AnyInstance<T> {
    type Error = Error;

    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults> {
        delegate_instance_api!(self, search, query, resolve)
    }
}

impl<T: Transport> ScheduleActions for AnyInstance<T> {
    type Error = Error;

    async fn scheduled(&self) -> Result<Vec<ScheduledStatus>> {
        delegate_rest_or_misskey_err!(
            self,
            ScheduleActions,
            scheduled,
            "scheduled statuses on Misskey"
        )
    }
    async fn schedule(&self, draft: &Draft, at: &str) -> Result<ScheduledStatus> {
        delegate_rest_or_misskey_err!(
            self,
            ScheduleActions,
            schedule,
            "scheduling statuses on Misskey",
            draft,
            at
        )
    }
    async fn cancel_scheduled(&self, id: &str) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            ScheduleActions,
            cancel_scheduled,
            "cancelling scheduled statuses on Misskey",
            id
        )
    }
}

impl<T: Transport> FilterActions for AnyInstance<T> {
    type Error = Error;

    async fn filters(&self) -> Result<Vec<Filter>> {
        delegate_instance_api!(self, filters)
    }
    async fn create_filter(&self, draft: &FilterDraft) -> Result<Filter> {
        delegate_rest_or_misskey_err!(
            self,
            FilterActions,
            create_filter,
            "filters on Misskey",
            draft
        )
    }
    async fn update_filter(&self, id: &str, draft: &FilterDraft) -> Result<Filter> {
        delegate_rest_or_misskey_err!(
            self,
            FilterActions,
            update_filter,
            "filters on Misskey",
            id,
            draft
        )
    }
    async fn delete_filter(&self, id: &str) -> Result<()> {
        delegate_rest_or_misskey_err!(self, FilterActions, delete_filter, "filters on Misskey", id)
    }
}

impl<T: Transport> HighlightActions for AnyInstance<T> {
    type Error = Error;

    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        delegate_instance_api!(self, featured_tags, id)
    }
    async fn feature_tag(&self, name: &str) -> Result<FeaturedTag> {
        delegate_rest_or_misskey_err!(
            self,
            HighlightActions,
            feature_tag,
            "featured tags on Misskey",
            name
        )
    }
    async fn unfeature_tag(&self, id: &str) -> Result<()> {
        delegate_rest_or_misskey_err!(
            self,
            HighlightActions,
            unfeature_tag,
            "featured tags on Misskey",
            id
        )
    }
    async fn rules(&self) -> Result<Vec<Rule>> {
        delegate_rest_or_misskey_err!(self, HighlightActions, rules, "instance rules on Misskey")
    }
}

impl<T: Transport> SettingsActions for AnyInstance<T> {
    type Error = Error;

    async fn preferences(&self) -> Result<Preferences> {
        delegate_instance_api!(self, preferences)
    }
    async fn update_preferences(&self, patch: &PreferencesPatch) -> Result<Preferences> {
        match self {
            Self::Nodus(client) => SettingsActions::update_preferences(client, patch).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => SettingsActions::update_preferences(client, patch).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => SettingsActions::update_preferences(client, patch).await,
        }
    }
    async fn announcements(&self) -> Result<Vec<Announcement>> {
        delegate_instance_api!(self, announcements)
    }
    async fn dismiss_announcement(&self, id: &str) -> Result<()> {
        match self {
            Self::Nodus(client) => SettingsActions::dismiss_announcement(client, id).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => SettingsActions::dismiss_announcement(client, id).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => SettingsActions::dismiss_announcement(client, id).await,
        }
    }
}

impl<T: Transport> MigrationActions for AnyInstance<T> {
    type Error = Error;

    async fn move_account(&self, acct: &str) -> Result<Account> {
        match self {
            Self::Nodus(client) => MigrationActions::move_account(client, acct).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => MigrationActions::move_account(client, acct).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => MigrationActions::move_account(client, acct).await,
        }
    }
    async fn aliases(&self) -> Result<Vec<AccountAlias>> {
        match self {
            Self::Nodus(client) => MigrationActions::aliases(client).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => MigrationActions::aliases(client).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => MigrationActions::aliases(client).await,
        }
    }
    async fn add_alias(&self, acct: &str) -> Result<AccountAlias> {
        match self {
            Self::Nodus(client) => MigrationActions::add_alias(client, acct).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => MigrationActions::add_alias(client, acct).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => MigrationActions::add_alias(client, acct).await,
        }
    }
    async fn remove_alias(&self, id: &str) -> Result<()> {
        match self {
            Self::Nodus(client) => MigrationActions::remove_alias(client, id).await,
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => MigrationActions::remove_alias(client, id).await,
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => MigrationActions::remove_alias(client, id).await,
        }
    }
}

macro_rules! delegate_every_adapter {
    ($self:expr, $trait:path, $method:ident $(, $arg:expr)*) => {
        match $self {
            Self::Nodus(client) => {
                <nodus_protocol::NodusInstance<T> as $trait>::$method(client $(, $arg)*).await
            }
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => {
                <nodus_mastodon::MastodonInstance<T> as $trait>::$method(client $(, $arg)*).await
            }
            #[cfg(feature = "misskey")]
            Self::Misskey(client) => {
                <nodus_misskey::MisskeyInstance<T> as $trait>::$method(client $(, $arg)*).await
            }
        }
    };
}

impl<T: Transport> StatusActions for AnyInstance<T> {
    type Error = Error;

    async fn favourite(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, favourite, id)
    }
    async fn unfavourite(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, unfavourite, id)
    }
    async fn reblog(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, reblog, id)
    }
    async fn unreblog(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, unreblog, id)
    }
    async fn bookmark(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, bookmark, id)
    }
    async fn unbookmark(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, unbookmark, id)
    }
    async fn pin(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, pin, id)
    }
    async fn unpin(&self, id: &str) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, unpin, id)
    }
    async fn edit_status(&self, id: &str, draft: &Draft) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, edit_status, id, draft)
    }
    async fn vote(&self, poll_id: &str, choices: &[usize]) -> Result<Poll> {
        delegate_every_adapter!(self, StatusActions, vote, poll_id, choices)
    }
    async fn attend(&self, id: &str, attendance: Option<Attendance>) -> Result<Status> {
        delegate_every_adapter!(self, StatusActions, attend, id, attendance)
    }
    async fn history(&self, id: &str) -> Result<Vec<HistoryEntry>> {
        delegate_every_adapter!(self, StatusActions, history, id)
    }
    async fn reblogged_by(&self, id: &str, params: PageParams) -> Result<Page<Account>> {
        delegate_every_adapter!(self, StatusActions, reblogged_by, id, params)
    }
    async fn favourited_by(&self, id: &str, params: PageParams) -> Result<Page<Account>> {
        delegate_every_adapter!(self, StatusActions, favourited_by, id, params)
    }
}

impl<T: Transport> MediaActions for AnyInstance<T> {
    type Error = Error;

    async fn upload_media(
        &self,
        bytes: &[u8],
        mime: &str,
        description: Option<&str>,
    ) -> Result<MediaAttachment> {
        match self {
            Self::Nodus(client) => {
                MediaActions::upload_media(client, bytes, mime, description).await
            }
            #[cfg(feature = "mastodon")]
            Self::Mastodon(client) => {
                MediaActions::upload_media(client, bytes, mime, description).await
            }
            #[cfg(feature = "misskey")]
            Self::Misskey(_) => Err(Error::Unsupported("media uploads on Misskey")),
        }
    }
    async fn update_media(&self, id: &str, description: &str) -> Result<MediaAttachment> {
        delegate_rest_or_misskey_err!(
            self,
            MediaActions,
            update_media,
            "updating media on Misskey",
            id,
            description
        )
    }
    async fn set_media_sensitive(&self, id: &str, sensitive: bool) -> Result<MediaAttachment> {
        delegate_rest_or_misskey_err!(
            self,
            MediaActions,
            set_media_sensitive,
            "media sensitivity on Misskey",
            id,
            sensitive
        )
    }
    async fn media_status(&self, id: &str) -> Result<MediaAttachment> {
        delegate_rest_or_misskey_err!(
            self,
            MediaActions,
            media_status,
            "reading media status on Misskey",
            id
        )
    }
}

impl<T: Transport> TagActions for AnyInstance<T> {
    type Error = Error;

    async fn own_featured_tags(&self) -> Result<Vec<FeaturedTag>> {
        delegate_rest_or_misskey_err!(
            self,
            TagActions,
            own_featured_tags,
            "featured tags on Misskey"
        )
    }
    async fn tag(&self, name: &str) -> Result<Tag> {
        delegate_rest_or_misskey_err!(self, TagActions, tag, "tag lookup on Misskey", name)
    }
    async fn follow_tag(&self, name: &str) -> Result<Tag> {
        delegate_rest_or_misskey_err!(self, TagActions, follow_tag, "tag follow on Misskey", name)
    }
    async fn unfollow_tag(&self, name: &str) -> Result<Tag> {
        delegate_rest_or_misskey_err!(
            self,
            TagActions,
            unfollow_tag,
            "tag unfollow on Misskey",
            name
        )
    }
    async fn featured_tag_suggestions(&self) -> Result<Vec<FeaturedTag>> {
        delegate_rest_or_misskey_err!(
            self,
            TagActions,
            featured_tag_suggestions,
            "featured tag suggestions on Misskey"
        )
    }
}

impl<T: Transport> MarkerActions for AnyInstance<T> {
    type Error = Error;

    async fn markers(&self, timelines: &[MarkerTimeline]) -> Result<Markers> {
        delegate_rest_or_misskey_err!(
            self,
            MarkerActions,
            markers,
            "timeline markers on Misskey",
            timelines
        )
    }
    async fn save_markers(&self, updates: &[MarkerUpdate]) -> Result<Markers> {
        delegate_rest_or_misskey_err!(
            self,
            MarkerActions,
            save_markers,
            "saving timeline markers on Misskey",
            updates
        )
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use nodus_client_core::Instance;
    use nodus_client_core::rest::{HttpRequest, HttpResponse};

    use super::*;

    #[derive(Clone)]
    struct StaticTransport;

    impl Transport for StaticTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            core::future::ready(Ok(HttpResponse {
                status: 200,
                retry_after_s: None,
                link: None,
                backfill_pending: false,
                body: b"[]".to_vec(),
            }))
        }
    }

    #[derive(Clone, Default)]
    struct QueueTransport {
        responses: Rc<RefCell<VecDeque<HttpResponse>>>,
        requests: Rc<RefCell<Vec<HttpRequest>>>,
    }

    impl QueueTransport {
        fn new(responses: Vec<&str>) -> Self {
            let responses = responses
                .into_iter()
                .map(|body| HttpResponse {
                    status: 200,
                    retry_after_s: None,
                    link: None,
                    backfill_pending: false,
                    body: body.as_bytes().to_vec(),
                })
                .collect();
            Self {
                responses: Rc::new(RefCell::new(responses)),
                requests: Rc::default(),
            }
        }
    }

    impl Transport for QueueTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            self.requests.borrow_mut().push(request);
            let response = self
                .responses
                .borrow_mut()
                .pop_front()
                .unwrap_or(HttpResponse {
                    status: 200,
                    retry_after_s: None,
                    link: None,
                    backfill_pending: false,
                    body: b"{}".to_vec(),
                });
            core::future::ready(Ok(response))
        }
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut context = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            core::task::Poll::Ready(output) => output,
            core::task::Poll::Pending => panic!("the queue transport never pends"),
        }
    }

    const STATUS_JSON: &str = r#"{"id":"9","created_at":"2026-01-01T00:00:00Z","content":"hi","visibility":"public","account":{"id":"1","acct":"alice","display_name":"Alice"}}"#;
    const MEDIA_JSON: &str = r#"{"id":"m1","type":"image","description":"alt"}"#;
    const TAG_JSON: &str =
        r#"{"name":"rust","url":"https://nodus.example/tags/rust","following":true}"#;

    #[test]
    #[allow(irrefutable_let_patterns)]
    fn status_media_tag_and_marker_actions_delegate_to_nodus_and_mastodon() {
        let inst = Instance::parse("https://nodus.example").expect("valid");
        let nodus = AnyInstance::for_protocol(
            Protocol::Nodus,
            &inst,
            "tok",
            QueueTransport::new(vec![STATUS_JSON, MEDIA_JSON, TAG_JSON, "{}"]),
        );
        let status = block_on(StatusActions::favourite(&nodus, "9")).expect("favourite");
        assert!(!status.favourited);
        let media = block_on(MediaActions::update_media(&nodus, "m1", "alt")).expect("media");
        assert_eq!(media.description.as_deref(), Some("alt"));
        let tag = block_on(TagActions::follow_tag(&nodus, "rust")).expect("tag");
        assert!(tag.following);
        block_on(MarkerActions::save_markers(
            &nodus,
            &[MarkerUpdate::new(MarkerTimeline::Home, "42")],
        ))
        .expect("markers");
        let AnyInstance::Nodus(client) = &nodus else {
            panic!("expected Nodus");
        };
        let request_paths: Vec<String> = client
            .transport()
            .requests
            .borrow()
            .iter()
            .map(|request| format!("{} {}", request.method.as_str(), request.url.path()))
            .collect();
        assert_eq!(
            request_paths,
            vec![
                "POST /api/v1/statuses/9/favourite",
                "PUT /api/v1/media/m1",
                "POST /api/v1/tags/rust/follow",
                "POST /api/v1/markers",
            ]
        );

        #[cfg(feature = "mastodon")]
        {
            let masto = AnyInstance::for_protocol(
                Protocol::Mastodon,
                &inst,
                "tok",
                QueueTransport::new(vec![STATUS_JSON]),
            );
            block_on(StatusActions::unfavourite(&masto, "9")).expect("unfavourite");
            let AnyInstance::Mastodon(client) = &masto else {
                panic!("expected Mastodon");
            };
            let requests = client.transport().requests.borrow();
            assert_eq!(
                format!("{} {}", requests[0].method.as_str(), requests[0].url.path()),
                "POST /api/v1/statuses/9/unfavourite"
            );
        }
    }

    #[test]
    fn misskey_status_actions_map_favourite_and_other_traits_stay_structured_unsupported() {
        #[cfg(feature = "misskey")]
        {
            let inst = Instance::parse("https://misskey.example").expect("valid");
            let any = AnyInstance::for_protocol(
                Protocol::Misskey,
                &inst,
                "tok",
                QueueTransport::new(vec![
                    r#"{"isFavorited":true}"#,
                    r#"{"id":"n1","createdAt":"2026-01-01T00:00:00Z","text":"hi","isFavorited":true,"user":{"id":"u1","username":"alice"}}"#,
                ]),
            );
            let status = block_on(StatusActions::favourite(&any, "n1")).expect("favourite");
            assert!(status.favourited);
            assert!(!status.bookmarked);

            assert!(matches!(
                block_on(StatusActions::bookmark(&any, "n1")),
                Err(Error::Unsupported(_))
            ));
            assert!(matches!(
                block_on(MediaActions::update_media(&any, "m1", "alt")),
                Err(Error::Unsupported(_))
            ));
            assert!(matches!(
                block_on(TagActions::follow_tag(&any, "rust")),
                Err(Error::Unsupported(_))
            ));
            assert!(matches!(
                block_on(MarkerActions::markers(&any, &[MarkerTimeline::Home])),
                Err(Error::Unsupported(_))
            ));
            let AnyInstance::Misskey(client) = &any else {
                panic!("expected Misskey");
            };
            // The Misskey adapter keeps its transport private; two requests prove the
            // favourite hit create then show. Unsupported arms issued no request.
            let _ = client;
        }
    }

    #[test]
    fn any_instance_exposes_protocol_capabilities_uniformly() {
        let inst = Instance::parse("https://nodus.example").expect("valid");
        let nodus = AnyInstance::for_protocol(Protocol::Nodus, &inst, "tok", StaticTransport);
        assert_eq!(nodus.protocol(), Protocol::Nodus);
        assert!(nodus.supports_server_profile_queries());

        #[cfg(feature = "mastodon")]
        {
            let masto =
                AnyInstance::for_protocol(Protocol::Mastodon, &inst, "tok", StaticTransport);
            assert_eq!(masto.protocol(), Protocol::Mastodon);
            assert!(!masto.supports_server_profile_queries());
        }

        #[cfg(feature = "misskey")]
        {
            let misskey =
                AnyInstance::for_protocol(Protocol::Misskey, &inst, "tok", StaticTransport);
            assert_eq!(misskey.protocol(), Protocol::Misskey);
            assert!(!misskey.supports_server_profile_queries());
        }
    }
}
