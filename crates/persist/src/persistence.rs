//! Cache port: where derived state survives a reload.
//!
//! [`Persistence`] is a port; the browser adapter (`IndexedDB`) and
//! [`MemoryPersistence`] are adapters. Values cross the port as bytes so the port
//! does not need to know about every cached type and the adapters do not need to
//! know about `serde`.

use core::future::Future;

use nodus_state::Timeline;

use crate::error::PersistenceError;

/// A cache slot. Keys are coarse on purpose: one entry per host per kind, so the
/// adapter can evict a whole class (all statuses on a host) without scanning.
///
/// Account-private slots also name the account that owns them: two accounts on
/// the same host share nothing private, so a warm start cannot restore another
/// account's timeline or statuses.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CacheKey {
    /// One timeline on one host, for one account.
    Timeline {
        /// Instance host.
        host: String,
        /// Account id that owns the cached timeline.
        account_id: String,
        /// Which timeline.
        which: Timeline,
        /// Hashtag for [`Timeline::Tag`].
        tag: Option<String>,
    },
    /// Status bodies on one host, for one account, as an LRU blob.
    Statuses {
        /// Instance host.
        host: String,
        /// Account id that owns the cached statuses.
        account_id: String,
    },
    /// Notifications on one host, for one account.
    Notifications {
        /// Instance host.
        host: String,
        /// Account id that owns the cached notifications.
        account_id: String,
    },
    /// Account summaries on one host.
    Accounts {
        /// Instance host.
        host: String,
    },
    /// Custom emoji on one host.
    Emoji {
        /// Instance host.
        host: String,
    },
    /// Unsent compose drafts, for one account on one host.
    Drafts {
        /// Instance host.
        host: String,
        /// Account id that owns the drafts.
        account_id: String,
    },
    /// Persistent offline send queue, for one account on one host.
    SendQueue {
        /// Instance host.
        host: String,
        /// Account id that owns the queue.
        account_id: String,
    },
}

/// Coarse class of a [`CacheKey`], used for per-class schema and TTL policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CacheKeyKind {
    /// A cached timeline page.
    Timeline,
    /// A cached status entity blob.
    Statuses,
    /// A cached notifications page.
    Notifications,
    /// Cached account summaries.
    Accounts,
    /// Cached custom emoji.
    Emoji,
    /// Unsent compose drafts: user data that must never expire as a cache.
    Drafts,
    /// The offline send queue: user data that must never expire as a cache.
    SendQueue,
}

impl CacheKey {
    /// The class of this key for schema and TTL policy lookup.
    #[must_use]
    pub const fn kind(&self) -> CacheKeyKind {
        match self {
            Self::Timeline { .. } => CacheKeyKind::Timeline,
            Self::Statuses { .. } => CacheKeyKind::Statuses,
            Self::Notifications { .. } => CacheKeyKind::Notifications,
            Self::Accounts { .. } => CacheKeyKind::Accounts,
            Self::Emoji { .. } => CacheKeyKind::Emoji,
            Self::Drafts { .. } => CacheKeyKind::Drafts,
            Self::SendQueue { .. } => CacheKeyKind::SendQueue,
        }
    }

    /// A stable string form, for adapters that key by string (`IndexedDB`).
    #[must_use]
    pub fn as_str(&self) -> String {
        match self {
            Self::Timeline {
                host,
                account_id,
                which,
                tag,
            } => format!(
                "timeline:{host}:{account_id}:{which:?}:{}",
                tag.as_deref().unwrap_or("-")
            ),
            Self::Statuses { host, account_id } => format!("statuses:{host}:{account_id}"),
            Self::Notifications { host, account_id } => {
                format!("notifications:{host}:{account_id}")
            }
            Self::Accounts { host } => format!("accounts:{host}"),
            Self::Emoji { host } => format!("emoji:{host}"),
            Self::Drafts { host, account_id } => format!("drafts:{host}:{account_id}"),
            Self::SendQueue { host, account_id } => format!("send_queue:{host}:{account_id}"),
        }
    }
}

/// Byte store for cached state.
///
/// Implementations must be cheap to call and must not block: on `wasm32` the
/// browser adapter is asynchronous but resolves on the same thread.
pub trait Persistence {
    /// Reads a slot, `None` when absent or expired.
    fn load(
        &self,
        key: &CacheKey,
    ) -> impl Future<Output = core::result::Result<Option<Vec<u8>>, PersistenceError>>;

