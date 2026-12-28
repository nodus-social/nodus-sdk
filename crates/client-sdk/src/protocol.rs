//! Protocol detection for instances that expose more than one API.
//!
//! The client never assumes a server speaks the API it was built for. It probes the
//! documents a server already publishes, then picks the richest surface the server
//! actually implements. Nodus is preferred, Misskey is next (its endpoint set is
//! larger than Mastodon's for notes), and Mastodon is the compatibility floor.

use serde_json::Value;

#[cfg(any(
    all(feature = "native", not(target_arch = "wasm32")),
    target_arch = "wasm32"
))]
use nodus_client_core::Instance;

/// One API dialect a server can expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Protocol {
    /// Nodus-native performance surface (`/api/v1/nodus/*`).
    Nodus,
    /// Misskey client API (`/api/*`, body token `i`).
    Misskey,
    /// Mastodon client API (`/api/v1/*`, bearer token).
    Mastodon,
}

/// Evidence gathered from the instance documents.
///
/// Each field is the raw document, not a parsed model: detection must keep working when
/// a server adds fields, and a client should not fail to identify a server just because
/// its own typed decoder is older than the server.
#[derive(Debug, Clone, Default)]
pub struct Probe<'a> {
    /// `/api/v1/nodus/capabilities`, when the server answered.
    pub nodus: Option<&'a Value>,
    /// `/api/v1/instance` or `/api/v2/instance`, when the server answered.
    pub mastodon: Option<&'a Value>,
    /// `/api/meta`, when the server answered.
    pub misskey: Option<&'a Value>,
}

impl Probe<'_> {
    /// Chooses the protocol with the most evidence.
    ///
    /// A Nodus document only counts when it carries a non-empty contract, because a
    /// generic 404 page or an empty object is not an implementation. Misskey's meta is
    /// identified by `maxNoteTextLength` (camelCase) or `max_note_text_length`, which a
    /// Mastodon instance never publishes. Mastodon is the fallback whenever its
    /// instance document is present.
    #[must_use]
    pub fn detect(&self) -> Option<Protocol> {
        if self.nodus.is_some_and(is_nodus) {
            return Some(Protocol::Nodus);
        }
        if self.misskey.is_some_and(is_misskey) {
            return Some(Protocol::Misskey);
        }
        if self.mastodon.is_some_and(is_mastodon) {
            return Some(Protocol::Mastodon);
        }
        None
    }
}

/// Whether a document is a Nodus capabilities answer.
#[must_use]
pub fn is_nodus(value: &Value) -> bool {
    value
        .get("contract")
        .and_then(Value::as_str)
        .is_some_and(|contract| !contract.trim().is_empty())
        && value.get("features").and_then(Value::as_array).is_some()
}

/// Whether a document is Misskey's `/api/meta`.
#[must_use]
pub fn is_misskey(value: &Value) -> bool {
    value.get("maxNoteTextLength").is_some() || value.get("max_note_text_length").is_some()
}

/// Whether a document is a Mastodon `/api/v1/instance` or `/api/v2/instance`.
#[must_use]
pub fn is_mastodon(value: &Value) -> bool {
    let has_non_empty_str = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };
    has_non_empty_str("version") || has_non_empty_str("domain") || has_non_empty_str("uri")
}

/// The endpoints a chosen protocol uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoints {
    /// Timeline path.
    pub timeline: &'static str,
    /// Instance metadata path.
    pub instance: &'static str,
    /// Whether the protocol takes a bearer token rather than a body `i` field.
    pub bearer: bool,
}

impl Protocol {
    /// A human-readable name for settings screens.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nodus => "Nodus",
            Self::Misskey => "Misskey",
            Self::Mastodon => "Mastodon",
        }
    }

    /// Whether this protocol natively supports server-side profile post and graph queries.
    #[must_use]
    pub const fn supports_server_profile_queries(self) -> bool {
        matches!(self, Self::Nodus)
    }

    /// The paths and token style for this protocol.
    #[must_use]
    pub const fn endpoints(self) -> Endpoints {
        match self {
            Self::Nodus => Endpoints {
                timeline: "/api/v1/nodus/batch",
                instance: "/api/v1/nodus/capabilities",
                bearer: true,
            },
            Self::Misskey => Endpoints {
                timeline: "/api/notes/timeline",
                instance: "/api/meta",
                bearer: false,
            },
            Self::Mastodon => Endpoints {
                timeline: "/api/v1/timelines/home",
                instance: "/api/v2/instance",
                bearer: true,
            },
        }
    }
}

