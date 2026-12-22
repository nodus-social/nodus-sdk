//! Typed access to the Nodus performance surface.
//!
//! The wire types are `nodus-protocol`'s, matching the bodies `nodus-backend`
//! serves: a batch carries semantic `method` calls and answers `value` and `error`
//! per call id, and sync is a forward diff from a hash the client already holds.
//! Only `BatchResult::value` stays JSON, because the client decodes the value it
//! asked for and nothing else.

use core::fmt;

use reqwest::Client;
use reqwest::RequestBuilder;
use reqwest::header::{ACCEPT, HeaderMap, RETRY_AFTER};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use nodus_client_core::{Error, Instance, Result};
pub use nodus_protocol::{
    BatchCall, BatchResponse, BatchResult, Capabilities, Feature, StateSyncRequest, SyncDiff,
    SyncEvent, SyncRoot, SyncStatus, Verb,
};

/// Seconds to wait when the server rate-limits us without a `Retry-After`.
///
/// The same fallback the recommendation transport uses: long enough for a limiter
/// window to clear, short enough that a caller retrying on the instance's terms
/// does not stall for minutes.
const DEFAULT_RETRY_AFTER_S: u32 = 60;

/// How much of an unexpected error body is kept in the error message.
const MAX_ERROR_BODY: usize = 200;

/// The Nodus-native client.
#[derive(Clone)]
pub struct NodusClient {
    base: Url,
    token: String,
    http: Client,
}

impl fmt::Debug for NodusClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NodusClient")
            .field("base", &self.base.as_str())
            .field("token", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl NodusClient {
    /// Build a client for one instance and token.
    ///
    /// An empty token is an anonymous client: the `Authorization` header is omitted
    /// rather than sent with an empty bearer value.
    ///
    /// # Panics
    ///
    /// Panics when the TLS backend cannot be initialised.
    #[must_use]
    pub fn new(instance: &Instance, token: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent(concat!("nodus-client-sdk/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("the platform TLS backend initialises");
        Self {
            base: instance.base.clone(),
            token: token.into(),
            http,
        }
    }

    fn url(&self, path: &str) -> Result<Url> {
        endpoint_url(&self.base, path)
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        let request = request.header(ACCEPT, "application/json");
        if self.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }

    async fn decode<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let response = self
            .authorize(request)
            .send()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        let status = response.status();
        let retry_after_s = retry_after_s(response.headers());
        let body = response
            .bytes()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body);
            return Err(status_error(status.as_u16(), retry_after_s, &text));
        }
        serde_json::from_slice(&body).map_err(|error| Error::Decode(error.to_string()))
    }

    /// Read the server's capabilities.
    ///
    /// # Errors
    ///
    /// Returns a transport, status or decode error.
    pub async fn capabilities(&self) -> Result<Capabilities> {
        let value: Value = self
            .decode(self.http.get(self.url("/api/v1/nodus/capabilities")?))
            .await?;
        Capabilities::from_meta(&value).map_err(|error| Error::Decode(error.to_string()))
    }

    /// Run ordered batch calls.
    ///
    /// Every call is answered, in request order: a call that failed has
    /// `value: null` and a sentence in `error` while its neighbours still answer.
    ///
    /// # Errors
    ///
    /// Returns a transport, status or decode error for the batch request itself; a
    /// failure inside one call is in its [`BatchResult`].
    pub async fn batch(&self, calls: &[BatchCall]) -> Result<BatchResponse> {
        self.decode(self.http.post(self.url("/api/v1/nodus/batch")?).json(calls))
            .await
    }

    /// The current root of a collection.
    ///
    /// # Errors
    ///
    /// Returns a transport, status or decode error.
    pub async fn sync_root(&self, collection: &str) -> Result<SyncRoot> {
        let mut url = self.url("/api/v1/nodus/sync/root")?;
        url.query_pairs_mut().append_pair("collection", collection);
        self.decode(self.http.get(url)).await
    }

    /// Ask for events after a known root.
    ///
    /// `since` is a hash from a previous [`SyncDiff::to`] or [`SyncRoot::hash`]; an
    /// empty one is rejected by the server. A `409 Conflict` means `since` is no
    /// longer in the collection's retained history: the histories diverged, so the
    /// caller must fetch the collection and re-root with [`Self::sync_root`] instead
    /// of retrying the same cursor. It surfaces as [`Error::Status`] with status
    /// `409`, carrying the server's `{"error": …}` sentence.
    ///
    /// # Errors
    ///
    /// Returns a transport, status or decode error; `409` is the documented
    /// divergence.
    pub async fn sync_diff(&self, collection: &str, since: &str) -> Result<SyncDiff> {
        let body = StateSyncRequest::new(collection, since);
        self.decode(
            self.http
                .post(self.url("/api/v1/nodus/sync/diff")?)
                .json(&body),
        )
        .await
    }
}

