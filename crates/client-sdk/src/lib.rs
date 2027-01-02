//! The Nodus client SDK.
//!
//! One state machine and command vocabulary for every client. The crate owns no
//! protocol logic: `nodus-client-core` defines the shared model and operation
//! traits, `nodus-runtime` runs the state machine, and `nodus-state` is the
//! observed tree. `ActivityPub`, Mastodon and Misskey are optional protocol
//! adapters around that core.
//!
//! ```text
//! web/mobile/desktop ──► nodus-client-sdk ──► runtime ──► state
//!                                                │          ▲
//!                                                └► persist ┘
//!                           client-core (model + traits)
//!                              ▲                 ▲
//!                     nodus-mastodon      nodus-misskey
//! ```
//!
//! [`Protocol`] and [`Probe`] turn the instance documents into a transport choice;
//! the caller then picks `nodus-mastodon`, `nodus-misskey`, or the Nodus surface.
//! Detection never replaces the compatibility fallback.

pub use nodus_client_core as core;
pub use nodus_client_core::model::{
    FollowListFilter, FollowListQuery, FollowListSort, FollowListView, ProfilePostFilter,
    ProfilePostQuery, ProfilePostSort, ProfilePostsView,
};
pub use nodus_client_core::{ErrorDisposition, InstanceApi};
pub use nodus_persist::{
    CacheEnvelope, CacheKey, CacheKeyKind, CachePolicy, MemoryPersistence, Persistence,
    PersistenceError, VersionedPersistence,
};
pub use nodus_runtime::{
    Answer, Budget, Clock, Drive, Driver, FixedClock, Headless, OnlineState, Plan, Reads,
    Scheduler, Sdk, SdkError, SendQueueReport, ShellSdk, StreamPhase, SyncService,
    SyncServiceState, SyncTick, SystemClock, Unavailable, UnavailableBackend, Want, WeakSdk,
    jittered_backoff, shell_sdk,
};
pub use nodus_state::{
    AppState, CacheLimits, CacheStats, Chunk, Command, GapToken, Handle, LinkedChunk,
    LocalEchoStatus, LruIndex, MAX_TRANSIENT_RETRIES, PaginationState, QueuedAction, QueuedItem,
    SendErrorKind, SendQueueState, Session, StreamState, Subscription, SyncIndicator,
    SyncIndicatorConfig, SyncIndicatorState, Timeline, TimelineKey, TimelinePage, TimelineRequest,
    VectorDiff, diff_slices,
};

pub use nodus_protocol::{
    BatchCall, BatchResponse, BatchResult, CLIENT_SYNC_PATH, CLIENT_SYNC_PROTOCOL, Capabilities,
    ClientSyncCommand, Feature, HttpRequest, HttpResponse, Method, NodusInstance, RestInstance,
    ServerSyncFrame, StateSyncRequest, SyncDiff, SyncEvent, SyncRoot, SyncStatus, SyncTopic,
    SyncTopicParseError, Token, Transport, Verb,
};

#[cfg(all(target_arch = "wasm32", feature = "wasm", feature = "mastodon"))]
pub use nodus_mastodon::MastodonBrowserInstance;
#[cfg(all(feature = "native", feature = "mastodon"))]
pub use nodus_mastodon::MastodonHttpInstance;
#[cfg(all(target_arch = "wasm32", feature = "wasm", feature = "misskey"))]
pub use nodus_misskey::MisskeyBrowserInstance;
#[cfg(all(feature = "native", feature = "misskey"))]
pub use nodus_misskey::MisskeyHttpInstance;
#[cfg(all(target_arch = "wasm32", feature = "wasm"))]
pub use nodus_protocol::{BrowserInstance, GlooTransport, NodusBrowserInstance};
#[cfg(feature = "native")]
pub use nodus_protocol::{HttpInstance, NodusHttpInstance, ReqwestTransport};

/// Detect which client API an instance speaks before opening a transport.
pub mod protocol;
pub use protocol::{Endpoints, Probe, Protocol};

/// Single Nodus-first polymorphic transport wrapping Nodus, Mastodon, and Misskey.
pub mod any;
pub use any::AnyInstance;

/// The Nodus-native performance surface.
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub mod nodus;
#[cfg(all(feature = "native", not(target_arch = "wasm32")))]
pub use nodus::NodusClient;

/// Mastodon compatibility adapter (enabled by default).
#[cfg(feature = "mastodon")]
pub use nodus_mastodon as mastodon;

/// Misskey compatibility adapter (enabled by default).
#[cfg(feature = "misskey")]
pub use nodus_misskey as misskey;

/// Pages other than timelines: notifications, messages, saved posts, people, search.
pub mod page {
    pub use nodus_state::page::*;
}

/// The clock port and its system/fixed adapters.
pub mod clock {
    pub use nodus_runtime::clock::*;
}

/// The command vocabulary that changes [`AppState`](crate::AppState).
pub mod command {
    pub use nodus_state::command::*;
}

/// Errors crossing the SDK boundary.
pub mod error {
    pub use nodus_runtime::error::{PersistenceError, SdkError};
}

/// The observable [`Handle`](crate::Handle) state lives in.
pub mod handle {
    pub use nodus_state::handle::*;
}

/// The reads both clients answer: the wire trait and its headless implementation.
pub mod reads {
    pub use nodus_runtime::reads::*;
}

/// The cache port, its keys and the in-memory adapter.
pub mod persistence {
    pub use nodus_persist::persistence::*;
}

/// The state machine.
pub mod sdk {
    pub use nodus_runtime::sdk::*;
}

/// The M0 shell wiring: no transports, memory cache.
pub mod shell {
    pub use nodus_runtime::shell::*;
}

/// The state tree and the timeline types.
pub mod state {
    pub use nodus_state::state::*;
}

/// The instance surface as traits, plus the model it speaks.
pub mod instance_api {
    pub use nodus_client_core::*;
}

/// The everyday set: state, commands, the SDK and its ports.
///
/// ```
/// use nodus_client_sdk::prelude::*;
///
/// fn is_offline(state: &AppState) -> bool {
///     state.stream.get() == StreamState::Disconnected
/// }
/// ```
pub mod prelude {
    pub use crate::{
        AppState, Command, Handle, InstanceApi, Sdk, SdkError, Session, StreamState, Timeline,
        TimelinePage,
    };
}
