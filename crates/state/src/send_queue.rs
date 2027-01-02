//! Offline send queue & optimistic local echo state (inspired by `matrix-rust-sdk`'s `SendQueue`).
//!
//! Actions queued offline or during transient failures carry a stable `txn_id` (matching
//! the draft's `idempotency_key`), persist across reloads via `CacheKey::SendQueue`, and
//! expose optimistic local-echo `Status` records so UIs render them immediately.

use nodus_client_core::model::{Account, Draft, Status, StatusEvent};
use serde::{Deserialize, Serialize};

/// Maximum automatic retries for transient failures before wedging the item.
pub const MAX_TRANSIENT_RETRIES: u32 = 5;

/// Initial exponential backoff delay for transient send-queue retries (ms).
const RETRY_BASE_MS: i64 = 2_000;

/// Maximum exponential backoff delay for transient send-queue retries (ms).
const RETRY_CAP_MS: i64 = 60_000;

/// Classifies a send failure as retryable or terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SendErrorKind {
    /// Network blip, timeout, 429, or 5xx — eligible for exponential backoff retries.
    Transient,
    /// Permanent validation/auth/not-found error — wedges the queue until unwedged or aborted.
    Permanent,
}

/// One queued write operation waiting to be delivered to the instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(
    clippy::large_enum_variant,
    reason = "a queued post owns its full draft; boxing it would only move the allocation to deserialization"
)]
pub enum QueuedAction {
    /// Publish a new status or reply.
    PostStatus(Draft),
    /// Delete an existing status by id.
    DeleteStatus {
        /// Status id to remove.
        id: String,
    },
    /// Follow or unfollow an account.
    Follow {
        /// Target account id.
        account_id: String,
        /// `true` to follow, `false` to unfollow.
        on: bool,
    },
}

/// Delivery state of a queued action (drives local-echo badges in the UI).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LocalEchoStatus {
    /// Waiting to be sent on the next flush.
    #[default]
    Pending,
    /// Currently in flight.
    Sending,
    /// Last attempt failed; kept until retried or cancelled.
    Failed {
        /// Human-readable failure reason.
        error: String,
        /// Number of failed attempts so far.
        retries: u32,
    },
}

/// One item stored in the persistent send queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedItem {
    /// Client-generated transaction id (also used as `Idempotency-Key` for posts).
    pub txn_id: String,
    /// The write to perform.
    pub action: QueuedAction,
    /// Creation timestamp in Unix milliseconds.
    pub created_at: i64,
    /// Current delivery state.
    pub status: LocalEchoStatus,
    /// Parent transaction id that must succeed before this item can be sent.
    #[serde(default)]
    pub parent_txn_id: Option<String>,
    /// Earliest Unix millisecond timestamp when a transient failure may retry.
    #[serde(default)]
    pub next_retry_at: Option<i64>,
    /// Classification of the most recent failure, if any.
    #[serde(default)]
    pub error_kind: Option<SendErrorKind>,
}

/// Observable state of the account's outgoing send queue.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SendQueueState {
    /// Queued items in FIFO order.
    pub items: Vec<QueuedItem>,
    /// True when automatic flushing is paused (e.g. offline mode).
    pub paused: bool,
    /// True when an item encountered a permanent error or exhausted retries, blocking FIFO flush.
    #[serde(default)]
    pub wedged: bool,
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Plain text a status body represents, for comparison with a draft.
fn status_plain_text(status: &Status) -> String {
    if let Some(source) = status.content_source.as_deref() {
        let trimmed = source.trim();
        if !trimmed.is_empty() {
            return normalize_whitespace(trimmed);
        }
    }
    normalize_whitespace(&strip_html(&status.content))
}

fn strip_html(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                text.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => text.push(ch),
            _ => {}
        }
    }
    decode_html_entities(&text)
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

impl SendQueueState {
    /// Adds `item` to the queue unless an item with the same `txn_id` is already held.
    pub fn enqueue(&mut self, item: QueuedItem) {
        if self.items.iter().any(|held| held.txn_id == item.txn_id) {
            return;
        }
        self.items.push(item);
    }

    /// Marks `txn_id` as in flight.
    pub fn mark_sending(&mut self, txn_id: &str) {
        if let Some(item) = self.items.iter_mut().find(|held| held.txn_id == txn_id) {
            item.status = LocalEchoStatus::Sending;
            item.next_retry_at = None;
        }
    }

    /// Marks `txn_id` as failed, incrementing its retry counter.
    pub fn mark_failed(&mut self, txn_id: &str, error: String) {
        self.mark_failed_classified(txn_id, error, SendErrorKind::Transient, 0);
    }

