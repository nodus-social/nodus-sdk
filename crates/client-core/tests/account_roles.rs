//! Account roles and local tags as the Nodus account document emits them.

use nodus_client_core::model::{Account, AccountRole};

#[test]
fn an_account_decodes_remote_roles_and_local_tags_and_round_trips_them() {
    let json = r##"{
        "id": "01LOCALACCOUNT",
        "username": "alice",
        "acct": "alice",
        "display_name": "Alice",
        "locked": false,
        "bot": false,
        "discoverable": true,
        "group": false,
        "created_at": "2026-11-01T00:00:00Z",
        "note": "<p>hello</p>",
        "url": "https://social.test/@alice",
        "avatar": "https://social.test/media/a/avatar",
        "avatar_static": "https://social.test/media/a/avatar_static",
        "header": "",
        "header_static": "",
        "avatar_meta": null,
        "header_meta": null,
        "followers_count": 3,
        "following_count": 2,
        "statuses_count": 5,
        "last_status_at": "2026-11-07",
        "noindex": false,
        "emojis": [],
        "roles": [
            {
                "name": "Staff & Friends",
                "color": "#A1B2C3",
                "icon_url": "https://misskey.test/roles/staff.png",
                "description": "Regular member <not html>",
                "badge": false
            },
            {
                "name": "Rust",
                "color": null,
                "icon_url": null,
                "description": "",
                "badge": true
            }
        ],
        "fields": [],
        "moved": null,
        "moved_to": null,
        "suspended": false,
        "limited": false,
        "role": null,
        "staff_role": null
    }"##;

    let account: Account = serde_json::from_str(json).expect("valid account");
    let roles: &[AccountRole] = &account.roles;
    assert_eq!(roles.len(), 2);
    assert_eq!(roles[0].name, "Staff & Friends");
    assert_eq!(roles[0].color.as_deref(), Some("#A1B2C3"));
    assert_eq!(
        roles[0].icon_url.as_deref(),
        Some("https://misskey.test/roles/staff.png")
    );
    assert_eq!(roles[0].description, "Regular member <not html>");
    assert!(!roles[0].badge);
    assert_eq!(roles[1].name, "Rust");
    assert_eq!(roles[1].color, None);
    assert_eq!(roles[1].icon_url, None);
    assert_eq!(roles[1].description, "");
    assert!(roles[1].badge);

    let expected = serde_json::json!([
        {
            "name": "Staff & Friends",
            "color": "#A1B2C3",
            "icon_url": "https://misskey.test/roles/staff.png",
            "description": "Regular member <not html>",
            "badge": false
        },
        {
            "name": "Rust",
            "color": null,
            "icon_url": null,
            "description": "",
            "badge": true
        }
    ]);
    let encoded = serde_json::to_value(&account).expect("serialisable account");
    assert_eq!(encoded["roles"], expected);
    let decoded: Account = serde_json::from_value(encoded).expect("round trip");
    assert_eq!(decoded, account);
}

#[test]
fn an_account_without_roles_decodes_an_empty_list_and_omits_it_when_serialised() {
    let account: Account =
        serde_json::from_str(r#"{"id": "1", "acct": "alice"}"#).expect("valid account");

    assert_eq!(account.roles, Vec::<AccountRole>::new());
    let encoded = serde_json::to_value(&account).expect("serialisable account");
    assert!(encoded.get("roles").is_none());
}
