//! Misskey's API, mapped onto the same [`InstanceApi`] the Mastodon crate implements.
//!
//! Misskey is not a Mastodon dialect: every call is a JSON POST, ids are opaque
//! strings, visibility has five values, and notes carry MFM rather than HTML. The
//! mapping lives here so the SDK state machine and the views never branch on the
//! server software.

#![allow(
    clippy::needless_pass_by_value,
    clippy::unnecessary_wraps,
    clippy::format_push_string,
    clippy::cast_possible_truncation,
    clippy::unused_self,
    reason = "Misskey wire values are consumed by the mapper, and the port signatures are the Mastodon ones"
)]

pub mod convert;
mod migration;
pub mod note_actions;

use core::fmt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nodus_client_core::model::{
    Account, Announcement, Context, Conversation, CredentialAccount, Draft, FeaturedTag, Filter,
    List, LocalId, MarkerTimeline, Markers, Notification, Page, PageParams, Preferences,
    PreferencesPatch, Relationship, SearchResults, Status, StreamKind, Tag,
};
use nodus_client_core::{Error, Instance, Result};
use nodus_protocol::Capabilities;
use nodus_protocol::rest::{
    DEFAULT_RETRY_AFTER_S, HttpRequest, HttpResponse, MAX_ERROR_BODY, Method, Token, Transport,
};
use serde_json::{Value, json};
use url::Url;

pub use convert::note_html;
pub use note_actions::Reactions;

/// One Misskey instance, one token, one transport (built on [`nodus_protocol::rest`]).
pub struct MisskeyInstance<T: Transport> {
    base: Url,
    token: Token,
    transport: T,
    /// Successful creates keyed by draft idempotency key, shared across clones.
    ///
    /// Misskey has no server-side idempotency endpoint; remembering the note a
    /// key already created stops a retry of the same queued draft from posting twice.
    idempotent_posts: Arc<Mutex<HashMap<String, Status>>>,
}

/// Native `reqwest` Misskey adapter.
#[cfg(feature = "native")]
pub type MisskeyHttpInstance = MisskeyInstance<nodus_protocol::ReqwestTransport>;

/// Browser `gloo-net` Misskey adapter.
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub type MisskeyBrowserInstance = MisskeyInstance<nodus_protocol::GlooTransport>;

impl<T: Transport> fmt::Debug for MisskeyInstance<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MisskeyInstance")
            .field("base", &self.base.as_str())
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl<T: Transport> Clone for MisskeyInstance<T> {
    fn clone(&self) -> Self {
        Self {
            base: self.base.clone(),
            token: self.token.clone(),
            transport: self.transport.clone(),
            idempotent_posts: Arc::clone(&self.idempotent_posts),
        }
    }
}

