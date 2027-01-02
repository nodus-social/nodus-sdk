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
    let sparse = freshness == Freshness::Live && account_payload_is_sparse(&incoming);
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
        avatar_meta: merge_option(existing.avatar_meta, incoming.avatar_meta, freshness, false),
        header_meta: merge_option(existing.header_meta, incoming.header_meta, freshness, false),
        bot: merge_flag(existing.bot, incoming.bot, freshness, sparse),
        locked: merge_flag(existing.locked, incoming.locked, freshness, sparse),
        followers_count: merge_count(
            existing.followers_count,
            incoming.followers_count,
            cache,
            sparse,
        ),
        following_count: merge_count(
            existing.following_count,
            incoming.following_count,
            cache,
            sparse,
        ),
        statuses_count: merge_count(
            existing.statuses_count,
            incoming.statuses_count,
            cache,
            sparse,
        ),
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
        discoverable: merge_option(
            existing.discoverable,
            incoming.discoverable,
            freshness,
            false,
        ),
        indexable: merge_option(existing.indexable, incoming.indexable, freshness, false),
        noindex: merge_option(existing.noindex, incoming.noindex, freshness, false),
        moved_to: merge_option(existing.moved_to, incoming.moved_to, freshness, false),
        also_known_as: merge_vec(existing.also_known_as, incoming.also_known_as, cache, false),
        fields: merge_vec(existing.fields, incoming.fields, cache, false),
        emojis: merge_vec(existing.emojis, incoming.emojis, cache, false),
        roles: merge_vec(existing.roles, incoming.roles, cache, false),
        avatar_decorations: merge_vec(
            existing.avatar_decorations,
            incoming.avatar_decorations,
            cache,
            false,
        ),
        is_cat: merge_flag(existing.is_cat, incoming.is_cat, freshness, sparse),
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

#[allow(clippy::too_many_lines)]
fn merge_status_depth(
    existing: Status,
    incoming: Status,
    freshness: Freshness,
    depth: u8,
) -> Status {
    let cache = freshness == Freshness::Cache;
    let authoritative = freshness == Freshness::Live && is_authoritative_edit(&existing, &incoming);
    let sparse =
        freshness == Freshness::Live && !authoritative && status_payload_is_sparse(&incoming);

    let account = merge_account(existing.account, incoming.account, freshness);
    let (reblog, quote) = if depth < MAX_MERGE_DEPTH {
        (
            merge_nested_status(
                existing.reblog,
                incoming.reblog,
                freshness,
                depth + 1,
                false,
            ),
            merge_nested_status(
                existing.quote,
                incoming.quote,
                freshness,
                depth + 1,
                authoritative,
            ),
        )
    } else {
        (
            incoming.reblog.or(existing.reblog),
            if authoritative {
                incoming.quote
            } else {
                incoming.quote.or(existing.quote)
            },
        )
    };
    let clear_missing = authoritative;
    let viewer_reaction = if cache || sparse {
        existing.viewer_reaction.or(incoming.viewer_reaction)
    } else {
        incoming.viewer_reaction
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
        favourites_count: merge_count(
            existing.favourites_count,
            incoming.favourites_count,
            cache,
            sparse,
        ),
        reblogs_count: merge_count(
            existing.reblogs_count,
            incoming.reblogs_count,
            cache,
            sparse,
        ),
        replies_count: merge_count(
            existing.replies_count,
            incoming.replies_count,
            cache,
            sparse,
        ),
        favourited: merge_flag(existing.favourited, incoming.favourited, freshness, sparse),
        reblogged: merge_flag(existing.reblogged, incoming.reblogged, freshness, sparse),
        bookmarked: merge_flag(existing.bookmarked, incoming.bookmarked, freshness, sparse),
        reblog,
        quote,
        in_reply_to_id: merge_optional_text(
            existing.in_reply_to_id,
            incoming.in_reply_to_id,
            freshness,
        ),
        group_id: merge_optional_text(existing.group_id, incoming.group_id, freshness),
        emojis: merge_vec(existing.emojis, incoming.emojis, cache, clear_missing),
        url: merge_optional_text(existing.url, incoming.url, freshness),
        sensitive: merge_flag(existing.sensitive, incoming.sensitive, freshness, sparse),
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
            clear_missing,
        ),
        mentions: merge_vec(existing.mentions, incoming.mentions, cache, clear_missing),
        tags: merge_vec(existing.tags, incoming.tags, cache, clear_missing),
        poll: merge_option(existing.poll, incoming.poll, freshness, clear_missing),
        edited_at: merge_timestamp(existing.edited_at, incoming.edited_at),
        pinned: merge_option(existing.pinned, incoming.pinned, freshness, false),
        card: merge_option(existing.card, incoming.card, freshness, clear_missing),
        reactions: merge_vec(existing.reactions, incoming.reactions, cache, clear_missing),
        viewer_reaction,
        place: merge_option(existing.place, incoming.place, freshness, clear_missing),
        event: merge_option(existing.event, incoming.event, freshness, clear_missing),
    }
}

