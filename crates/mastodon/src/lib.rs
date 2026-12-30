//! Thin Mastodon API compatibility adapter over [`nodus_protocol`].
//!
//! All HTTP/WS/SSE transports, pagination rules, error mapping, and endpoint builders
//! live once in `nodus-protocol` (`NodusInstance<T>`). This crate wraps that canonical
//! client with Mastodon-compatibility guards — stripping Nodus-only query parameters
//! before hitting plain Mastodon servers and falling back to client-side DOD
//! filter/sort projections so external SDK callers lose zero functionality.

use std::collections::{HashMap, HashSet};

use nodus_client_core::actions::{
    AccountActions, Browse, FilterActions, HighlightActions, MarkerActions, MediaActions,
    MigrationActions, ScheduleActions, Search, SettingsActions, StatusActions, TagActions,
};
use nodus_protocol::Capabilities;

pub use nodus_client_core::model::*;
pub use nodus_client_core::{
    AppRegistration, Error, Instance, InstanceApi, Result, Streaming, SyncApi, actions, api, model,
    sync_api,
};
pub use nodus_protocol::rest::{
    self, DEFAULT_RETRY_AFTER_S, HttpRequest, HttpResponse, MAX_ERROR_BODY, Method, NodusInstance,
    RestInstance, Token, Transport,
};

#[cfg(feature = "native")]
pub use nodus_protocol::native::{self, HttpInstance, NodusHttpInstance, ReqwestTransport};
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub use nodus_protocol::wasm::{self, BrowserInstance, GlooTransport, NodusBrowserInstance};

/// Thin Mastodon-dialect instance wrapper built directly on [`NodusInstance<T>`].
#[derive(Debug, Clone)]
pub struct MastodonInstance<T: Transport>(NodusInstance<T>);

/// Native `reqwest` Mastodon adapter.
#[cfg(feature = "native")]
pub type MastodonHttpInstance = MastodonInstance<ReqwestTransport>;

/// Browser `gloo-net` Mastodon adapter.
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub type MastodonBrowserInstance = MastodonInstance<GlooTransport>;

impl<T: Transport> MastodonInstance<T> {
    /// Wraps an already-constructed [`NodusInstance<T>`] with Mastodon compatibility guards.
    #[must_use]
    pub const fn from_nodus(inner: NodusInstance<T>) -> Self {
        Self(inner)
    }

    /// Builds a Mastodon adapter from an instance URL, token, and transport.
    #[must_use]
    pub fn with_transport(instance: &Instance, token: impl Into<String>, transport: T) -> Self {
        Self(NodusInstance::with_transport(instance, token, transport))
    }

    /// Borrows the underlying [`NodusInstance<T>`].
    #[must_use]
    pub const fn inner(&self) -> &NodusInstance<T> {
        &self.0
    }

    /// Consumes this wrapper and returns the underlying [`NodusInstance<T>`].
    #[must_use]
    pub fn into_inner(self) -> NodusInstance<T> {
        self.0
    }

    /// Baseline Mastodon capability set advertised by this adapter.
    #[must_use]
    pub fn capabilities() -> Capabilities {
        Capabilities::mastodon()
    }

    /// Instance base URL.
    #[must_use]
    pub const fn base(&self) -> &nodus_protocol::rest::Url {
        self.0.base()
    }

    /// Bearer token newtype (redacted in `Debug`).
    #[must_use]
    pub fn token(&self) -> &Token {
        self.0.token()
    }

    /// Underlying transport.
    #[must_use]
    pub const fn transport(&self) -> &T {
        self.0.transport()
    }
}

#[cfg(feature = "native")]
impl MastodonHttpInstance {
    /// Creates a native Mastodon adapter using [`ReqwestTransport`].
    #[must_use]
    pub fn new(instance: &Instance, token: impl Into<String>) -> Self {
        Self(NodusHttpInstance::new(instance, token))
    }
}