    /// Marks `txn_id` as failed with error classification and exponential backoff / wedging.
    pub fn mark_failed_classified(
        &mut self,
        txn_id: &str,
        error: String,
        kind: SendErrorKind,
        now_ms: i64,
    ) {
        if let Some(item) = self.items.iter_mut().find(|held| held.txn_id == txn_id) {
            let retries = match &item.status {
                LocalEchoStatus::Failed { retries, .. } => retries.saturating_add(1),
                LocalEchoStatus::Pending | LocalEchoStatus::Sending => 1,
            };
            item.status = LocalEchoStatus::Failed { error, retries };
            item.error_kind = Some(kind);
            if kind == SendErrorKind::Transient && retries <= MAX_TRANSIENT_RETRIES {
                let shift = retries.saturating_sub(1).min(6);
                let delay = RETRY_BASE_MS
                    .saturating_mul(1_i64 << shift)
                    .min(RETRY_CAP_MS);
                item.next_retry_at = Some(now_ms.saturating_add(delay));
            } else {
                item.next_retry_at = None;
                self.wedged = true;
            }
        }
    }

    /// Whether `item` is eligible to be sent at `now_ms`.
    #[must_use]
    pub fn is_ready(&self, item: &QueuedItem, now_ms: i64) -> bool {
        if item.parent_txn_id.is_some() {
            return false;
        }
        match item.status {
            LocalEchoStatus::Pending => true,
            LocalEchoStatus::Failed { retries, .. } => {
                item.error_kind == Some(SendErrorKind::Transient)
                    && retries <= MAX_TRANSIENT_RETRIES
                    && item.next_retry_at.is_none_or(|at| now_ms >= at)
            }
            LocalEchoStatus::Sending => false,
        }
    }

    /// Marks a successful parent transaction as resolved, rewriting dependent actions to use
    /// `server_status_id` and unlocking them for immediate delivery.
    pub fn resolve_parent(&mut self, parent_txn_id: &str, server_status_id: &str) {
        self.items.retain(|held| held.txn_id != parent_txn_id);
        for item in &mut self.items {
            if item.parent_txn_id.as_deref() == Some(parent_txn_id) {
                item.parent_txn_id = None;
                match &mut item.action {
                    QueuedAction::PostStatus(draft) => {
                        if draft.in_reply_to_id.as_deref() == Some(parent_txn_id) {
                            draft.in_reply_to_id = Some(server_status_id.to_owned());
                        }
                    }
                    QueuedAction::DeleteStatus { id } if id == parent_txn_id => {
                        server_status_id.clone_into(id);
                    }
                    QueuedAction::DeleteStatus { .. } | QueuedAction::Follow { .. } => {}
                }
            }
        }
        self.recompute_wedged();
    }

    /// Transitively removes `txn_id` and every dependent item waiting on it.
    pub fn abort_with_dependents(&mut self, txn_id: &str) -> Vec<String> {
        let mut doomed = vec![txn_id.to_owned()];
        let mut idx = 0usize;
        while idx < doomed.len() {
            let parent = doomed[idx].clone();
            idx += 1;
            for item in &self.items {
                if item.parent_txn_id.as_deref() == Some(parent.as_str())
                    && !doomed.iter().any(|d| d == &item.txn_id)
                {
                    doomed.push(item.txn_id.clone());
                }
            }
        }
        let mut removed = Vec::new();
        self.items.retain(|item| {
            if doomed.iter().any(|d| d == &item.txn_id) {
                removed.push(item.txn_id.clone());
                false
            } else {
                true
            }
        });
        self.recompute_wedged();
        removed
    }