/// Appends `path` to the instance base, keeping any path prefix the base carries.
///
/// `Url::join` would replace the last prefix segment unless the base ended in `/`,
/// silently dropping a deployment mounted under a sub-path. Every segment is
/// appended instead, and `.`/`..` are refused so a caller cannot escape the base.
fn endpoint_url(base: &Url, path: &str) -> Result<Url> {
    let mut url = base.clone();
    {
        let mut segments = url.path_segments_mut().map_err(|()| {
            Error::Transport("the instance base cannot carry path segments".to_owned())
        })?;
        segments.pop_if_empty();
        for segment in path.split('/').filter(|segment| !segment.is_empty()) {
            if matches!(segment, "." | "..") {
                return Err(Error::Transport(format!(
                    "invalid path segment {segment:?}"
                )));
            }
            segments.push(segment);
        }
    }
    Ok(url)
}

/// The status-to-error table, kept free of the request so tests can drive it.
///
/// `401` and `403` collapse to [`Error::Unauthorized`] because both send the user
/// back through authorisation; `429` honours `Retry-After`; every other status keeps
/// its code and the server's `{"error": …}` sentence. A `409` from the diff route is
/// therefore [`Error::Status`] with status `409`: history diverged and the caller
/// must refetch and re-root rather than retry the same cursor.
fn status_error(status: u16, retry_after_s: Option<u32>, body: &str) -> Error {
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

/// Best-effort extraction of the server's error text.
///
/// `nodus-backend` answers `{"error": "…"}`; a proxy in front of it may answer HTML,
/// so a slice of whatever arrived is more useful in a log than an empty string. The
/// slice is capped so a huge body cannot flood the message.
fn error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return message.to_owned();
        }
    }
    let trimmed = body.trim();
    if trimmed.len() <= MAX_ERROR_BODY {
        return trimmed.to_owned();
    }
    let mut cut = MAX_ERROR_BODY;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &trimmed[..cut])
}