#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
impl MastodonBrowserInstance {
    /// Creates a browser Mastodon adapter using [`GlooTransport`].
    #[must_use]
    pub fn new(instance: &Instance, token: impl Into<String>) -> Self {
        Self(NodusBrowserInstance::new(instance, token))
    }
}

/// Strips Nodus-only `offset:` cursors so plain Mastodon servers never return HTTP 400.
fn strip_offset_cursor(params: PageParams) -> PageParams {
    PageParams {
        limit: params.limit,
        max_id: params
            .max_id
            .filter(|cursor| !cursor.starts_with("offset:")),
        since_id: params.since_id,
    }
}

/// Keeps only standard Mastodon profile-post query flags; replies/sorting fall back locally.
const fn mastodon_safe_post_query(query: ProfilePostQuery) -> ProfilePostQuery {
    let filter = match query.filter {
        ProfilePostFilter::RepliesOnly => ProfilePostFilter::All,
        other => other,
    };
    ProfilePostQuery {
        filter,
        sort: ProfilePostSort::Newest,
        pinned: query.pinned,
    }
}

impl<T: Transport> InstanceApi for MastodonInstance<T> {
    type Error = Error;

    async fn verify_credentials(&self) -> Result<Account> {
        InstanceApi::verify_credentials(&self.0).await
    }
    async fn credential_account(&self) -> Result<CredentialAccount> {
        InstanceApi::credential_account(&self.0).await
    }
    async fn timeline(&self, kind: StreamKind, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::timeline(&self.0, kind, strip_offset_cursor(params)).await
    }
    async fn tag_timeline(&self, tag: &str, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::tag_timeline(&self.0, tag, strip_offset_cursor(params)).await
    }
    async fn list_timeline(&self, list_id: &str, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::list_timeline(&self.0, list_id, strip_offset_cursor(params)).await
    }
    async fn status(&self, id: &str) -> Result<Status> {
        InstanceApi::status(&self.0, id).await
    }
    async fn status_context(&self, id: &str) -> Result<Context> {
        InstanceApi::status_context(&self.0, id).await
    }
    async fn notifications(&self, params: PageParams) -> Result<Page<Notification>> {
        InstanceApi::notifications(&self.0, strip_offset_cursor(params)).await
    }
    async fn account(&self, id: &LocalId) -> Result<Account> {
        InstanceApi::account(&self.0, id).await
    }
    async fn account_lookup(&self, acct: &str) -> Result<Account> {
        InstanceApi::account_lookup(&self.0, acct).await
    }
    async fn account_followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        InstanceApi::account_followers(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn account_following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        InstanceApi::account_following(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn account_statuses(&self, id: &LocalId, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::account_statuses(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn account_statuses_query(
        &self,
        id: &LocalId,
        query: &ProfilePostQuery,
        params: PageParams,
    ) -> Result<Page<Status>> {
        let safe_query = mastodon_safe_post_query(*query);
        let mut page = InstanceApi::account_statuses_query(
            &self.0,
            id,
            &safe_query,
            strip_offset_cursor(params),
        )
        .await?;
        if query.filter == ProfilePostFilter::RepliesOnly || query.sort != ProfilePostSort::Newest {
            page.items = query.apply_local(page.items);
        }
        Ok(page)
    }
    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        InstanceApi::featured_tags(&self.0, id).await
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::bookmarks(&self.0, strip_offset_cursor(params)).await
    }
    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        InstanceApi::favourites(&self.0, strip_offset_cursor(params)).await
    }
    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>> {
        InstanceApi::conversations(&self.0, strip_offset_cursor(params)).await
    }
    async fn lists(&self) -> Result<Vec<List>> {
        InstanceApi::lists(&self.0).await
    }
    async fn follow_requests(&self) -> Result<Vec<Account>> {
        InstanceApi::follow_requests(&self.0).await
    }
    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        InstanceApi::mutes(&self.0, strip_offset_cursor(params)).await
    }
    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        InstanceApi::blocks(&self.0, strip_offset_cursor(params)).await
    }
    async fn preferences(&self) -> Result<Preferences> {
        InstanceApi::preferences(&self.0).await
    }
    async fn filters(&self) -> Result<Vec<Filter>> {
        InstanceApi::filters(&self.0).await
    }
    async fn markers(&self, timelines: &[MarkerTimeline]) -> Result<Markers> {
        InstanceApi::markers(&self.0, timelines).await
    }
    async fn announcements(&self) -> Result<Vec<Announcement>> {
        InstanceApi::announcements(&self.0).await
    }
    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        InstanceApi::directory(&self.0, local_only, offset).await
    }
    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults> {
        InstanceApi::search(&self.0, query, resolve).await
    }
    async fn relationship(&self, id: &LocalId) -> Result<Relationship> {
        InstanceApi::relationship(&self.0, id).await
    }
    async fn follow(&self, id: &LocalId) -> Result<Relationship> {
        InstanceApi::follow(&self.0, id).await
    }
    async fn unfollow(&self, id: &LocalId) -> Result<Relationship> {
        InstanceApi::unfollow(&self.0, id).await
    }
    async fn post_status(&self, draft: &Draft) -> Result<Status> {
        InstanceApi::post_status(&self.0, draft).await
    }
    async fn delete_status(&self, id: &str) -> Result<()> {
        InstanceApi::delete_status(&self.0, id).await
    }
}

