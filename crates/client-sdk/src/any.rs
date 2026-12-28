//! Single polymorphic transport wrapping Nodus, Mastodon, and Misskey instances.
//!
//! Inspired by `matrix-rust-sdk`: callers construct one `Sdk<AnyInstance<T>, D, P, C>`
//! instead of keeping separate side-bridges per server dialect.

use nodus_client_core::actions::{
    AccountActions, Browse, FilterActions, HighlightActions, MigrationActions, ScheduleActions,
    Search, SettingsActions,
};
use nodus_client_core::api::InstanceApi;
use nodus_client_core::model::{
    Account, AccountAlias, Announcement, Context, Conversation, CredentialAccount, Draft,
    FeaturedTag, Filter, FilterDraft, FollowListQuery, List, LocalId, MarkerTimeline, Markers,
    Notification, Page, PageParams, Preferences, PreferencesPatch, ProfilePostQuery, ProfileUpdate,
    Relationship, Rule, ScheduledStatus, SearchResults, Status, StreamKind, Suggestion,
};
use nodus_client_core::rest::Transport;
use nodus_client_core::{Error, Result};

use crate::Protocol;

/// One transport handle covering Nodus, Mastodon, and Misskey servers.
#[derive(Debug, Clone)]
pub enum AnyInstance<T: Transport> {
    /// Mastodon-compatible REST server (tagged as [`Protocol::Nodus`] or [`Protocol::Mastodon`]).
    Mastodon {
        /// Whether this server advertises Nodus native extensions.
        protocol: Protocol,
        /// Underlying Mastodon REST adapter.
        client: nodus_mastodon::rest::RestInstance<T>,
    },
    /// Misskey server (JSON POST `/api/*` dialect).
    Misskey(nodus_misskey::MisskeyInstance<T>),
}

impl<T: Transport> AnyInstance<T> {
    /// Wraps a Nodus instance (full server-side filtering, sorting, and offset cursors).
    #[must_use]
    pub const fn nodus(client: nodus_mastodon::rest::RestInstance<T>) -> Self {
        Self::Mastodon {
            protocol: Protocol::Nodus,
            client,
        }
    }

    /// Wraps a plain Mastodon instance.
    #[must_use]
    pub const fn mastodon(client: nodus_mastodon::rest::RestInstance<T>) -> Self {
        Self::Mastodon {
            protocol: Protocol::Mastodon,
            client,
        }
    }

    /// Wraps a Misskey instance.
    #[must_use]
    pub const fn misskey(client: nodus_misskey::MisskeyInstance<T>) -> Self {
        Self::Misskey(client)
    }

    /// The active protocol dialect.
    #[must_use]
    pub const fn protocol(&self) -> Protocol {
        match self {
            Self::Mastodon { protocol, .. } => *protocol,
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
            Self::Mastodon { client, .. } => InstanceApi::$method(client $(, $arg)*).await,
            Self::Misskey(client) => InstanceApi::$method(client $(, $arg)*).await,
        }
    };
}

impl<T: Transport> InstanceApi for AnyInstance<T> {
    type Error = Error;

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
        match self {
            Self::Mastodon { client, .. } => AccountActions::block(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("blocking via AccountActions on Misskey")),
        }
    }
    async fn unblock(&self, id: &LocalId) -> Result<Relationship> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::unblock(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported(
                "unblocking via AccountActions on Misskey",
            )),
        }
    }
    async fn mute(&self, id: &LocalId) -> Result<Relationship> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::mute(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("muting via AccountActions on Misskey")),
        }
    }
    async fn unmute(&self, id: &LocalId) -> Result<Relationship> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::unmute(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("unmuting via AccountActions on Misskey")),
        }
    }
    async fn relationships(&self, ids: &[LocalId]) -> Result<Vec<Relationship>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::relationships(client, ids).await,
            Self::Misskey(_) => Err(Error::Unsupported("batch relationships on Misskey")),
        }
    }
    async fn followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::followers(client, id, params).await,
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
            Self::Mastodon { client, .. } => {
                AccountActions::followers_query(client, id, query, params).await
            }
            Self::Misskey(client) => InstanceApi::account_followers(client, id, params).await,
        }
    }
    async fn follow_requests(&self) -> Result<Vec<Account>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::follow_requests(client).await,
            Self::Misskey(client) => InstanceApi::follow_requests(client).await,
        }
    }
    async fn authorize_follow_request(&self, id: &LocalId) -> Result<Relationship> {
        match self {
            Self::Mastodon { client, .. } => {
                AccountActions::authorize_follow_request(client, id).await
            }
            Self::Misskey(_) => Err(Error::Unsupported("authorizing follow requests on Misskey")),
        }
    }
    async fn reject_follow_request(&self, id: &LocalId) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => {
                AccountActions::reject_follow_request(client, id).await
            }
            Self::Misskey(_) => Err(Error::Unsupported("rejecting follow requests on Misskey")),
        }
    }
    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::mutes(client, params).await,
            Self::Misskey(client) => InstanceApi::mutes(client, params).await,
        }
    }
    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::blocks(client, params).await,
            Self::Misskey(client) => InstanceApi::blocks(client, params).await,
        }
    }
    async fn following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::following(client, id, params).await,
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
            Self::Mastodon { client, .. } => {
                AccountActions::following_query(client, id, query, params).await
            }
            Self::Misskey(client) => InstanceApi::account_following(client, id, params).await,
        }
    }
    async fn update_profile(&self, update: &ProfileUpdate) -> Result<Account> {
        match self {
            Self::Mastodon { client, .. } => AccountActions::update_profile(client, update).await,
            Self::Misskey(_) => Err(Error::Unsupported("updating profile on Misskey")),
        }
    }
}

