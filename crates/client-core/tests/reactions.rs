//! Display-only reaction tallies on a status document.

use nodus_client_core::model::{ReactionCount, Status};

#[test]
fn a_status_decodes_and_round_trips_the_backend_reaction_tally() {
    let json = r#"{
        "id": "200",
        "created_at": "2026-11-12T03:00:00Z",
        "in_reply_to_id": null,
        "in_reply_to_account_id": null,
        "sensitive": false,
        "spoiler_text": "",
        "visibility": "public",
        "language": "en",
        "uri": "https://social.test/@alice/200",
        "url": "https://social.test/@alice/200",
        "replies_count": 0,
        "reblogs_count": 1,
        "favourites_count": 3,
        "edited_at": null,
        "content": "<p>hello :blob:</p>",
        "content_format": "html",
        "content_source": null,
        "reblog": null,
        "quote": null,
        "account": {"id": "1", "acct": "alice", "display_name": "Alice"},
        "media_attachments": [],
        "mentions": [],
        "tags": [],
        "emojis": [],
        "card": null,
        "poll": null,
        "application": {"name": "Nodus", "website": null},
        "favourited": false,
        "reblogged": false,
        "muted": false,
        "bookmarked": false,
        "reactions": [
            {"reaction": "❤️", "count": 2},
            {"reaction": ":blob:", "count": 1}
        ]
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid status");
    let reactions: &[ReactionCount] = &status.reactions;
    assert_eq!(reactions.len(), 2);
    assert_eq!(reactions[0].reaction, "❤️");
    assert_eq!(reactions[0].count, 2);
    assert_eq!(reactions[1].reaction, ":blob:");
    assert_eq!(reactions[1].count, 1);
    assert_eq!(status.card, None);

    let expected = serde_json::json!([
        {"reaction": "❤️", "count": 2},
        {"reaction": ":blob:", "count": 1}
    ]);
    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert_eq!(encoded["reactions"], expected);
    assert!(
        encoded.get("card").is_none(),
        "an absent card must not serialise as null: {encoded}"
    );
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn a_status_without_reactions_decodes_an_empty_list_and_omits_them_when_serialised() {
    let json = r#"{
        "id": "201",
        "created_at": "2026-11-12T03:00:00Z",
        "visibility": "public",
        "account": {"id": "1", "acct": "alice"}
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid status");
    assert_eq!(status.reactions, Vec::<ReactionCount>::new());
    assert_eq!(status.card, None);

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert!(encoded.get("reactions").is_none());
    assert!(encoded.get("card").is_none());
}
