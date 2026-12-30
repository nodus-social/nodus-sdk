//! Canonical multiplexed client sync protocol (`nodus.client_sync.v1`).
//!
//! Defines the wire contract between clients (native and `wasm32`) and the
//! backend's `GET /api/v1/sync/ws` endpoint. One WebSocket multiplexes private
//! account streams, public account/thread backfill notifications, and shared
//! remote timeline streams with sequence numbers and resumable replay.

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// Protocol identifier negotiated/documented for Nodus client sync.
pub const CLIENT_SYNC_PROTOCOL: &str = "nodus.client_sync.v1";

/// Default WebSocket path for Nodus client sync.
pub const CLIENT_SYNC_PATH: &str = "/api/v1/sync/ws";

/// Error returned when parsing a canonical [`SyncTopic`] string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid sync topic {topic:?}: {reason}")]
pub struct SyncTopicParseError {
    /// The rejected topic string.
    pub topic: String,
    /// Why the topic was rejected.
    pub reason: &'static str,
}

impl SyncTopicParseError {
    fn new(topic: &str, reason: &'static str) -> Self {
        Self {
            topic: topic.to_owned(),
            reason,
        }
    }
}

/// A subscribable topic on a `nodus.client_sync.v1` connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SyncTopic {
    /// The authenticated user's home timeline updates and deletions.
    Home,
    /// The authenticated user's incoming notifications.
    Notifications,
    /// Updates and backfill completion for an account id.
    Account(String),
    /// Updates and backfill completion for a thread focal status id.
    Thread(String),
    /// Live notes and deletions from a remote host's public timeline channel.
    RemoteTimeline {
        /// Normalized remote host name.
        host: String,
        /// Channel name (`local`, `hybrid`, or `global`).
        channel: String,
    },
}

impl SyncTopic {
    /// Whether subscribing to this topic requires an authenticated session.
    #[must_use]
    pub const fn is_private(&self) -> bool {
        matches!(self, Self::Home | Self::Notifications)
    }

    /// Returns the canonical wire representation of this topic.
    #[must_use]
    pub fn as_canonical(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for SyncTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Home => f.write_str("home"),
            Self::Notifications => f.write_str("notifications"),
            Self::Account(id) => write!(f, "account:{id}"),
            Self::Thread(id) => write!(f, "thread:{id}"),
            Self::RemoteTimeline { host, channel } => {
                write!(f, "remote_timeline:{host}:{channel}")
            }
        }
    }
}

impl FromStr for SyncTopic {
    type Err = SyncTopicParseError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed == "home" {
            return Ok(Self::Home);
        }
        if trimmed == "notifications" {
            return Ok(Self::Notifications);
        }
        if let Some(id) = trimmed.strip_prefix("account:") {
            validate_segment(
                trimmed,
                id,
                "account id must not be empty or contain whitespace",
            )?;
            return Ok(Self::Account(id.to_owned()));
        }
        if let Some(id) = trimmed.strip_prefix("thread:") {
            validate_segment(
                trimmed,
                id,
                "thread id must not be empty or contain whitespace",
            )?;
            return Ok(Self::Thread(id.to_owned()));
        }
        if let Some(rest) = trimmed.strip_prefix("remote_timeline:") {
            let Some((host, channel)) = rest.split_once(':') else {
                return Err(SyncTopicParseError::new(
                    trimmed,
                    "expected remote_timeline:<host>:<channel>",
                ));
            };
            if host.is_empty() || host.chars().any(char::is_whitespace) || host.contains(':') {
                return Err(SyncTopicParseError::new(
                    trimmed,
                    "remote timeline host is invalid",
                ));
            }
            if channel.is_empty()
                || channel.chars().any(char::is_whitespace)
                || channel.contains(':')
            {
                return Err(SyncTopicParseError::new(
                    trimmed,
                    "remote timeline channel is invalid",
                ));
            }
            return Ok(Self::RemoteTimeline {
                host: host.to_ascii_lowercase(),
                channel: channel.to_ascii_lowercase(),
            });
        }
        Err(SyncTopicParseError::new(trimmed, "unknown topic prefix"))
    }
}

