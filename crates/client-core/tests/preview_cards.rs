//! Status preview cards: the backend link and account shapes, plus a plain Mastodon
//! card that omits the Nodus extensions.

use nodus_client_core::model::{PreviewCard, PreviewCardKind, Status};

fn status_with_card(json: &str) -> (serde_json::Value, Status) {
    let fixture: serde_json::Value = serde_json::from_str(json).expect("fixture json");
    let status: Status = serde_json::from_value(fixture.clone()).expect("valid status");
    (fixture, status)
}

#[test]
fn a_link_card_decodes_and_round_trips_the_full_backend_shape() {
    let json = r#"{
        "id": "300",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>see https://example.test/article</p>",
        "visibility": "public",
        "account": {"id": "1", "acct": "alice"},
        "card": {
            "url": "https://example.test/article",
            "title": "A page",
            "description": "Description",
            "type": "video",
            "author_name": "Alice",
            "author_url": "https://example.test/alice",
            "provider_name": "Example",
            "provider_url": "https://example.test",
            "html": "",
            "width": 640,
            "height": 480,
            "image": "https://example.test/card.png",
            "image_description": "Card image",
            "embed_url": "https://example.test/embed/1",
            "blurhash": "LEHV6nWB2yk8pyo0adR*.7kCMdnj",
            "kind": "link",
            "favicon": "https://example.test/favicon.ico"
        }
    }"#;

    let (fixture, status) = status_with_card(json);
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.url, "https://example.test/article");
    assert_eq!(card.title, "A page");
    assert_eq!(card.description, "Description");
    assert_eq!(card.card_type, "video");
    assert_eq!(card.kind, PreviewCardKind::Link);
    assert_eq!(card.width, 640);
    assert_eq!(card.height, 480);
    assert_eq!(card.image.as_deref(), Some("https://example.test/card.png"));
    assert_eq!(card.image_description.as_deref(), Some("Card image"));
    assert_eq!(card.embed_url, "https://example.test/embed/1");
    assert_eq!(
        card.blurhash.as_deref(),
        Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj")
    );
    assert_eq!(
        card.favicon.as_deref(),
        Some("https://example.test/favicon.ico")
    );
    assert!(card.account.is_none());
    assert!(card.status.is_none());

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert_eq!(encoded["card"], fixture["card"]);
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn an_account_card_embeds_the_public_account_with_its_roles() {
    let json = r##"{
        "id": "301",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>profile https://social.test/@alice</p>",
        "visibility": "public",
        "account": {"id": "2", "acct": "bob"},
        "card": {
            "url": "https://social.test/@alice",
            "title": "Alice",
            "description": "bio",
            "type": "link",
            "author_name": "Alice",
            "author_url": "https://social.test/@alice",
            "provider_name": "social.test",
            "provider_url": "https://social.test",
            "html": "",
            "width": 0,
            "height": 0,
            "image": "https://social.test/avatar.png",
            "image_description": null,
            "embed_url": "",
            "blurhash": null,
            "kind": "account",
            "account": {
                "id": "1",
                "acct": "alice",
                "display_name": "Alice",
                "avatar": "https://social.test/avatar.png",
                "roles": [
                    {
                        "name": "Staff",
                        "color": "#A1B2C3",
                        "icon_url": "https://social.test/roles/staff.png",
                        "description": "Team",
                        "badge": true
                    }
                ]
            }
        }
    }"##;

    let (_, status) = status_with_card(json);
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.kind, PreviewCardKind::Account);
    assert!(card.status.is_none());
    let account = card.account.as_ref().expect("nested account");
    assert_eq!(account.acct, "alice");
    assert_eq!(account.avatar, "https://social.test/avatar.png");
    assert_eq!(account.roles.len(), 1);
    assert_eq!(account.roles[0].name, "Staff");
    assert!(account.roles[0].badge);

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    assert_eq!(encoded["card"]["kind"], "account");
    assert_eq!(encoded["card"]["account"]["acct"], "alice");
    assert_eq!(
        encoded["card"]["account"]["roles"][0]["name"],
        serde_json::json!("Staff")
    );
    assert!(encoded["card"].get("status").is_none());
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn a_mastodon_card_without_nodus_extensions_still_decodes() {
    let json = r#"{
        "id": "304",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>link https://mastodon.test/status/1</p>",
        "visibility": "public",
        "account": {"id": "1", "acct": "alice"},
        "card": {
            "url": "https://mastodon.test/status/1",
            "title": "Mastodon post",
            "description": "",
            "type": "link",
            "author_name": "",
            "author_url": "",
            "provider_name": "mastodon.test",
            "provider_url": "https://mastodon.test",
            "html": "",
            "width": 0,
            "height": 0,
            "image": null,
            "embed_url": "",
            "blurhash": null
        }
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid Mastodon status");
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.kind, PreviewCardKind::Link);
    assert_eq!(card.image_description, None);
    assert_eq!(card.favicon, None);
    assert!(card.account.is_none());
    assert!(card.status.is_none());
    assert_eq!(status.reactions, Vec::new());

    let encoded = serde_json::to_value(&status).expect("serialisable status");
    let decoded: Status = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, status);
}

#[test]
fn an_unknown_card_kind_decodes_as_unknown() {
    let json = r#"{
        "id": "305",
        "created_at": "2026-11-12T03:00:00Z",
        "content": "<p>see https://example.test/clip</p>",
        "visibility": "public",
        "account": {"id": "1", "acct": "alice"},
        "card": {
            "url": "https://example.test/clip",
            "title": "Clip",
            "type": "video",
            "kind": "clip"
        }
    }"#;

    let status: Status = serde_json::from_str(json).expect("valid status with future card kind");
    let card: &PreviewCard = status.card.as_ref().expect("card");
    assert_eq!(card.kind, PreviewCardKind::Unknown);
    assert_eq!(card.card_type, "video");
}
