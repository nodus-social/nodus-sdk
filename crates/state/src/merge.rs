//! Non-destructive entity merge rules for the canonical data-flow pipeline.
//!
//! Every status and account that enters [`crate::AppState`] passes through one of the two
//! merge functions below. A live update prefers the newer source's fields, but a sparse
//! payload carrying an empty/default placeholder never erases a richer value already held.
//! A cache/cold source only fills gaps: present fields stay as they are, and missing ones
//! are completed from the older copy.

use nodus_client_core::model::{Account, Post as Status};

/// Freshness of an incoming entity relative to what the store already holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// An older or cold source (cache restore, background replay): only fill gaps.
    Cache,
    /// A live/fresh source (network answer, stream event, SSR seed): prefer incoming fields.
    Live,
}

/// Merges an account update into the account already held.
///
/// `existing` is what the store holds; `incoming` is the update. The returned account keeps
/// the incoming identity and takes the newer fields according to `freshness`, while a
/// present avatar/display field is never replaced by an empty or default placeholder.
#[must_use]
pub fn merge_account(existing: Account, incoming: Account, freshness: Freshness) -> Account {
    let cache = freshness == Freshness::Cache;
    let display_name_placeholder = display_name_placeholder(&incoming, &existing);
    let note_placeholder = is_placeholder_html(&incoming.note);

    Account {
        id: existing.id,
        acct: merge_acct(existing.acct, incoming.acct, freshness),
        display_name: merge_text(
            existing.display_name,
            incoming.display_name,
            freshness,
            display_name_placeholder,
        ),
        note: merge_text(existing.note, incoming.note, freshness, note_placeholder),
        avatar: merge_picture(existing.avatar, incoming.avatar, freshness),
        header: merge_picture(existing.header, incoming.header, freshness),
        avatar_meta: merge_option(existing.avatar_meta, incoming.avatar_meta, freshness),
        header_meta: merge_option(existing.header_meta, incoming.header_meta, freshness),
        bot: merge_flag(existing.bot, incoming.bot, freshness),
        locked: merge_flag(existing.locked, incoming.locked, freshness),
        followers_count: merge_count(existing.followers_count, incoming.followers_count, cache),
        following_count: merge_count(existing.following_count, incoming.following_count, cache),
        statuses_count: merge_count(existing.statuses_count, incoming.statuses_count, cache),
        last_status_at: merge_optional_text(
            existing.last_status_at,
            incoming.last_status_at,
            freshness,
        ),
        created_at: merge_optional_text(existing.created_at, incoming.created_at, freshness),
        language: merge_optional_text(existing.language, incoming.language, freshness),
        location: merge_optional_text(existing.location, incoming.location, freshness),
        birthday: merge_optional_text(existing.birthday, incoming.birthday, freshness),
        avatar_blurhash: merge_optional_text(
            existing.avatar_blurhash,
            incoming.avatar_blurhash,
            freshness,
        ),
        banner_blurhash: merge_optional_text(
            existing.banner_blurhash,
            incoming.banner_blurhash,
            freshness,
        ),
        discoverable: merge_option(existing.discoverable, incoming.discoverable, freshness),
        indexable: merge_option(existing.indexable, incoming.indexable, freshness),
        noindex: merge_option(existing.noindex, incoming.noindex, freshness),
        moved_to: merge_option(existing.moved_to, incoming.moved_to, freshness),
        also_known_as: merge_vec(existing.also_known_as, incoming.also_known_as, cache),
        fields: merge_vec(existing.fields, incoming.fields, cache),
        emojis: merge_vec(existing.emojis, incoming.emojis, cache),
        roles: merge_vec(existing.roles, incoming.roles, cache),
        avatar_decorations: merge_vec(
            existing.avatar_decorations,
            incoming.avatar_decorations,
            cache,
        ),
        is_cat: merge_flag(existing.is_cat, incoming.is_cat, freshness),
        online_status: merge_optional_text(
            existing.online_status,
            incoming.online_status,
            freshness,
        ),
        followers_visibility: merge_optional_text(
            existing.followers_visibility,
            incoming.followers_visibility,
            freshness,
        ),
        following_visibility: merge_optional_text(
            existing.following_visibility,
            incoming.following_visibility,
            freshness,
        ),
    }
}

