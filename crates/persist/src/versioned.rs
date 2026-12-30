//! Schema-versioned, TTL-aware envelope wrapper for [`Persistence`] adapters.
//!
//! Inspired by `matrix-sdk` store migrations: cached blobs carry their schema version,
//! write timestamp, and optional TTL so corrupt, obsolete, or expired entries are cleanly
//! evicted on read instead of crashing deserialization or serving stale shapes.

use core::future::Future;

use serde::{Deserialize, Serialize};

use crate::error::PersistenceError;
use crate::persistence::{CacheKey, Persistence};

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

/// Wraps any [`Persistence`] implementation with schema-version checks and TTL expiration.
#[derive(Debug)]
pub struct VersionedPersistence<P> {
    inner: P,
    schema_version: u16,
    default_ttl_ms: Option<i64>,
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
            schema_version,
            default_ttl_ms,
            now_ms,
        }
    }

    /// Configured schema version.
    #[must_use]
    pub const fn schema_version(&self) -> u16 {
        self.schema_version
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
        if envelope.schema_version != self.schema_version || envelope.is_expired((self.now_ms)()) {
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
        let envelope = CacheEnvelope {
            schema_version: self.schema_version,
            stored_at_ms: (self.now_ms)(),
            ttl_ms: self.default_ttl_ms,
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

    fn test_clock() -> i64 {
        TEST_NOW.load(Ordering::SeqCst)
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