impl<T: Transport> MisskeyInstance<T> {
    /// Build from an already-parsed instance and a transport.
    #[must_use]
    pub fn with_transport(instance: &Instance, token: impl Into<String>, transport: T) -> Self {
        Self {
            base: instance.base.clone(),
            token: Token::from(token.into()),
            transport,
            idempotent_posts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Baseline Misskey capability set advertised by this adapter.
    #[must_use]
    pub fn capabilities() -> Capabilities {
        Capabilities::misskey()
    }

    /// The instance this client talks to.
    #[must_use]
    pub const fn base(&self) -> &Url {
        &self.base
    }

    /// POST one JSON call with the token in the body's `i` field.
    ///
    /// Misskey has no GET endpoints, and it rejects a request that carries both a
    /// bearer header and `i`, so the header alone authenticates nothing.
    ///
    /// Returns the raw response so migration calls can inspect the error code before
    /// ordinary status mapping; every other call goes through [`Self::call`].
    async fn post(&self, path: &str, body: Value) -> Result<HttpResponse> {
        self.post_with_headers(path, body, Vec::new()).await
    }

    async fn post_with_headers(
        &self,
        path: &str,
        mut body: Value,
        extra_headers: Vec<(String, String)>,
    ) -> Result<HttpResponse> {
        let token = self.token.expose();
        if !token.is_empty() {
            if let Value::Object(ref mut fields) = body {
                fields.insert("i".to_owned(), Value::String(token.to_owned()));
            }
        }
        let url = self.url(path)?;
        let mut headers = vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            (
                nodus_protocol::CONTRACT_HEADER.to_owned(),
                nodus_shared::CONTRACT_VERSION.to_owned(),
            ),
            (
                nodus_protocol::INSTANCE_HEADER.to_owned(),
                self.base.host_str().unwrap_or_default().to_owned(),
            ),
        ];
        headers.extend(extra_headers);
        let request = HttpRequest {
            method: Method::Post,
            url,
            headers,
            body: Some(body.to_string().into_bytes()),
        };
        self.transport.send(request).await
    }

    async fn call(&self, path: &str, body: Value) -> Result<Value> {
        let response = self.post(path, body).await?;
        self.finish(response)
    }

    fn idempotent_posts(&self) -> std::sync::MutexGuard<'_, HashMap<String, Status>> {
        self.idempotent_posts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn cached_idempotent_post(&self, key: &str) -> Option<Status> {
        self.idempotent_posts().get(key).cloned()
    }

    fn remember_idempotent_post(&self, key: &str, status: &Status) {
        self.idempotent_posts()
            .insert(key.to_owned(), status.clone());
    }

    fn finish(&self, response: HttpResponse) -> Result<Value> {
        match response.status {
            // The mutating verbs — delete a note, favourite, react, follow — answer with
            // 204 No Content and a 0-byte body, so an empty success is still a success;
            // only a body that is present and not JSON is a decode error.
            200..=299 if response.status == 204 || response.body.is_empty() => Ok(Value::Null),
            200..=299 => serde_json::from_slice(&response.body)
                .map_err(|error| Error::Decode(error.to_string())),
            401 | 403 => Err(Error::Unauthorized),
            429 => Err(Error::RateLimited {
                retry_after_s: response.retry_after_s.unwrap_or(DEFAULT_RETRY_AFTER_S),
            }),
            status => {
                let body = String::from_utf8_lossy(&response.body);
                let message = serde_json::from_slice::<Value>(&response.body)
                    .ok()
                    .and_then(|value| {
                        value
                            .pointer("/error/message")
                            .or_else(|| value.get("message"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| body.chars().take(MAX_ERROR_BODY).collect());
                Err(Error::Status { status, message })
            }
        }
    }

    fn url(&self, path: &str) -> Result<Url> {
        let joined = format!("{}{path}", self.base.as_str().trim_end_matches('/'));
        Url::parse(&joined).map_err(|error| Error::Transport(format!("{joined}: {error}")))
    }

    fn body(params: &PageParams) -> Value {
        let mut body = serde_json::Map::new();
        if let Some(limit) = params.limit {
            body.insert("limit".to_owned(), json!(limit));
        }
        if let Some(until) = &params.max_id {
            body.insert("untilId".to_owned(), json!(until));
        }
        if let Some(since) = &params.since_id {
            body.insert("sinceId".to_owned(), json!(since));
        }
        Value::Object(body)
    }

    async fn page<U>(
        &self,
        path: &str,
        params: &PageParams,
        map: impl Fn(Value) -> Option<U>,
    ) -> Result<Page<U>> {
        self.page_with_body(path, Self::body(params), params, map)
            .await
    }

    async fn page_with_body<U>(
        &self,
        path: &str,
        body: Value,
        params: &PageParams,
        map: impl Fn(Value) -> Option<U>,
    ) -> Result<Page<U>> {
        let value = self.call(path, body).await?;
        let array = value.as_array().cloned().unwrap_or_default();
        let next = items_next(&array, params);
        let items: Vec<U> = array.into_iter().filter_map(map).collect();
        Ok(Page::new(items).with_next(next))
    }

    async fn relation(&self, id: &LocalId) -> Result<Relationship> {
        let value = self
            .call("/api/users/relation", json!({ "userId": id.0 }))
            .await?;
        convert::relationship(&value, id)
            .ok_or_else(|| Error::Decode("a relation without the other account".to_owned()))
    }

    async fn resolve_search_handle(
        &self,
        user: &str,
        host: &str,
        limit: usize,
        accounts: &mut Vec<Account>,
    ) -> bool {
        let is_local = self
            .base
            .host_str()
            .is_some_and(|own| own.eq_ignore_ascii_case(host));
        let remote_host = if is_local {
            Value::Null
        } else {
            Value::String(host.to_owned())
        };
        let mut resolved = false;
        if let Ok(value) = self
            .call(
                "/api/users/show",
                json!({ "username": user, "host": remote_host }),
            )
            .await
        {
            if let Some(account) = convert::account(&value) {
                prepend_unique_account(accounts, account);
                resolved = true;
            }
        }
        if let Ok(value) = self
            .call(
                "/api/users/search-by-username-and-host",
                json!({ "username": user, "host": remote_host, "limit": limit }),
            )
            .await
        {
            if let Some(items) = value.as_array() {
                for candidate in items.iter().filter_map(convert::account) {
                    if !accounts.iter().any(|existing| existing.id == candidate.id) {
                        accounts.push(candidate);
                        resolved = true;
                    }
                }
            }
        }
        resolved
    }

    async fn resolve_search_uri(
        &self,
        uri: &str,
        accounts: &mut Vec<Account>,
        statuses: &mut Vec<Status>,
    ) -> bool {
        let Ok(value) = self.call("/api/ap/show", json!({ "uri": uri })).await else {
            return false;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("User") => {
                if let Some(account) = value.get("object").and_then(convert::account) {
                    prepend_unique_account(accounts, account);
                    return true;
                }
            }
            Some("Note") => {
                if let Some(status) = value.get("object").cloned().and_then(convert::status) {
                    prepend_unique_status(statuses, status);
                    return true;
                }
            }
            _ => {}
        }
        false
    }
}

/// Parse a Misskey handle or profile URL into `(username, host)`.
///
/// Accepts `@user@host`, `user@host`, `acct:user@host` (case-insensitive `acct:`),
/// and `https://{host}/@{user}` (optional trailing `/`, no query, fragment, or
/// extra path segments). `host` is lowercased and must contain `.`; `user` must
/// be non-empty with no whitespace or slashes.
fn parse_misskey_handle(query: &str) -> Option<(String, String)> {
    let trimmed = query.trim();
    if trimmed.contains("://") {
        let url = Url::parse(trimmed).ok()?;
        if !matches!(url.scheme(), "https" | "http")
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let path = url.path();
        let path = path.strip_suffix('/').unwrap_or(path);
        let user = path.strip_prefix("/@")?;
        if user.is_empty() || user.contains('/') || user.chars().any(char::is_whitespace) {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        if !host.contains('.') || host.chars().any(char::is_whitespace) {
            return None;
        }
        return Some((user.to_owned(), host));
    }

    let without_scheme = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("acct:"))
    {
        &trimmed[5..]
    } else {
        trimmed
    };
    let without_at = without_scheme.strip_prefix('@').unwrap_or(without_scheme);
    let (user, host) = without_at.split_once('@')?;
    if user.is_empty() || user.contains('/') || user.chars().any(char::is_whitespace) {
        return None;
    }
    let host = host.to_ascii_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || host.contains('@')
        || host.contains('/')
        || host.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some((user.to_owned(), host))
}

fn prepend_unique_account(accounts: &mut Vec<Account>, account: Account) {
    accounts.retain(|existing| existing.id != account.id);
    accounts.insert(0, account);
}

fn prepend_unique_status(statuses: &mut Vec<Status>, status: Status) {
    statuses.retain(|existing| existing.id != status.id);
    statuses.insert(0, status);
}

fn items_next(items: &[Value], params: &PageParams) -> Option<String> {
    let full = params
        .limit
        .is_none_or(|limit| items.len() >= usize::from(limit));
    if !full {
        return None;
    }
    items
        .last()
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

impl<T: Transport> nodus_client_core::InstanceApi for MisskeyInstance<T> {
    type Error = Error;

    async fn verify_credentials(&self) -> Result<Account> {
        let value = self.call("/api/i", json!({})).await?;
        convert::account(&value).ok_or_else(|| Error::Decode("i is not an account".to_owned()))
    }

    async fn credential_account(&self) -> Result<CredentialAccount> {
        let value = self.call("/api/i", json!({})).await?;
        let account = convert::account(&value)
            .ok_or_else(|| Error::Decode("i is not an account".to_owned()))?;
        Ok(CredentialAccount {
            account,
            source: convert::source(&value),
        })
    }

    async fn timeline(&self, kind: StreamKind, params: PageParams) -> Result<Page<Status>> {
        let path = match kind {
            StreamKind::User => "/api/notes/timeline",
            StreamKind::Local => "/api/notes/local-timeline",
            StreamKind::Federated => "/api/notes/global-timeline",
        };
        self.page(path, &params, convert::status).await
    }

    async fn tag_timeline(&self, tag: &str, params: PageParams) -> Result<Page<Status>> {
        let mut body = Self::body(&params);
        body["tag"] = json!(tag);
        self.page_with_body("/api/notes/search-by-tag", body, &params, convert::status)
            .await
    }

    async fn list_timeline(&self, list_id: &str, params: PageParams) -> Result<Page<Status>> {
        let mut body = Self::body(&params);
        body["listId"] = json!(list_id);
        self.page_with_body(
            "/api/notes/user-list-timeline",
            body,
            &params,
            convert::status,
        )
        .await
    }

    async fn status(&self, id: &str) -> Result<Status> {
        let value = self
            .call("/api/notes/show", json!({ "noteId": id }))
            .await?;
        convert::status(value).ok_or_else(|| Error::Decode("note is not a status".to_owned()))
    }

    async fn status_context(&self, id: &str) -> Result<Context> {
        let conversation = self
            .call(
                "/api/notes/conversation",
                json!({ "noteId": id, "limit": 40 }),
            )
            .await?;
        let children = self
            .call("/api/notes/children", json!({ "noteId": id, "limit": 40 }))
            .await?;
        let mut ancestors: Vec<Status> = conversation
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(convert::status)
            .collect();
        // `/api/notes/conversation` answers newest first; `Context::ancestors` is
        // oldest first, matching Mastodon's context endpoint.
        ancestors.reverse();
        Ok(Context {
            ancestors,
            descendants: children
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(convert::status)
                .collect(),
        })
    }

    async fn notifications(&self, params: PageParams) -> Result<Page<Notification>> {
        self.page("/api/i/notifications", &params, convert::notification)
            .await
    }

    async fn account(&self, id: &LocalId) -> Result<Account> {
        let value = self
            .call("/api/users/show", json!({ "userId": id.0 }))
            .await?;
        convert::account(&value).ok_or_else(|| Error::Decode("user is not an account".to_owned()))
    }

    async fn account_lookup(&self, acct: &str) -> Result<Account> {
        let acct = acct.strip_prefix('@').unwrap_or(acct);
        let (username, host) = acct
            .split_once('@')
            .map_or((acct, None), |(user, host)| (user, Some(host)));
        let mut body = json!({ "username": username });
        if let Some(host) = host {
            body["host"] = json!(host);
        }
        let value = self.call("/api/users/show", body).await?;
        convert::account(&value).ok_or_else(|| Error::Decode("user is not an account".to_owned()))
    }

    async fn account_followers(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        let mut body = Self::body(&params);
        body["userId"] = json!(id.0);
        self.page_with_body("/api/users/followers", body, &params, |value| {
            convert::account(value.get("follower").unwrap_or(&value))
        })
        .await
    }

    async fn account_following(&self, id: &LocalId, params: PageParams) -> Result<Page<Account>> {
        let mut body = Self::body(&params);
        body["userId"] = json!(id.0);
        self.page_with_body("/api/users/following", body, &params, |value| {
            convert::account(value.get("followee").unwrap_or(&value))
        })
        .await
    }

    async fn account_statuses(&self, id: &LocalId, params: PageParams) -> Result<Page<Status>> {
        let mut body = Self::body(&params);
        body["userId"] = json!(id.0);
        self.page_with_body("/api/users/notes", body, &params, convert::status)
            .await
    }

    async fn account_statuses_query(
        &self,
        id: &LocalId,
        query: &nodus_client_core::model::ProfilePostQuery,
        params: PageParams,
    ) -> Result<Page<Status>> {
        use nodus_client_core::model::ProfilePostFilter;
        let mut body = Self::body(&params);
        body["userId"] = json!(id.0);
        match query.filter {
            ProfilePostFilter::All => {}
            ProfilePostFilter::MediaOnly => {
                body["withFiles"] = json!(true);
            }
            ProfilePostFilter::PostsOnly => {
                body["withReplies"] = json!(false);
                body["withRenotes"] = json!(false);
            }
            ProfilePostFilter::NoBoosts => {
                body["withRenotes"] = json!(false);
            }
            ProfilePostFilter::RepliesOnly => {
                body["withReplies"] = json!(true);
            }
        }
        let page = self
            .page_with_body("/api/users/notes", body, &params, convert::status)
            .await?;
        Ok(Page::new(query.apply_local(page.items)).with_next(page.next_max_id))
    }

    fn featured_tags(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Vec<FeaturedTag>>> {
        // Misskey pins notes to a profile; it has no notion of a featured hashtag.
        core::future::ready(Err(Error::Unsupported("the featured tags endpoint")))
    }

    fn bookmarks(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>>> {
        // Misskey keeps favourites only: /api/i/favorites is the whole collection,
        // and there is no second list to keep notes in.
        core::future::ready(Err(Error::Unsupported("the bookmarks endpoint")))
    }

    async fn favourites(&self, params: PageParams) -> Result<Page<Status>> {
        self.page("/api/i/favorites", &params, |favorite| {
            let note = favorite.get("note").cloned();
            convert::status(note.unwrap_or(favorite))
        })
        .await
    }

    fn conversations(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Conversation>>> {
        // Misskey v13 renamed `messaging/*` to `chat/*`, so `POST /api/chat/history`
        // is the server's 1:1 direct-message history (nodus-web#9). It answers flat
        // chat messages keyed by `fromUserId`/`toUserId`, not the `accounts` plus
        // `last_status` shape `Conversation` needs, and this adapter does not map
        // them yet: the baseline reports the route as served, and the web surface
        // treats the unmapped read as unsupported until the mapping lands.
        core::future::ready(Err(Error::Unsupported("the conversations endpoint")))
    }

    async fn lists(&self) -> Result<Vec<List>> {
        let value = self.call("/api/users/lists/list", json!({})).await?;
        Ok(value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|list| {
                Some(List {
                    id: list.get("id")?.as_str()?.to_owned(),
                    title: list.get("name")?.as_str()?.to_owned(),
                    replies_policy: String::new(),
                    exclusive: None,
                })
            })
            .collect())
    }

    async fn follow_requests(&self) -> Result<Vec<Account>> {
        let value = self.call("/api/following/requests/list", json!({})).await?;
        Ok(value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|request| convert::account(request.get("follower")?))
            .collect())
    }

    async fn mutes(&self, params: PageParams) -> Result<Page<Account>> {
        self.page("/api/mute/list", &params, |value| {
            convert::account(value.get("mutee").unwrap_or(&value))
        })
        .await
    }

    async fn blocks(&self, params: PageParams) -> Result<Page<Account>> {
        self.page("/api/blocking/list", &params, |value| {
            convert::account(value.get("blockee").unwrap_or(&value))
        })
        .await
    }

    fn preferences(&self) -> impl core::future::Future<Output = Result<Preferences>> {
        // Client settings live in i/registry, which is per-app storage, not a
        // posting-defaults endpoint the server applies.
        core::future::ready(Err(Error::Unsupported("reading preferences")))
    }

    fn filters(&self) -> impl core::future::Future<Output = Result<Vec<Filter>>> {
        // Word mutes live in i/registry on the client; the server filters nothing.
        core::future::ready(Err(Error::Unsupported("server-side filters")))
    }

    fn markers(
        &self,
        _timelines: &[MarkerTimeline],
    ) -> impl core::future::Future<Output = Result<Markers>> {
        core::future::ready(Err(Error::Unsupported("reading markers")))
    }

    async fn announcements(&self) -> Result<Vec<Announcement>> {
        let value = self.call("/api/announcements", json!({})).await?;
        Ok(value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|announcement| {
                let title = announcement.get("title").and_then(Value::as_str);
                let text = announcement.get("text").and_then(Value::as_str);
                let content = match (title, text) {
                    (Some(title), Some(text)) => format!("{title}\n\n{text}"),
                    (Some(title), None) => title.to_owned(),
                    (None, Some(text)) => text.to_owned(),
                    (None, None) => return None,
                };
                Some(Announcement {
                    id: announcement.get("id")?.as_str()?.to_owned(),
                    content,
                    published: true,
                    all_day: false,
                    published_at: announcement
                        .get("createdAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    starts_at: None,
                    ends_at: None,
                    read: announcement.get("isRead").and_then(Value::as_bool),
                })
            })
            .collect())
    }

    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>> {
        let value = self
            .call(
                "/api/users",
                json!({
                    "limit": 40,
                    "offset": offset,
                    "origin": if local_only { "local" } else { "combined" },
                    "sort": "+follower",
                }),
            )
            .await?;
        Ok(value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|user| convert::account(&user))
            .collect())
    }

    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults> {
        // Misskey splits what Mastodon returns in one object across three endpoints.
        // Its text searches do not resolve handles or remote ActivityPub objects, so
        // handle queries and `resolve` URL lookups supplement them best-effort.
        let limit = 20;
        let handle = parse_misskey_handle(query);
        let notes_res = self
            .call(
                "/api/notes/search",
                json!({ "query": query, "limit": limit }),
            )
            .await;
        let notes = if handle.is_some() {
            notes_res.ok()
        } else {
            Some(notes_res?)
        };
        let users_res = self
            .call(
                "/api/users/search",
                json!({ "query": query, "limit": limit }),
            )
            .await;
        let users_res = match users_res {
            Ok(value) => Ok(Some(value)),
            Err(err) if handle.is_some() => Err(err),
            Err(err) => return Err(err),
        };
        let hashtags_res = self
            .call(
                "/api/hashtags/search",
                json!({ "query": query, "limit": limit }),
            )
            .await;
        let hashtags = if handle.is_some() {
            hashtags_res.ok()
        } else {
            Some(hashtags_res?)
        };

        let mut accounts: Vec<Account> = users_res
            .as_ref()
            .ok()
            .and_then(|value| value.as_ref())
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(convert::account)
            .collect();
        let mut statuses: Vec<Status> = notes
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(convert::status)
            .collect();
        let hashtags: Vec<Tag> = hashtags
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|tag| {
                let name = match tag {
                    Value::String(name) => name,
                    tag => tag.get("tag")?.as_str()?.to_owned(),
                };
                Some(Tag {
                    id: None,
                    name: name.trim_start_matches('#').to_owned(),
                    url: String::new(),
                    history: Vec::new(),
                    following: false,
                    statuses_count: None,
                    following_count: None,
                })
            })
            .collect();

        let mut handle_resolved = false;
        if let Some((user, host)) = handle {
            handle_resolved = self
                .resolve_search_handle(&user, &host, limit, &mut accounts)
                .await;
        }

        let trimmed = query.trim();
        if resolve && !handle_resolved && trimmed.contains("://") {
            handle_resolved = self
                .resolve_search_uri(trimmed, &mut accounts, &mut statuses)
                .await;
        }

        if !handle_resolved {
            users_res?;
        }

        Ok(SearchResults {
            accounts,
            statuses,
            hashtags,
        })
    }

    async fn relationship(&self, id: &LocalId) -> Result<Relationship> {
        self.relation(id).await
    }

    async fn follow(&self, id: &LocalId) -> Result<Relationship> {
        self.call("/api/following/create", json!({ "userId": id.0 }))
            .await?;
        self.relation(id).await
    }

    async fn unfollow(&self, id: &LocalId) -> Result<Relationship> {
        self.call("/api/following/delete", json!({ "userId": id.0 }))
            .await?;
        self.relation(id).await
    }

    async fn post_status(&self, draft: &Draft) -> Result<Status> {
        let idempotency_key = draft
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty());
        if let Some(key) = idempotency_key
            && let Some(status) = self.cached_idempotent_post(key)
        {
            return Ok(status);
        }
        let mut body = json!({
            "text": draft.text,
            "cw": if draft.spoiler_text.is_empty() { Value::Null } else { json!(draft.spoiler_text) },
            "visibility": convert::visibility_out(draft.visibility),
        });
        if let Some(reply) = &draft.in_reply_to_id {
            body["replyId"] = json!(reply);
        }
        if !draft.media_ids.is_empty() {
            body["fileIds"] = json!(draft.media_ids);
        }
        if let Some(poll) = &draft.poll {
            body["poll"] = json!({
                "choices": poll.options,
                "multiple": poll.multiple,
                "expiredAfter": u64::from(poll.expires_in) * 1000,
            });
        }
        let extra_headers = idempotency_key
            .map(|key| vec![("Idempotency-Key".to_owned(), key.to_owned())])
            .unwrap_or_default();
        let response = self
            .post_with_headers("/api/notes/create", body, extra_headers)
            .await?;
        let value = self.finish(response)?;
        let note = value.get("createdNote").cloned().unwrap_or(value);
        let status = convert::status(note)
            .ok_or_else(|| Error::Decode("created note is not a status".to_owned()))?;
        if let Some(key) = idempotency_key {
            self.remember_idempotent_post(key, &status);
        }
        Ok(status)
    }

    async fn delete_status(&self, id: &str) -> Result<()> {
        self.call("/api/notes/delete", json!({ "noteId": id }))
            .await
            .map(|_| ())
    }
}

impl<T: Transport> nodus_client_core::actions::SettingsActions for MisskeyInstance<T> {
    type Error = Error;

    async fn preferences(&self) -> Result<Preferences> {
        <Self as nodus_client_core::InstanceApi>::preferences(self).await
    }

    fn update_preferences(
        &self,
        _patch: &PreferencesPatch,
    ) -> impl core::future::Future<Output = Result<Preferences>> {
        // `i/registry` is per-app client storage, not a server-side set of posting
        // defaults, so there is no endpoint to write to.
        core::future::ready(Err(Error::Unsupported(
            "writing preferences: Misskey keeps per-account settings in client-side i/registry storage, with no server-side preferences endpoint",
        )))
    }

    async fn announcements(&self) -> Result<Vec<Announcement>> {
        <Self as nodus_client_core::InstanceApi>::announcements(self).await
    }

    fn dismiss_announcement(&self, _id: &str) -> impl core::future::Future<Output = Result<()>> {
        core::future::ready(Err(Error::Unsupported("dismissing Misskey announcements")))
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use nodus_client_core::InstanceApi;
    use nodus_client_core::actions::MigrationActions;
    use nodus_client_core::model::{
        Draft, LocalId, MigrationRefusal, PageParams, PollDraft, StreamKind, Visibility,
    };

    use super::*;

    #[derive(Clone)]
    struct RecordedRequest {
        url: String,
        headers: Vec<(String, String)>,
        body: Value,
    }

    #[derive(Clone, Default)]
    struct MockTransport {
        requests: Rc<RefCell<Vec<RecordedRequest>>>,
        responses: Rc<RefCell<VecDeque<HttpResponse>>>,
    }

    impl MockTransport {
        fn with_responses(responses: Vec<HttpResponse>) -> Self {
            Self {
                requests: Rc::default(),
                responses: Rc::new(RefCell::new(responses.into())),
            }
        }
    }

    impl Transport for MockTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            let body = request
                .body
                .as_deref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or(Value::Null);
            let url = request.url.to_string();
            self.requests.borrow_mut().push(RecordedRequest {
                url,
                headers: request.headers,
                body,
            });
            let response = self
                .responses
                .borrow_mut()
                .pop_front()
                .unwrap_or(HttpResponse {
                    status: 200,
                    retry_after_s: None,
                    link: None,
                    backfill_pending: false,
                    body: b"[]".to_vec(),
                });
            core::future::ready(Ok(response))
        }
    }

    fn instance_with(
        responses: Vec<HttpResponse>,
    ) -> (
        MisskeyInstance<MockTransport>,
        Rc<RefCell<Vec<RecordedRequest>>>,
    ) {
        instance_with_token("token", responses)
    }

    fn instance_with_token(
        token: &str,
        responses: Vec<HttpResponse>,
    ) -> (
        MisskeyInstance<MockTransport>,
        Rc<RefCell<Vec<RecordedRequest>>>,
    ) {
        let transport = MockTransport::with_responses(responses);
        let requests = Rc::clone(&transport.requests);
        let instance = Instance::parse("https://misskey.example").expect("valid host");
        (
            MisskeyInstance::with_transport(&instance, token, transport),
            requests,
        )
    }

    fn ok_json(json: &Value) -> HttpResponse {
        HttpResponse {
            status: 200,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: json.to_string().into_bytes(),
        }
    }

    fn no_content() -> HttpResponse {
        HttpResponse {
            status: 204,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        }
    }

    fn misskey_error(status: u16, code: &str, message: &str) -> HttpResponse {
        let body = json!({
            "error": {
                "code": code,
                "message": message,
            }
        })
        .to_string();
        HttpResponse {
            status,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: body.into_bytes(),
        }
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut context = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            core::task::Poll::Ready(output) => output,
            core::task::Poll::Pending => panic!("the mock transport never pends"),
        }
    }

    #[test]
    fn authenticated_calls_put_the_token_in_body_i_and_never_send_authorization() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "alice" })),
            ok_json(&sample_note("n1")),
        ]);

        block_on(client.verify_credentials()).expect("verify");
        block_on(client.status("n1")).expect("status");

        let sent = requests.borrow();
        assert_eq!(sent[0].url, "https://misskey.example/api/i");
        assert_eq!(sent[0].body, json!({ "i": "token" }));
        assert_eq!(sent[1].url, "https://misskey.example/api/notes/show");
        assert_eq!(sent[1].body, json!({ "noteId": "n1", "i": "token" }));
        for request in sent.iter() {
            assert!(
                request
                    .headers
                    .iter()
                    .all(|(name, _)| !name.eq_ignore_ascii_case("authorization")),
                "a Misskey request must not carry an Authorization header"
            );
            assert_eq!(
                request
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("X-Contract-Version"))
                    .map(|(_, value)| value.as_str()),
                Some(nodus_shared::CONTRACT_VERSION)
            );
            assert_eq!(
                request
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("X-Instance-Host"))
                    .map(|(_, value)| value.as_str()),
                Some("misskey.example")
            );
        }
    }

    #[test]
    fn an_empty_token_sends_neither_body_i_nor_authorization() {
        let (client, requests) = instance_with_token(
            "",
            vec![ok_json(&json!({ "id": "u1", "username": "alice" }))],
        );

        block_on(client.verify_credentials()).expect("verify");

        let sent = requests.borrow();
        assert_eq!(sent[0].body, json!({}));
        assert!(
            sent[0]
                .headers
                .iter()
                .all(|(name, _)| !name.eq_ignore_ascii_case("authorization"))
        );
    }

    #[test]
    fn search_merges_notes_users_and_hashtags() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!([sample_note("n1")])),
            ok_json(&json!([{ "id": "u1", "username": "alice" }])),
            ok_json(&json!(["rust", "fediverse"])),
        ]);

        let results = block_on(client.search("rust", false)).expect("search");
        let sent = requests.borrow();
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].url, "https://misskey.example/api/notes/search");
        assert_eq!(sent[0].body["query"], json!("rust"));
        assert_eq!(sent[1].url, "https://misskey.example/api/users/search");
        assert_eq!(sent[2].url, "https://misskey.example/api/hashtags/search");
        assert_eq!(results.statuses.len(), 1);
        assert_eq!(results.accounts[0].acct, "alice");
        assert_eq!(results.hashtags.len(), 2);
        assert_eq!(results.hashtags[0].name, "rust");
        assert_eq!(results.hashtags[1].name, "fediverse");
    }

    #[test]
    fn search_accepts_hashtag_objects_as_well_as_strings() {
        let (client, _) = instance_with(vec![
            ok_json(&json!([])),
            ok_json(&json!([])),
            ok_json(&json!([{ "tag": "#rust" }])),
        ]);

        let results = block_on(client.search("rust", false)).expect("search");
        assert_eq!(results.hashtags.len(), 1);
        assert_eq!(results.hashtags[0].name, "rust");
    }

    #[test]
    fn parse_misskey_handle_supports_handles_acct_and_profile_urls() {
        assert_eq!(
            parse_misskey_handle("@123456seven89x@Misskey.IO"),
            Some(("123456seven89x".to_owned(), "misskey.io".to_owned()))
        );
        assert_eq!(
            parse_misskey_handle("123456seven89x@misskey.io"),
            Some(("123456seven89x".to_owned(), "misskey.io".to_owned()))
        );
        assert_eq!(
            parse_misskey_handle("acct:123456seven89x@misskey.io"),
            Some(("123456seven89x".to_owned(), "misskey.io".to_owned()))
        );
        assert_eq!(
            parse_misskey_handle("ACCT:@123456seven89x@misskey.io"),
            Some(("123456seven89x".to_owned(), "misskey.io".to_owned()))
        );
        assert_eq!(
            parse_misskey_handle("https://Misskey.IO/@123456seven89x/"),
            Some(("123456seven89x".to_owned(), "misskey.io".to_owned()))
        );
        for invalid in [
            "rust",
            "#rust",
            "@alice",
            "alice@localhost",
            "@@alice@misskey.io",
            "alice@bob@misskey.io",
            "ali ce@misskey.io",
            "ali/ce@misskey.io",
            "https://misskey.io/@alice?tab=notes",
            "https://misskey.io/@alice#bio",
            "https://misskey.io/@alice/notes/123",
            "https://misskey.io/@alice//",
            "https://misskey.io/users/alice",
        ] {
            assert_eq!(parse_misskey_handle(invalid), None, "input: {invalid:?}");
        }
    }

    #[test]
    fn search_resolves_handle_via_users_show_and_prepends_without_duplicates() {
        let target = json!({
            "id": "u-target",
            "username": "123456seven89x",
            "host": "misskey.io"
        });
        let other = json!({
            "id": "u-other",
            "username": "someone",
            "host": "remote.test"
        });
        let (client, requests) = instance_with(vec![
            ok_json(&json!([])),
            ok_json(&json!([other, target])),
            ok_json(&json!([])),
            ok_json(&target),
            ok_json(&json!([target, {
                "id": "u-extra",
                "username": "123456seven89x_alt",
                "host": "misskey.io"
            }])),
        ]);

        let results =
            block_on(client.search("@123456seven89x@misskey.io", true)).expect("handle search");
        let ids: Vec<&str> = results.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["u-target", "u-other", "u-extra"]);

        let sent = requests.borrow();
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[3].url, "https://misskey.example/api/users/show");
        assert_eq!(sent[3].body["username"], json!("123456seven89x"));
        assert_eq!(sent[3].body["host"], json!("misskey.io"));
        assert_eq!(
            sent[4].url,
            "https://misskey.example/api/users/search-by-username-and-host"
        );
        assert_eq!(sent[4].body["username"], json!("123456seven89x"));
        assert_eq!(sent[4].body["host"], json!("misskey.io"));
        assert_eq!(sent[4].body["limit"], json!(20));
    }

    #[test]
    fn search_handle_uses_null_host_for_own_domain_and_survives_users_search_error() {
        let local_target = json!({
            "id": "u-local",
            "username": "alice"
        });
        let (client, requests) = instance_with(vec![
            ok_json(&json!([])),
            misskey_error(500, "INTERNAL_ERROR", "boom"),
            ok_json(&json!([])),
            ok_json(&local_target),
            ok_json(&json!([])),
        ]);

        let results = block_on(client.search("alice@MISSKEY.EXAMPLE", false)).expect("search");
        assert_eq!(results.accounts.len(), 1);
        assert_eq!(results.accounts[0].id, "u-local");

        let sent = requests.borrow();
        assert_eq!(sent[3].url, "https://misskey.example/api/users/show");
        assert_eq!(sent[3].body["username"], json!("alice"));
        assert_eq!(sent[3].body["host"], Value::Null);
        assert_eq!(
            sent[4].url,
            "https://misskey.example/api/users/search-by-username-and-host"
        );
        assert_eq!(sent[4].body["host"], Value::Null);
    }

    #[test]
    fn search_resolves_remote_note_and_user_urls_via_ap_show() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!([])),
            ok_json(&json!([])),
            ok_json(&json!([])),
            ok_json(&json!({
                "type": "Note",
                "object": sample_note("ap-note-1")
            })),
        ]);

        let results = block_on(client.search("https://misskey.io/notes/ap-note-1", true))
            .expect("note url search");
        assert_eq!(results.statuses.len(), 1);
        assert_eq!(results.statuses[0].id, "ap-note-1");

        let sent = requests.borrow();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[3].url, "https://misskey.example/api/ap/show");
        assert_eq!(
            sent[3].body["uri"],
            json!("https://misskey.io/notes/ap-note-1")
        );
    }

    #[test]
    fn favourites_unwraps_note_favorite_records() {
        let favorites = json!([{
            "id": "fav1",
            "createdAt": "2026-11-12T03:05:00.000Z",
            "note": sample_note("n1")
        }]);
        let (client, requests) = instance_with(vec![ok_json(&favorites)]);

        let page = block_on(client.favourites(PageParams::first(5))).expect("favourites");

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "n1");
        assert_eq!(page.items[0].account.acct, "alice");
        assert_eq!(
            requests.borrow()[0].url,
            "https://misskey.example/api/i/favorites"
        );
    }

    #[test]
    fn mutes_unwraps_mutee_records() {
        let mutes = json!([{
            "id": "mute1",
            "createdAt": "2026-11-12T03:05:00.000Z",
            "mutee": {
                "id": "u2",
                "username": "bob",
                "host": "remote.test"
            }
        }]);
        let (client, requests) = instance_with(vec![ok_json(&mutes)]);

        let page = block_on(client.mutes(PageParams::first(5))).expect("mutes");

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "u2");
        assert_eq!(page.items[0].acct, "bob@remote.test");
        assert_eq!(
            requests.borrow()[0].url,
            "https://misskey.example/api/mute/list"
        );
    }

    #[test]
    fn blocks_unwraps_blockee_records() {
        let blocks = json!([{
            "id": "block1",
            "createdAt": "2026-11-12T03:05:00.000Z",
            "blockee": {
                "id": "u3",
                "username": "carol",
                "host": "remote.test"
            }
        }]);
        let (client, requests) = instance_with(vec![ok_json(&blocks)]);

        let page = block_on(client.blocks(PageParams::first(5))).expect("blocks");

        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "u3");
        assert_eq!(page.items[0].acct, "carol@remote.test");
        assert_eq!(
            requests.borrow()[0].url,
            "https://misskey.example/api/blocking/list"
        );
    }

    #[test]
    fn status_context_orders_ancestors_oldest_first() {
        let conversation = json!([sample_note("n3"), sample_note("n2"), sample_note("n1")]);
        let children = json!([sample_note("reply-1")]);
        let (client, requests) = instance_with(vec![ok_json(&conversation), ok_json(&children)]);

        let context = block_on(client.status_context("focus")).expect("context");

        let ancestor_ids: Vec<&str> = context.ancestors.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ancestor_ids, vec!["n1", "n2", "n3"]);
        let descendant_ids: Vec<&str> = context.descendants.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(descendant_ids, vec!["reply-1"]);
        let sent = requests.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0].url,
            "https://misskey.example/api/notes/conversation"
        );
        assert_eq!(sent[0].body["noteId"], json!("focus"));
        assert_eq!(sent[1].url, "https://misskey.example/api/notes/children");
    }

    #[test]
    fn status_context_propagates_errors_instead_of_returning_an_empty_context() {
        let (client, conversation_requests) = instance_with(vec![HttpResponse {
            status: 401,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        }]);

        let error = block_on(client.status_context("focus")).expect_err("unauthorized");
        assert!(matches!(error, Error::Unauthorized), "got {error:?}");
        assert_eq!(conversation_requests.borrow().len(), 1);

        let (client, children_requests) = instance_with(vec![
            ok_json(&json!([])),
            HttpResponse {
                status: 429,
                retry_after_s: None,
                link: None,
                backfill_pending: false,
                body: Vec::new(),
            },
        ]);

        let error = block_on(client.status_context("focus")).expect_err("rate limited");
        assert!(
            matches!(error, Error::RateLimited { retry_after_s: 300 }),
            "got {error:?}"
        );
        assert_eq!(children_requests.borrow().len(), 2);
    }

    #[test]
    fn account_lookup_strips_a_leading_at_sign() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "alice", "host": "remote.test" })),
            ok_json(&json!({ "id": "u2", "username": "bob" })),
        ]);

        let remote = block_on(client.account_lookup("@alice@remote.test")).expect("remote");
        let local = block_on(client.account_lookup("@bob")).expect("local");

        assert_eq!(remote.acct, "alice@remote.test");
        assert_eq!(local.acct, "bob");
        let sent = requests.borrow();
        assert_eq!(sent[0].url, "https://misskey.example/api/users/show");
        assert_eq!(sent[0].body["username"], json!("alice"));
        assert_eq!(sent[0].body["host"], json!("remote.test"));
        assert_eq!(sent[1].body["username"], json!("bob"));
        assert!(sent[1].body.get("host").is_none());
    }

    fn sample_note(id: &str) -> Value {
        json!({
            "id": id,
            "createdAt": "2026-11-12T03:00:00.000Z",
            "text": "hello",
            "user": { "id": "u1", "username": "alice" }
        })
    }

    #[test]
    fn post_status_sends_idempotency_key_and_dedups_retries() {
        let response = json!({
            "createdNote": sample_note("note-1")
        });
        let (client, requests) = instance_with(vec![ok_json(&response)]);
        let mut draft = Draft::text("hello", Visibility::Public);
        draft.idempotency_key = Some("idem-1".to_owned());

        let first = block_on(client.post_status(&draft)).expect("first post");
        let second = block_on(client.post_status(&draft)).expect("deduplicated retry");

        assert_eq!(first.id, "note-1");
        assert_eq!(second.id, first.id);
        let sent = requests.borrow();
        assert_eq!(
            sent.len(),
            1,
            "a cached idempotency key must not post twice"
        );
        assert_eq!(
            sent[0]
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("Idempotency-Key"))
                .map(|(_, value)| value.as_str()),
            Some("idem-1")
        );
    }

    #[test]
    fn post_status_with_poll_uses_relative_expired_after() {
        let response = json!({
            "createdNote": sample_note("note-1")
        });
        let (client, requests) = instance_with(vec![ok_json(&response)]);
        let mut draft = Draft::text("pick one", Visibility::Public);
        draft.poll =
            Some(PollDraft::new(vec!["A".to_owned(), "B".to_owned()], 3600).multiple(true));

        let _status = block_on(client.post_status(&draft)).expect("post_status");
        let sent = &requests.borrow()[0];
        assert_eq!(sent.url, "https://misskey.example/api/notes/create");
        let poll = &sent.body["poll"];
        assert_eq!(poll["choices"], json!(["A", "B"]));
        assert_eq!(poll["multiple"], json!(true));
        assert_eq!(poll["expiredAfter"], json!(3_600_000));
        assert!(poll.get("expiresAt").is_none());
    }

    #[test]
    fn tag_timeline_calls_search_by_tag_and_omits_cursor_on_short_page() {
        let notes = json!([sample_note("n1"), sample_note("n2")]);
        let (client, requests) = instance_with(vec![ok_json(&notes)]);

        let page =
            block_on(client.tag_timeline("rust", PageParams::first(5))).expect("tag_timeline");
        let sent = &requests.borrow()[0];
        assert_eq!(sent.url, "https://misskey.example/api/notes/search-by-tag");
        assert_eq!(sent.body["tag"], json!("rust"));
        assert_eq!(sent.body["limit"], json!(5));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.next_max_id, None);
    }

    #[test]
    fn pagination_returns_cursor_only_when_page_reaches_limit() {
        let two_notes = json!([sample_note("n1"), sample_note("n2")]);
        let two_followers = json!([
            { "id": "rel1", "follower": { "id": "u1", "username": "alice" } },
            { "id": "rel2", "follower": { "id": "u2", "username": "bob" } }
        ]);
        let two_following = json!([
            { "id": "rel3", "followee": { "id": "u3", "username": "carol" } },
            { "id": "rel4", "followee": { "id": "u4", "username": "dave" } }
        ]);
        let two_notifications = json!([
            {
                "id": "notif1",
                "type": "follow",
                "createdAt": "2026-11-12T03:00:00.000Z",
                "user": { "id": "u1", "username": "alice" }
            },
            {
                "id": "notif2",
                "type": "follow",
                "createdAt": "2026-11-12T03:00:00.000Z",
                "user": { "id": "u2", "username": "bob" }
            }
        ]);
        let (client, _) = instance_with(vec![
            ok_json(&two_notes),
            ok_json(&two_notes),
            ok_json(&two_followers),
            ok_json(&two_followers),
            ok_json(&two_following),
            ok_json(&two_notifications),
            ok_json(&two_notes),
        ]);

        // Full page (2 == limit 2) -> has cursor
        let full_tl =
            block_on(client.timeline(StreamKind::Local, PageParams::first(2))).expect("tl");
        assert_eq!(full_tl.next_max_id.as_deref(), Some("n2"));

        // Short page (2 < limit 10) -> no cursor
        let short_tl =
            block_on(client.timeline(StreamKind::Local, PageParams::first(10))).expect("tl");
        assert_eq!(short_tl.next_max_id, None);

        // Followers: full page -> cursor, short page -> None
        let full_followers =
            block_on(client.account_followers(&LocalId("u0".to_owned()), PageParams::first(2)))
                .expect("followers");
        assert_eq!(full_followers.next_max_id.as_deref(), Some("rel2"));

        let short_followers =
            block_on(client.account_followers(&LocalId("u0".to_owned()), PageParams::first(5)))
                .expect("followers");
        assert_eq!(short_followers.next_max_id, None);

        // Following, notifications, account_statuses short pages -> None
        let short_following =
            block_on(client.account_following(&LocalId("u0".to_owned()), PageParams::first(5)))
                .expect("following");
        assert_eq!(short_following.next_max_id, None);

        let short_notifs =
            block_on(client.notifications(PageParams::first(5))).expect("notifications");
        assert_eq!(short_notifs.next_max_id, None);

        let short_statuses =
            block_on(client.account_statuses(&LocalId("u0".to_owned()), PageParams::first(5)))
                .expect("account_statuses");
        assert_eq!(short_statuses.next_max_id, None);
    }

    #[test]
    fn preferences_reads_and_writes_are_unsupported_without_a_request() {
        let (client, requests) = instance_with(Vec::new());

        let read = block_on(InstanceApi::preferences(&client)).expect_err("Misskey has no read");
        assert!(matches!(read, Error::Unsupported(reason) if reason.contains("preferences")));

        let error = block_on(
            nodus_client_core::actions::SettingsActions::update_preferences(
                &client,
                &PreferencesPatch::default(),
            ),
        )
        .expect_err("Misskey has no write");
        assert!(matches!(
            error,
            Error::Unsupported(reason) if reason.contains("i/registry")
        ));
        assert!(requests.borrow().is_empty());
    }

    #[test]
    fn move_posts_the_target_and_reads_the_bare_redirect() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({})),
            ok_json(&json!({
                "id": "u1",
                "username": "mover",
                "movedTo": "u2"
            })),
        ]);

        let account = block_on(client.move_account("heir@remote.test")).expect("move");
        assert_eq!(account.moved_to.expect("redirect").id, "u2");

        let sent = requests.borrow();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].url, "https://misskey.example/api/i/move");
        assert_eq!(sent[0].body["moveToAccount"], json!("heir@remote.test"));
        assert_eq!(sent[1].url, "https://misskey.example/api/i");
    }

    #[test]
    fn delete_status_treats_a_204_no_content_as_success() {
        let (client, requests) = instance_with(vec![no_content()]);

        block_on(client.delete_status("n1")).expect("204 No Content is a successful delete");

        let sent = &requests.borrow()[0];
        assert_eq!(sent.url, "https://misskey.example/api/notes/delete");
        assert_eq!(sent.body, json!({ "noteId": "n1", "i": "token" }));
    }

    #[test]
    fn an_empty_200_body_is_also_a_success() {
        let (client, _) = instance_with(vec![HttpResponse {
            status: 200,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: Vec::new(),
        }]);

        block_on(client.delete_status("n1")).expect("an empty success body is not a decode error");
    }

    #[test]
    fn a_non_empty_2xx_body_that_is_not_json_stays_a_decode_error() {
        let (client, _) = instance_with(vec![HttpResponse {
            status: 200,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: b"not json".to_vec(),
        }]);

        let error = block_on(client.delete_status("n1")).expect_err("the body is garbled");
        assert!(matches!(error, Error::Decode(_)), "got {error:?}");
    }

    #[test]
    fn a_missing_user_lookup_reports_the_status_not_a_move_refusal() {
        let (client, _) = instance_with(vec![misskey_error(404, "NO_SUCH_USER", "No such user.")]);

        let error = block_on(client.account(&LocalId("missing".to_owned())))
            .expect_err("the user does not exist");
        assert!(
            matches!(error, Error::Status { status: 404, .. }),
            "got {error:?}"
        );
    }

    #[test]
    fn a_move_to_a_missing_user_is_still_a_migration_refusal() {
        let (client, requests) =
            instance_with(vec![misskey_error(404, "NO_SUCH_USER", "No such user.")]);

        let error =
            block_on(client.move_account("missing")).expect_err("the move target does not exist");
        assert!(matches!(
            error,
            Error::MigrationRefused(MigrationRefusal::UnknownAccount)
        ));
        assert_eq!(requests.borrow().len(), 1);
    }

    #[test]
    fn a_consent_refusal_is_typed_by_its_misskey_code() {
        let body = serde_json::json!({
            "error": {
                "code": "DESTINATION_ACCOUNT_FORBIDS",
                "message": "Destination account doesn't have proper 'Known As' alias, or has already moved."
            }
        })
        .to_string();
        let (client, requests) = instance_with(vec![HttpResponse {
            status: 400,
            retry_after_s: None,
            link: None,
            backfill_pending: false,
            body: body.into_bytes(),
        }]);

        let error = block_on(client.move_account("heir@remote.test"))
            .expect_err("the target did not consent");
        assert!(matches!(
            error,
            Error::MigrationRefused(MigrationRefusal::TargetDidNotConsent)
        ));
        assert_eq!(requests.borrow().len(), 1);
    }

    #[test]
    fn aliases_resolve_each_published_id_through_users_show() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2"] })),
            ok_json(&json!({ "id": "u2", "username": "heir", "host": "remote.test" })),
        ]);

        let aliases = block_on(client.aliases()).expect("aliases");
        assert_eq!(aliases.len(), 1);
        assert_eq!(aliases[0].id, "u2");
        assert_eq!(aliases[0].accounts[0].acct, "heir@remote.test");

        let sent = requests.borrow();
        assert_eq!(sent[0].url, "https://misskey.example/api/i");
        assert_eq!(sent[1].url, "https://misskey.example/api/users/show");
        assert_eq!(sent[1].body["userId"], json!("u2"));
    }

    #[test]
    fn adding_an_alias_rewrites_the_whole_list_as_handles() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2"] })),
            ok_json(&json!({ "id": "u3", "username": "heir", "host": "remote.test" })),
            ok_json(&json!({ "id": "u2", "username": "old", "host": "remote.test" })),
            ok_json(&json!({ "id": "u1", "username": "me" })),
        ]);

        let alias = block_on(client.add_alias("heir@remote.test")).expect("add");
        assert_eq!(alias.id, "u3");
        assert_eq!(alias.accounts[0].acct, "heir@remote.test");

        let sent = requests.borrow();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[1].body["username"], json!("heir"));
        assert_eq!(sent[1].body["host"], json!("remote.test"));
        assert_eq!(sent[3].url, "https://misskey.example/api/i/update");
        assert_eq!(
            sent[3].body["alsoKnownAs"],
            json!(["old@remote.test", "heir@remote.test"])
        );
    }

    #[test]
    fn removing_an_alias_succeeds_when_another_alias_no_longer_resolves() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2", "u3", "u4"] })),
            misskey_error(404, "NO_SUCH_USER", "No such user."),
            ok_json(&json!({ "id": "u4", "username": "carol", "host": "remote.test" })),
            ok_json(&json!({ "id": "u1", "username": "me" })),
        ]);

        block_on(client.remove_alias("u2")).expect("remove");

        let sent = requests.borrow();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[3].url, "https://misskey.example/api/i/update");
        assert_eq!(sent[3].body["alsoKnownAs"], json!(["carol@remote.test"]));
    }

    #[test]
    fn adding_an_alias_succeeds_when_an_existing_alias_no_longer_resolves() {
        let (client, requests) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2", "u3"] })),
            ok_json(&json!({ "id": "u5", "username": "heir", "host": "remote.test" })),
            misskey_error(404, "NO_SUCH_USER", "No such user."),
            ok_json(&json!({ "id": "u3", "username": "old", "host": "remote.test" })),
            ok_json(&json!({ "id": "u1", "username": "me" })),
        ]);

        let alias = block_on(client.add_alias("heir@remote.test")).expect("add");
        assert_eq!(alias.id, "u5");
        assert_eq!(alias.accounts[0].acct, "heir@remote.test");

        let sent = requests.borrow();
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[1].body["username"], json!("heir"));
        assert_eq!(sent[1].body["host"], json!("remote.test"));
        assert_eq!(sent[4].url, "https://misskey.example/api/i/update");
        assert_eq!(
            sent[4].body["alsoKnownAs"],
            json!(["old@remote.test", "heir@remote.test"])
        );
    }

    #[test]
    fn an_alias_write_refusal_is_typed_by_its_misskey_code() {
        let (client, _) = instance_with(vec![
            ok_json(&json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2"] })),
            misskey_error(400, "YOUR_ACCOUNT_MOVED", "Your account has already moved."),
        ]);

        let error = block_on(client.remove_alias("u2")).expect_err("the account has moved");
        assert!(matches!(
            error,
            Error::MigrationRefused(MigrationRefusal::AlreadyMoved)
        ));
    }

    #[test]
    fn removing_a_missing_alias_never_rewrites_the_list() {
        let (client, requests) = instance_with(vec![ok_json(
            &json!({ "id": "u1", "username": "me", "alsoKnownAs": ["u2"] }),
        )]);

        let error = block_on(client.remove_alias("u9")).expect_err("not listed");
        assert!(matches!(
            error,
            Error::MigrationRefused(MigrationRefusal::AliasNotFound)
        ));
        assert_eq!(requests.borrow().len(), 1);
    }
}
