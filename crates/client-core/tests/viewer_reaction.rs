//! The signed-in account's own reaction on a status document.

use nodus_client_core::model::Status;

#[test]
fn a_status_decodes_and_round_trips_the_viewer_reaction() {
    let json = r#"{
        "id": "300",
        "created_at": "2026-11-12T03:00:00Z",
        "visibility": "public",
        "content": "<p>hello :blob:</p>",
        "account": {"id": "1", "acct": "alice", "display_name": "Alice"},
        "reactions": [{"reaction": ":blob:", "count": 1}],
        "viewer_reaction": ":blob:"
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid status");
    assert_eq!(status.viewer_reaction.as_deref(), Some(":blob:"));

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert_eq!(encoded["viewer_reaction"], ":blob:");
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn a_status_without_a_viewer_reaction_omits_the_member_when_serialised() {
    let json = r#"{
        "id": "301",
        "created_at": "2026-11-12T03:00:00Z",
        "visibility": "public",
        "account": {"id": "1", "acct": "alice"}
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid status");
    assert_eq!(status.viewer_reaction, None);

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert!(
        encoded.get("viewer_reaction").is_none(),
        "an absent viewer reaction must not serialise as null: {encoded}"
    );
}