impl<T: Transport> Browse for AnyInstance<T> {
    type Error = Error;

    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        match self {
            Self::Mastodon { client, .. } => Browse::favourites(client, params).await,
            Self::Misskey(client) => InstanceApi::favourites(client, params).await,
        }
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        match self {
            Self::Mastodon { client, .. } => Browse::bookmarks(client, params).await,
            Self::Misskey(client) => InstanceApi::bookmarks(client, params).await,
        }
    }
    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>> {
        match self {
            Self::Mastodon { client, .. } => Browse::conversations(client, params).await,
            Self::Misskey(client) => InstanceApi::conversations(client, params).await,
        }
    }
    async fn mark_conversation_read(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => Browse::mark_conversation_read(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("marking conversations read on Misskey")),
        }
    }
    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        match self {
            Self::Mastodon { client, .. } => Browse::directory(client, local_only, offset).await,
            Self::Misskey(client) => InstanceApi::directory(client, local_only, offset).await,
        }
    }
    async fn suggestions(&self, limit: u16) -> Result<Vec<Suggestion>> {
        match self {
            Self::Mastodon { client, .. } => Browse::suggestions(client, limit).await,
            Self::Misskey(_) => Err(Error::Unsupported("suggestions on Misskey")),
        }
    }
    async fn mute_conversation(&self, id: &str, muted: bool) -> Result<Conversation> {
        match self {
            Self::Mastodon { client, .. } => Browse::mute_conversation(client, id, muted).await,
            Self::Misskey(_) => Err(Error::Unsupported("muting conversations on Misskey")),
        }
    }
    async fn lists(&self) -> Result<Vec<List>> {
        match self {
            Self::Mastodon { client, .. } => Browse::lists(client).await,
            Self::Misskey(client) => InstanceApi::lists(client).await,
        }
    }
    async fn create_list(&self, title: &str) -> Result<List> {
        match self {
            Self::Mastodon { client, .. } => Browse::create_list(client, title).await,
            Self::Misskey(_) => Err(Error::Unsupported("creating lists on Misskey")),
        }
    }
    async fn rename_list(&self, id: &str, title: &str) -> Result<List> {
        match self {
            Self::Mastodon { client, .. } => Browse::rename_list(client, id, title).await,
            Self::Misskey(_) => Err(Error::Unsupported("renaming lists on Misskey")),
        }
    }
    async fn delete_list(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => Browse::delete_list(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("deleting lists on Misskey")),
        }
    }
    async fn add_to_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => Browse::add_to_list(client, id, accounts).await,
            Self::Misskey(_) => Err(Error::Unsupported("editing lists on Misskey")),
        }
    }
    async fn remove_from_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => Browse::remove_from_list(client, id, accounts).await,
            Self::Misskey(_) => Err(Error::Unsupported("editing lists on Misskey")),
        }
    }
    async fn list_accounts(&self, id: &str) -> Result<Vec<Account>> {
        match self {
            Self::Mastodon { client, .. } => Browse::list_accounts(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("list members on Misskey")),
        }
    }
    async fn list_timeline(&self, id: &str, params: PageParams) -> Result<Page<Status>> {
        match self {
            Self::Mastodon { client, .. } => Browse::list_timeline(client, id, params).await,
            Self::Misskey(client) => InstanceApi::list_timeline(client, id, params).await,
        }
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
        match self {
            Self::Mastodon { client, .. } => ScheduleActions::scheduled(client).await,
            Self::Misskey(_) => Err(Error::Unsupported("scheduled statuses on Misskey")),
        }
    }
    async fn schedule(&self, draft: &Draft, at: &str) -> Result<ScheduledStatus> {
        match self {
            Self::Mastodon { client, .. } => ScheduleActions::schedule(client, draft, at).await,
            Self::Misskey(_) => Err(Error::Unsupported("scheduling statuses on Misskey")),
        }
    }
    async fn cancel_scheduled(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => ScheduleActions::cancel_scheduled(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported(
                "cancelling scheduled statuses on Misskey",
            )),
        }
    }
}

impl<T: Transport> FilterActions for AnyInstance<T> {
    type Error = Error;

