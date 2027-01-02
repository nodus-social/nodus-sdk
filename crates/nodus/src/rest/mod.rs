//! One endpoint implementation, two transports.
//!
//! The duplication this module removes: previously every endpoint was written
//! twice — once over `reqwest`, once over `gloo-net` — together with its error
//! mapping, its query building and its pagination rule. A rule fixed in one copy
//! stayed broken in the other.
//!
//! Now the split runs through one seam, [`Transport`], which is small enough to
//! review in one screen: build a request, send it, hand back status, headers and
//! bytes. Everything above it — URL building, form encoding, JSON decoding,
//! status → [`Error`] mapping, the "a short page has no next cursor" rule — is
//! written once against that seam.
//!
//! The transports themselves (`native::ReqwestTransport`,
//! `wasm::GlooTransport`) contain no endpoint knowledge at all.

use core::fmt;

use serde::de::DeserializeOwned;
pub use url::Url;

#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
use crate::model::StreamKind;
use crate::model::{Account, Conversation, List, Notification, Page, PageParams, Status};
use crate::{Error, Instance, Result};

pub mod api;

/// Seconds to wait when an instance rate-limits us without saying for how long.
///
/// Mastodon always sends `Retry-After` on a 429, but a reverse proxy in front of
/// it may not; 300 s is the documented window for its own limits, so it is the
/// safe guess rather than an aggressive one.
pub const DEFAULT_RETRY_AFTER_S: u32 = 300;

/// How much of an unexpected error body is kept in the error message.
pub const MAX_ERROR_BODY: usize = 200;