/// Reads `Retry-After` as integer seconds.
///
/// The header may be an HTTP date, which this client does not parse; the default in
/// [`status_error`] is the safer answer.
fn retry_after_s(headers: &HeaderMap) -> Option<u32> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_read_feature_names() {
        let answer = Capabilities::from_meta(&serde_json::json!({
            "contract": "nodus-1",
            "features": ["batch", "events", "state_sync"]
        }))
        .expect("capabilities");
        assert!(answer.supports(Feature::Batch));
        assert!(answer.supports(Feature::Events));
        assert!(!answer.supports(Feature::SyncToken));
    }

    #[test]
    fn a_diff_decodes_the_backend_body() {
        let diff: SyncDiff = serde_json::from_value(serde_json::json!({
            "collection": "timeline:local",
            "from": "9f2c",
            "to": "41ab",
            "events": [{ "id": "01J", "kind": "status", "payload": { "status_id": "01JS" } }]
        }))
        .expect("diff");
        assert_eq!(diff.collection, "timeline:local");
        assert_eq!(diff.from, "9f2c");
        assert_eq!(diff.to, "41ab");
        assert_eq!(diff.events.len(), 1);
        assert_eq!(diff.events[0].kind, "status");
    }

    #[test]
    fn the_base_path_prefix_survives_endpoint_appending() {
        for (base, path, expected) in [
            (
                "https://example.social",
                "/api/v1/nodus/batch",
                "https://example.social/api/v1/nodus/batch",
            ),
            (
                "https://example.social/sub",
                "/api/v1/nodus/capabilities",
                "https://example.social/sub/api/v1/nodus/capabilities",
            ),
            (
                "https://example.social/sub/",
                "/api/v1/nodus/sync/diff",
                "https://example.social/sub/api/v1/nodus/sync/diff",
            ),
            (
                "http://localhost:3000",
                "/api/v1/nodus/sync/root",
                "http://localhost:3000/api/v1/nodus/sync/root",
            ),
        ] {
            let instance = Instance::parse(base).expect("instance");
            assert_eq!(
                endpoint_url(&instance.base, path).expect("url").as_str(),
                expected
            );
        }
        let instance = Instance::parse("https://example.social").expect("instance");
        assert!(endpoint_url(&instance.base, "/api/v1/../escape").is_err());
    }

    #[test]
    fn the_error_table_maps_each_status_the_backend_answers() {
        assert!(matches!(status_error(401, None, ""), Error::Unauthorized));
        assert!(matches!(status_error(403, None, ""), Error::Unauthorized));
        assert!(matches!(
            status_error(429, Some(30), ""),
            Error::RateLimited { retry_after_s: 30 }
        ));
        assert!(matches!(
            status_error(429, None, ""),
            Error::RateLimited {
                retry_after_s: DEFAULT_RETRY_AFTER_S
            }
        ));
        assert!(matches!(
            status_error(
                409,
                None,
                r#"{"error":"history diverged; fetch the timeline and re-root"}"#
            ),
            Error::Status { status: 409, message }
                if message == "history diverged; fetch the timeline and re-root"
        ));
        assert!(matches!(
            status_error(422, None, r#"{"error":"unknown collection"}"#),
            Error::Status { status: 422, message } if message == "unknown collection"
        ));
        assert!(matches!(
            status_error(502, None, "  <html>bad gateway</html>  "),
            Error::Status { status: 502, message } if message == "<html>bad gateway</html>"
        ));
    }

    #[test]
    fn an_unexpected_error_body_is_bounded_before_it_enters_the_message() {
        let long = "x".repeat(MAX_ERROR_BODY + 20);
        let message = error_message(&long);
        assert_eq!(message.chars().count(), MAX_ERROR_BODY + 1);
        assert!(message.ends_with('…'));
    }

    #[test]
    fn retry_after_is_read_as_integer_seconds() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, "45".parse().expect("header"));
        assert_eq!(retry_after_s(&headers), Some(45));
        headers.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2026 07:28:00 GMT".parse().expect("header"),
        );
        assert_eq!(retry_after_s(&headers), None);
        assert_eq!(retry_after_s(&HeaderMap::new()), None);
    }

    #[test]
    fn an_empty_token_sends_no_authorization_header() {
        let instance = Instance::parse("https://example.social").expect("instance");
        let anonymous = NodusClient::new(&instance, "");
        let request = anonymous
            .authorize(
                anonymous
                    .http
                    .get(anonymous.url("/api/v1/nodus/sync/root").expect("url")),
            )
            .build()
            .expect("request");
        assert!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .is_none()
        );

        let signed = NodusClient::new(&instance, "super-secret-bearer-token");
        let request = signed
            .authorize(
                signed
                    .http
                    .get(signed.url("/api/v1/nodus/capabilities").expect("url")),
            )
            .build()
            .expect("request");
        assert_eq!(
            request
                .headers()
                .get(reqwest::header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer super-secret-bearer-token")
        );
    }

    #[test]
    fn debug_redacts_the_bearer_token() {
        let instance = Instance::parse("https://example.social").expect("instance");
        let client = NodusClient::new(&instance, "super-secret-bearer-token");
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("super-secret-bearer-token"));
        assert!(rendered.contains("<redacted>"));
    }
}