fn merge_nested_status(
    existing: Option<Box<Status>>,
    incoming: Option<Box<Status>>,
    freshness: Freshness,
    depth: u8,
    clear_missing: bool,
) -> Option<Box<Status>> {
    match (existing, incoming) {
        (Some(existing), Some(incoming)) => Some(Box::new(merge_status_depth(
            *existing, *incoming, freshness, depth,
        ))),
        (Some(existing), None) if clear_missing => {
            let _ = existing;
            None
        }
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

/// Whether a live status payload is an explicit edit that may clear absent structure.
///
/// Edits carry `edited_at`; an older or missing marker means the payload may be a
/// sparse notification/repair copy whose defaults must not erase richer held state.
fn is_authoritative_edit(existing: &Status, incoming: &Status) -> bool {
    match (&incoming.edited_at, &existing.edited_at) {
        (Some(new), Some(old)) => new >= old,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Whether a live status payload looks like a partial/sparse placeholder rather than a
/// complete authoritative status.
fn status_payload_is_sparse(incoming: &Status) -> bool {
    let placeholder = is_placeholder_html(&incoming.content);
    let empty_collections = incoming.media_attachments.is_empty()
        && incoming.tags.is_empty()
        && incoming.mentions.is_empty()
        && incoming.emojis.is_empty()
        && incoming.reactions.is_empty();
    let default_viewer_state = !incoming.favourited
        && !incoming.reblogged
        && !incoming.bookmarked
        && incoming.favourites_count == 0
        && incoming.reblogs_count == 0
        && incoming.replies_count == 0
        && incoming.viewer_reaction.is_none();
    let empty_options =
        incoming.poll.is_none() && incoming.card.is_none() && incoming.quote.is_none();
    empty_options && (placeholder || (empty_collections && default_viewer_state))
}

fn account_payload_is_sparse(incoming: &Account) -> bool {
    let name_placeholder = incoming.display_name.trim().is_empty()
        || incoming
            .display_name
            .trim()
            .eq_ignore_ascii_case(incoming.acct.trim().trim_start_matches('@'))
        || incoming
            .display_name
            .trim()
            .eq_ignore_ascii_case(incoming.id.trim());
    let picture_placeholder = is_placeholder_picture(&incoming.avatar);
    let note_placeholder = is_placeholder_html(&incoming.note);
    (name_placeholder || picture_placeholder || note_placeholder)
        && incoming.followers_count == 0
        && incoming.following_count == 0
        && incoming.statuses_count == 0
        && incoming.fields.is_empty()
        && incoming.emojis.is_empty()
        && incoming.roles.is_empty()
        && incoming.avatar_decorations.is_empty()
}

fn merge_count(existing: u64, incoming: u64, cache: bool, sparse: bool) -> u64 {
    if cache || sparse {
        existing.max(incoming)
    } else {
        incoming
    }
}

fn merge_flag(existing: bool, incoming: bool, freshness: Freshness, sparse: bool) -> bool {
    match freshness {
        Freshness::Cache => existing || incoming,
        Freshness::Live if sparse => existing || incoming,
        Freshness::Live => incoming,
    }
}

fn merge_option<T: Clone>(
    existing: Option<T>,
    incoming: Option<T>,
    freshness: Freshness,
    clear_missing: bool,
) -> Option<T> {
    match (existing, incoming) {
        (_, Some(value)) if freshness == Freshness::Live => Some(value),
        (existing, Some(value)) => existing.or(Some(value)),
        (_, None) if clear_missing => None,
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
        false,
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

fn merge_vec<T: Clone>(
    existing: Vec<T>,
    incoming: Vec<T>,
    cache: bool,
    clear_missing: bool,
) -> Vec<T> {
    if incoming.is_empty() {
        if clear_missing { incoming } else { existing }
    } else if cache && !existing.is_empty() {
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
        assert_eq!(
            merged.followers_count, 12,
            "a sparse zero count must not erase a richer held count"
        );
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
            merged.favourited,
            "a sparse live payload must not erase a held viewer flag"
        );
        assert_eq!(
            merged.favourites_count, 7,
            "a sparse live count must not erase a richer held count"
        );
    }

    #[test]
    fn a_sparse_live_status_keeps_held_collections_poll_card_and_quote() {
        let existing: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>rich body</p>",
            "visibility": "public",
            "favourites_count": 3,
            "favourited": true,
            "reblogged": true,
            "bookmarked": true,
            "viewer_reaction": "🔥",
            "media_attachments": [{"id": "m1", "url": "https://remote.test/m1.png", "type": "image"}],
            "tags": [{"name": "rust", "url": "https://remote.test/tags/rust"}],
            "poll": {"id": "p1", "options": [{"title": "A", "votes_count": 1}]},
            "card": {"url": "https://remote.test/card", "title": "Card"},
            "quote": {
                "id": "q1",
                "created_at": "2026-11-07T00:00:00.000Z",
                "content": "<p>quoted</p>",
                "visibility": "public",
                "account": {"id": "a2", "acct": "bob@remote.test", "display_name": "Bob"}
            },
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Alice"}
        }))
        .expect("existing status");
        let sparse: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p></p>",
            "visibility": "public",
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Alice"}
        }))
        .expect("sparse status");

        let merged = merge_status(existing, sparse, Freshness::Live);
        assert_eq!(merged.media_attachments.len(), 1);
        assert_eq!(merged.tags.len(), 1);
        assert!(merged.poll.is_some());
        assert!(merged.card.is_some());
        assert!(merged.quote.is_some());
        assert_eq!(merged.viewer_reaction.as_deref(), Some("🔥"));
        assert!(merged.favourited && merged.reblogged && merged.bookmarked);
    }

    #[test]
    fn an_authoritative_edit_clears_removed_collections_poll_quote_and_card() {
        let existing: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>before edit</p>",
            "visibility": "public",
            "edited_at": "2026-11-07T01:00:00.000Z",
            "media_attachments": [{"id": "m1", "url": "https://remote.test/m1.png", "type": "image"}],
            "tags": [{"name": "rust", "url": "https://remote.test/tags/rust"}],
            "poll": {"id": "p1", "options": [{"title": "A", "votes_count": 1}]},
            "card": {"url": "https://remote.test/card", "title": "Card"},
            "quote": {
                "id": "q1",
                "created_at": "2026-11-07T00:00:00.000Z",
                "content": "<p>quoted</p>",
                "visibility": "public",
                "account": {"id": "a2", "acct": "bob@remote.test", "display_name": "Bob"}
            },
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Alice"}
        }))
        .expect("existing status");
        let edited: Status = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>after edit</p>",
            "visibility": "public",
            "edited_at": "2026-11-07T02:00:00.000Z",
            "account": {"id": "a1", "acct": "a1@remote.test", "display_name": "Alice"}
        }))
        .expect("edited status");

        let merged = merge_status(existing, edited, Freshness::Live);
        assert_eq!(merged.content, "<p>after edit</p>");
        assert_eq!(
            merged.edited_at.as_deref(),
            Some("2026-11-07T02:00:00.000Z")
        );
        assert_eq!(merged.media_attachments.len(), 0);
        assert_eq!(merged.tags.len(), 0);
        assert!(merged.poll.is_none());
        assert!(merged.card.is_none());
        assert!(merged.quote.is_none());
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