    /// Writes a slot, replacing it.
    fn store(
        &self,
        key: &CacheKey,
        value: Vec<u8>,
    ) -> impl Future<Output = core::result::Result<(), PersistenceError>>;

    /// Removes a slot; removing an absent slot is not an error.
    fn remove(
        &self,
        key: &CacheKey,
    ) -> impl Future<Output = core::result::Result<(), PersistenceError>>;

    /// Removes everything, e.g. on sign-out.
    fn clear(&self) -> impl Future<Output = core::result::Result<(), PersistenceError>>;
}

/// In-memory cache: the default in tests, and the fallback when the browser
/// denies storage (private mode, quota exhausted).
#[derive(Debug, Default)]
pub struct MemoryPersistence {
    entries: std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>>,
}

impl MemoryPersistence {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    /// Whether nothing is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }
}

impl Persistence for MemoryPersistence {
    fn load(
        &self,
        key: &CacheKey,
    ) -> impl Future<Output = core::result::Result<Option<Vec<u8>>, PersistenceError>> {
        let value = self.entries.borrow().get(&key.as_str()).cloned();
        core::future::ready(Ok(value))
    }

    fn store(
        &self,
        key: &CacheKey,
        value: Vec<u8>,
    ) -> impl Future<Output = core::result::Result<(), PersistenceError>> {
        self.entries.borrow_mut().insert(key.as_str(), value);
        core::future::ready(Ok(()))
    }

    fn remove(
        &self,
        key: &CacheKey,
    ) -> impl Future<Output = core::result::Result<(), PersistenceError>> {
        self.entries.borrow_mut().remove(&key.as_str());
        core::future::ready(Ok(()))
    }

    fn clear(&self) -> impl Future<Output = core::result::Result<(), PersistenceError>> {
        self.entries.borrow_mut().clear();
        core::future::ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Poll, Waker};

    /// Drives a future that never actually waits (every SDK future in tests resolves
    /// on the first poll or not at all).
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("future stalled: the test cache must resolve immediately"),
        }
    }

    #[test]
    fn timeline_keys_distinguish_tag_and_untagged() {
        let tagged = CacheKey::Timeline {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
            which: Timeline::Tag,
            tag: Some("rust".to_owned()),
        };
        let untagged = CacheKey::Timeline {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
            which: Timeline::Tag,
            tag: None,
        };
        assert_ne!(tagged.as_str(), untagged.as_str());
    }

    #[test]
    fn account_private_keys_distinguish_accounts_on_the_same_host() {
        let timeline = |account_id: &str| CacheKey::Timeline {
            host: "example.social".to_owned(),
            account_id: account_id.to_owned(),
            which: Timeline::Home,
            tag: None,
        };
        let statuses = |account_id: &str| CacheKey::Statuses {
            host: "example.social".to_owned(),
            account_id: account_id.to_owned(),
        };
        let notifications = |account_id: &str| CacheKey::Notifications {
            host: "example.social".to_owned(),
            account_id: account_id.to_owned(),
        };
        let drafts = |host: &str, account_id: &str| CacheKey::Drafts {
            host: host.to_owned(),
            account_id: account_id.to_owned(),
        };

        assert_ne!(timeline("acct-a").as_str(), timeline("acct-b").as_str());
        assert_ne!(statuses("acct-a").as_str(), statuses("acct-b").as_str());
        assert_ne!(
            notifications("acct-a").as_str(),
            notifications("acct-b").as_str()
        );
        assert_ne!(
            drafts("example.social", "acct-a").as_str(),
            drafts("example.social", "acct-b").as_str()
        );
        assert_ne!(
            drafts("one.social", "acct-a").as_str(),
            drafts("two.social", "acct-a").as_str()
        );
    }

    #[test]
    fn memory_cache_round_trips_and_clears() {
        let cache = MemoryPersistence::new();
        let key = CacheKey::Drafts {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
        };

        block_on(async {
            cache
                .store(&key, b"draft".to_vec())
                .await
                .expect("memory store cannot fail");
            assert_eq!(
                cache.load(&key).await.expect("memory load cannot fail"),
                Some(b"draft".to_vec())
            );
            assert_eq!(cache.len(), 1);

            cache.clear().await.expect("memory clear cannot fail");
            assert!(cache.is_empty());
            assert_eq!(
                cache.load(&key).await.expect("memory load cannot fail"),
                None
            );
        });
    }
}
