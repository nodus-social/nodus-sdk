//! Schema-versioned, TTL-aware envelope wrapper for [`Persistence`] adapters.
//!
//! Inspired by `matrix-sdk` store migrations: cached blobs carry their schema version,
//! write timestamp, and optional TTL so corrupt, obsolete, or expired entries are cleanly
//! evicted on read instead of crashing deserialization or serving stale shapes.

use core::future::Future;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::PersistenceError;
use crate::persistence::{CacheKey, CacheKeyKind, Persistence};

/// Wire envelope persisted around raw cache bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEnvelope {
    /// Schema revision that produced `payload`.
    pub schema_version: u16,
    /// When the entry was written, in Unix milliseconds.
    pub stored_at_ms: i64,
    /// Optional lifetime in milliseconds; `None` means never expire.
    pub ttl_ms: Option<i64>,
    /// Raw cached payload bytes.
    pub payload: Vec<u8>,
}

impl CacheEnvelope {
    /// Whether this envelope is expired at `now_ms`.
    #[must_use]
    pub fn is_expired(&self, now_ms: i64) -> bool {
        self.ttl_ms
            .is_some_and(|ttl| now_ms.saturating_sub(self.stored_at_ms) >= ttl)
    }
}

/// Schema revision and lifetime applied to one cache key class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePolicy {
    /// Schema revision that produced the payload.
    pub schema_version: u16,
    /// Lifetime in milliseconds; `None` means the entry never expires.
    pub ttl_ms: Option<i64>,
}

impl CachePolicy {
    /// A policy with an explicit schema revision and lifetime.
    #[must_use]
    pub const fn new(schema_version: u16, ttl_ms: Option<i64>) -> Self {
        Self {
            schema_version,
            ttl_ms,
        }
    }

    /// A policy for durable user data that never expires as a cache.
    #[must_use]
    pub const fn durable(schema_version: u16) -> Self {
        Self::new(schema_version, None)
    }
}

/// Wraps any [`Persistence`] implementation with schema-version checks and TTL expiration.
///
/// The wrapper's default policy applies to every key unless [`Self::with_key_policy`]
/// installs a class-specific one. Durable user data such as [`CacheKeyKind::SendQueue`]
/// and [`CacheKeyKind::Drafts`] should use a durable policy with its own schema revision,
/// so bumping the cache schema or expiring cheap cached pages never drops user data.
#[derive(Debug)]
pub struct VersionedPersistence<P> {
    inner: P,
    default_policy: CachePolicy,
    policies: BTreeMap<CacheKeyKind, CachePolicy>,
    now_ms: fn() -> i64,
}

impl<P> VersionedPersistence<P> {
    /// Creates a versioned wrapper around `inner`.
    #[must_use]
    pub const fn new(
        inner: P,
        schema_version: u16,
        default_ttl_ms: Option<i64>,
        now_ms: fn() -> i64,
    ) -> Self {
        Self {
            inner,
            default_policy: CachePolicy::new(schema_version, default_ttl_ms),
            policies: BTreeMap::new(),
            now_ms,
        }
    }

    /// Assigns a schema/TTL policy to one key class, overriding the default.
    #[must_use]
    pub fn with_key_policy(mut self, kind: CacheKeyKind, policy: CachePolicy) -> Self {
        self.policies.insert(kind, policy);
        self
    }

    /// The default schema version configured by [`Self::new`].
    #[must_use]
    pub const fn schema_version(&self) -> u16 {
        self.default_policy.schema_version
    }

    /// The policy that applies to `key`.
    #[must_use]
    pub fn policy_for(&self, key: &CacheKey) -> CachePolicy {
        self.policies
            .get(&key.kind())
            .copied()
            .unwrap_or(self.default_policy)
    }

    /// Borrows the underlying persistence adapter.
    #[must_use]
    pub const fn inner(&self) -> &P {
        &self.inner
    }
}