    async fn filters(&self) -> Result<Vec<Filter>> {
        delegate_instance_api!(self, filters)
    }
    async fn create_filter(&self, draft: &FilterDraft) -> Result<Filter> {
        match self {
            Self::Mastodon { client, .. } => FilterActions::create_filter(client, draft).await,
            Self::Misskey(_) => Err(Error::Unsupported("filters on Misskey")),
        }
    }
    async fn update_filter(&self, id: &str, draft: &FilterDraft) -> Result<Filter> {
        match self {
            Self::Mastodon { client, .. } => FilterActions::update_filter(client, id, draft).await,
            Self::Misskey(_) => Err(Error::Unsupported("filters on Misskey")),
        }
    }
    async fn delete_filter(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => FilterActions::delete_filter(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("filters on Misskey")),
        }
    }
}

impl<T: Transport> HighlightActions for AnyInstance<T> {
    type Error = Error;

    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        delegate_instance_api!(self, featured_tags, id)
    }
    async fn feature_tag(&self, name: &str) -> Result<FeaturedTag> {
        match self {
            Self::Mastodon { client, .. } => HighlightActions::feature_tag(client, name).await,
            Self::Misskey(_) => Err(Error::Unsupported("featured tags on Misskey")),
        }
    }
    async fn unfeature_tag(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => HighlightActions::unfeature_tag(client, id).await,
            Self::Misskey(_) => Err(Error::Unsupported("featured tags on Misskey")),
        }
    }
    async fn rules(&self) -> Result<Vec<Rule>> {
        match self {
            Self::Mastodon { client, .. } => HighlightActions::rules(client).await,
            Self::Misskey(_) => Err(Error::Unsupported("instance rules on Misskey")),
        }
    }
}

impl<T: Transport> SettingsActions for AnyInstance<T> {
    type Error = Error;

    async fn preferences(&self) -> Result<Preferences> {
        delegate_instance_api!(self, preferences)
    }
    async fn update_preferences(&self, patch: &PreferencesPatch) -> Result<Preferences> {
        match self {
            Self::Mastodon { client, .. } => {
                SettingsActions::update_preferences(client, patch).await
            }
            Self::Misskey(client) => SettingsActions::update_preferences(client, patch).await,
        }
    }
    async fn announcements(&self) -> Result<Vec<Announcement>> {
        delegate_instance_api!(self, announcements)
    }
    async fn dismiss_announcement(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => {
                SettingsActions::dismiss_announcement(client, id).await
            }
            Self::Misskey(client) => SettingsActions::dismiss_announcement(client, id).await,
        }
    }
}

impl<T: Transport> MigrationActions for AnyInstance<T> {
    type Error = Error;

    async fn move_account(&self, acct: &str) -> Result<Account> {
        match self {
            Self::Mastodon { client, .. } => MigrationActions::move_account(client, acct).await,
            Self::Misskey(client) => MigrationActions::move_account(client, acct).await,
        }
    }
    async fn aliases(&self) -> Result<Vec<AccountAlias>> {
        match self {
            Self::Mastodon { client, .. } => MigrationActions::aliases(client).await,
            Self::Misskey(client) => MigrationActions::aliases(client).await,
        }
    }
    async fn add_alias(&self, acct: &str) -> Result<AccountAlias> {
        match self {
            Self::Mastodon { client, .. } => MigrationActions::add_alias(client, acct).await,
            Self::Misskey(client) => MigrationActions::add_alias(client, acct).await,
        }
    }
    async fn remove_alias(&self, id: &str) -> Result<()> {
        match self {
            Self::Mastodon { client, .. } => MigrationActions::remove_alias(client, id).await,
            Self::Misskey(client) => MigrationActions::remove_alias(client, id).await,
        }
    }
}

#[cfg(test)]
mod tests {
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
                body: b"[]".to_vec(),
            }))
        }
    }

    #[test]
    fn any_instance_exposes_protocol_capabilities_uniformly() {
        let inst = Instance::parse("https://nodus.example").expect("valid");
        let nodus = AnyInstance::nodus(nodus_mastodon::rest::RestInstance::with_transport(
            &inst,
            "tok",
            StaticTransport,
        ));
        assert_eq!(nodus.protocol(), Protocol::Nodus);
        assert!(nodus.supports_server_profile_queries());

        let masto = AnyInstance::mastodon(nodus_mastodon::rest::RestInstance::with_transport(
            &inst,
            "tok",
            StaticTransport,
        ));
        assert_eq!(masto.protocol(), Protocol::Mastodon);
        assert!(!masto.supports_server_profile_queries());

        let misskey = AnyInstance::misskey(nodus_misskey::MisskeyInstance::with_transport(
            &inst,
            "tok",
            StaticTransport,
        ));
        assert_eq!(misskey.protocol(), Protocol::Misskey);
        assert!(!misskey.supports_server_profile_queries());
    }
}