impl<T: Transport> StatusActions for MastodonInstance<T> {
    type Error = Error;

    async fn favourite(&self, id: &str) -> Result<Status> {
        StatusActions::favourite(&self.0, id).await
    }
    async fn unfavourite(&self, id: &str) -> Result<Status> {
        StatusActions::unfavourite(&self.0, id).await
    }
    async fn reblog(&self, id: &str) -> Result<Status> {
        StatusActions::reblog(&self.0, id).await
    }
    async fn unreblog(&self, id: &str) -> Result<Status> {
        StatusActions::unreblog(&self.0, id).await
    }
    async fn bookmark(&self, id: &str) -> Result<Status> {
        StatusActions::bookmark(&self.0, id).await
    }
    async fn unbookmark(&self, id: &str) -> Result<Status> {
        StatusActions::unbookmark(&self.0, id).await
    }
    async fn pin(&self, id: &str) -> Result<Status> {
        StatusActions::pin(&self.0, id).await
    }
    async fn unpin(&self, id: &str) -> Result<Status> {
        StatusActions::unpin(&self.0, id).await
    }
    async fn edit_status(&self, id: &str, draft: &Draft) -> Result<Status> {
        StatusActions::edit_status(&self.0, id, draft).await
    }
    async fn vote(&self, poll_id: &str, choices: &[usize]) -> Result<Poll> {
        StatusActions::vote(&self.0, poll_id, choices).await
    }
    async fn attend(
        &self,
        id: &str,
        attendance: Option<nodus_client_core::model::Attendance>,
    ) -> Result<Status> {
        StatusActions::attend(&self.0, id, attendance).await
    }
    async fn history(&self, id: &str) -> Result<Vec<HistoryEntry>> {
        StatusActions::history(&self.0, id).await
    }
    async fn reblogged_by(&self, id: &str, params: PageParams) -> Result<Page<Account>> {
        StatusActions::reblogged_by(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn favourited_by(&self, id: &str, params: PageParams) -> Result<Page<Account>> {
        StatusActions::favourited_by(&self.0, id, strip_offset_cursor(params)).await
    }
}

impl<T: Transport> AccountActions for MastodonInstance<T> {
    type Error = Error;

    async fn block(&self, id: &LocalId) -> Result<Relationship> {
        AccountActions::block(&self.0, id).await
    }
    async fn unblock(&self, id: &LocalId) -> Result<Relationship> {
        AccountActions::unblock(&self.0, id).await
    }
    async fn mute(&self, id: &LocalId) -> Result<Relationship> {
        AccountActions::mute(&self.0, id).await
    }
    async fn unmute(&self, id: &LocalId) -> Result<Relationship> {
        AccountActions::unmute(&self.0, id).await
    }
    async fn relationships(&self, ids: &[LocalId]) -> Result<Vec<Relationship>> {
        AccountActions::relationships(&self.0, ids).await
    }
    async fn followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        AccountActions::followers(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn followers_query(
        &self,
        id: &LocalId,
        query: &FollowListQuery,
        params: PageParams,
    ) -> Result<Page<Account>> {
        let mut page = AccountActions::followers(&self.0, id, strip_offset_cursor(params)).await?;
        if !query.is_default() {
            let local_host = self.0.base().host_str().unwrap_or_default();
            page.items =
                query.apply_local(page.items, &HashMap::new(), &HashSet::new(), local_host);
        }
        Ok(page)
    }
    async fn follow_requests(&self) -> Result<Vec<Account>> {
        AccountActions::follow_requests(&self.0).await
    }
    async fn authorize_follow_request(&self, id: &LocalId) -> Result<Relationship> {
        AccountActions::authorize_follow_request(&self.0, id).await
    }
    async fn reject_follow_request(&self, id: &LocalId) -> Result<()> {
        AccountActions::reject_follow_request(&self.0, id).await
    }
    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        AccountActions::mutes(&self.0, strip_offset_cursor(params)).await
    }
    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        AccountActions::blocks(&self.0, strip_offset_cursor(params)).await
    }
    async fn following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        AccountActions::following(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn following_query(
        &self,
        id: &LocalId,
        query: &FollowListQuery,
        params: PageParams,
    ) -> Result<Page<Account>> {
        let mut page = AccountActions::following(&self.0, id, strip_offset_cursor(params)).await?;
        if !query.is_default() {
            let local_host = self.0.base().host_str().unwrap_or_default();
            page.items =
                query.apply_local(page.items, &HashMap::new(), &HashSet::new(), local_host);
        }
        Ok(page)
    }
    async fn update_profile(&self, update: &ProfileUpdate) -> Result<Account> {
        AccountActions::update_profile(&self.0, update).await
    }
}

impl<T: Transport> MediaActions for MastodonInstance<T> {
    type Error = Error;

    async fn upload_media(
        &self,
        bytes: &[u8],
        mime: &str,
        description: Option<&str>,
    ) -> Result<MediaAttachment> {
        MediaActions::upload_media(&self.0, bytes, mime, description).await
    }
    async fn update_media(&self, id: &str, description: &str) -> Result<MediaAttachment> {
        MediaActions::update_media(&self.0, id, description).await
    }
    async fn set_media_sensitive(&self, id: &str, sensitive: bool) -> Result<MediaAttachment> {
        MediaActions::set_media_sensitive(&self.0, id, sensitive).await
    }
    async fn media_status(&self, id: &str) -> Result<MediaAttachment> {
        MediaActions::media_status(&self.0, id).await
    }
}

impl<T: Transport> Browse for MastodonInstance<T> {
    type Error = Error;

    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        Browse::favourites(&self.0, strip_offset_cursor(params)).await
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        Browse::bookmarks(&self.0, strip_offset_cursor(params)).await
    }
    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>> {
        Browse::conversations(&self.0, strip_offset_cursor(params)).await
    }
    async fn mark_conversation_read(&self, id: &str) -> Result<()> {
        Browse::mark_conversation_read(&self.0, id).await
    }
    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        Browse::directory(&self.0, local_only, offset).await
    }
    async fn suggestions(&self, limit: u16) -> Result<Vec<Suggestion>> {
        Browse::suggestions(&self.0, limit).await
    }
    async fn mute_conversation(&self, id: &str, muted: bool) -> Result<Conversation> {
        Browse::mute_conversation(&self.0, id, muted).await
    }
    async fn lists(&self) -> Result<Vec<List>> {
        Browse::lists(&self.0).await
    }
    async fn create_list(&self, title: &str) -> Result<List> {
        Browse::create_list(&self.0, title).await
    }
    async fn rename_list(&self, id: &str, title: &str) -> Result<List> {
        Browse::rename_list(&self.0, id, title).await
    }
    async fn delete_list(&self, id: &str) -> Result<()> {
        Browse::delete_list(&self.0, id).await
    }
    async fn add_to_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        Browse::add_to_list(&self.0, id, accounts).await
    }
    async fn remove_from_list(&self, id: &str, accounts: &[LocalId]) -> Result<()> {
        Browse::remove_from_list(&self.0, id, accounts).await
    }
    async fn list_accounts(&self, id: &str) -> Result<Vec<Account>> {
        Browse::list_accounts(&self.0, id).await
    }
    async fn list_timeline(&self, id: &str, params: PageParams) -> Result<Page<Status>> {
        Browse::list_timeline(&self.0, id, strip_offset_cursor(params)).await
    }
}