fn display_name_placeholder(incoming: &Account, existing: &Account) -> bool {
    let name = incoming.display_name.trim();
    name.is_empty()
        || name.eq_ignore_ascii_case(incoming.acct.trim().trim_start_matches('@'))
        || name.eq_ignore_ascii_case(incoming.id.trim())
        || (name.eq_ignore_ascii_case(existing.acct.trim().trim_start_matches('@'))
            && !existing.display_name.trim().is_empty()
            && !existing
                .display_name
                .trim()
                .eq_ignore_ascii_case(existing.acct.trim().trim_start_matches('@')))
}

/// Merges a status update into the status already held.
///
/// Nested boosts and quotes are merged recursively (bounded to the same depth the store
/// indexes) so a sparse wrapper cannot erase a rich nested post or its author. Live updates
/// win for viewer flags, counts and explicit fields; cache updates only fill gaps. Missing
/// content, media, poll, card, or quote in an update never erases a present richer value.
#[must_use]
pub fn merge_status(existing: Status, incoming: Status, freshness: Freshness) -> Status {
    merge_status_depth(existing, incoming, freshness, 0)
}

const MAX_MERGE_DEPTH: u8 = 4;

fn merge_status_depth(
    existing: Status,
    incoming: Status,
    freshness: Freshness,
    depth: u8,
) -> Status {
    let cache = freshness == Freshness::Cache;

    let account = merge_account(existing.account, incoming.account, freshness);
    let (reblog, quote) = if depth < MAX_MERGE_DEPTH {
        (
            merge_nested_status(existing.reblog, incoming.reblog, freshness, depth + 1),
            merge_nested_status(existing.quote, incoming.quote, freshness, depth + 1),
        )
    } else {
        (
            incoming.reblog.or(existing.reblog),
            incoming.quote.or(existing.quote),
        )
    };

    Status {
        id: existing.id,
        created_at: if existing.created_at.trim().is_empty() {
            incoming.created_at
        } else {
            existing.created_at
        },
        content: merge_html(existing.content, incoming.content, freshness),
        visibility: if cache {
            existing.visibility
        } else {
            incoming.visibility
        },
        account,
        favourites_count: merge_count(existing.favourites_count, incoming.favourites_count, cache),
        reblogs_count: merge_count(existing.reblogs_count, incoming.reblogs_count, cache),
        replies_count: merge_count(existing.replies_count, incoming.replies_count, cache),
        favourited: merge_flag(existing.favourited, incoming.favourited, freshness),
        reblogged: merge_flag(existing.reblogged, incoming.reblogged, freshness),
        bookmarked: merge_flag(existing.bookmarked, incoming.bookmarked, freshness),
        reblog,
        quote,
        in_reply_to_id: merge_optional_text(
            existing.in_reply_to_id,
            incoming.in_reply_to_id,
            freshness,
        ),
        group_id: merge_optional_text(existing.group_id, incoming.group_id, freshness),
        emojis: merge_vec(existing.emojis, incoming.emojis, cache),
        url: merge_optional_text(existing.url, incoming.url, freshness),
        sensitive: merge_flag(existing.sensitive, incoming.sensitive, freshness),
        spoiler_text: merge_text(
            existing.spoiler_text,
            incoming.spoiler_text,
            freshness,
            false,
        ),
        language: merge_optional_text(existing.language, incoming.language, freshness),
        content_format: merge_optional_text(
            existing.content_format,
            incoming.content_format,
            freshness,
        ),
        content_source: merge_optional_text(
            existing.content_source,
            incoming.content_source,
            freshness,
        ),
        media_attachments: merge_vec(
            existing.media_attachments,
            incoming.media_attachments,
            cache,
        ),
        mentions: merge_vec(existing.mentions, incoming.mentions, cache),
        tags: merge_vec(existing.tags, incoming.tags, cache),
        poll: merge_option(existing.poll, incoming.poll, freshness),
        edited_at: merge_timestamp(existing.edited_at, incoming.edited_at),
        pinned: merge_option(existing.pinned, incoming.pinned, freshness),
        card: merge_option(existing.card, incoming.card, freshness),
        reactions: merge_vec(existing.reactions, incoming.reactions, cache),
        viewer_reaction: if cache {
            existing.viewer_reaction.or(incoming.viewer_reaction)
        } else {
            incoming.viewer_reaction
        },
        place: merge_option(existing.place, incoming.place, freshness),
        event: merge_option(existing.event, incoming.event, freshness),
    }
}