impl<P: Persistence> Persistence for VersionedPersistence<P> {
    async fn load(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, PersistenceError> {
        let Some(raw) = self.inner.load(key).await? else {
            return Ok(None);
        };
        let Ok(envelope) = serde_json::from_slice::<CacheEnvelope>(&raw) else {
            let _ = self.inner.remove(key).await;
            return Ok(None);
        };
        let policy = self.policy_for(key);
        if envelope.schema_version != policy.schema_version || envelope.is_expired((self.now_ms)())
        {
            let _ = self.inner.remove(key).await;
            return Ok(None);
        }
        Ok(Some(envelope.payload))
    }

    fn store(
        &self,
        key: &CacheKey,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<(), PersistenceError>> {
        let policy = self.policy_for(key);
        let envelope = CacheEnvelope {
            schema_version: policy.schema_version,
            stored_at_ms: (self.now_ms)(),
            ttl_ms: policy.ttl_ms,
            payload: value,
        };
        let encoded = serde_json::to_vec(&envelope);
        async move {
            let bytes = encoded.map_err(|error| PersistenceError::Serde(error.to_string()))?;
            self.inner.store(key, bytes).await
        }
    }

    fn remove(&self, key: &CacheKey) -> impl Future<Output = Result<(), PersistenceError>> {
        self.inner.remove(key)
    }

    fn clear(&self) -> impl Future<Output = Result<(), PersistenceError>> {
        self.inner.clear()
    }
}

#[cfg(test)]
mod tests {
    use core::pin::pin;
    use core::sync::atomic::{AtomicI64, Ordering};
    use core::task::{Context, Poll, Waker};

    use super::*;
    use crate::persistence::MemoryPersistence;

    static TEST_NOW: AtomicI64 = AtomicI64::new(1_000);
    static POLICY_TEST_NOW: AtomicI64 = AtomicI64::new(1_000);

    fn test_clock() -> i64 {
        TEST_NOW.load(Ordering::SeqCst)
    }

    fn policy_clock() -> i64 {
        POLICY_TEST_NOW.load(Ordering::SeqCst)
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("future stalled"),
        }
    }

    #[derive(Clone)]
    struct Shared(std::rc::Rc<MemoryPersistence>);

    impl Persistence for Shared {
        fn load(
            &self,
            key: &CacheKey,
        ) -> impl Future<Output = Result<Option<Vec<u8>>, PersistenceError>> {
            self.0.load(key)
        }
        fn store(
            &self,
            key: &CacheKey,
            value: Vec<u8>,
        ) -> impl Future<Output = Result<(), PersistenceError>> {
            self.0.store(key, value)
        }
        fn remove(&self, key: &CacheKey) -> impl Future<Output = Result<(), PersistenceError>> {
            self.0.remove(key)
        }
        fn clear(&self) -> impl Future<Output = Result<(), PersistenceError>> {
            self.0.clear()
        }
    }

    #[test]
    fn per_key_policy_keeps_durable_classes_unexpired_and_independently_versioned() {
        let queue = CacheKey::SendQueue {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
        };
        let drafts = CacheKey::Drafts {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
        };
        let timeline = CacheKey::Timeline {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
            which: nodus_state::Timeline::Home,
            tag: None,
        };
        POLICY_TEST_NOW.store(1_000, Ordering::SeqCst);
        let raw = std::rc::Rc::new(MemoryPersistence::new());
        let cache =
            VersionedPersistence::new(Shared(std::rc::Rc::clone(&raw)), 7, Some(500), policy_clock)
                .with_key_policy(CacheKeyKind::SendQueue, CachePolicy::durable(1))
                .with_key_policy(CacheKeyKind::Drafts, CachePolicy::durable(2));

        block_on(async {
            cache
                .store(&queue, b"queue".to_vec())
                .await
                .expect("store queue");
            cache
                .store(&drafts, b"drafts".to_vec())
                .await
                .expect("store drafts");
            cache
                .store(&timeline, b"cache".to_vec())
                .await
                .expect("store timeline");

            POLICY_TEST_NOW.store(10_000, Ordering::SeqCst);
            assert_eq!(cache.load(&timeline).await.expect("load"), None);
            assert_eq!(
                cache.load(&queue).await.expect("load"),
                Some(b"queue".to_vec()),
                "the send queue never expires with the cache TTL"
            );
            assert_eq!(
                cache.load(&drafts).await.expect("load"),
                Some(b"drafts".to_vec()),
                "drafts never expire with the cache TTL"
            );

            let queue_envelope: CacheEnvelope = serde_json::from_slice(
                &raw.load(&queue)
                    .await
                    .expect("raw load")
                    .expect("queue stored"),
            )
            .expect("queue envelope");
            assert_eq!(queue_envelope.schema_version, 1);
            assert_eq!(queue_envelope.ttl_ms, None);

            let draft_envelope: CacheEnvelope = serde_json::from_slice(
                &raw.load(&drafts)
                    .await
                    .expect("raw load")
                    .expect("drafts stored"),
            )
            .expect("drafts envelope");
            assert_eq!(draft_envelope.schema_version, 2);
            assert_eq!(draft_envelope.ttl_ms, None);

            // A cache-schema bump only invalidates cache classes; the durable keys
            // keep loading under their own schema revisions.
            let cache_v8 = VersionedPersistence::new(
                Shared(std::rc::Rc::clone(&raw)),
                8,
                Some(500),
                policy_clock,
            )
            .with_key_policy(CacheKeyKind::SendQueue, CachePolicy::durable(1))
            .with_key_policy(CacheKeyKind::Drafts, CachePolicy::durable(2));
            assert_eq!(cache_v8.load(&timeline).await.expect("load"), None);
            assert_eq!(
                cache_v8.load(&queue).await.expect("load"),
                Some(b"queue".to_vec())
            );
            assert_eq!(
                cache_v8.load(&drafts).await.expect("load"),
                Some(b"drafts".to_vec())
            );
        });
    }

    #[test]
    fn validates_schema_version_ttl_and_corrupt_entries() {
        let key = CacheKey::Drafts {
            host: "example.social".to_owned(),
            account_id: "acct-1".to_owned(),
        };
        TEST_NOW.store(1_000, Ordering::SeqCst);

        let raw = MemoryPersistence::new();
        let v1 = VersionedPersistence::new(raw, 1, Some(500), test_clock);

        block_on(async {
            v1.store(&key, b"hello".to_vec()).await.expect("store ok");
            assert_eq!(
                v1.load(&key).await.expect("load ok"),
                Some(b"hello".to_vec())
            );

            // Expired entry is evicted automatically.
            TEST_NOW.store(1_600, Ordering::SeqCst);
            assert_eq!(v1.load(&key).await.expect("load ok"), None);
            assert!(v1.inner().is_empty());

            // Corrupt payload is evicted automatically.
            v1.inner()
                .store(&key, b"not-json".to_vec())
                .await
                .expect("raw store ok");
            assert_eq!(v1.load(&key).await.expect("load ok"), None);
            assert!(v1.inner().is_empty());

            // Schema mismatch is evicted automatically.
            v1.store(&key, b"v1-data".to_vec()).await.expect("store ok");
            let v2_raw = MemoryPersistence::new();
            let env = v1
                .inner()
                .load(&key)
                .await
                .expect("raw load")
                .expect("present");
            v2_raw.store(&key, env).await.expect("raw store");
            let v2 = VersionedPersistence::new(v2_raw, 2, Some(500), test_clock);
            assert_eq!(v2.load(&key).await.expect("load ok"), None);
            assert!(v2.inner().is_empty());
        });
    }
}