    /// Clears a wedged item so the queue can resume flushing.
    pub fn unwedge(&mut self, txn_id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|held| held.txn_id == txn_id) {
            item.status = LocalEchoStatus::Pending;
            item.next_retry_at = None;
            item.error_kind = None;
            self.paused = false;
            self.recompute_wedged();
            return true;
        }
        false
    }

    /// Pauses or resumes automatic queue flushing.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Reconciles an incoming remote status against an in-flight/pending local echo.
    ///
    /// Identity is matched by transaction/idempotency key or by plain text, never by
    /// raw `Status::content` HTML: Mastodon/Nodus serialise the body as `<p>…</p>`
    /// while the draft holds plain text. `content_source` is preferred when the
    /// instance sends it; otherwise tags and common entities are stripped for comparison.
    pub fn reconcile_remote_echo(&mut self, status: &Status) -> Option<String> {
        let matched = self.items.iter().find_map(|item| {
            let QueuedAction::PostStatus(draft) = &item.action else {
                return None;
            };
            let id_match = item.txn_id == status.id
                || draft.idempotency_key.as_deref() == Some(status.id.as_str());
            let content_match = matches!(item.status, LocalEchoStatus::Sending)
                && normalize_whitespace(&draft.text) == status_plain_text(status)
                && draft.in_reply_to_id == status.in_reply_to_id;
            (id_match || content_match).then(|| item.txn_id.clone())
        })?;
        self.resolve_parent(&matched, &status.id);
        Some(matched)
    }

    fn recompute_wedged(&mut self) {
        self.wedged = self.items.iter().any(|item| match item.status {
            LocalEchoStatus::Failed { retries, .. } => {
                item.error_kind == Some(SendErrorKind::Permanent) || retries > MAX_TRANSIENT_RETRIES
            }
            LocalEchoStatus::Pending | LocalEchoStatus::Sending => false,
        });
    }

    /// Resets a failed item back to [`LocalEchoStatus::Pending`] so the next flush sends it.
    pub fn retry(&mut self, txn_id: &str) -> bool {
        self.unwedge(txn_id)
    }

    /// Resets any items left in [`LocalEchoStatus::Sending`] after a crash or reload.
    pub fn reset_in_flight(&mut self) {
        for item in &mut self.items {
            if matches!(item.status, LocalEchoStatus::Sending) {
                item.status = LocalEchoStatus::Pending;
            }
        }
    }

    /// Recovers items a previous process left in [`LocalEchoStatus::Sending`].
    ///
    /// An interrupted send may already have reached the instance (for example a
    /// successful POST whose queue-state write failed). Marking it failed and wedged
    /// stops restore + flush from blindly posting it again until the caller verifies
    /// and retries it explicitly.
    pub fn recover_interrupted(&mut self) {
        for item in &mut self.items {
            if matches!(item.status, LocalEchoStatus::Sending) {
                item.status = LocalEchoStatus::Failed {
                    error: "interrupted while sending; verify on the instance before retrying"
                        .to_owned(),
                    retries: 1,
                };
                item.error_kind = Some(SendErrorKind::Permanent);
                item.next_retry_at = None;
            }
        }
        self.recompute_wedged();
    }

    /// Removes `txn_id` from the queue, returning whether it was present.
    pub fn remove(&mut self, txn_id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|held| held.txn_id != txn_id);
        self.recompute_wedged();
        self.items.len() != before
    }

    /// Number of items ready to send on the next flush.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| matches!(item.status, LocalEchoStatus::Pending))
            .count()
    }

    /// Number of items awaiting retry or cancellation.
    #[must_use]
    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| matches!(item.status, LocalEchoStatus::Failed { .. }))
            .count()
    }

    /// Synthesizes optimistic local-echo [`Status`] items for queued [`QueuedAction::PostStatus`] drafts.
    #[must_use]
    pub fn local_echoes(&self, author: &Account) -> Vec<Status> {
        self.items
            .iter()
            .filter_map(|item| {
                let QueuedAction::PostStatus(draft) = &item.action else {
                    return None;
                };
                Some(Status {
                    id: item.txn_id.clone(),
                    created_at: item.created_at.to_string(),
                    content: draft.text.clone(),
                    visibility: draft.visibility,
                    account: author.clone(),
                    favourites_count: 0,
                    reblogs_count: 0,
                    replies_count: 0,
                    favourited: false,
                    reblogged: false,
                    bookmarked: false,
                    reblog: None,
                    quote: None,
                    in_reply_to_id: draft.in_reply_to_id.clone(),
                    group_id: draft.group_id.clone(),
                    emojis: Vec::new(),
                    url: None,
                    sensitive: draft.sensitive,
                    spoiler_text: draft.spoiler_text.clone(),
                    language: draft.language.clone(),
                    content_format: Some("plain".to_owned()),
                    content_source: Some(draft.text.clone()),
                    media_attachments: Vec::new(),
                    mentions: Vec::new(),
                    tags: Vec::new(),
                    poll: None,
                    edited_at: None,
                    pinned: None,
                    card: None,
                    reactions: Vec::new(),
                    viewer_reaction: None,
                    place: draft.place.clone(),
                    event: draft.event.as_ref().map(|event| StatusEvent {
                        start_time: event.start_time.clone(),
                        end_time: event.end_time.clone(),
                        will_attend: 0,
                        might_attend: 0,
                        will_not_attend: 0,
                        viewer_attendance: None,
                    }),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_client_core::model::Visibility;

    fn author() -> Account {
        Account {
            id: "1".to_owned(),
            acct: "ada".to_owned(),
            display_name: "Ada".to_owned(),
            note: String::new(),
            avatar: String::new(),
            avatar_meta: None,
            created_at: None,
            language: None,
            location: None,
            birthday: None,
            avatar_blurhash: None,
            banner_blurhash: None,
            header: String::new(),
            header_meta: None,
            bot: false,
            locked: false,
            followers_count: 0,
            following_count: 0,
            statuses_count: 0,
            last_status_at: None,
            discoverable: None,
            indexable: None,
            noindex: None,
            moved_to: None,
            also_known_as: Vec::new(),
            fields: Vec::new(),
            emojis: Vec::new(),
            roles: Vec::new(),
            avatar_decorations: Vec::new(),
            is_cat: false,
            online_status: None,
            followers_visibility: None,
            following_visibility: None,
        }
    }

    #[test]
    fn enqueue_retry_reset_and_local_echoes() {
        let mut q = SendQueueState::default();
        let draft = Draft {
            text: "Hello offline".to_owned(),
            visibility: Visibility::Public,
            in_reply_to_id: None,
            idempotency_key: Some("txn-1".to_owned()),
            media_ids: Vec::new(),
            spoiler_text: String::new(),
            sensitive: false,
            poll: None,
            language: Some("en".to_owned()),
            place: None,
            event: None,
            group_id: None,
        };
        q.enqueue(QueuedItem {
            txn_id: "txn-1".to_owned(),
            action: QueuedAction::PostStatus(draft),
            created_at: 42,
            status: LocalEchoStatus::Pending,
            parent_txn_id: None,
            next_retry_at: None,
            error_kind: None,
        });
        assert_eq!(q.pending_count(), 1);
        assert_eq!(q.local_echoes(&author())[0].id, "txn-1");

        q.mark_sending("txn-1");
        q.reset_in_flight();
        assert_eq!(q.pending_count(), 1);

        q.mark_failed("txn-1", "offline".to_owned());
        assert_eq!(q.failed_count(), 1);
        assert!(q.retry("txn-1"));
        assert_eq!(q.pending_count(), 1);
        assert!(q.remove("txn-1"));
        assert_eq!(q.items, Vec::<QueuedItem>::new());
    }

    fn queued_post(text: &str) -> SendQueueState {
        let mut q = SendQueueState::default();
        q.enqueue(QueuedItem {
            txn_id: "local-1".to_owned(),
            action: QueuedAction::PostStatus(Draft {
                text: text.to_owned(),
                visibility: Visibility::Public,
                in_reply_to_id: None,
                idempotency_key: Some("local-1".to_owned()),
                media_ids: Vec::new(),
                spoiler_text: String::new(),
                sensitive: false,
                poll: None,
                language: None,
                place: None,
                event: None,
                group_id: None,
            }),
            created_at: 42,
            status: LocalEchoStatus::Pending,
            parent_txn_id: None,
            next_retry_at: None,
            error_kind: None,
        });
        q
    }

    #[test]
    fn reconcile_remote_echo_matches_plain_html_and_content_source() {
        let mut html_queue = queued_post("echo & me");
        let mut remote = html_queue.local_echoes(&author())[0].clone();
        remote.id = "srv-1".to_owned();
        remote.content = "<p>echo &amp; me</p>".to_owned();
        remote.content_source = None;
        html_queue.mark_sending("local-1");
        assert_eq!(
            html_queue.reconcile_remote_echo(&remote).as_deref(),
            Some("local-1"),
            "HTML paragraph markup must not prevent plain-text matching"
        );

        let mut source_queue = queued_post("source text");
        let mut source_status = source_queue.local_echoes(&author())[0].clone();
        source_status.id = "srv-2".to_owned();
        source_status.content = "<p>different rendering</p>".to_owned();
        source_status.content_source = Some("source text".to_owned());
        source_queue.mark_sending("local-1");
        assert_eq!(
            source_queue
                .reconcile_remote_echo(&source_status)
                .as_deref(),
            Some("local-1"),
            "content_source is authoritative when present"
        );
    }

    #[test]
    fn recover_interrupted_does_not_blindly_resend_sending_items() {
        let mut q = queued_post("already may have sent");
        q.mark_sending("local-1");
        q.recover_interrupted();
        assert_eq!(q.pending_count(), 0);
        assert_eq!(q.failed_count(), 1);
        assert!(q.wedged);
        assert!(!q.is_ready(&q.items[0], i64::MAX));
        assert!(q.retry("local-1"));
        assert_eq!(q.pending_count(), 1);
        assert!(!q.wedged);
    }
}
