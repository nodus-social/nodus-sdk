//! The groups contract: group, member, channel and message shapes, plus the `group_id`
//! carried by statuses.

use nodus_client_core::model::{
    GroupChannel, GroupChannelMessage, GroupDto, GroupMember, GroupRole, GroupVisibility, Status,
};

#[test]
fn group_list_and_detail_decode_the_contract_shape() {
    let json = r#"[
        {
            "id": "g1",
            "name": "Rust",
            "slug": "rust",
            "description": "Systems people",
            "visibility": "private",
            "owner_id": "a1",
            "member_count": 12,
            "viewer_role": "owner"
        },
        {
            "id": "g2",
            "name": "Music",
            "slug": "music",
            "description": "",
            "visibility": "public",
            "owner_id": "a2",
            "member_count": 3,
            "viewer_role": null
        }
    ]"#;
    let groups: Vec<GroupDto> = serde_json::from_str(json).expect("groups decode");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].id, "g1");
    assert_eq!(groups[0].name, "Rust");
    assert_eq!(groups[0].slug, "rust");
    assert_eq!(groups[0].visibility, GroupVisibility::Private);
    assert_eq!(groups[0].owner_id, "a1");
    assert_eq!(groups[0].member_count, 12);
    assert_eq!(groups[0].viewer_role, Some(GroupRole::Owner));
    assert_eq!(groups[1].visibility, GroupVisibility::Public);
    assert_eq!(groups[1].viewer_role, None);

    let encoded = serde_json::to_value(&groups[0]).expect("serialisable group");
    assert_eq!(encoded["visibility"], "private");
    assert_eq!(encoded["viewer_role"], "owner");
}

#[test]
fn unknown_group_visibility_and_role_fall_back_safely() {
    let json = r#"{
        "id": "g1",
        "name": "Odd",
        "visibility": "secret",
        "viewer_role": "intern"
    }"#;
    let group: GroupDto = serde_json::from_str(json).expect("lenient group decode");
    assert_eq!(group.visibility, GroupVisibility::Public);
    assert_eq!(group.viewer_role, Some(GroupRole::Member));
}

#[test]
fn group_member_channel_and_message_decode_with_accounts() {
    let member: GroupMember = serde_json::from_str(
        r#"{
            "account": {"id": "a2", "acct": "bob", "display_name": "Bob"},
            "role": "admin",
            "joined_at": "2026-01-01T00:00:00Z"
        }"#,
    )
    .expect("member");
    assert_eq!(member.account.acct, "bob");
    assert_eq!(member.role, GroupRole::Admin);
    assert_eq!(member.joined_at, "2026-01-01T00:00:00Z");

    let channel: GroupChannel = serde_json::from_str(
        r#"{
            "id": "c1",
            "group_id": "g1",
            "name": "general",
            "description": "Chat",
            "created_at": "2026-01-02T00:00:00Z"
        }"#,
    )
    .expect("channel");
    assert_eq!(channel.group_id, "g1");
    assert_eq!(channel.name, "general");

    let message: GroupChannelMessage = serde_json::from_str(
        r#"{
            "id": "m1",
            "channel_id": "c1",
            "account": {"id": "a2", "acct": "bob", "display_name": "Bob"},
            "content": "hello",
            "created_at": "2026-01-03T00:00:00Z"
        }"#,
    )
    .expect("message");
    assert_eq!(message.channel_id, "c1");
    assert_eq!(message.account.id, "a2");
    assert_eq!(message.content, "hello");
}

#[test]
fn status_carries_an_optional_group_id_and_omits_it_when_absent() {
    let plain: Status = serde_json::from_str(
        r#"{
            "id": "s1",
            "created_at": "2026-01-01T00:00:00Z",
            "content": "<p>hello</p>",
            "visibility": "public",
            "account": {"id": "a1", "acct": "alice"}
        }"#,
    )
    .expect("plain status");
    assert_eq!(plain.group_id, None);
    let encoded = serde_json::to_value(&plain).expect("serialisable");
    assert!(encoded.get("group_id").is_none(), "{encoded}");

    let grouped: Status = serde_json::from_str(
        r#"{
            "id": "s2",
            "created_at": "2026-01-01T00:00:00Z",
            "content": "<p>in group</p>",
            "visibility": "private",
            "account": {"id": "a1", "acct": "alice"},
            "group_id": "g1"
        }"#,
    )
    .expect("grouped status");
    assert_eq!(grouped.group_id.as_deref(), Some("g1"));
    let encoded = serde_json::to_value(&grouped).expect("serialisable");
    assert_eq!(encoded["group_id"], "g1");
}