impl<T: Transport> Search for MastodonInstance<T> {
    type Error = Error;

    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults> {
        Search::search(&self.0, query, resolve).await
    }
}

impl<T: Transport> ScheduleActions for MastodonInstance<T> {
    type Error = Error;

    async fn scheduled(&self) -> Result<Vec<ScheduledStatus>> {
        ScheduleActions::scheduled(&self.0).await
    }
    async fn schedule(&self, draft: &Draft, at: &str) -> Result<ScheduledStatus> {
        ScheduleActions::schedule(&self.0, draft, at).await
    }
    async fn cancel_scheduled(&self, id: &str) -> Result<()> {
        ScheduleActions::cancel_scheduled(&self.0, id).await
    }
}

impl<T: Transport> FilterActions for MastodonInstance<T> {
    type Error = Error;

    async fn filters(&self) -> Result<Vec<Filter>> {
        FilterActions::filters(&self.0).await
    }
    async fn create_filter(&self, draft: &FilterDraft) -> Result<Filter> {
        FilterActions::create_filter(&self.0, draft).await
    }
    async fn update_filter(&self, id: &str, draft: &FilterDraft) -> Result<Filter> {
        FilterActions::update_filter(&self.0, id, draft).await
    }
    async fn delete_filter(&self, id: &str) -> Result<()> {
        FilterActions::delete_filter(&self.0, id).await
    }
}