/// The bearer token, kept in a newtype so it cannot be printed by accident.
///
/// `Debug` is redacted and there is no `Display`, which makes `{:?}` in a log
/// line — the common way a token leaks — harmless. `expose` is the one way out.
#[derive(Clone)]
pub struct Token(String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl Token {
    /// The raw token, for the one place that needs it: an `Authorization` header.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Token {
    fn from(value: String) -> Self {
        Self(value)
    }
}

pub use nodus_client_core::rest::{HttpRequest, HttpResponse, Method, Transport};

/// One Nodus instance, one token, one transport.
///
/// Everything that does not depend on the platform lives here; `native` and
/// `wasm` add a `Transport` and, in the browser, a streaming socket.
#[derive(Clone)]
pub struct NodusInstance<T: Transport> {
    base: Url,
    token: Token,
    transport: T,
}

/// Compatibility alias for [`NodusInstance`].
pub type RestInstance<T> = NodusInstance<T>;

impl<T: Transport> fmt::Debug for NodusInstance<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodusInstance")
            .field("base", &self.base.as_str())
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl<T: Transport> NodusInstance<T> {
    /// Builds an instance from a token and a transport.
    ///
    /// Each platform adds a `new(instance, token)` on top that supplies its own
    /// transport, so a caller never names the transport type.
    #[must_use]
    pub fn with_transport(instance: &Instance, token: impl Into<String>, transport: T) -> Self {
        Self {
            base: instance.base.clone(),
            token: Token::from(token.into()),
            transport,
        }
    }

    /// The instance this transport talks to.
    #[must_use]
    pub const fn base(&self) -> &Url {
        &self.base
    }

    /// The token, for the one place that must write it down: a streaming URL.
    #[must_use]
    pub fn token(&self) -> &Token {
        &self.token
    }

    /// The transport, for a caller that needs a socket (streaming) or a test.
    #[must_use]
    pub const fn transport(&self) -> &T {
        &self.transport
    }

    /// An absolute URL for `path`, which must start with `/`.
    pub fn url(&self, path: &str) -> Result<Url> {
        let mut url = self.base.clone();
        let trimmed = path.trim_start_matches('/');
        if !trimmed.is_empty() {
            let segments: Vec<&str> = trimmed.split('/').collect();
            push_segments(&mut url, &segments)?;
        }
        Ok(url)
    }

    /// An absolute URL built from literal or dynamic path segments.
    ///
    /// Each entry in `segments` is appended with [`url::PathSegmentsMut::push`],
    /// percent-encoding reserved characters (`/`, `?`, `#`, `%`) so untrusted
    /// identifiers cannot traverse paths or inject query strings or fragments.
    pub fn url_segments(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base.clone();
        push_segments(&mut url, segments)?;
        Ok(url)
    }

    /// An absolute URL with the pagination parameters applied as a query string.
    pub fn page_url(&self, path: &str, params: &PageParams) -> Result<Url> {
        let mut url = self.url(path)?;
        apply_page_params(&mut url, params);
        Ok(url)
    }

    /// An absolute URL built from path segments with pagination parameters applied.
    pub fn page_url_segments(&self, segments: &[&str], params: &PageParams) -> Result<Url> {
        let mut url = self.url_segments(segments)?;
        apply_page_params(&mut url, params);
        Ok(url)
    }

    /// The WebSocket (`wss://` or `ws://`) URL for a streaming timeline.
    ///
    /// The token rides in the query string because a browser `WebSocket` cannot
    /// send headers; this is the one place the token is written into a URL, and
    /// no error or log line ever includes that query string.
    #[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
    pub(crate) fn stream_url(&self, kind: StreamKind) -> Result<Url> {
        let mut url = self.url("/api/v1/streaming")?;
        let ws_scheme = match url.scheme() {
            "https" => "wss",
            "http" => "ws",
            _ => {
                return Err(Error::Transport(
                    "/api/v1/streaming: the instance URL has no websocket form".to_owned(),
                ));
            }
        };
        url.set_scheme(ws_scheme).map_err(|()| {
            Error::Transport("/api/v1/streaming: the instance URL has no websocket form".to_owned())
        })?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("stream", stream_name(kind));
            query.append_pair("access_token", self.token.expose());
        }
        Ok(url)
    }

    /// Builds a request, with the bearer token attached when there is one.
    ///
    /// A reader who is not signed in reads public pages through this client with an empty
    /// token: sending `Bearer ` with nothing after it is a malformed credential, and an
    /// instance that checks it answers `401` where the same read needs no credential at all.
    ///
    /// Every request carries `X-Contract-Version` and `X-Instance-Host`: the first lets a
    /// server reject a client it no longer accepts, and the second lets it verify a token
    /// against the instance that issued it without a round trip to the token's own origin.
    fn request(&self, method: Method, url: Url, body: Option<(String, Vec<u8>)>) -> HttpRequest {
        let mut headers = vec![
            (
                crate::CONTRACT_HEADER.to_owned(),
                nodus_shared::CONTRACT_VERSION.to_owned(),
            ),
            (
                crate::INSTANCE_HEADER.to_owned(),
                self.base.host_str().unwrap_or_default().to_owned(),
            ),
        ];
        if !self.token.expose().is_empty() {
            headers.push((
                "Authorization".to_owned(),
                format!("Bearer {}", self.token.expose()),
            ));
        }
        if let Some((content_type, body)) = body {
            headers.push(("Content-Type".to_owned(), content_type));
            return HttpRequest {
                method,
                url,
                headers,
                body: Some(body),
            };
        }
        HttpRequest {
            method,
            url,
            headers,
            body: None,
        }
    }

    /// A GET with the bearer token attached.
    pub fn get(&self, url: Url) -> HttpRequest {
        self.request(Method::Get, url, None)
    }

    /// A POST with the bearer token attached.
    pub fn post(&self, url: Url) -> HttpRequest {
        self.request(Method::Post, url, None)
    }

    /// A PUT with the bearer token attached.
    pub fn put(&self, url: Url) -> HttpRequest {
        self.request(Method::Put, url, None)
    }

    /// A form-encoded PUT.
    pub fn put_form(&self, url: Url, form: &[(&str, String)]) -> HttpRequest {
        self.request(Method::Put, url, Some(form_body(form)))
    }

    /// A form-encoded partial update.
    ///
    /// `PATCH` rather than `PUT` because the profile is the account's, and a `PUT` that
    /// omitted a field would be read by some instances as "clear it".
    pub fn patch_form(&self, url: Url, form: &[(&str, String)]) -> HttpRequest {
        self.request(Method::Patch, url, Some(form_body(form)))
    }

    /// A form-encoded POST.
    pub fn post_form(&self, url: Url, form: &[(&str, String)]) -> HttpRequest {
        self.request(Method::Post, url, Some(form_body(form)))
    }

    /// A POST with a caller-built body (multipart uploads).
    /// A POST with a raw body and the bearer token attached.
    ///
    /// It goes through `request` for the same reason every other verb does: a request
    /// built by hand is a request that can forget the token, and an upload that forgets
    /// it comes back as "token rejected (revoked or insufficient scope)".
    pub fn post_body(&self, url: Url, content_type: &str, body: Vec<u8>) -> HttpRequest {
        self.request(Method::Post, url, Some((content_type.to_owned(), body)))
    }

    /// A PATCH with a caller-built body and the bearer token attached.
    ///
    /// The profile endpoints take images inline, and those travel as
    /// `multipart/form-data`; a raw-body helper for `PATCH` is the only way to send them.
    pub fn patch_body(&self, url: Url, content_type: &str, body: Vec<u8>) -> HttpRequest {
        self.request(Method::Patch, url, Some((content_type.to_owned(), body)))
    }

    /// A PUT with a JSON body and the bearer token attached.
    ///
    /// Exists for the structured updates (scanner rules, warning presets) that the
    /// server reads as JSON rather than as a form.
    pub fn put_body(&self, url: Url, body: Vec<u8>) -> HttpRequest {
        self.request(
            Method::Put,
            url,
            Some(("application/json".to_owned(), body)),
        )
    }

    /// A DELETE with the bearer token attached.
    pub fn delete(&self, url: Url) -> HttpRequest {
        self.request(Method::Delete, url, None)
    }

    /// A form-encoded DELETE.
    ///
    /// Mastodon's "remove these accounts from this list" is a DELETE with a body; a
    /// query string would work for small batches and break on long ones, so the body it
    /// is, and it is the only reason this method exists.
    pub fn delete_form(&self, url: Url, form: &[(&str, String)]) -> HttpRequest {
        self.request(Method::Delete, url, Some(form_body(form)))
    }

    /// Sends a request and decodes the body, mapping statuses to [`Error`].
    pub async fn fetch<R: DeserializeOwned>(&self, request: HttpRequest) -> Result<R> {
        let response = self.transport.send(request).await?;
        decode(&response)
    }

    /// Sends a request and checks for a 2xx status without decoding the body.
    ///
    /// Used for endpoints whose success response may be an empty 200/204 body or an
    /// ignored JSON object such as `{}`.
    pub async fn send_empty(&self, request: HttpRequest) -> Result<()> {
        let response = self.transport.send(request).await?;
        check_status(&response)
    }

    /// Sends a request and returns the body untouched.
    ///
    /// Only the scanner asset download answers with something other than JSON, and it is
    /// the only caller: decoding it as a string would mangle the bytes and decoding it as
    /// JSON would fail.
    pub async fn fetch_bytes(&self, request: HttpRequest) -> Result<Vec<u8>> {
        let response = self.transport.send(request).await?;
        check_status(&response)?;
        Ok(response.body)
    }

    /// Fetches a page, preferring the server's `Link: rel="next"` cursor.
    ///
    /// Join-table endpoints such as favourites and followers carry a cursor in the
    /// `Link` header whose id space differs from the items' ids, and a capped or
    /// filtered page can be shorter than the requested limit yet still have a next
    /// page. When the server sends a `Link` header, its `rel="next"` `max_id` is
    /// therefore the cursor, and a header without one ends the crawl.
    ///
    /// Only when no `Link` header is present do we keep the older rule: the last
    /// item's id is the cursor when the page came back full, and a short page has
    /// no next cursor. Without an explicit `limit` we cannot know a page is full,
    /// so no cursor is fabricated from its last item; callers that page by item id
    /// must pass a limit or rely on the server's `Link` header.
    pub async fn fetch_page<R: HasId + DeserializeOwned>(
        &self,
        request: HttpRequest,
        params: &PageParams,
    ) -> Result<Page<R>> {
        let base = request.url.clone();
        let response = self.transport.send(request).await?;
        let items: Vec<R> = decode(&response)?;
        let pending = response.backfill_pending;
        let full = params
            .limit
            .is_some_and(|limit| items.len() >= usize::from(limit));
        let item_cursor = full
            .then(|| items.last().map(|item| item.id().to_owned()))
            .flatten();
        let fallback = if pending {
            // A pending page without a next link is not the end: keep the cursor that
            // asked for it (or the last item of a full page) so the client can resume.
            params.max_id.clone().or(item_cursor)
        } else {
            item_cursor
        };
        let next = match response.link.as_deref() {
            Some(link) => match next_max_id_from_link(link, &base) {
                Some(next) => Some(next),
                None if pending => fallback,
                None => None,
            },
            None => fallback,
        };
        Ok(Page::new(items)
            .with_next(next)
            .with_backfill_pending(pending))
    }
}

