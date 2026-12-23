//! Posts that have not happened yet.

use serde::{Deserialize, Serialize};

/// What a scheduled post will say when it is published.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledParams {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub sensitive: Option<bool>,
    #[serde(default)]
    pub spoiler_text: Option<String>,
    /// Explicitly `null` on a scheduled post with no media attached, so a null is an
    /// empty list rather than a decode failure.
    #[serde(default, deserialize_with = "list_or_null")]
    pub media_ids: Vec<String>,
    #[serde(default)]
    pub in_reply_to_id: Option<String>,
}

/// Reads a list the instance may send as an explicit `null`.
///
/// The scheduled-status endpoint spells out `"media_ids": null` when nothing is
/// attached, and serde's `default` covers an absent key, not a null one.
fn list_or_null<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let list = Option::<Vec<String>>::deserialize(deserializer)?;
    Ok(list.unwrap_or_default())
}

/// A post the instance will publish later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledStatus {
    pub id: String,
    /// RFC 3339, as the instance stores it.
    pub scheduled_at: String,
    #[serde(default)]
    pub params: ScheduledParams,
}

impl ScheduledStatus {
    /// A one-line preview, so a list of these is readable without opening each one.
    pub fn summary(&self) -> String {
        let text = self.params.text.trim();
        if text.is_empty() {
            "(media only)".to_owned()
        } else {
            text.lines().next().unwrap_or_default().to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_is_the_first_line() {
        let scheduled = ScheduledStatus {
            id: "1".into(),
            scheduled_at: "2026-11-08T09:00:00.000Z".into(),
            params: ScheduledParams {
                text: "first line\nsecond line".into(),
                ..ScheduledParams::default()
            },
        };
        assert_eq!(scheduled.summary(), "first line");
    }

    #[test]
    fn a_scheduled_status_with_null_media_ids_still_parses() {
        // `GET /api/v1/scheduled_statuses` sends an explicit null when the post has no
        // attachment; that is an empty list, not a malformed payload.
        let scheduled: ScheduledStatus = serde_json::from_str(
            r#"{"id":"3","scheduled_at":"2026-11-08T09:00:00.000Z","params":{"text":"later","media_ids":null}}"#,
        )
        .expect("null media_ids is a legal payload");
        assert_eq!(scheduled.params.media_ids, Vec::<String>::new());
        assert_eq!(scheduled.params.text, "later");
    }

    #[test]
    fn an_empty_body_is_named_as_media_only() {
        let scheduled = ScheduledStatus {
            id: "2".into(),
            scheduled_at: "2026-11-08T09:00:00.000Z".into(),
            params: ScheduledParams::default(),
        };
        assert_eq!(scheduled.summary(), "(media only)");
    }
}
