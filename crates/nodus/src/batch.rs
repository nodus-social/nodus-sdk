//! Several requests in one round trip.
//!
//! The cost we are removing is not the bytes, it is the round trips: a timeline that
//! needs the statuses, their authors and the relationships of each one pays a round
//! trip per shape, and on a mobile connection that is the whole latency budget. A
//! batch is the same reads under one request, answered in request order and tagged
//! with the caller's own call ids, so a client can match answers to questions.
//!
//! The wire schema is the one `nodus-backend` serves: a bare JSON array of
//! [`BatchCall`]s (`{"id", "method", "params", "after"}`) answered by
//! `{"results": [{"id", "value", "error"}]}`. A batch is not atomic — one failed call
//! answers `value: null` and a sentence in `error` while the others still answer.

use serde::{Deserialize, Serialize};

/// What one batch call asks for.
///
/// The wire tag is `method` and the arguments are `params`, matching the server's
/// adjacently tagged enum. Only semantic reads are expressible: a batch that could
/// post statuses is a batch that can half-succeed in ways the user cannot see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Verb {
    /// One account by id.
    Account {
        /// Account id.
        id: String,
    },
    /// One status by id, visibility-checked for the caller.
    Status {
        /// Status id.
        id: String,
    },
    /// One status's reply context.
    Context {
        /// Status id.
        id: String,
    },
    /// One page of a timeline.
    Timeline {
        /// Timeline name, e.g. `home`, `local` or `federated`.
        name: String,
        /// Newest status id to include, when paging backwards.
        max_id: Option<String>,
        /// Maximum statuses to return; the server clamps it.
        limit: Option<u32>,
    },
}

/// One call inside a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchCall {
    /// Caller-chosen id, echoed in the matching [`BatchResult`].
    pub id: String,
    /// The method and its parameters, flattened into the call object.
    #[serde(flatten)]
    pub call: Verb,
    /// Ids of earlier calls that must finish first.
    #[serde(default)]
    pub after: Vec<String>,
}

impl BatchCall {
    /// A call with no dependencies.
    #[must_use]
    pub fn new(id: impl Into<String>, call: Verb) -> Self {
        Self {
            id: id.into(),
            call,
            after: Vec::new(),
        }
    }

    /// The same call, run after `id` has finished.
    #[must_use]
    pub fn after(mut self, id: impl Into<String>) -> Self {
        self.after.push(id.into());
        self
    }
}

/// One answer, in the order of the [`BatchCall`] that produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchResult {
    /// The [`BatchCall::id`] this answers.
    pub id: String,
    /// The answer, or `None` when the call failed.
    pub value: Option<serde_json::Value>,
    /// Why the call failed, or `None` when it succeeded.
    pub error: Option<String>,
}

impl BatchResult {
    /// Whether this call succeeded.
    #[must_use]
    pub const fn is_ok(&self) -> bool {
        self.error.is_none()
    }
}

/// The answer to a batch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BatchResponse {
    /// One entry per call, in the same order.
    pub results: Vec<BatchResult>,
}