/// Anything with an id the instance paginates by.
pub trait HasId {
    /// The id.
    fn id(&self) -> &str;
}

impl HasId for Account {
    fn id(&self) -> &str {
        &self.id
    }
}

impl HasId for Status {
    fn id(&self) -> &str {
        &self.id
    }
}

impl HasId for Notification {
    fn id(&self) -> &str {
        &self.id
    }
}

impl HasId for Conversation {
    fn id(&self) -> &str {
        &self.id
    }
}

impl HasId for List {
    fn id(&self) -> &str {
        &self.id
    }
}

impl HasId for crate::model::GroupChannelMessage {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Encodes a form body and its content type.
///
/// Shared by `post_form`, `put_form` and the two endpoints that send a repeated key
/// (`choices[]`, `id[]`), so the encoding cannot drift between verbs.
fn form_body(form: &[(&str, String)]) -> (String, Vec<u8>) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(key, value)| (*key, value.as_str())))
        .finish()
        .into_bytes();
    ("application/x-www-form-urlencoded".to_owned(), body)
}

/// Maps a non-2xx response to an [`Error`].
fn check_status(response: &HttpResponse) -> Result<()> {
    if !(200..300).contains(&response.status) {
        return Err(status_error(
            response.status,
            response.retry_after_s,
            &response.body,
        ));
    }
    Ok(())
}

