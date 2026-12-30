//! The observed state tree and the vocabulary that changes it.
//!
//! Everything here is plain data in a [`Handle`]: no methods that reach the
//! network, no framework types, no transport. Views read [`AppState`], a
//! [`Command`] describes a change, and `nodus-runtime` is the crate that decides
//! when to dispatch one.

pub mod cache;
pub mod command;
pub mod diff;
pub mod handle;
pub mod linked_chunk;
pub mod merge;
pub mod page;
pub mod send_queue;
pub mod state;
pub mod sync_indicator;

pub use cache::{CacheLimits, CacheStats, LruIndex};
pub use command::Command;
pub use diff::{VectorDiff, diff_slices};
pub use handle::{Handle, Subscription};
pub use linked_chunk::{Chunk, GapToken, LinkedChunk};
pub use merge::{Freshness, merge_account, merge_status};
pub use page::PaginationState;
pub use send_queue::{
    LocalEchoStatus, MAX_TRANSIENT_RETRIES, QueuedAction, QueuedItem, SendErrorKind, SendQueueState,
};
pub use state::{
    AppState, Session, StreamState, Timeline, TimelineKey, TimelinePage, TimelineRequest,
};
pub use sync_indicator::{SyncIndicator, SyncIndicatorConfig, SyncIndicatorState};
