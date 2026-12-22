//! State sync: the forward hash chain a client uses to fill a gap.
//!
//! A timeline is not a page of JSON, it is a projection. The client says which
//! collection it has and the hash of the last event it applied; the server answers
//! the events after that hash and its current root. When the client's hash is no
//! longer in the retained log the server answers `409 Conflict` instead of a body:
//! the histories diverged, so the client must fetch the collection and re-root from
//! [`SyncRoot`]. The wire shapes here are the ones `nodus-backend` serves.

use serde::{Deserialize, Serialize};

/// What the server concluded about the client's position.
///
/// The diff route carries no status field in its body — `200 OK` is a [`SyncDiff`]
/// and a cursor the server cannot place is `409 Conflict` — but the spellings are
/// the shared protocol vocabulary and stay identical to `nodus-server-sdk`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    /// The client is already at the server's root.
    UpToDate,
    /// The events after the client's hash are in the answer.
    Diff,
    /// The client's hash is not in the retained history; refetch and re-root.
    Diverged,
    /// The collection was compacted or recreated; start again from its root.
    Reset,
}

/// The body of `POST /api/v1/nodus/sync/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSyncRequest {
    /// The collection to sync, e.g. `timeline:local` or `timeline:01J…`.
    pub collection: String,
    /// The hash of the last event the client applied; a new client reads it from
    /// [`SyncRoot::hash`]. The server rejects an empty one.
    pub since: String,
    /// The maximum events to return; the server defaults and clamps this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl StateSyncRequest {
    /// A request for events after `since`.
    #[must_use]
    pub fn new(collection: impl Into<String>, since: impl Into<String>) -> Self {
        Self {
            collection: collection.into(),
            since: since.into(),
            limit: None,
        }
    }

    /// The same request capped at `limit` events.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// The current root of a collection, from `GET /api/v1/nodus/sync/root`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRoot {
    /// Echoes the requested collection.
    pub collection: String,
    /// The hash of the newest event, empty when the collection has none.
    pub hash: String,
    /// How many events the collection holds.
    pub count: u64,
}

/// One link in the collection's forward hash chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncEvent {
    /// The event row's wire id.
    pub id: String,
    /// What happened, as the server's event kind string.
    pub kind: String,
    /// The body.
    pub payload: serde_json::Value,
}

/// The answer to a diff request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncDiff {
    /// Echoes the requested collection.
    pub collection: String,
    /// The hash the client sent.
    pub from: String,
    /// The server's current root hash.
    pub to: String,
    /// Events after `from`, oldest first.
    pub events: Vec<SyncEvent>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_request_matches_the_diff_body_the_backend_reads() {
        let request = StateSyncRequest::new("timeline:local", "9f2c");
        assert_eq!(
            serde_json::to_value(&request).expect("json"),
            json!({ "collection": "timeline:local", "since": "9f2c" })
        );
        let capped = request.limit(100);
        assert_eq!(
            serde_json::to_value(&capped).expect("json"),
            json!({ "collection": "timeline:local", "since": "9f2c", "limit": 100 })
        );
        let decoded: StateSyncRequest = serde_json::from_value(
            json!({ "collection": "timeline:local", "since": "9f2c", "limit": 100 }),
        )
        .expect("decode");
        assert_eq!(decoded, capped);
    }

    #[test]
    fn a_diff_matches_the_backend_body() {
        let raw = json!({
            "collection": "timeline:local",
            "from": "9f2c",
            "to": "41ab",
            "events": [
                { "id": "01JEVENT", "kind": "status", "payload": { "status_id": "01JSTATUS" } }
            ]
        });
        let diff: SyncDiff = serde_json::from_value(raw.clone()).expect("decode");
        assert_eq!(diff.collection, "timeline:local");
        assert_eq!(diff.from, "9f2c");
        assert_eq!(diff.to, "41ab");
        assert_eq!(
            diff.events,
            vec![SyncEvent {
                id: "01JEVENT".to_owned(),
                kind: "status".to_owned(),
                payload: json!({ "status_id": "01JSTATUS" }),
            }]
        );
        assert_eq!(serde_json::to_value(&diff).expect("json"), raw);
    }

    #[test]
    fn an_up_to_date_diff_keeps_the_same_root_and_no_events() {
        let diff: SyncDiff = serde_json::from_value(json!({
            "collection": "timeline:local",
            "from": "41ab",
            "to": "41ab",
            "events": []
        }))
        .expect("decode");
        assert_eq!(diff.events, Vec::new());
        assert_eq!(diff.from, diff.to);
    }

    #[test]
    fn a_root_matches_the_backend_body() {
        let raw = json!({ "collection": "timeline:local", "hash": "41ab", "count": 9182 });
        let root: SyncRoot = serde_json::from_value(raw.clone()).expect("decode");
        assert_eq!(root.collection, "timeline:local");
        assert_eq!(root.hash, "41ab");
        assert_eq!(root.count, 9182);
        assert_eq!(serde_json::to_value(&root).expect("json"), raw);
        let empty: SyncRoot = serde_json::from_value(
            json!({ "collection": "timeline:local", "hash": "", "count": 0 }),
        )
        .expect("decode");
        assert_eq!(empty.hash, "");
        assert_eq!(empty.count, 0);
    }

    #[test]
    fn sync_status_round_trips_as_snake_case() {
        for (status, wire) in [
            (SyncStatus::UpToDate, "up_to_date"),
            (SyncStatus::Diff, "diff"),
            (SyncStatus::Diverged, "diverged"),
            (SyncStatus::Reset, "reset"),
        ] {
            assert_eq!(serde_json::to_value(status).expect("json"), json!(wire));
            assert_eq!(
                serde_json::from_value::<SyncStatus>(json!(wire)).expect("parse"),
                status
            );
        }
    }
}