/// Decodes a response body or turns its status into an [`Error`].
fn decode<R: DeserializeOwned>(response: &HttpResponse) -> Result<R> {
    check_status(response)?;
    serde_json::from_slice(&response.body)
        .map_err(|e| Error::Decode(format!("{}: {e}", response.status)))
}

/// Maps an unsuccessful response to the error the caller must act on.
///
/// The distinction matters upstream: `Unauthorized` stops sync until the user
/// re-authorises, `RateLimited` schedules a retry on the instance's terms, and
/// anything else is a retry with backoff.
#[must_use]
pub fn status_error(status: u16, retry_after_s: Option<u32>, body: &[u8]) -> Error {
    match status {
        401 | 403 => Error::Unauthorized,
        429 => Error::RateLimited {
            retry_after_s: retry_after_s.unwrap_or(DEFAULT_RETRY_AFTER_S),
        },
        code => Error::Status {
            status: code,
            message: error_message(body),
        },
    }
}

/// Best-effort extraction of an instance's error text.
///
/// Mastodon answers `{"error": "…"}`, but a proxy in front of it may answer HTML;
/// keeping a short slice of whatever arrived is more useful in a log than an
/// empty string, and bounded so a huge body cannot flood it.
#[must_use]
pub fn error_message(body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(message) = value.get("error").and_then(serde_json::Value::as_str) {
            return message.to_owned();
        }
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.len() <= MAX_ERROR_BODY {
        return trimmed.to_owned();
    }
    let mut cut = MAX_ERROR_BODY;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &trimmed[..cut])
}