/// Fetches the capability documents from `base` and returns the protocol to use.
///
/// A failed request is evidence of absence, not an error: an instance that does not
/// answer `/api/meta` is still a Mastodon instance if `/api/v2/instance` answered. Older
/// Mastodon-compatible servers publish only `/api/v1/instance`, so that route is the
/// fallback when `/api/v2/instance` does not answer with a Mastodon document.
///
/// A non-empty base is validated through [`Instance::parse`] before any request.
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub async fn detect(base: &str) -> Option<Protocol> {
    let base = probe_base(base)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .user_agent(concat!("nodus-client-sdk/", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()?;
    let nodus = fetch(&client, &format!("{base}/api/v1/nodus/capabilities")).await;
    let misskey = post_json(&client, &format!("{base}/api/meta")).await;
    let mastodon = match fetch(&client, &format!("{base}/api/v2/instance")).await {
        Some(document) if is_mastodon(&document) => Some(document),
        _ => fetch(&client, &format!("{base}/api/v1/instance")).await,
    };
    Probe {
        nodus: nodus.as_ref(),
        mastodon: mastodon.as_ref(),
        misskey: misskey.as_ref(),
    }
    .detect()
}

/// Fetches the same documents from the browser. A failed request is absence, not an
/// error, for the same reason as the native probe. An empty base is kept as a
/// same-origin probe relative to the page's own origin.
#[cfg(target_arch = "wasm32")]
pub async fn detect(base: &str) -> Option<Protocol> {
    let base = probe_base(base)?;
    let nodus = fetch_wasm(&format!("{base}/api/v1/nodus/capabilities")).await;
    let misskey = post_json_wasm(&format!("{base}/api/meta")).await;
    let mastodon = match fetch_wasm(&format!("{base}/api/v2/instance")).await {
        Some(document) if is_mastodon(&document) => Some(document),
        _ => fetch_wasm(&format!("{base}/api/v1/instance")).await,
    };
    Probe {
        nodus: nodus.as_ref(),
        mastodon: mastodon.as_ref(),
        misskey: misskey.as_ref(),
    }
    .detect()
}

/// The Nodus capability names this server advertises.
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub async fn capabilities(base: &str) -> Vec<String> {
    let Some(base) = probe_base(base) else {
        return Vec::new();
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return Vec::new();
    };
    fetch(&client, &format!("{base}/api/v1/nodus/capabilities"))
        .await
        .map(|value| feature_names(&value))
        .unwrap_or_default()
}

/// The Nodus capability names this server advertises, from the browser.
#[cfg(target_arch = "wasm32")]
pub async fn capabilities(base: &str) -> Vec<String> {
    let Some(base) = probe_base(base) else {
        return Vec::new();
    };
    fetch_wasm(&format!("{base}/api/v1/nodus/capabilities"))
        .await
        .map(|value| feature_names(&value))
        .unwrap_or_default()
}

/// Normalises a probe base and rejects unsafe schemes and non-loopback plain HTTP.
///
/// An empty base, or a bare `/`, is valid only in the browser, where the probe resolves
/// against the page's own origin; a native caller must name the instance it is probing.
#[cfg(any(
    all(feature = "native", not(target_arch = "wasm32")),
    target_arch = "wasm32"
))]
fn probe_base(base: &str) -> Option<String> {
    let trimmed = base.trim();
    if cfg!(target_arch = "wasm32") && trimmed.trim_matches('/').is_empty() {
        return Some(String::new());
    }
    Instance::parse(trimmed)
        .ok()
        .map(|instance| instance.base.as_str().trim_end_matches('/').to_owned())
}

