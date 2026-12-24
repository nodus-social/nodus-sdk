//! Profile updates serialise only the members the caller set.

use nodus_client_core::model::ProfileUpdate;

#[test]
fn a_profile_update_with_tags_serialises_the_tags_list() {
    let update = ProfileUpdate::new()
        .display_name("Alice")
        .tags(vec!["rust".to_owned(), "foss".to_owned()]);

    let encoded = serde_json::to_value(&update).expect("serialisable update");
    assert_eq!(
        encoded,
        serde_json::json!({
            "display_name": "Alice",
            "tags": ["rust", "foss"]
        })
    );
    assert!(!update.is_empty());
}

#[test]
fn a_profile_update_with_empty_tags_serialises_the_empty_list() {
    let update = ProfileUpdate::new().tags(Vec::new());

    let encoded = serde_json::to_value(&update).expect("serialisable update");
    assert_eq!(encoded, serde_json::json!({ "tags": [] }));
    assert!(!update.is_empty());
}

#[test]
fn a_profile_update_without_tags_omits_the_member() {
    let update = ProfileUpdate::new().display_name("Alice").note("Hello");

    let encoded = serde_json::to_value(&update).expect("serialisable update");
    assert_eq!(
        encoded,
        serde_json::json!({
            "display_name": "Alice",
            "note": "Hello"
        })
    );
    assert!(encoded.get("tags").is_none());
    assert!(ProfileUpdate::new().is_empty());
}