fn merge_nested_status(
    existing: Option<Box<Status>>,
    incoming: Option<Box<Status>>,
    freshness: Freshness,
    depth: u8,
) -> Option<Box<Status>> {
    match (existing, incoming) {
        (Some(existing), Some(incoming)) => Some(Box::new(merge_status_depth(
            *existing, *incoming, freshness, depth,
        ))),
        (Some(existing), None) => Some(existing),
        (None, Some(incoming)) => Some(incoming),
        (None, None) => None,
    }
}

fn merge_text(
    existing: String,
    incoming: String,
    freshness: Freshness,
    placeholder: bool,
) -> String {
    let existing_empty = existing.trim().is_empty();
    let incoming_empty = incoming.trim().is_empty();
    if placeholder || incoming_empty {
        if existing_empty { incoming } else { existing }
    } else if freshness == Freshness::Cache && !existing_empty {
        existing
    } else {
        incoming
    }
}

fn merge_html(existing: String, incoming: String, freshness: Freshness) -> String {
    let placeholder = is_placeholder_html(&incoming);
    merge_text(existing, incoming, freshness, placeholder)
}

fn is_placeholder_html(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return true;
    }
    let inner = trimmed
        .strip_prefix("<p>")
        .and_then(|rest| rest.strip_suffix("</p>"));
    inner.is_some_and(|inner| {
        let inner = inner.trim();
        inner.is_empty() || matches!(inner, "<br>" | "<br/>" | "<br />" | "&nbsp;")
    })
}

fn merge_picture(existing: String, incoming: String, freshness: Freshness) -> String {
    let existing_placeholder = is_placeholder_picture(&existing);
    let incoming_placeholder = is_placeholder_picture(&incoming);
    if incoming_placeholder {
        if existing_placeholder {
            incoming
        } else {
            existing
        }
    } else if freshness == Freshness::Cache && !existing_placeholder {
        existing
    } else {
        incoming
    }
}

fn is_placeholder_picture(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty()
        || trimmed.contains("default-avatar")
        || trimmed.contains("default-header")
        || trimmed.contains("/avatars/original/missing")
        || trimmed.ends_with("/missing.png")
}

fn merge_acct(existing: String, incoming: String, freshness: Freshness) -> String {
    if incoming.trim().is_empty() {
        return existing;
    }
    if existing.trim().is_empty() {
        return incoming;
    }
    if freshness == Freshness::Cache {
        return existing;
    }
    let existing_qualified = existing.contains('@');
    let incoming_qualified = incoming.contains('@');
    if existing_qualified && !incoming_qualified {
        existing
    } else {
        incoming
    }
}

fn merge_count(existing: u64, incoming: u64, cache: bool) -> u64 {
    if cache {
        existing.max(incoming)
    } else {
        incoming
    }
}

fn merge_flag(existing: bool, incoming: bool, freshness: Freshness) -> bool {
    match freshness {
        Freshness::Cache => existing || incoming,
        Freshness::Live => incoming,
    }
}

fn merge_option<T: Clone>(
    existing: Option<T>,
    incoming: Option<T>,
    freshness: Freshness,
) -> Option<T> {
    match (existing, incoming) {
        (_, Some(value)) if freshness == Freshness::Live => Some(value),
        (existing, Some(value)) => existing.or(Some(value)),
        (existing, None) => existing,
    }
}

fn merge_optional_text(
    existing: Option<String>,
    incoming: Option<String>,
    freshness: Freshness,
) -> Option<String> {
    merge_option(
        existing.and_then(non_empty_text),
        incoming.and_then(non_empty_text),
        freshness,
    )
}

