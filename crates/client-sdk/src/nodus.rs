//! Typed access to the Nodus performance surface.
//!
//! Thin native facade delegating directly to [`nodus_protocol::NodusHttpInstance`]
//! so HTTP error mapping, retry handling, URL building, and extension endpoints live
//! in exactly one place (`nodus-protocol`).

use nodus_client_core::{Instance, Result};
pub use nodus_protocol::{
    BatchCall, BatchResponse, BatchResult, Capabilities, Feature, NodusHttpInstance,
    StateSyncRequest, SyncDiff, SyncEvent, SyncRoot, SyncStatus, Verb,
};

/// The Nodus-native native HTTP client.
#[derive(Debug, Clone)]
pub struct NodusClient(NodusHttpInstance);

impl NodusClient {
    /// Build a client for one instance and token.
    ///
    /// An empty token is an anonymous client: the `Authorization` header is omitted
    /// rather than sent with an empty bearer value.
    #[must_use]
    pub fn new(instance: &Instance, token: impl Into<String>) -> Self {
        Self(NodusHttpInstance::new(instance, token))
    }

    /// Borrows the underlying canonical [`NodusHttpInstance`].
    #[must_use]
    pub const fn inner(&self) -> &NodusHttpInstance {
        &self.0
    }

    /// Read the server's capabilities.
    pub async fn capabilities(&self) -> Result<Capabilities> {
        self.0.capabilities().await
    }

    /// Run ordered batch calls.
    pub async fn batch(&self, calls: &[BatchCall]) -> Result<BatchResponse> {
        self.0.batch(calls).await
    }

    /// The current root of a collection.
    pub async fn sync_root(&self, collection: &str) -> Result<SyncRoot> {
        self.0.sync_root(collection).await
    }

    /// Ask for events after a known root.
    pub async fn sync_diff(&self, collection: &str, since: &str) -> Result<SyncDiff> {
        self.0.sync_diff(collection, since).await
    }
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
    fn debug_redacts_the_bearer_token() {
        let instance = Instance::parse("https://example.social").expect("instance");
        let client = NodusClient::new(&instance, "super-secret-bearer-token");
        let rendered = format!("{client:?}");
        assert!(!rendered.contains("super-secret-bearer-token"));
        assert!(rendered.contains("<redacted>"));
    }
}