fn validate_segment(
    topic: &str,
    value: &str,
    reason: &'static str,
) -> Result<(), SyncTopicParseError> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(SyncTopicParseError::new(topic, reason));
    }
    Ok(())
}

impl Serialize for SyncTopic {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SyncTopic {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

/// Commands sent from a client to the server over `GET /api/v1/sync/ws`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientSyncCommand {
    /// Opens a fresh session or resumes a prior session from `last_seq`.
    Hello {
        /// Previously issued session id to resume, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// Last event sequence number successfully processed by the client.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_seq: Option<u64>,
    },
    /// Subscribes to one or more canonical topic strings.
    Subscribe {
        /// Canonical topic strings to add to the session.
        topics: Vec<String>,
    },
    /// Unsubscribes from one or more canonical topic strings.
    Unsubscribe {
        /// Canonical topic strings to remove from the session.
        topics: Vec<String>,
    },
    /// Application-level keepalive probe carrying a client timestamp (ms).
    Ping {
        /// Unix timestamp in milliseconds.
        ts: i64,
    },
    /// Application-level keepalive response echoing the ping timestamp (ms).
    Pong {
        /// Unix timestamp in milliseconds.
        ts: i64,
    },
}

/// Frames sent from the server to a client over `GET /api/v1/sync/ws`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ServerSyncFrame {
    /// Sent in response to [`ClientSyncCommand::Hello`].
    Welcome {
        /// Active session identifier (ULID).
        session_id: String,
        /// Current highest sequence number on this session.
        seq: u64,
        /// Whether an existing session was resumed.
        resumed: bool,
        /// Server heartbeat cadence in milliseconds.
        heartbeat_ms: u64,
        /// Maximum number of concurrent topics allowed on one session.
        max_topics: usize,
    },
    /// Confirms topics accepted by a [`ClientSyncCommand::Subscribe`].
    Subscribed {
        /// Canonical topic strings now active.
        topics: Vec<String>,
    },
    /// Confirms topics removed by a [`ClientSyncCommand::Unsubscribe`].
    Unsubscribed {
        /// Canonical topic strings removed.
        topics: Vec<String>,
    },
    /// Delivers a sequenced event for a subscribed topic.
    Event {
        /// Monotonic per-session sequence number.
        seq: u64,
        /// Canonical topic string.
        topic: String,
        /// Event kind (e.g. `status.upsert`, `backfill.done`, `remote.status`).
        kind: String,
        /// Event payload JSON.
        payload: Value,
    },
    /// Signals that the client must refetch state because replay could not cover the gap.
    Resync {
        /// Affected topic, or `None` when the whole session must resync.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        topic: Option<String>,
        /// Machine-readable reason (e.g. `buffer_expired`).
        reason: String,
    },
    /// Application-level keepalive probe carrying a server timestamp (ms).
    Ping {
        /// Unix timestamp in milliseconds.
        ts: i64,
    },
    /// Application-level keepalive response echoing the client ping timestamp (ms).
    Pong {
        /// Unix timestamp in milliseconds.
        ts: i64,
    },
    /// Reports a non-fatal protocol or authorization error.
    Error {
        /// Machine-readable error code.
        code: String,
        /// Human-readable error message.
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn sync_topic_round_trips_and_classifies_privacy() {
        let cases = [
            ("home", SyncTopic::Home, true),
            ("notifications", SyncTopic::Notifications, true),
            (
                "account:01abc",
                SyncTopic::Account("01abc".to_owned()),
                false,
            ),
            ("thread:01xyz", SyncTopic::Thread("01xyz".to_owned()), false),
            (
                "remote_timeline:misskey.io:local",
                SyncTopic::RemoteTimeline {
                    host: "misskey.io".to_owned(),
                    channel: "local".to_owned(),
                },
                false,
            ),
        ];

        for (raw, expected, private) in cases {
            let parsed = SyncTopic::from_str(raw).expect("valid topic");
            assert_eq!(parsed, expected);
            assert_eq!(parsed.is_private(), private);
            assert_eq!(parsed.to_string(), raw);
            let encoded = serde_json::to_string(&parsed).expect("serialize topic");
            assert_eq!(encoded, format!("\"{raw}\""));
            let decoded: SyncTopic = serde_json::from_str(&encoded).expect("deserialize topic");
            assert_eq!(decoded, expected);
        }

        let normalized = SyncTopic::from_str("remote_timeline:Misskey.IO:Hybrid").expect("valid");
        assert_eq!(normalized.to_string(), "remote_timeline:misskey.io:hybrid");
    }

    #[test]
    fn sync_topic_rejects_invalid_inputs() {
        for bad in [
            "",
            "public",
            "account:",
            "account:has space",
            "thread:",
            "thread:a\tb",
            "remote_timeline:",
            "remote_timeline:misskey.io",
            "remote_timeline::local",
            "remote_timeline:misskey.io:",
            "remote_timeline:misskey.io:local:extra",
            "remote_timeline:miss key.io:local",
        ] {
            assert!(
                SyncTopic::from_str(bad).is_err(),
                "expected error for invalid topic {bad:?}"
            );
        }
    }

    #[test]
    fn client_sync_commands_round_trip_json() {
        let commands = [
            ClientSyncCommand::Hello {
                session_id: Some("01sess".to_owned()),
                last_seq: Some(42),
            },
            ClientSyncCommand::Hello {
                session_id: None,
                last_seq: None,
            },
            ClientSyncCommand::Subscribe {
                topics: vec!["home".to_owned(), "thread:123".to_owned()],
            },
            ClientSyncCommand::Unsubscribe {
                topics: vec!["thread:123".to_owned()],
            },
            ClientSyncCommand::Ping {
                ts: 1_700_000_000_000,
            },
            ClientSyncCommand::Pong {
                ts: 1_700_000_000_001,
            },
        ];

        for cmd in commands {
            let json = serde_json::to_value(&cmd).expect("serialize command");
            assert!(json.get("op").is_some(), "missing op tag: {json}");
            let back: ClientSyncCommand =
                serde_json::from_value(json).expect("deserialize command");
            assert_eq!(back, cmd);
        }

        let hello_json = serde_json::to_value(ClientSyncCommand::Hello {
            session_id: None,
            last_seq: None,
        })
        .expect("serialize hello");
        assert_eq!(hello_json, json!({ "op": "hello" }));
    }

    #[test]
    fn server_sync_frames_round_trip_json() {
        let frames = [
            ServerSyncFrame::Welcome {
                session_id: "01sess".to_owned(),
                seq: 7,
                resumed: true,
                heartbeat_ms: 20_000,
                max_topics: 64,
            },
            ServerSyncFrame::Subscribed {
                topics: vec!["home".to_owned()],
            },
            ServerSyncFrame::Unsubscribed {
                topics: vec!["home".to_owned()],
            },
            ServerSyncFrame::Event {
                seq: 8,
                topic: "thread:99".to_owned(),
                kind: "backfill.done".to_owned(),
                payload: json!({ "topic": "thread:99" }),
            },
            ServerSyncFrame::Resync {
                topic: None,
                reason: "buffer_expired".to_owned(),
            },
            ServerSyncFrame::Resync {
                topic: Some("account:1".to_owned()),
                reason: "stale".to_owned(),
            },
            ServerSyncFrame::Ping { ts: 100 },
            ServerSyncFrame::Pong { ts: 101 },
            ServerSyncFrame::Error {
                code: "unauthorized".to_owned(),
                message: "sign in required".to_owned(),
            },
        ];

        for frame in frames {
            let json = serde_json::to_value(&frame).expect("serialize frame");
            assert!(json.get("op").is_some(), "missing op tag: {json}");
            let back: ServerSyncFrame = serde_json::from_value(json).expect("deserialize frame");
            assert_eq!(back, frame);
        }
    }
}