fn non_empty_text(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

fn merge_timestamp(existing: Option<String>, incoming: Option<String>) -> Option<String> {
    match (existing, incoming) {
        (Some(existing), Some(incoming)) => Some(existing.max(incoming)),
        (Some(existing), None) => Some(existing),
        (None, Some(incoming)) => Some(incoming),
        (None, None) => None,
    }
}

fn merge_vec<T: Clone>(existing: Vec<T>, incoming: Vec<T>, cache: bool) -> Vec<T> {
    if incoming.is_empty() || (cache && !existing.is_empty()) {
        existing
    } else {
        incoming
    }
}

#[cfg(test)]
mod tests {
    use nodus_client_core::model::{Account, Status};

    use super::*;

    fn account(id: &str) -> Account {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "acct": format!("{id}@remote.test"),
            "display_name": id,
            "avatar": "https://remote.test/media/fresh.png",
            "header": "https://remote.test/media/banner.png",
            "followers_count": 12
        }))
        .expect("account")
    }

    #[test]
    fn a_sparse_live_account_does_not_erase_a_richer_avatar_or_name() {
        let existing = account("a1");
        let sparse: Account = serde_json::from_value(serde_json::json!({
            "id": "a1",
            "acct": "a1@remote.test",
            "display_name": "a1@remote.test",
            "avatar": "/media/default-avatar.png",
            "header": "",
            "followers_count": 0
        }))
        .expect("sparse account");

        let merged = merge_account(existing, sparse, Freshness::Live);
        assert_eq!(
            merged.avatar, "https://remote.test/media/fresh.png",
            "default placeholder must not replace a rich avatar"
        );
        assert_eq!(merged.display_name, "a1");
        assert_eq!(merged.header, "https://remote.test/media/banner.png");
    }

    #[test]
    fn a_newer_live_avatar_replaces_an_older_present_avatar() {
        let existing = account("a1");
        let newer: Account = serde_json::from_value(serde_json::json!({
            "id": "a1",
            "acct": "a1@remote.test",
            "display_name": "Fresh Name",
            "avatar": "https://remote.test/media/newer.png"
        }))
        .expect("newer account");
        let merged = merge_account(existing, newer, Freshness::Live);
        assert_eq!(merged.avatar, "https://remote.test/media/newer.png");
        assert_eq!(merged.display_name, "Fresh Name");
    }

    #[test]
    fn a_cache_merge_only_fills_missing_account_fields() {
        let existing = account("a1");
        let cached: Account = serde_json::from_value(serde_json::json!({
            "id": "a1",
            "acct": "a1@remote.test",
            "display_name": "Cached Name",
            "avatar": "https://remote.test/media/cached.png",
            "location": "Oslo"
        }))
        .expect("cached account");

        let merged = merge_account(existing, cached, Freshness::Cache);
        assert_eq!(merged.avatar, "https://remote.test/media/fresh.png");
        assert_eq!(merged.display_name, "a1");
        assert_eq!(merged.location.as_deref(), Some("Oslo"));
    }

    #[test]
    fn a_sparse_live_status_keeps_richer_content_media_and_nested_fields() {
        let existing: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>rich body</p>",
            "visibility": "public",
            "favourites_count": 7,
            "favourited": true,
            "media_attachments": [{"id": "m1", "url": "https://remote.test/m1.png", "type": "image"}],
            "account": {
                "id": "a1",
                "acct": "a1@remote.test",
                "display_name": "Alice",
                "avatar": "https://remote.test/media/alice.png"
            }
        }))
        .expect("existing status");
        let sparse: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p></p>",
            "visibility": "public",
            "account": {
                "id": "a1",
                "acct": "a1@remote.test",
                "display_name": "a1@remote.test",
                "avatar": "/media/default-avatar.png"
            }
        }))
        .expect("sparse status");

        let merged = merge_status(existing, sparse, Freshness::Live);
        assert_eq!(merged.content, "<p>rich body</p>");
        assert_eq!(merged.media_attachments.len(), 1);
        assert_eq!(merged.account.avatar, "https://remote.test/media/alice.png");
        assert_eq!(merged.account.display_name, "Alice");
        assert!(
            !merged.favourited,
            "live viewer flag follows the new source"
        );
        assert_eq!(
            merged.favourites_count, 0,
            "live count follows the new source"
        );
    }

    #[test]
    fn a_cache_status_does_not_overwrite_present_content_or_counts() {
        let existing: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>live body</p>",
            "visibility": "public",
            "favourites_count": 3,
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Alice"}
        }))
        .expect("existing status");
        let cached: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>cached body</p>",
            "visibility": "public",
            "favourites_count": 1,
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Cached Alice"}
        }))
        .expect("cached status");

        let merged = merge_status(existing, cached, Freshness::Cache);
        assert_eq!(merged.content, "<p>live body</p>");
        assert_eq!(merged.favourites_count, 3);
        assert_eq!(merged.account.display_name, "Alice");
    }
}
