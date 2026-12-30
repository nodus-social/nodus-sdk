//! Wire contract shared by the Nodus client and server.
//!
//! This crate must stay free of I/O, async runtimes and platform-specific
//! dependencies: it is compiled for both `x86_64` (the API) and
//! `wasm32-unknown-unknown` (the Leptos client).
//!
//! Compatibility rules:
//!
//! * additive only within a minor version — new fields are optional and
//!   `#[serde(default)]`;
//! * a field is never removed or renamed inside a minor;
//! * [`CONTRACT_VERSION`] is bumped together with the git tag used by
//!   `backend` and `web`.

use serde::{Deserialize, Serialize};

/// Version of the wire contract implemented by this build.
///
/// The API reports this in `GET /api/v1/meta`; clients send it as
/// `X-Contract-Version`. Bump the minor for additive changes, the major for
/// breaking ones.
pub const CONTRACT_VERSION: &str = "0.1.0";

/// Oldest contract version this build still accepts from a client.
///
/// Raised only on a major change, once the server no longer honours the old
/// semantics. A client that sends `X-Contract-Version` below this value receives
/// `426 client_too_old` and must be updated. See `sdk/docs/03-contract.md`.
pub const MIN_CONTRACT_VERSION: &str = "0.1.0";

/// Public capability description served at `GET /api/v1/meta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// Version of our HTTP API.
    pub api: String,
    /// Contract version this server serializes with.
    pub contract: String,
    /// Oldest contract version this server still accepts.
    pub min_contract: String,
    /// Capability flags the client gates UI on.
    pub features: Vec<String>,
}

/// Standard error envelope for every non-2xx response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    /// Machine-readable error.
    pub error: ApiError,
}

/// Machine-readable error details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// Stable code, e.g. `rate_limited`.
    pub code: String,
    /// Human-readable message; not stable, do not parse.
    pub message: String,
    /// Seconds to wait before retrying, for `rate_limited`.
    #[serde(default)]
    pub retry_after_s: Option<u32>,
}