impl BatchResponse {
    /// The answer at `index`, if the server returned one.
    ///
    /// Returns `Option` rather than indexing because a shorter answer is a server bug:
    /// the caller must be able to treat it as "no data" instead of panicking in a
    /// view that is already on screen.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&BatchResult> {
        self.results.get(index)
    }

    /// How many calls failed.
    #[must_use]
    pub fn failures(&self) -> usize {
        self.results.iter().filter(|result| !result.is_ok()).count()
    }

    /// Whether every call succeeded.
    #[must_use]
    pub fn all_ok(&self) -> bool {
        self.results.iter().all(BatchResult::is_ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn batch_calls_match_the_backend_request_schema() {
        let calls = vec![
            BatchCall::new(
                "me",
                Verb::Account {
                    id: "01JA".to_owned(),
                },
            ),
            BatchCall::new(
                "post",
                Verb::Status {
                    id: "01JS".to_owned(),
                },
            )
            .after("me"),
            BatchCall::new(
                "thread",
                Verb::Context {
                    id: "01JS".to_owned(),
                },
            ),
            BatchCall::new(
                "home",
                Verb::Timeline {
                    name: "home".to_owned(),
                    max_id: Some("01JC".to_owned()),
                    limit: Some(20),
                },
            ),
        ];
        assert_eq!(
            serde_json::to_value(&calls).expect("json"),
            json!([
                { "id": "me", "method": "account", "params": { "id": "01JA" }, "after": [] },
                {
                    "id": "post",
                    "method": "status",
                    "params": { "id": "01JS" },
                    "after": ["me"]
                },
                {
                    "id": "thread",
                    "method": "context",
                    "params": { "id": "01JS" },
                    "after": []
                },
                {
                    "id": "home",
                    "method": "timeline",
                    "params": { "name": "home", "max_id": "01JC", "limit": 20 },
                    "after": []
                }
            ])
        );
    }

    #[test]
    fn the_call_shape_the_backend_tests_send_decodes_and_round_trips() {
        // The shape used by nodus-backend's batch tests: no `after`, and a timeline
        // with the optional paging arguments omitted.
        let raw = json!([
            { "id": "p", "method": "status", "params": { "id": "01JS" } },
            { "id": "home", "method": "timeline", "params": { "name": "local" } }
        ]);
        let calls: Vec<BatchCall> = serde_json::from_value(raw).expect("decode");
        assert_eq!(
            calls,
            vec![
                BatchCall::new(
                    "p",
                    Verb::Status {
                        id: "01JS".to_owned()
                    }
                ),
                BatchCall::new(
                    "home",
                    Verb::Timeline {
                        name: "local".to_owned(),
                        max_id: None,
                        limit: None,
                    }
                ),
            ]
        );
        assert_eq!(
            serde_json::to_value(&calls).expect("json"),
            json!([
                { "id": "p", "method": "status", "params": { "id": "01JS" }, "after": [] },
                {
                    "id": "home",
                    "method": "timeline",
                    "params": { "name": "local", "max_id": null, "limit": null },
                    "after": []
                }
            ])
        );
    }

    #[test]
    fn a_batch_response_matches_the_backend_schema() {
        let raw = json!({
            "results": [
                {
                    "id": "me",
                    "value": { "id": "01JA", "username": "lux" },
                    "error": null
                },
                {
                    "id": "thread",
                    "value": null,
                    "error": "context is not implemented in batch yet"
                }
            ]
        });
        let response: BatchResponse = serde_json::from_value(raw.clone()).expect("decode");
        assert_eq!(response.results[0].id, "me");
        assert!(response.results[0].is_ok());
        assert_eq!(
            response.results[0].value,
            Some(json!({ "id": "01JA", "username": "lux" }))
        );
        assert_eq!(response.results[1].id, "thread");
        assert!(!response.results[1].is_ok());
        assert_eq!(
            response.results[1].error.as_deref(),
            Some("context is not implemented in batch yet")
        );
        assert_eq!(response.failures(), 1);
        assert!(!response.all_ok());
        assert_eq!(serde_json::to_value(&response).expect("json"), raw);
    }

    #[test]
    fn a_short_answer_is_readable_as_missing_rather_than_panicking() {
        let response = BatchResponse {
            results: vec![BatchResult {
                id: "me".to_owned(),
                value: Some(json!([])),
                error: None,
            }],
        };
        assert!(response.get(0).is_some());
        assert!(response.get(1).is_none());
    }

    #[test]
    fn failures_are_counted_per_call() {
        let response = BatchResponse {
            results: vec![
                BatchResult {
                    id: "me".to_owned(),
                    value: Some(json!([])),
                    error: None,
                },
                BatchResult {
                    id: "missing".to_owned(),
                    value: None,
                    error: Some("status not found".to_owned()),
                },
            ],
        };
        assert_eq!(response.failures(), 1);
        assert!(!response.all_ok());
        assert!(BatchResponse::default().all_ok());
    }

    #[test]
    fn a_batch_round_trips() {
        let response = BatchResponse {
            results: vec![BatchResult {
                id: "me".to_owned(),
                value: Some(json!({ "id": "01J" })),
                error: None,
            }],
        };
        let json = serde_json::to_string(&response).expect("json");
        let back: BatchResponse = serde_json::from_str(&json).expect("parse");
        assert_eq!(back, response);
    }
}
