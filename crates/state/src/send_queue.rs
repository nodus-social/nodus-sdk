//! Offline send queue & optimistic local echo state (inspired by `matrix-rust-sdk`'s `SendQueue`).
//!
//! Actions queued offline or during transient failures carry a stable `txn_id` (matching
//! the draft's `idempotency_key`), persist across reloads via `CacheKey::SendQueue`, and
//! expose optimistic local-echo `Status` records so UIs render them immediately.

use nodus_client_core::model::{Account, Draft, Status};
use serde::{Deserialize, Serialize};

/// One queued write operation waiting to be delivered to the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedItem {
    /// Client-generated transaction id (also used as `Idempotency-Key` for posts).
    pub txn_id: String,
    /// The write to perform.
    pub action: QueuedAction,
    /// Creation timestamp in Unix milliseconds.
    pub created_at: i64,
    /// Current delivery state.
    pub status: LocalEchoStatus,
}

/// Observable state of the account's outgoing send queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendQueueState {
    /// Queued items in FIFO order.
    pub items: Vec<QueuedItem>,
    /// True when automatic flushing is paused (e.g. offline mode).
    pub paused: bool,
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
        }
    }

    /// Marks `txn_id` as failed, incrementing its retry counter.
    pub fn mark_failed(&mut self, txn_id: &str, error: String) {
        if let Some(item) = self.items.iter_mut().find(|held| held.txn_id == txn_id) {
            let retries = match &item.status {
                LocalEchoStatus::Failed { retries, .. } => retries.saturating_add(1),
                LocalEchoStatus::Pending | LocalEchoStatus::Sending => 1,
            };
            item.status = LocalEchoStatus::Failed { error, retries };
        }
    }

    /// Resets a failed item back to [`LocalEchoStatus::Pending`] so the next flush sends it.
    pub fn retry(&mut self, txn_id: &str) -> bool {
        if let Some(item) = self.items.iter_mut().find(|held| held.txn_id == txn_id) {
            item.status = LocalEchoStatus::Pending;
            self.paused = false;
            return true;
        }
        false
    }

    /// Resets any items left in [`LocalEchoStatus::Sending`] after a crash or reload.
    pub fn reset_in_flight(&mut self) {
        for item in &mut self.items {
            if matches!(item.status, LocalEchoStatus::Sending) {
                item.status = LocalEchoStatus::Pending;
            }
        }
    }

    /// Removes `txn_id` from the queue, returning whether it was present.
    pub fn remove(&mut self, txn_id: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|held| held.txn_id != txn_id);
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
        };
        q.enqueue(QueuedItem {
            txn_id: "txn-1".to_owned(),
            action: QueuedAction::PostStatus(draft),
            created_at: 42,
            status: LocalEchoStatus::Pending,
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
}
