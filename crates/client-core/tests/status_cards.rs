//! The compact public status embedded inside a `"status"` preview card.

use nodus_client_core::model::{PreviewCard, PreviewCardKind, PreviewStatus, Status, Visibility};

fn status_with_card(json: &str) -> Status {
    let fixture: serde_json::Value = serde_json::from_str(json).expect("fixture json");
    serde_json::from_value(fixture).expect("valid status")
}

#[test]
fn a_status_card_embeds_the_compact_status_preview() {
    let json = r#"{
        "id": "302",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>post https://social.test/@alice/400</p>",
        "visibility": "public",
        "account": {"id": "2", "acct": "bob"},
        "card": {
            "url": "https://social.test/@alice/400",
            "title": "Alice",
            "description": "the target body",
            "type": "link",
            "author_name": "Alice",
            "author_url": "https://social.test/@alice",
            "provider_name": "social.test",
            "provider_url": "https://social.test",
            "html": "",
            "width": 0,
            "height": 0,
            "image": null,
            "image_description": null,
            "embed_url": "",
            "blurhash": null,
            "kind": "status",
            "status": {
                "id": "400",
                "uri": "https://social.test/@alice/400",
                "url": "https://social.test/@alice/400",
                "created_at": "2026-11-10T00:00:00Z",
                "content": "<p>the target body</p>",
                "content_text": "the target body",
                "spoiler_text": "",
                "sensitive": false,
                "visibility": "public",
                "account": {"id": "1", "acct": "alice", "display_name": "Alice"}
            }
        }
    }"#;

    let status = status_with_card(json);
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.kind, PreviewCardKind::Status);
    assert!(card.account.is_none());
    let preview: &PreviewStatus = card.status.as_ref().expect("preview");
    assert_eq!(preview.id, "400");
    assert_eq!(preview.uri, "https://social.test/@alice/400");
    assert_eq!(preview.url, "https://social.test/@alice/400");
    assert_eq!(preview.created_at, "2026-11-10T00:00:00Z");
    assert_eq!(preview.content.as_deref(), Some("<p>the target body</p>"));
    assert_eq!(preview.content_text.as_deref(), Some("the target body"));
    assert_eq!(preview.spoiler_text, "");
    assert!(!preview.sensitive);
    assert_eq!(preview.visibility, Visibility::Public);
    assert_eq!(preview.account.acct, "alice");

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert_eq!(encoded["card"]["kind"], "status");
    assert_eq!(
        encoded["card"]["status"]["content_text"],
        serde_json::json!("the target body")
    );
    assert!(encoded["card"].get("account").is_none());
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn a_sensitive_status_card_omits_content_and_decodes_without_it() {
    let json = r#"{
        "id": "303",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>post https://social.test/@alice/401</p>",
        "visibility": "public",
        "account": {"id": "2", "acct": "bob"},
        "card": {
            "url": "https://social.test/@alice/401",
            "title": "Alice",
            "description": "CW warning 914",
            "type": "link",
            "author_name": "Alice",
            "author_url": "https://social.test/@alice",
            "provider_name": "social.test",
            "provider_url": "https://social.test",
            "html": "",
            "width": 0,
            "height": 0,
            "image": null,
            "image_description": null,
            "embed_url": "",
            "blurhash": null,
            "kind": "status",
            "status": {
                "id": "401",
                "uri": "https://social.test/@alice/401",
                "url": "https://social.test/@alice/401",
                "created_at": "2026-11-10T00:00:00Z",
                "spoiler_text": "CW warning 914",
                "sensitive": true,
                "visibility": "public",
                "account": {"id": "1", "acct": "alice"}
            }
        }
    }"#;

    let status = status_with_card(json);
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.kind, PreviewCardKind::Status);
    assert_eq!(card.description, "CW warning 914");
    let preview: &PreviewStatus = card.status.as_ref().expect("preview");
    assert!(preview.sensitive);
    assert_eq!(preview.spoiler_text, "CW warning 914");
    assert_eq!(preview.content, None);
    assert_eq!(preview.content_text, None);

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert!(
        encoded["card"]["status"].get("content").is_none(),
        "a sensitive preview must not invent content: {encoded}"
    );
    assert!(
        encoded["card"]["status"].get("content_text").is_none(),
        "a sensitive preview must not invent content_text: {encoded}"
    );
    assert_eq!(
        encoded["card"]["status"]["sensitive"],
        serde_json::json!(true)
    );
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}
