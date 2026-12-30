//! The canonical Nodus client protocol, REST/WS/SSE transports, and extensions.
//!
//! Nodus is the source of truth for every capability and endpoint the SDK supports.
//! Compatibility adapters (`nodus-mastodon`, `nodus-misskey`) build on top of this
//! crate's shared [`rest`] transport and error/pagination primitives rather than the
//! other way around.
//!
//! # Transports
//!
//! Default features keep this crate transport-free so `nodus-state` and
//! `nodus-runtime` never pull in `reqwest` or `web-sys`. Enable:
//! - `native` for [`HttpInstance`] / [`NodusHttpInstance`] over [`ReqwestTransport`];
//! - `wasm` (on `wasm32`) for [`BrowserInstance`] / [`NodusBrowserInstance`] over [`GlooTransport`].

pub mod active;
pub mod baseline;
pub mod batch;
pub mod capabilities;
pub mod client_sync;
pub mod events;
pub mod feature;
pub mod plan;
pub mod rest;
pub mod state_sync;
pub mod unsupported;

#[cfg(feature = "native")]
pub mod native;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub mod wasm;

pub use nodus_client_core::model::*;
pub use nodus_client_core::{
    AppRegistration, Error, Instance, InstanceApi, Result, Streaming, SyncApi, actions, api, model,
    sync_api,
};

pub use active::ActiveFeatures;
pub use batch::{BatchCall, BatchResponse, BatchResult, Verb};
pub use capabilities::{Capabilities, Provider};
pub use client_sync::{
    CLIENT_SYNC_PATH, CLIENT_SYNC_PROTOCOL, ClientSyncCommand, ServerSyncFrame, SyncTopic,
    SyncTopicParseError,
};
pub use events::{Event, EventKind, Subscription};
pub use feature::Feature;
pub use plan::{Need, Plan, Surface, choose};
pub use rest::{
    DEFAULT_RETRY_AFTER_S, HttpRequest, HttpResponse, MAX_ERROR_BODY, Method, NodusInstance,
    RestInstance, Token, Transport,
};
pub use state_sync::{StateSyncRequest, SyncDiff, SyncEvent, SyncRoot, SyncStatus};

#[cfg(feature = "native")]
pub use native::{HttpInstance, NodusHttpInstance, ReqwestTransport};
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub use wasm::{BrowserInstance, GlooTransport, NodusBrowserInstance};

/// The header carrying the contract version on every Nodus call.
pub const CONTRACT_HEADER: &str = "X-Contract-Version";

/// The header naming the instance a token belongs to.
///
/// Our API verifies a Mastodon token against the instance that issued it, so the
/// request has to say which instance that is; an instance URL taken from the token's
/// own account would need a network round trip before authentication.
pub const INSTANCE_HEADER: &str = "X-Instance-Host";