fn push_segments(url: &mut Url, segments: &[&str]) -> Result<()> {
    let mut path_segments = url.path_segments_mut().map_err(|()| {
        Error::Transport("the instance base cannot carry path segments".to_owned())
    })?;
    path_segments.pop_if_empty();
    for segment in segments {
        if matches!(*segment, "" | "." | "..") {
            return Err(Error::Transport(format!(
                "invalid path segment {segment:?}"
            )));
        }
        path_segments.push(segment);
    }
    Ok(())
}

fn apply_page_params(url: &mut Url, params: &PageParams) {
    let offset = params.cursor_offset();
    if params.limit.is_none()
        && offset.is_none()
        && params.max_id.is_none()
        && params.since_id.is_none()
    {
        return;
    }
    let mut query = url.query_pairs_mut();
    if let Some(limit) = params.limit {
        query.append_pair("limit", &limit.to_string());
    }
    if let Some(offset) = offset {
        query.append_pair("offset", &offset.to_string());
    } else if let Some(max_id) = &params.max_id {
        query.append_pair("max_id", max_id);
    }
    if let Some(since_id) = &params.since_id {
        query.append_pair("since_id", since_id);
    }
}

/// The `max_id`, `until_id` (or `"offset:<n>"`) cursor of a `Link` header's `rel="next"` entry.
///
/// A target may be absolute or relative to the request URL. `until_id` and Misskey's
/// camelCase `untilId` are older-item cursors too and map onto the same [`PageParams::max_id`]
/// slot. A header without a `rel="next"` entry is a final page, not a reason to
/// fall back to the last item; a `rel="next"` target carrying only a cursor this client
/// cannot express ends the crawl rather than guessing at an unrelated query parameter.
fn next_max_id_from_link(header: &str, base: &Url) -> Option<String> {
    for (target, params) in link_entries(header) {
        if !rel_contains_next(params) {
            continue;
        }
        let Ok(url) = base.join(target) else {
            continue;
        };
        if let Some(max_id) = url.query_pairs().find_map(|(name, value)| {
            (!value.is_empty() && matches!(name.as_ref(), "max_id" | "until_id" | "untilId"))
                .then(|| value.into_owned())
        }) {
            return Some(max_id);
        }
        if let Some(offset) = url.query_pairs().find_map(|(name, value)| {
            (name == "offset" && !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()))
                .then(|| format!("offset:{value}"))
        }) {
            return Some(offset);
        }
    }
    None
}

/// Splits a `Link` header into its `<target>` and parameter text pairs.
///
/// Commas inside an angle-bracketed target or a quoted parameter belong to the
/// entry, not to the next one.
fn link_entries(header: &str) -> Vec<(&str, &str)> {
    let mut entries = Vec::new();
    let mut rest = header;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            break;
        };
        let target = &rest[..close];
        rest = &rest[close + 1..];
        let end = link_params_end(rest);
        entries.push((target, &rest[..end]));
        rest = if end < rest.len() {
            &rest[end + 1..]
        } else {
            ""
        };
    }
    entries
}

/// The index of the comma that ends one link entry's parameters, if any.
fn link_params_end(rest: &str) -> usize {
    let mut in_quotes = false;
    for (index, ch) in rest.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => return index,
            _ => {}
        }
    }
    rest.len()
}

