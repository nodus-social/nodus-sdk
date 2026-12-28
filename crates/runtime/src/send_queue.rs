//! Persistent offline send queue runtime for [`Sdk`].
//!
//! Inspired by `matrix-rust-sdk`'s `SendQueue`: outgoing writes receive a stable
//! `txn_id` (matching the draft's `idempotency_key`), persist across reloads in
//! [`CacheKey::SendQueue`], expose optimistic local-echo statuses via
//! [`SendQueueState::local_echoes`], and flush FIFO with per-item retry state.

use nodus_client_core::InstanceApi;
use nodus_client_core::model::LocalId;
use nodus_persist::{CacheKey, Persistence};
use nodus_state::{Command, Discovery, LocalEchoStatus, QueuedAction, QueuedItem, SendQueueState};

use crate::clock::Clock;
use crate::error::{PersistenceError, SdkError};
use crate::sdk::Sdk;

/// Outcome of one [`Sdk::flush_send_queue`] pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SendQueueReport {
    /// Items delivered successfully during this pass.
    pub sent: usize,
    /// Items that failed during this pass and remain in the queue for retry.
    pub failed: usize,
    /// Total items still remaining in the queue after this pass.
    pub remaining: usize,
}

impl<I, D, P, C> Sdk<I, D, P, C>
where
    I: InstanceApi,
    D: Discovery,
    P: Persistence,
    C: Clock,
{
    fn send_queue_key(&self) -> Option<CacheKey> {
        self.state.session.with(|session| {
            session.as_ref().map(|session| CacheKey::SendQueue {
                host: session.host.clone(),
                account_id: session.account_id.clone(),
            })
        })
    }

    async fn persist_send_queue(
        &self,
        state: &SendQueueState,
    ) -> Result<(), SdkError<I::Error, D::Error>> {
        let Some(key) = self.send_queue_key() else {
            return Ok(());
        };
        if state.items.is_empty() {
            let _ = self.persistence.remove(&key).await;
            return Ok(());
        }
        let bytes = serde_json::to_vec(state)
            .map_err(|error| SdkError::Persistence(PersistenceError::Serde(error.to_string())))?;
        self.persistence
            .store(&key, bytes)
            .await
            .map_err(SdkError::Persistence)
    }

    fn next_txn_id(&self) -> String {
        let seq = self.send_seq.get().wrapping_add(1);
        self.send_seq.set(seq);
        format!("local-{}-{seq}", self.clock.now_unix_millis())
    }

    /// Current snapshot of the persistent outgoing send queue.
    #[must_use]
    pub fn send_queue(&self) -> SendQueueState {
        self.state.send_queue.get()
    }

    /// Enqueues an outgoing write action with a stable `txn_id`, updates state, and persists it.
    pub async fn enqueue_action(
        &self,
        mut action: QueuedAction,
    ) -> Result<String, SdkError<I::Error, D::Error>> {
        let txn_id = match &mut action {
            QueuedAction::PostStatus(draft) => {
                let id = draft
                    .idempotency_key
                    .clone()
                    .filter(|key| !key.trim().is_empty())
                    .unwrap_or_else(|| self.next_txn_id());
                draft.idempotency_key = Some(id.clone());
                id
            }
            QueuedAction::DeleteStatus { .. } | QueuedAction::Follow { .. } => self.next_txn_id(),
        };
        let item = QueuedItem {
            txn_id: txn_id.clone(),
            action,
            created_at: self.clock.now_unix_millis(),
            status: LocalEchoStatus::Pending,
        };
        let mut next = self.state.send_queue.get();
        next.enqueue(item);
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(txn_id)
    }

    /// Restores queued items for the active session from persistence, resetting any
    /// interrupted `Sending` items back to `Pending`.
    pub async fn restore_send_queue(&self) -> Result<usize, SdkError<I::Error, D::Error>> {
        let Some(key) = self.send_queue_key() else {
            return Ok(0);
        };
        let Some(bytes) = self
            .persistence
            .load(&key)
            .await
            .map_err(SdkError::Persistence)?
        else {
            return Ok(0);
        };
        let mut restored: SendQueueState = serde_json::from_slice(&bytes)
            .map_err(|error| SdkError::Persistence(PersistenceError::Serde(error.to_string())))?;
        restored.reset_in_flight();
        let count = restored.items.len();
        self.dispatch(Command::SendQueueUpdated(restored));
        Ok(count)
    }

    /// Marks a failed item back to `Pending` so the next flush retries it.
    pub async fn retry_send_queue_item(
        &self,
        txn_id: &str,
    ) -> Result<bool, SdkError<I::Error, D::Error>> {
        let mut next = self.state.send_queue.get();
        if !next.retry(txn_id) {
            return Ok(false);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(true)
    }

    /// Cancels and removes an item from the queue.
    pub async fn cancel_send_queue_item(
        &self,
        txn_id: &str,
    ) -> Result<bool, SdkError<I::Error, D::Error>> {
        let mut next = self.state.send_queue.get();
        if !next.remove(txn_id) {
            return Ok(false);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(true)
    }

    /// Attempts to deliver all pending items FIFO, persisting progress after each item.
    pub async fn flush_send_queue(&self) -> SendQueueReport {
        let epoch = self.session_epoch.get();
        let snapshot = self.state.send_queue.get();
        if snapshot.paused {
            return SendQueueReport {
                sent: 0,
                failed: 0,
                remaining: snapshot.items.len(),
            };
        }

        let pending_ids: Vec<String> = snapshot
            .items
            .iter()
            .filter(|item| matches!(item.status, LocalEchoStatus::Pending))
            .map(|item| item.txn_id.clone())
            .collect();

        let mut report = SendQueueReport::default();
        for txn_id in pending_ids {
            if self.session_epoch.get() != epoch {
                break;
            }
            let Some(item) = self
                .state
                .send_queue
                .with(|state| state.items.iter().find(|it| it.txn_id == txn_id).cloned())
            else {
                continue;
            };
            let mut sending = self.state.send_queue.get();
            sending.mark_sending(&txn_id);
            self.dispatch(Command::SendQueueUpdated(sending));

            let outcome = match item.action {
                QueuedAction::PostStatus(draft) => match self.instance.post_status(&draft).await {
                    Ok(status) => {
                        if self.session_epoch.get() == epoch {
                            self.upsert_entities(vec![status], Vec::new());
                        }
                        Ok(())
                    }
                    Err(error) => Err(format!("{error:?}")),
                },
                QueuedAction::DeleteStatus { id } => match self.instance.delete_status(&id).await {
                    Ok(()) => {
                        if self.session_epoch.get() == epoch {
                            self.dispatch(Command::StatusRemoved(id));
                        }
                        Ok(())
                    }
                    Err(error) => Err(format!("{error:?}")),
                },
                QueuedAction::Follow { account_id, on } => {
                    let target = LocalId(account_id);
                    let res = if on {
                        self.instance.follow(&target).await
                    } else {
                        self.instance.unfollow(&target).await
                    };
                    res.map(|_| ()).map_err(|error| format!("{error:?}"))
                }
            };

            if self.session_epoch.get() != epoch {
                break;
            }
            let mut next = self.state.send_queue.get();
            match outcome {
                Ok(()) => {
                    next.remove(&txn_id);
                    report.sent += 1;
                }
                Err(error) => {
                    next.mark_failed(&txn_id, error);
                    report.failed += 1;
                }
            }
            self.dispatch(Command::SendQueueUpdated(next.clone()));
            let _ = self.persist_send_queue(&next).await;
        }
        report.remaining = self.state.send_queue.with(|state| state.items.len());
        report
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use std::rc::Rc;

    use nodus_client_core::model::{
        Account, Announcement, Context, Conversation, CredentialAccount, Draft, FeaturedTag,
        Filter, List, MarkerTimeline, Markers, Notification, Page, PageParams, Preferences,
        Relationship, SearchResults, Status, StreamKind, Visibility,
    };
    use nodus_persist::MemoryPersistence;
    use nodus_state::Session;

    use super::*;
    use crate::clock::FixedClock;

    #[derive(Clone, Default)]
    struct TestInstance {
        fail_post: Rc<RefCell<bool>>,
        posted_keys: Rc<RefCell<Vec<Option<String>>>>,
    }

    fn account() -> Account {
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

    fn status(id: &str, text: &str) -> Status {
        Status {
            id: id.to_owned(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            content: text.to_owned(),
            visibility: Visibility::Public,
            account: account(),
            favourites_count: 0,
            reblogs_count: 0,
            replies_count: 0,
            favourited: false,
            reblogged: false,
            bookmarked: false,
            reblog: None,
            quote: None,
            in_reply_to_id: None,
            emojis: Vec::new(),
            url: None,
            sensitive: false,
            spoiler_text: String::new(),
            language: None,
            content_format: None,
            content_source: None,
            media_attachments: Vec::new(),
            mentions: Vec::new(),
            tags: Vec::new(),
            poll: None,
            edited_at: None,
            pinned: None,
            card: None,
            reactions: Vec::new(),
            viewer_reaction: None,
        }
    }

    impl InstanceApi for TestInstance {
        type Error = String;
        fn verify_credentials(
            &self,
        ) -> impl core::future::Future<Output = Result<Account, String>> {
            core::future::ready(Ok(account()))
        }
        fn credential_account(
            &self,
        ) -> impl core::future::Future<Output = Result<CredentialAccount, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn timeline(
            &self,
            _kind: StreamKind,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn tag_timeline(
            &self,
            _tag: &str,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn list_timeline(
            &self,
            _id: &str,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn status(&self, id: &str) -> impl core::future::Future<Output = Result<Status, String>> {
            core::future::ready(Ok(status(id, "")))
        }
        fn status_context(
            &self,
            _id: &str,
        ) -> impl core::future::Future<Output = Result<Context, String>> {
            core::future::ready(Ok(Context::default()))
        }
        fn notifications(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Notification>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn account(
            &self,
            _id: &LocalId,
        ) -> impl core::future::Future<Output = Result<Account, String>> {
            core::future::ready(Ok(account()))
        }
        fn account_lookup(
            &self,
            _acct: &str,
        ) -> impl core::future::Future<Output = Result<Account, String>> {
            core::future::ready(Ok(account()))
        }
        fn account_followers(
            &self,
            _id: &LocalId,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Account>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn account_following(
            &self,
            _id: &LocalId,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Account>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn account_statuses(
            &self,
            _id: &LocalId,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn featured_tags(
            &self,
            _id: &LocalId,
        ) -> impl core::future::Future<Output = Result<Vec<FeaturedTag>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn bookmarks(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn favourites(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Status>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn conversations(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Conversation>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn lists(&self) -> impl core::future::Future<Output = Result<Vec<List>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn follow_requests(
            &self,
        ) -> impl core::future::Future<Output = Result<Vec<Account>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn mutes(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Account>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn blocks(
            &self,
            _params: PageParams,
        ) -> impl core::future::Future<Output = Result<Page<Account>, String>> {
            core::future::ready(Ok(Page::new(Vec::new())))
        }
        fn preferences(&self) -> impl core::future::Future<Output = Result<Preferences, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn filters(&self) -> impl core::future::Future<Output = Result<Vec<Filter>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn markers(
            &self,
            _timelines: &[MarkerTimeline],
        ) -> impl core::future::Future<Output = Result<Markers, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn announcements(
            &self,
        ) -> impl core::future::Future<Output = Result<Vec<Announcement>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn directory(
            &self,
            _local_only: bool,
            _offset: u32,
        ) -> impl core::future::Future<Output = Result<Vec<Account>, String>> {
            core::future::ready(Ok(Vec::new()))
        }
        fn search(
            &self,
            _query: &str,
            _resolve: bool,
        ) -> impl core::future::Future<Output = Result<SearchResults, String>> {
            core::future::ready(Ok(SearchResults::default()))
        }
        fn relationship(
            &self,
            _id: &LocalId,
        ) -> impl core::future::Future<Output = Result<Relationship, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn follow(
            &self,
            _id: &LocalId,
        ) -> impl core::future::Future<Output = Result<Relationship, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn unfollow(
            &self,
            _id: &LocalId,
        ) -> impl core::future::Future<Output = Result<Relationship, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn post_status(
            &self,
            draft: &Draft,
        ) -> impl core::future::Future<Output = Result<Status, String>> {
            self.posted_keys
                .borrow_mut()
                .push(draft.idempotency_key.clone());
            let fail = *self.fail_post.borrow();
            let body = draft.text.clone();
            core::future::ready(if fail {
                Err("network down".to_owned())
            } else {
                Ok(status("srv-99", &body))
            })
        }
        fn delete_status(
            &self,
            _id: &str,
        ) -> impl core::future::Future<Output = Result<(), String>> {
            core::future::ready(Ok(()))
        }
    }

    #[derive(Clone, Default)]
    struct NoDiscovery;
    impl Discovery for NoDiscovery {
        type Error = String;
        fn meta(&self) -> impl core::future::Future<Output = Result<nodus_shared::Meta, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn feed(
            &self,
            _cursor: Option<&str>,
        ) -> impl core::future::Future<Output = Result<nodus_shared::AccountFeed, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn refresh(
            &self,
            _feed_id: &str,
        ) -> impl core::future::Future<Output = Result<nodus_shared::AccountFeed, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn posts(
            &self,
            _cursor: Option<&str>,
        ) -> impl core::future::Future<Output = Result<nodus_shared::PostFeed, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn send_events(
            &self,
            _batch: &nodus_shared::EventBatch,
        ) -> impl core::future::Future<Output = Result<(), String>> {
            core::future::ready(Ok(()))
        }
        fn me(
            &self,
        ) -> impl core::future::Future<Output = Result<nodus_shared::MeResponse, String>> {
            core::future::ready(Err("unused".to_owned()))
        }
        fn set_sync(
            &self,
            _enable: bool,
            _telemetry_opt_in: bool,
        ) -> impl core::future::Future<Output = Result<nodus_shared::SyncSettings, String>>
        {
            core::future::ready(Err("unused".to_owned()))
        }
    }

    fn block_on<F: core::future::Future>(future: F) -> F::Output {
        let mut future = core::pin::pin!(future);
        let mut ctx = core::task::Context::from_waker(core::task::Waker::noop());
        match future.as_mut().poll(&mut ctx) {
            core::task::Poll::Ready(out) => out,
            core::task::Poll::Pending => panic!("unexpected pending"),
        }
    }

    #[test]
    fn send_queue_persists_retries_and_flushes_with_idempotency_key() {
        #[derive(Clone)]
        struct SharedPersist(Rc<MemoryPersistence>);
        impl Persistence for SharedPersist {
            fn load(
                &self,
                key: &CacheKey,
            ) -> impl core::future::Future<Output = Result<Option<Vec<u8>>, PersistenceError>>
            {
                self.0.load(key)
            }
            fn store(
                &self,
                key: &CacheKey,
                value: Vec<u8>,
            ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
                self.0.store(key, value)
            }
            fn remove(
                &self,
                key: &CacheKey,
            ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
                self.0.remove(key)
            }
            fn clear(&self) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
                self.0.clear()
            }
        }

        let instance = TestInstance::default();
        *instance.fail_post.borrow_mut() = true;
        let persistence = Rc::new(MemoryPersistence::new());

        let sdk = Sdk::new(
            instance.clone(),
            NoDiscovery,
            SharedPersist(Rc::clone(&persistence)),
            FixedClock::at(1000),
        );
        sdk.adopt_session(Session {
            host: "nodus.test".to_owned(),
            account_id: "1".to_owned(),
            acct: "ada".to_owned(),
            scopes: vec!["write:statuses".to_owned()],
        });

        let txn_id = block_on(sdk.enqueue_action(QueuedAction::PostStatus(Draft {
            text: "Queued post".to_owned(),
            visibility: Visibility::Public,
            in_reply_to_id: None,
            idempotency_key: None,
            media_ids: Vec::new(),
            spoiler_text: String::new(),
            sensitive: false,
            poll: None,
            language: None,
        })))
        .expect("enqueue");
        assert_eq!(sdk.send_queue().local_echoes(&account()).len(), 1);

        let failed = block_on(sdk.flush_send_queue());
        assert_eq!(failed.failed, 1);
        assert_eq!(failed.remaining, 1);

        // Reload into a fresh SDK sharing the same persistence store.
        let reloaded = Sdk::new(
            instance.clone(),
            NoDiscovery,
            SharedPersist(persistence),
            FixedClock::at(2000),
        );
        reloaded.adopt_session(Session {
            host: "nodus.test".to_owned(),
            account_id: "1".to_owned(),
            acct: "ada".to_owned(),
            scopes: vec!["write:statuses".to_owned()],
        });
        assert_eq!(block_on(reloaded.restore_send_queue()).expect("restore"), 1);
        assert!(block_on(reloaded.retry_send_queue_item(&txn_id)).expect("retry"));

        *instance.fail_post.borrow_mut() = false;
        let sent = block_on(reloaded.flush_send_queue());
        assert_eq!(sent.sent, 1);
        assert_eq!(sent.remaining, 0);
        assert_eq!(
            reloaded.read_status("srv-99").unwrap().content,
            "Queued post"
        );
        assert_eq!(
            *instance.posted_keys.borrow(),
            vec![Some(txn_id.clone()), Some(txn_id)]
        );
    }
}