impl<T: Transport> HighlightActions for MastodonInstance<T> {
    type Error = Error;

    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        HighlightActions::featured_tags(&self.0, id).await
    }
    async fn feature_tag(&self, name: &str) -> Result<FeaturedTag> {
        HighlightActions::feature_tag(&self.0, name).await
    }
    async fn unfeature_tag(&self, id: &str) -> Result<()> {
        HighlightActions::unfeature_tag(&self.0, id).await
    }
    async fn rules(&self) -> Result<Vec<Rule>> {
        HighlightActions::rules(&self.0).await
    }
}

impl<T: Transport> MarkerActions for MastodonInstance<T> {
    type Error = Error;

    async fn markers(&self, timelines: &[MarkerTimeline]) -> Result<Markers> {
        MarkerActions::markers(&self.0, timelines).await
    }
    async fn save_markers(&self, updates: &[MarkerUpdate]) -> Result<Markers> {
        MarkerActions::save_markers(&self.0, updates).await
    }
}

impl<T: Transport> MigrationActions for MastodonInstance<T> {
    type Error = Error;

    async fn move_account(&self, acct: &str) -> Result<Account> {
        MigrationActions::move_account(&self.0, acct).await
    }
    async fn aliases(&self) -> Result<Vec<AccountAlias>> {
        MigrationActions::aliases(&self.0).await
    }
    async fn add_alias(&self, acct: &str) -> Result<AccountAlias> {
        MigrationActions::add_alias(&self.0, acct).await
    }
    async fn remove_alias(&self, id: &str) -> Result<()> {
        MigrationActions::remove_alias(&self.0, id).await
    }
}

impl<T: Transport> SettingsActions for MastodonInstance<T> {
    type Error = Error;