/// Whether a link entry's parameters include a `rel` token naming `next`.
fn rel_contains_next(params: &str) -> bool {
    params.split(';').any(|param| {
        let Some((name, value)) = param.split_once('=') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("rel")
            && value
                .trim()
                .trim_matches('"')
                .split_ascii_whitespace()
                .any(|rel| rel.eq_ignore_ascii_case("next"))
    })
}

#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
const fn stream_name(kind: StreamKind) -> &'static str {
    match kind {
        StreamKind::User => "user",
        StreamKind::Local => "local",
        StreamKind::Federated => "federated",
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::{CONTRACT_HEADER, INSTANCE_HEADER};

    #[derive(Clone, Default)]
    struct DummyTransport;

    impl Transport for DummyTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            core::future::ready(Err(Error::Transport("unused".to_owned())))
        }
    }

    #[derive(Clone)]
    struct FixedResponse {
        response: HttpResponse,
        requests: Rc<RefCell<Vec<HttpRequest>>>,
    }

    impl FixedResponse {
        fn new(response: HttpResponse) -> Self {
            Self {
                response,
                requests: Rc::default(),
            }
        }
    }

    impl Transport for FixedResponse {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl core::future::Future<Output = Result<HttpResponse>> {
            self.requests.borrow_mut().push(request);
            core::future::ready(Ok(self.response.clone()))
        }
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut context = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut context) {
            core::task::Poll::Ready(output) => output,
            core::task::Poll::Pending => panic!("the fixed transport never pends"),
        }
    }

    const ACCOUNT_PAGE: &str = r#"[{"id":"10","acct":"a"},{"id":"11","acct":"b"}]"#;
    const SHORT_ACCOUNT_PAGE: &str = r#"[{"id":"10","acct":"a"}]"#;

    fn fetch_account_page(body: &str, link: Option<&str>, params: &PageParams) -> Page<Account> {
        let instance = Instance::parse("https://nodus.example").expect("valid instance");
        let transport = FixedResponse::new(HttpResponse {
            status: 200,
            retry_after_s: None,
            link: link.map(str::to_owned),
            backfill_pending: false,
            body: body.as_bytes().to_vec(),
        });
        let client = RestInstance::with_transport(&instance, "token", transport);
        let request = client.get(
            client
                .page_url("/api/v1/accounts/1/followers", params)
                .expect("valid page url"),
        );
        block_on(client.fetch_page(request, params)).expect("page decodes")
    }

    #[test]
    fn pending_backfill_page_keeps_its_cursor_and_pending_flag() {
        let instance = Instance::parse("https://nodus.example").expect("valid instance");
        let transport = FixedResponse::new(HttpResponse {
            status: 200,
            retry_after_s: None,
            link: None,
            backfill_pending: true,
            body: SHORT_ACCOUNT_PAGE.as_bytes().to_vec(),
        });
        let client = RestInstance::with_transport(&instance, "token", transport);
        let params = PageParams::after("cursor-1", 20);
        let request = client.get(
            client
                .page_url("/api/v1/accounts/1/statuses", &params)
                .expect("valid page url"),
        );
        let page: Page<Account> =
            block_on(client.fetch_page(request, &params)).expect("page decodes");
        assert!(page.backfill_pending);
        assert_eq!(
            page.next_max_id.as_deref(),
            Some("cursor-1"),
            "a pending empty page retains the cursor that asked for it instead of ending"
        );
    }

    #[test]
    fn link_next_cursor_replaces_item_id_for_join_table_pages() {
        let link = concat!(
            "<https://nodus.example/api/v1/accounts/1/followers?max_id=987654>",
            "; rel=\"next\""
        );
        let page = fetch_account_page(ACCOUNT_PAGE, Some(link), &PageParams::first(2));
        assert_eq!(
            page.items
                .iter()
                .map(|account| account.id.as_str())
                .collect::<Vec<_>>(),
            vec!["10", "11"]
        );
        assert_eq!(page.next_max_id.as_deref(), Some("987654"));
    }

    #[test]
    fn short_filtered_page_uses_link_next_cursor() {
        let link = "</api/v1/accounts/1/followers?max_id=555>; rel=\"next\"";
        let page = fetch_account_page(SHORT_ACCOUNT_PAGE, Some(link), &PageParams::first(20));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next_max_id.as_deref(), Some("555"));
    }

    #[test]
    fn final_page_with_only_a_prev_link_has_no_next_cursor() {
        let link = concat!(
            "<https://nodus.example/api/v1/accounts/1/followers?max_id=1>",
            "; rel=\"prev\""
        );
        let page = fetch_account_page(ACCOUNT_PAGE, Some(link), &PageParams::first(2));
        assert_eq!(page.next_max_id, None);
    }

    #[test]
    fn link_parser_selects_next_when_prev_comes_first() {
        let link = concat!(
            "<https://nodus.example/api/v1/accounts/1/followers?max_id=1>; rel=\"prev\", ",
            "<https://nodus.example/api/v1/accounts/1/followers?max_id=2>; rel=\"next\""
        );
        let page = fetch_account_page(ACCOUNT_PAGE, Some(link), &PageParams::first(2));
        assert_eq!(page.next_max_id.as_deref(), Some("2"));
    }

    #[test]
    fn link_next_cursor_accepts_absolute_and_relative_targets() {
        let base = Url::parse("https://nodus.example/api/v1/accounts/1/followers?limit=20")
            .expect("valid url");
        for target in [
            "https://nodus.example/api/v1/accounts/1/followers?max_id=42",
            "/api/v1/accounts/1/followers?max_id=42",
            "?max_id=42",
        ] {
            let header = format!("<{target}>; rel=\"next\"");
            assert_eq!(
                next_max_id_from_link(&header, &base).as_deref(),
                Some("42"),
                "target {target:?}"
            );
        }
    }

    #[test]
    fn page_without_link_header_keeps_last_item_fallback() {
        let full = fetch_account_page(ACCOUNT_PAGE, None, &PageParams::first(2));
        assert_eq!(full.next_max_id.as_deref(), Some("11"));

        let short = fetch_account_page(SHORT_ACCOUNT_PAGE, None, &PageParams::first(20));
        assert_eq!(short.next_max_id, None);

        let unlimited = fetch_account_page(ACCOUNT_PAGE, None, &PageParams::default());
        assert_eq!(
            unlimited.next_max_id, None,
            "without a limit a page is not known to be full, so no cursor is fabricated"
        );
    }

    #[test]
    fn link_next_cursor_accepts_until_id_aliases_and_ignores_unknown_cursors() {
        for target in [
            "/api/v1/accounts/1/followers?until_id=77",
            "/api/v1/accounts/1/followers?untilId=77",
            "/api/v1/accounts/1/followers?max_id=77",
        ] {
            let header = format!("<{target}>; rel=\"next\"");
            let page = fetch_account_page(ACCOUNT_PAGE, Some(&header), &PageParams::first(2));
            assert_eq!(page.next_max_id.as_deref(), Some("77"), "target {target:?}");
        }

        let page = fetch_account_page(
            ACCOUNT_PAGE,
            Some("</api/v1/accounts/1/followers?page=2>; rel=\"next\""),
            &PageParams::first(2),
        );
        assert_eq!(
            page.next_max_id, None,
            "an unknown cursor form ends the crawl instead of guessing"
        );
    }

    #[test]
    fn every_request_carries_contract_version_and_instance_host() {
        let instance = Instance::parse("https://nodus.example/sub").expect("valid instance");
        for (token, expected_auth) in [("", None), ("secret-token", Some("Bearer secret-token"))] {
            let client = RestInstance::with_transport(&instance, token, DummyTransport);
            let request = client.get(
                Url::parse("https://nodus.example/sub/api/v1/accounts/1/statuses")
                    .expect("valid url"),
            );
            let header = |name: &str| {
                request
                    .headers
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_str())
            };
            assert_eq!(
                header(CONTRACT_HEADER),
                Some(nodus_shared::CONTRACT_VERSION)
            );
            assert_eq!(header(INSTANCE_HEADER), Some("nodus.example"));
            assert_eq!(header("Authorization"), expected_auth);
            assert!(
                request
                    .headers
                    .iter()
                    .all(|(name, _)| name != "Authorization" || !token.is_empty()),
                "an anonymous read must not present an empty credential"
            );
        }
    }

    #[test]
    fn stream_url_maps_https_to_wss_and_http_to_ws() {
        let https = Instance::parse("https://mastodon.example/sub").expect("valid https");
        let secure_client = RestInstance::with_transport(&https, "secret-token", DummyTransport);
        assert_eq!(
            secure_client
                .stream_url(StreamKind::User)
                .expect("wss stream url")
                .as_str(),
            "wss://mastodon.example/sub/api/v1/streaming?stream=user&access_token=secret-token"
        );

        let http = Instance::parse("http://localhost:3000").expect("valid loopback http");
        let local_client = RestInstance::with_transport(&http, "secret-token", DummyTransport);
        assert_eq!(
            local_client
                .stream_url(StreamKind::Local)
                .expect("ws stream url")
                .as_str(),
            "ws://localhost:3000/api/v1/streaming?stream=local&access_token=secret-token"
        );

        let loopback_ip = Instance::parse("http://127.0.0.1:4000/prefix").expect("valid loopback");
        let loopback_client = RestInstance::with_transport(&loopback_ip, "tok", DummyTransport);
        assert_eq!(
            loopback_client
                .stream_url(StreamKind::Federated)
                .expect("ws stream url")
                .as_str(),
            "ws://127.0.0.1:4000/prefix/api/v1/streaming?stream=federated&access_token=tok"
        );
    }

    #[test]
    fn url_preserves_base_prefix_and_rejects_dot_segments() {
        let instance = Instance::parse("https://mastodon.example/sub/").expect("valid");
        let client = RestInstance::with_transport(&instance, "tok", DummyTransport);
        assert_eq!(
            client.url("/api/v1/timelines/home").unwrap().as_str(),
            "https://mastodon.example/sub/api/v1/timelines/home"
        );
        assert!(client.url("/api/v1/../admin").is_err());
        assert!(
            client
                .url_segments(&["api", "v1", "statuses", ".."])
                .is_err()
        );
        assert!(client.url_segments(&["api", "v1", "statuses", ""]).is_err());
    }

    #[test]
    fn offset_cursor_round_trips_through_page_url_and_link_header() {
        let instance = Instance::parse("https://nodus.example").expect("valid instance");
        let params = PageParams::after("offset:40", 40);
        let client = RestInstance::with_transport(&instance, "tok", DummyTransport);
        let url = client
            .page_url("/api/v1/accounts/1/followers", &params)
            .expect("valid page url");
        assert_eq!(
            url.as_str(),
            "https://nodus.example/api/v1/accounts/1/followers?limit=40&offset=40"
        );

        let page = fetch_account_page(
            ACCOUNT_PAGE,
            Some(r#"</api/v1/accounts/1/followers?offset=40&limit=40&filter=remote>; rel="next""#),
            &PageParams::first(40),
        );
        assert_eq!(page.next_max_id.as_deref(), Some("offset:40"));
    }

    #[test]
    fn empty_page_params_leave_no_trailing_separator() {
        let instance = Instance::parse("https://nodus.example").expect("valid instance");
        let client = RestInstance::with_transport(&instance, "tok", DummyTransport);
        let url = client
            .page_url("/api/v1/accounts/1/statuses", &PageParams::default())
            .expect("valid url");
        assert_eq!(
            url.as_str(),
            "https://nodus.example/api/v1/accounts/1/statuses"
        );
    }
}