#[cfg(any(
    all(feature = "native", not(target_arch = "wasm32")),
    target_arch = "wasm32"
))]
fn feature_names(value: &Value) -> Vec<String> {
    value
        .get("features")
        .and_then(Value::as_array)
        .map(|features| {
            features
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
async fn fetch_wasm(url: &str) -> Option<Value> {
    let response = gloo_net::http::Request::get(url).send().await.ok()?;
    if !response.ok() {
        return None;
    }
    let text = response.text().await.ok()?;
    serde_json::from_str(&text).ok()
}

/// The Misskey meta probe: its endpoint answers `GET` with `405`, so it takes `POST`
/// with an empty JSON object.
#[cfg(target_arch = "wasm32")]
async fn post_json_wasm(url: &str) -> Option<Value> {
    let request = gloo_net::http::Request::post(url)
        .header("content-type", "application/json")
        .body("{}")
        .ok()?;
    let response = request.send().await.ok()?;
    if !response.ok() {
        return None;
    }
    let text = response.text().await.ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
async fn fetch(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

/// The Misskey meta probe: its endpoint answers `GET` with `405`, so it takes `POST`
/// with an empty JSON object.
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
async fn post_json(client: &reqwest::Client, url: &str) -> Option<Value> {
    let response = client
        .post(url)
        .json(&serde_json::json!({}))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn nodus_wins_when_its_contract_is_present() {
        let nodus = json!({ "contract": "0.1.0", "features": ["batch"] });
        let probe = Probe {
            nodus: Some(&nodus),
            ..Probe::default()
        };
        assert_eq!(probe.detect(), Some(Protocol::Nodus));
        assert!(Protocol::Nodus.endpoints().bearer);
    }

    #[test]
    fn an_empty_object_is_not_a_nodus_server() {
        let empty = json!({});
        let mastodon = json!({ "version": "4.3.0" });
        let probe = Probe {
            nodus: Some(&empty),
            mastodon: Some(&mastodon),
            ..Probe::default()
        };
        assert_eq!(probe.detect(), Some(Protocol::Mastodon));
    }

    #[test]
    fn misskey_is_detected_from_its_meta_document() {
        let misskey = json!({ "maxNoteTextLength": 3000 });
        let probe = Probe {
            misskey: Some(&misskey),
            ..Probe::default()
        };
        assert_eq!(probe.detect(), Some(Protocol::Misskey));
        assert!(!Protocol::Misskey.endpoints().bearer);
    }

    #[test]
    fn a_mastodon_instance_uses_the_compatibility_endpoints() {
        let mastodon = json!({ "version": "4.3.0" });
        let probe = Probe {
            mastodon: Some(&mastodon),
            ..Probe::default()
        };
        assert_eq!(probe.detect(), Some(Protocol::Mastodon));
        assert_eq!(
            Protocol::Mastodon.endpoints().timeline,
            "/api/v1/timelines/home"
        );
    }

    #[test]
    fn no_document_means_no_detection() {
        assert_eq!(Probe::default().detect(), None);
    }

    #[test]
    fn an_empty_object_is_not_a_mastodon_server() {
        let empty = json!({});
        let blank_version = json!({ "version": "  " });
        assert_eq!(
            Probe {
                mastodon: Some(&empty),
                ..Probe::default()
            }
            .detect(),
            None
        );
        assert_eq!(
            Probe {
                mastodon: Some(&blank_version),
                ..Probe::default()
            }
            .detect(),
            None
        );
        let domain_only = json!({ "domain": "mastodon.social" });
        assert_eq!(
            Probe {
                mastodon: Some(&domain_only),
                ..Probe::default()
            }
            .detect(),
            Some(Protocol::Mastodon)
        );
    }

    #[cfg(all(feature = "native", not(target_arch = "wasm32")))]
    mod native_probe {
        use std::io::{Read, Write};
        use std::net::{Shutdown, TcpListener, TcpStream};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        use std::thread::{self, JoinHandle};
        use std::time::Duration;

        use serde_json::json;

        use super::super::*;

        /// One request as the stub instance saw it.
        #[derive(Debug, Clone, PartialEq, Eq)]
        struct Seen {
            method: String,
            path: String,
            content_type: Option<String>,
            body: String,
        }

        /// A loopback HTTP server that answers each request from a closure.
        struct Server {
            base: String,
            seen: Arc<Mutex<Vec<Seen>>>,
            stop: Arc<AtomicBool>,
            handle: Option<JoinHandle<()>>,
        }

        impl Server {
            fn start<F>(answer: F) -> Self
            where
                F: Fn(&Seen) -> (u16, String) + Send + 'static,
            {
                let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub instance");
                listener
                    .set_nonblocking(true)
                    .expect("nonblocking stub listener");
                let addr = listener.local_addr().expect("stub address");
                let seen = Arc::new(Mutex::new(Vec::new()));
                let stop = Arc::new(AtomicBool::new(false));
                let thread_seen = Arc::clone(&seen);
                let thread_stop = Arc::clone(&stop);
                let handle = thread::spawn(move || {
                    while !thread_stop.load(Ordering::Relaxed) {
                        let mut stream = match listener.accept() {
                            Ok((stream, _)) => stream,
                            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(2));
                                continue;
                            }
                            Err(_) => break,
                        };
                        stream.set_nonblocking(false).expect("blocking stub stream");
                        if let Some(request) = read_request(&mut stream) {
                            let (status, body) = answer(&request);
                            thread_seen
                                .lock()
                                .expect("seen requests lock")
                                .push(request);
                            respond(stream, status, &body);
                        }
                    }
                });
                Self {
                    base: format!("http://{addr}"),
                    seen,
                    stop,
                    handle: Some(handle),
                }
            }

            fn base(&self) -> &str {
                &self.base
            }

            fn seen(&self) -> Vec<Seen> {
                self.seen.lock().expect("seen requests lock").clone()
            }
        }

        impl Drop for Server {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Relaxed);
                if let Some(handle) = self.handle.take() {
                    let _ = handle.join();
                }
            }
        }

        fn read_request(stream: &mut TcpStream) -> Option<Seen> {
            stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 1024];
            let header_end = loop {
                let read = stream.read(&mut buffer).ok()?;
                if read == 0 {
                    return None;
                }
                bytes.extend_from_slice(&buffer[..read]);
                if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    break position + 4;
                }
            };
            let head = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
            let mut lines = head.split("\r\n");
            let mut request_line = lines.next()?.split_whitespace();
            let method = request_line.next()?.to_owned();
            let target = request_line.next()?;
            let path = target.split('?').next()?.to_owned();
            let mut content_length = 0_usize;
            let mut content_type = None;
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().ok()?;
                    } else if name.eq_ignore_ascii_case("content-type") {
                        content_type = Some(value.trim().to_owned());
                    }
                }
            }
            let mut body = bytes[header_end..].to_vec();
            while body.len() < content_length {
                let read = stream.read(&mut buffer).ok()?;
                if read == 0 {
                    break;
                }
                body.extend_from_slice(&buffer[..read]);
            }
            body.truncate(content_length);
            Some(Seen {
                method,
                path,
                content_type,
                body: String::from_utf8_lossy(&body).into_owned(),
            })
        }

        fn respond(mut stream: TcpStream, status: u16, body: &str) {
            let reason = match status {
                200 => "OK",
                404 => "Not Found",
                405 => "Method Not Allowed",
                _ => "Status",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(Shutdown::Both);
        }

        fn block_on<F: core::future::Future>(future: F) -> F::Output {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime")
                .block_on(future)
        }

        #[test]
        fn probe_base_validates_and_normalises() {
            assert_eq!(
                probe_base("mastodon.example").as_deref(),
                Some("https://mastodon.example")
            );
            assert_eq!(
                probe_base("http://127.0.0.1:3000/").as_deref(),
                Some("http://127.0.0.1:3000")
            );
            assert_eq!(probe_base("http://mastodon.example"), None);
            assert_eq!(probe_base("file:///etc/passwd"), None);
            assert_eq!(probe_base(""), None);
        }

        #[test]
        fn detect_and_capabilities_reject_unsafe_bases() {
            for bad in ["", "http://mastodon.example", "javascript://alert(1)"] {
                assert_eq!(block_on(detect(bad)), None, "base {bad:?}");
                assert!(
                    block_on(capabilities(bad)).is_empty(),
                    "capabilities for base {bad:?}"
                );
            }
        }

        #[test]
        fn misskey_is_detected_with_a_post_to_meta() {
            let server =
                Server::start(
                    |request| match (request.method.as_str(), request.path.as_str()) {
                        ("POST", "/api/meta")
                            if request.body == "{}"
                                && request.content_type.as_deref() == Some("application/json") =>
                        {
                            (200, json!({ "maxNoteTextLength": 3000 }).to_string())
                        }
                        ("GET", "/api/meta") => (405, "{}".to_owned()),
                        _ => (404, "{}".to_owned()),
                    },
                );

            assert_eq!(
                block_on(detect(server.base())),
                Some(Protocol::Misskey),
                "stub requests: {:?}",
                server.seen()
            );
            let seen = server.seen();
            let meta_probes: Vec<&Seen> = seen
                .iter()
                .filter(|request| request.path == "/api/meta")
                .collect();
            assert_eq!(meta_probes.len(), 1);
            assert_eq!(meta_probes[0].method, "POST");
            assert_eq!(meta_probes[0].body, "{}");
            assert_eq!(
                meta_probes[0].content_type.as_deref(),
                Some("application/json")
            );
        }

        #[test]
        fn mastodon_v1_instance_fallback_is_detected() {
            let server =
                Server::start(
                    |request| match (request.method.as_str(), request.path.as_str()) {
                        ("GET", "/api/v1/instance") => (
                            200,
                            json!({ "version": "3.5.0", "domain": "pleroma.example" }).to_string(),
                        ),
                        _ => (404, "{}".to_owned()),
                    },
                );

            assert_eq!(
                block_on(detect(server.base())),
                Some(Protocol::Mastodon),
                "stub requests: {:?}",
                server.seen()
            );
            let seen = server.seen();
            assert!(
                seen.iter()
                    .any(|request| request.method == "GET" && request.path == "/api/v2/instance")
            );
            assert!(
                seen.iter()
                    .any(|request| request.method == "GET" && request.path == "/api/v1/instance")
            );
        }

        #[test]
        fn mastodon_v2_instance_wins_when_it_answers_first() {
            let server =
                Server::start(
                    |request| match (request.method.as_str(), request.path.as_str()) {
                        ("GET", "/api/v2/instance") => {
                            (200, json!({ "version": "4.3.0" }).to_string())
                        }
                        ("GET", "/api/v1/instance") => (
                            200,
                            json!({ "version": "3.5.0", "domain": "pleroma.example" }).to_string(),
                        ),
                        _ => (404, "{}".to_owned()),
                    },
                );

            assert_eq!(
                block_on(detect(server.base())),
                Some(Protocol::Mastodon),
                "stub requests: {:?}",
                server.seen()
            );
            let seen = server.seen();
            assert!(
                seen.iter()
                    .any(|request| request.method == "GET" && request.path == "/api/v2/instance")
            );
            assert!(
                !seen
                    .iter()
                    .any(|request| request.path == "/api/v1/instance"),
                "v1 must not be probed when v2 answered: {seen:?}"
            );
        }

        #[test]
        fn mastodon_v1_fallback_is_probed_when_v2_is_not_a_mastodon_document() {
            let server =
                Server::start(
                    |request| match (request.method.as_str(), request.path.as_str()) {
                        ("GET", "/api/v2/instance") => (200, json!({}).to_string()),
                        ("GET", "/api/v1/instance") => (
                            200,
                            json!({ "version": "3.5.0", "domain": "pleroma.example" }).to_string(),
                        ),
                        _ => (404, "{}".to_owned()),
                    },
                );

            assert_eq!(
                block_on(detect(server.base())),
                Some(Protocol::Mastodon),
                "stub requests: {:?}",
                server.seen()
            );
            let seen = server.seen();
            assert!(
                seen.iter()
                    .any(|request| request.method == "GET" && request.path == "/api/v2/instance")
            );
            assert!(
                seen.iter()
                    .any(|request| request.method == "GET" && request.path == "/api/v1/instance")
            );
        }
    }
}
