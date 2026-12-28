//! Nodus-native extension endpoints implemented directly on [`NodusInstance<T>`]
//! so they work identically on both `native` and `wasm32`.

use serde_json::Value;

use crate::rest::{NodusInstance, Transport};
use crate::{
    BatchCall, BatchResponse, Capabilities, Error, Result, StateSyncRequest, SyncDiff, SyncRoot,
};

impl<T: Transport> NodusInstance<T> {
    /// Reads the server's Nodus capabilities document (`/api/v1/nodus/capabilities`).
    pub async fn capabilities(&self) -> Result<Capabilities> {
        let url = self.url("/api/v1/nodus/capabilities")?;
        let value: Value = self.fetch(self.get(url)).await?;
        Capabilities::from_meta(&value).map_err(|error| Error::Decode(error.to_string()))
    }

    /// Executes ordered batch calls (`/api/v1/nodus/batch`).
    pub async fn batch(&self, calls: &[BatchCall]) -> Result<BatchResponse> {
        let url = self.url("/api/v1/nodus/batch")?;
        let body = serde_json::to_vec(calls).map_err(|error| Error::Decode(error.to_string()))?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }

    /// Returns the current hash root for a synced collection (`/api/v1/nodus/sync/root`).
    pub async fn sync_root(&self, collection: &str) -> Result<SyncRoot> {
        let mut url = self.url("/api/v1/nodus/sync/root")?;
        url.query_pairs_mut().append_pair("collection", collection);
        self.fetch(self.get(url)).await
    }

    /// Requests forward events after a known collection root hash (`/api/v1/nodus/sync/diff`).
    ///
    /// A `409 Conflict` surfaces as [`Error::Status`] with `status: 409`, signalling that
    /// history diverged and the caller should refetch and re-root via [`Self::sync_root`].
    pub async fn sync_diff(&self, collection: &str, since: &str) -> Result<SyncDiff> {
        let url = self.url("/api/v1/nodus/sync/diff")?;
        let body = StateSyncRequest::new(collection, since);
        let bytes = serde_json::to_vec(&body).map_err(|error| Error::Decode(error.to_string()))?;
        self.fetch(self.post_body(url, "application/json", bytes))
            .await
    }
}