    async fn preferences(&self) -> Result<Preferences> {
        SettingsActions::preferences(&self.0).await
    }
    async fn update_preferences(&self, patch: &PreferencesPatch) -> Result<Preferences> {
        SettingsActions::update_preferences(&self.0, patch).await
    }
    async fn announcements(&self) -> Result<Vec<Announcement>> {
        SettingsActions::announcements(&self.0).await
    }
    async fn dismiss_announcement(&self, id: &str) -> Result<()> {
        SettingsActions::dismiss_announcement(&self.0, id).await
    }
}

impl<T: Transport> TagActions for MastodonInstance<T> {
    type Error = Error;

    async fn own_featured_tags(&self) -> Result<Vec<FeaturedTag>> {
        TagActions::own_featured_tags(&self.0).await
    }
    async fn tag(&self, name: &str) -> Result<Tag> {
        TagActions::tag(&self.0, name).await
    }
    async fn follow_tag(&self, name: &str) -> Result<Tag> {
        TagActions::follow_tag(&self.0, name).await
    }
    async fn unfollow_tag(&self, name: &str) -> Result<Tag> {
        TagActions::unfollow_tag(&self.0, name).await
    }
    async fn featured_tag_suggestions(&self) -> Result<Vec<FeaturedTag>> {
        TagActions::featured_tag_suggestions(&self.0).await
    }
}

impl<T: Transport> SyncApi for MastodonInstance<T> {
    type Error = Error;

    async fn following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        InstanceApi::account_following(&self.0, id, strip_offset_cursor(params)).await
    }
    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        Browse::favourites(&self.0, strip_offset_cursor(params)).await
    }
    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>> {
        Browse::bookmarks(&self.0, strip_offset_cursor(params)).await
    }
}

#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
impl Streaming for MastodonBrowserInstance {
    type Error = Error;

    fn subscribe(&self, kind: StreamKind) -> impl core::future::Future<Output = Result<()>> {
        Streaming::subscribe(&self.0, kind)
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone, Default)]
    struct RecordingTransport {
        urls: Rc<RefCell<Vec<String>>>,
        body: &'static [u8],
    }

    impl Transport for RecordingTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            self.urls.borrow_mut().push(request.url.to_string());
            core::future::ready(Ok(HttpResponse {
                status: 200,
                retry_after_s: None,
                link: None,
                backfill_pending: false,
                body: self.body.to_vec(),
            }))
        }
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut ctx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut ctx) {
            core::task::Poll::Ready(out) => out,
            core::task::Poll::Pending => panic!("unexpected pending"),
        }
    }

    #[test]
    fn mastodon_adapter_strips_nodus_only_params_and_falls_back_locally() {
        let transport = RecordingTransport {
            urls: Rc::new(RefCell::new(Vec::new())),
            body: br#"[{"id":"1","acct":"alice","display_name":"Alice","note":"","avatar":"","header":"","bot":false,"locked":false,"followers_count":5,"following_count":2,"statuses_count":1,"fields":[],"emojis":[]},{"id":"2","acct":"bob","display_name":"Bob","note":"","avatar":"","header":"","bot":false,"locked":false,"followers_count":99,"following_count":2,"statuses_count":1,"fields":[],"emojis":[]}]"#,
        };
        let inst = Instance::parse("https://mastodon.example").expect("valid");
        let client = MastodonInstance::with_transport(&inst, "tok", transport.clone());

        let page = block_on(client.followers_query(
            &LocalId("42".to_owned()),
            &FollowListQuery {
                q: String::new(),
                filter: FollowListFilter::All,
                sort: FollowListSort::MostFollowers,
            },
            PageParams::after("offset:20", 10),
        ))
        .expect("followers");

        let url = &transport.urls.borrow()[0];
        assert!(!url.contains("offset"), "unexpected offset param in {url}");
        assert!(!url.contains("sort="), "unexpected sort param in {url}");
        assert!(!url.contains("filter="), "unexpected filter param in {url}");
        assert_eq!(page.items[0].acct, "bob");
        assert_eq!(page.items[1].acct, "alice");
    }
}
