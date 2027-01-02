//! Persistent offline send queue runtime for [`Sdk`].
//!
//! Inspired by `matrix-rust-sdk`'s `SendQueue`: outgoing writes receive a stable
//! `txn_id` (matching the draft's `idempotency_key`), persist across reloads in
//! [`CacheKey::SendQueue`], expose optimistic local-echo statuses via
//! [`SendQueueState::local_echoes`], and flush FIFO with per-item retry state.

use nodus_client_core::model::LocalId;
use nodus_client_core::{ErrorDisposition, InstanceApi};
use nodus_persist::{CacheKey, Persistence};
use nodus_state::{
    Command, LocalEchoStatus, QueuedAction, QueuedItem, SendErrorKind, SendQueueState,
};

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
    /// Whether persisting queue progress failed during this pass.
    pub persist_failed: bool,
}

impl<I, P, C> Sdk<I, P, C>
where
    I: InstanceApi,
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

    async fn persist_send_queue(&self, state: &SendQueueState) -> Result<(), SdkError<I::Error>> {
        let Some(key) = self.send_queue_key() else {
            return Ok(());
        };
        if state.items.is_empty() {
            return self
                .persistence
                .remove(&key)
                .await
                .map_err(SdkError::Persistence);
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
    pub async fn enqueue_action(&self, action: QueuedAction) -> Result<String, SdkError<I::Error>> {
        self.enqueue_dependent_action(action, None).await
    }

    /// Enqueues an outgoing write action that waits until `parent_txn_id` succeeds.
    pub async fn enqueue_dependent_action(
        &self,
        mut action: QueuedAction,
        parent_txn_id: Option<String>,
    ) -> Result<String, SdkError<I::Error>> {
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
            parent_txn_id,
            next_retry_at: None,
            error_kind: None,
        };
        let mut next = self.state.send_queue.get();
        next.enqueue(item);
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(txn_id)
    }

    /// Pauses or resumes automatic send-queue flushing (e.g. on browser offline/online events).
    pub fn set_send_queue_paused(&self, paused: bool) {
        let mut next = self.state.send_queue.get();
        if next.paused == paused {
            return;
        }
        next.set_paused(paused);
        self.dispatch(Command::SendQueueUpdated(next));
    }

    /// Unwedges a failed item and clears the queue's wedged/paused flags so flushing resumes.
    pub async fn unwedge_send_queue_item(&self, txn_id: &str) -> Result<bool, SdkError<I::Error>> {
        let mut next = self.state.send_queue.get();
        if !next.unwedge(txn_id) {
            return Ok(false);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(true)
    }

    /// Aborts an item and transitively cancels every dependent action waiting on it.
    pub async fn abort_send_queue_item(
        &self,
        txn_id: &str,
    ) -> Result<Vec<String>, SdkError<I::Error>> {
        let mut next = self.state.send_queue.get();
        let removed = next.abort_with_dependents(txn_id);
        if removed.is_empty() {
            return Ok(removed);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(removed)
    }

    /// Restores queued items for the active session from persistence.
    ///
    /// An item left `Sending` by a previous process is recovered as failed/wedged
    /// instead of being auto-resent: the interrupted request may already have
    /// reached the instance, and the caller should verify before retrying it.
    pub async fn restore_send_queue(&self) -> Result<usize, SdkError<I::Error>> {
        let epoch = self.session_epoch.get();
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
        if self.session_epoch.get() != epoch {
            return Ok(0);
        }
        let mut restored: SendQueueState = serde_json::from_slice(&bytes)
            .map_err(|error| SdkError::Persistence(PersistenceError::Serde(error.to_string())))?;
        restored.recover_interrupted();
        let count = restored.items.len();
        self.dispatch(Command::SendQueueUpdated(restored));
        Ok(count)
    }

    /// Marks a failed item back to `Pending` so the next flush retries it.
    pub async fn retry_send_queue_item(&self, txn_id: &str) -> Result<bool, SdkError<I::Error>> {
        let mut next = self.state.send_queue.get();
        if !next.retry(txn_id) {
            return Ok(false);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(true)
    }

    /// Cancels and removes an item from the queue.
    pub async fn cancel_send_queue_item(&self, txn_id: &str) -> Result<bool, SdkError<I::Error>> {
        let mut next = self.state.send_queue.get();
        if !next.remove(txn_id) {
            return Ok(false);
        }
        self.dispatch(Command::SendQueueUpdated(next.clone()));
        self.persist_send_queue(&next).await?;
        Ok(true)
    }

    /// Executes one queued action against the instance port and updates entity state.
    async fn execute_queued_action(
        &self,
        action: QueuedAction,
        epoch: u64,
    ) -> Result<Option<String>, I::Error> {
        match action {
            QueuedAction::PostStatus(draft) => match self.instance.post_status(&draft).await {
                Ok(status) => {
                    let server_id = status.id.clone();
                    if self.session_epoch.get() == epoch {
                        self.upsert_entities(vec![status], Vec::new());
                    }
                    Ok(Some(server_id))
                }
                Err(error) => Err(error),
            },
            QueuedAction::DeleteStatus { id } => match self.instance.delete_status(&id).await {
                Ok(()) => {
                    if self.session_epoch.get() == epoch {
                        self.dispatch(Command::StatusRemoved(id));
                    }
                    Ok(None)
                }
                Err(error) => Err(error),
            },
            QueuedAction::Follow { account_id, on } => {
                let target = LocalId(account_id);
                if on {
                    self.instance.follow(&target).await.map(|_| None)
                } else {
                    self.instance.unfollow(&target).await.map(|_| None)
                }
            }
        }
    }

    /// Attempts to deliver eligible queued items FIFO, persisting progress after each item.
    ///
    /// Guards against concurrent flush passes so a reconnect + manual retry cannot double-send.
    #[allow(
        clippy::too_many_lines,
        reason = "the flush loop keeps the in-flight marker, send, retry classification and persistence in one readable sequence"
    )]
    pub async fn flush_send_queue(&self) -> SendQueueReport {
        struct FlushGuard<'a> {
            flag: &'a core::cell::Cell<bool>,
        }
        impl Drop for FlushGuard<'_> {
            fn drop(&mut self) {
                self.flag.set(false);
            }
        }
        if self.flushing_send_queue.get() {
            return SendQueueReport {
                sent: 0,
                failed: 0,
                remaining: self.state.send_queue.with(|state| state.items.len()),
                persist_failed: false,
            };
        }
        let snapshot = self.state.send_queue.get();
        if snapshot.paused || snapshot.wedged {
            return SendQueueReport {
                sent: 0,
                failed: 0,
                remaining: snapshot.items.len(),
                persist_failed: false,
            };
        }
        self.flushing_send_queue.set(true);
        let _guard = FlushGuard {
            flag: &self.flushing_send_queue,
        };

        let epoch = self.session_epoch.get();
        let mut report = SendQueueReport::default();
        loop {
            if self.session_epoch.get() != epoch {
                break;
            }
            let now_ms = self.clock.now_unix_millis();
            let candidate = self.state.send_queue.with(|state| {
                if state.paused || state.wedged {
                    return None;
                }
                state
                    .items
                    .iter()
                    .find(|item| state.is_ready(item, now_ms))
                    .cloned()
            });
            let Some(item) = candidate else {
                break;
            };
            let txn_id = item.txn_id.clone();
            let before = self.state.send_queue.get();
            let mut sending = before.clone();
            sending.mark_sending(&txn_id);
            self.dispatch(Command::SendQueueUpdated(sending.clone()));
            // Record the in-flight marker before the network call: if the process
            // dies or the post-send write fails, restore sees `Sending` and does not
            // blindly resend an action that may already have reached the instance.
            if self.persist_send_queue(&sending).await.is_err() {
                if self.session_epoch.get() == epoch {
                    self.dispatch(Command::SendQueueUpdated(before));
                }
                report.persist_failed = true;
                break;
            }
            if self.session_epoch.get() != epoch {
                break;
            }

            let outcome = self.execute_queued_action(item.action, epoch).await;
            if self.session_epoch.get() != epoch {
                break;
            }
            let mut next = self.state.send_queue.get();
            let mut stop_loop = false;
            match outcome {
                Ok(Some(server_id)) => {
                    next.resolve_parent(&txn_id, &server_id);
                    report.sent += 1;
                }
                Ok(None) => {
                    next.remove(&txn_id);
                    report.sent += 1;
                }
                Err(error) => {
                    let kind = match self.instance.error_disposition(&error) {
                        ErrorDisposition::Transient => SendErrorKind::Transient,
                        ErrorDisposition::Permanent => SendErrorKind::Permanent,
                    };
                    next.mark_failed_classified(&txn_id, format!("{error:?}"), kind, now_ms);
                    report.failed += 1;
                    // Back off / wedge rather than spinning on the same item in a tight loop.
                    stop_loop = true;
                }
            }
            self.dispatch(Command::SendQueueUpdated(next.clone()));
            if self.persist_send_queue(&next).await.is_err() {
                report.persist_failed = true;
                stop_loop = true;
            }
            if stop_loop {
                break;
            }
        }
        report.remaining = self.state.send_queue.with(|state| state.items.len());
        report
    }
}

#[cfg(test)]
mod tests {
    use core::cell::{Cell, RefCell};
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context as TaskContext, Poll};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use nodus_client_core::model::{
        Account, Announcement, Context, Conversation, CredentialAccount, Draft, FeaturedTag,
        Filter, List, MarkerTimeline, Markers, Notification, Page, PageParams, Preferences,
        Relationship, SearchResults, Status, StreamKind, Visibility,
    };
    use nodus_persist::MemoryPersistence;
    use nodus_protocol::rest::{HttpRequest, HttpResponse, Transport};
    use nodus_protocol::{Instance, RestInstance};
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
            group_id: None,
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
            place: None,
            event: None,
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

    #[derive(Clone)]
    struct SharedPersist(Rc<MemoryPersistence>);
    impl Persistence for SharedPersist {
        fn load(
            &self,
            key: &CacheKey,
        ) -> impl core::future::Future<Output = Result<Option<Vec<u8>>, PersistenceError>> {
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

    #[derive(Clone)]
    struct FlakyPersist {
        inner: SharedPersist,
        stores: Rc<Cell<usize>>,
        fail_store_on: Rc<Cell<Option<usize>>>,
    }

    impl FlakyPersist {
        fn new(inner: SharedPersist, fail_store_on: usize) -> Self {
            Self {
                inner,
                stores: Rc::new(Cell::new(0)),
                fail_store_on: Rc::new(Cell::new(Some(fail_store_on))),
            }
        }
    }

    impl Persistence for FlakyPersist {
        fn load(
            &self,
            key: &CacheKey,
        ) -> impl core::future::Future<Output = Result<Option<Vec<u8>>, PersistenceError>> {
            self.inner.load(key)
        }
        fn store(
            &self,
            key: &CacheKey,
            value: Vec<u8>,
        ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            let call = self.stores.get() + 1;
            self.stores.set(call);
            let fail = self.fail_store_on.get() == Some(call);
            async move {
                if fail {
                    Err(PersistenceError::Unavailable("quota exceeded".to_owned()))
                } else {
                    self.inner.store(key, value).await
                }
            }
        }
        fn remove(
            &self,
            key: &CacheKey,
        ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            self.inner.remove(key)
        }
        fn clear(&self) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            self.inner.clear()
        }
    }

    struct GateFuture {
        inner: core::future::Ready<Result<Option<Vec<u8>>, PersistenceError>>,
        gate: Rc<Cell<bool>>,
    }

    impl Future for GateFuture {
        type Output = Result<Option<Vec<u8>>, PersistenceError>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
            if !self.gate.get() {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Pin::new(&mut self.inner).poll(cx)
        }
    }

    #[derive(Clone)]
    struct GatedPersist {
        inner: SharedPersist,
        gate: Rc<Cell<bool>>,
    }

    impl Persistence for GatedPersist {
        fn load(
            &self,
            key: &CacheKey,
        ) -> impl core::future::Future<Output = Result<Option<Vec<u8>>, PersistenceError>> {
            let value = block_on(self.inner.load(key));
            GateFuture {
                inner: core::future::ready(value),
                gate: Rc::clone(&self.gate),
            }
        }
        fn store(
            &self,
            key: &CacheKey,
            value: Vec<u8>,
        ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            self.inner.store(key, value)
        }
        fn remove(
            &self,
            key: &CacheKey,
        ) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            self.inner.remove(key)
        }
        fn clear(&self) -> impl core::future::Future<Output = Result<(), PersistenceError>> {
            self.inner.clear()
        }
    }

    #[derive(Clone, Default)]
    struct StatusTransport {
        responses: Rc<RefCell<VecDeque<HttpResponse>>>,
        requests: Rc<RefCell<Vec<HttpRequest>>>,
    }

    impl Transport for StatusTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> impl Future<Output = core::result::Result<HttpResponse, nodus_protocol::Error>>
        {
            self.requests.borrow_mut().push(request);
            let response = self
                .responses
                .borrow_mut()
                .pop_front()
                .unwrap_or(HttpResponse {
                    status: 200,
                    retry_after_s: None,
                    link: None,
                    backfill_pending: false,
                    body: b"{}".to_vec(),
                });
            core::future::ready(Ok(response))
        }
    }

    fn session(account_id: &str) -> Session {
        Session {
            host: "nodus.test".to_owned(),
            account_id: account_id.to_owned(),
            acct: "ada".to_owned(),
            scopes: vec!["write:statuses".to_owned()],
        }
    }

    fn draft(text: &str) -> Draft {
        Draft {
            text: text.to_owned(),
            visibility: Visibility::Public,
            in_reply_to_id: None,
            idempotency_key: None,
            media_ids: Vec::new(),
            spoiler_text: String::new(),
            sensitive: false,
            poll: None,
            language: None,
            place: None,
            event: None,
            group_id: None,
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

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        let mut ctx = TaskContext::from_waker(core::task::Waker::noop());
        future.poll(&mut ctx)
    }

    #[test]
    fn send_queue_persists_retries_and_flushes_with_idempotency_key() {
        let instance = TestInstance::default();
        *instance.fail_post.borrow_mut() = true;
        let persistence = Rc::new(MemoryPersistence::new());

        let sdk = Sdk::new(
            instance.clone(),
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
            place: None,
            event: None,
            group_id: None,
        })))
        .expect("enqueue");
        assert_eq!(sdk.send_queue().local_echoes(&account()).len(), 1);

        let failed = block_on(sdk.flush_send_queue());
        assert_eq!(failed.failed, 1);
        assert_eq!(failed.remaining, 1);

        // Reload into a fresh SDK sharing the same persistence store.
        let reloaded = Sdk::new(
            instance.clone(),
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

    #[test]
    fn dependent_reply_rewrites_parent_id_and_abort_cascades() {
        let mut q = SendQueueState::default();
        let make_post =
            |txn: &str, text: &str, reply: Option<&str>, parent: Option<&str>| QueuedItem {
                txn_id: txn.to_owned(),
                action: QueuedAction::PostStatus(Draft {
                    text: text.to_owned(),
                    visibility: Visibility::Public,
                    in_reply_to_id: reply.map(ToOwned::to_owned),
                    idempotency_key: Some(txn.to_owned()),
                    media_ids: Vec::new(),
                    spoiler_text: String::new(),
                    sensitive: false,
                    poll: None,
                    language: None,
                    place: None,
                    event: None,
                    group_id: None,
                }),
                created_at: 10,
                status: LocalEchoStatus::Pending,
                parent_txn_id: parent.map(ToOwned::to_owned),
                next_retry_at: None,
                error_kind: None,
            };

        q.enqueue(make_post("p1", "root", None, None));
        q.enqueue(make_post("p2", "child", Some("p1"), Some("p1")));
        q.enqueue(make_post("p3", "grandchild", Some("p2"), Some("p2")));
        assert!(q.is_ready(&q.items[0], 10));
        assert!(!q.is_ready(&q.items[1], 10));

        q.resolve_parent("p1", "srv-1");
        assert_eq!(q.items.len(), 2);
        assert!(q.is_ready(&q.items[0], 10));
        match &q.items[0].action {
            QueuedAction::PostStatus(draft) => {
                assert_eq!(draft.in_reply_to_id.as_deref(), Some("srv-1"));
            }
            _ => panic!("expected post"),
        }

        let removed = q.abort_with_dependents("p2");
        assert_eq!(removed, vec!["p2", "p3"]);
        assert_eq!(q.items, Vec::<QueuedItem>::new());
    }

    #[test]
    fn transient_backoff_permanent_wedge_and_remote_echo_reconcile() {
        let mut q = SendQueueState::default();
        q.enqueue(QueuedItem {
            txn_id: "local-1".to_owned(),
            action: QueuedAction::PostStatus(Draft {
                text: "echo me".to_owned(),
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
            created_at: 100,
            status: LocalEchoStatus::Pending,
            parent_txn_id: None,
            next_retry_at: None,
            error_kind: None,
        });

        assert_eq!(
            nodus_client_core::Error::Status {
                status: 503,
                message: "service unavailable".to_owned(),
            }
            .disposition(),
            ErrorDisposition::Transient
        );
        assert_eq!(
            nodus_client_core::Error::Status {
                status: 422,
                message: "unprocessable entity".to_owned(),
            }
            .disposition(),
            ErrorDisposition::Permanent
        );

        q.mark_failed_classified("local-1", "503".to_owned(), SendErrorKind::Transient, 1_000);
        assert!(!q.wedged);
        assert!(!q.is_ready(&q.items[0], 2_500));
        assert!(q.is_ready(&q.items[0], 3_000));

        q.mark_failed_classified("local-1", "422".to_owned(), SendErrorKind::Permanent, 3_000);
        assert!(q.wedged);
        assert!(q.unwedge("local-1"));
        assert!(!q.wedged);

        q.mark_sending("local-1");
        let remote = Status {
            id: "srv-echo".to_owned(),
            created_at: "2026-12-28T00:00:00Z".to_owned(),
            content: "echo me".to_owned(),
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
            group_id: None,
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
            place: None,
            event: None,
        };
        assert_eq!(q.reconcile_remote_echo(&remote).as_deref(), Some("local-1"));
        assert_eq!(q.items, Vec::<QueuedItem>::new());
    }

    #[test]
    fn flush_classifies_typed_http_status_without_string_sniffing() {
        for (status, expect_wedged) in [(422, true), (503, false)] {
            let transport = StatusTransport::default();
            transport.responses.borrow_mut().push_back(HttpResponse {
                status,
                retry_after_s: None,
                link: None,
                backfill_pending: false,
                body: br#"{"error":"failure"}"#.to_vec(),
            });
            let instance = Instance::parse("https://nodus.example")
                .map(|instance| RestInstance::with_transport(&instance, "token", transport))
                .expect("instance");
            let sdk = Sdk::new(
                instance,
                SharedPersist(Rc::new(MemoryPersistence::new())),
                FixedClock::at(1_000),
            );
            sdk.adopt_session(session("1"));
            block_on(sdk.enqueue_action(QueuedAction::PostStatus(draft("hello"))))
                .expect("enqueue");
            let report = block_on(sdk.flush_send_queue());
            assert_eq!(report.failed, 1);
            assert_eq!(report.remaining, 1);
            assert_eq!(sdk.send_queue().wedged, expect_wedged, "status {status}");
            let item = &sdk.send_queue().items[0];
            assert_eq!(
                item.error_kind,
                Some(if expect_wedged {
                    SendErrorKind::Permanent
                } else {
                    SendErrorKind::Transient
                }),
                "status {status}"
            );
        }
    }

    #[test]
    fn failed_persist_after_send_leaves_a_sending_marker_instead_of_blind_resend() {
        let instance = TestInstance::default();
        let persistence = Rc::new(MemoryPersistence::new());
        let storage = SharedPersist(Rc::clone(&persistence));
        // Enqueue #1, enqueue #2, pre-send marker #3, post-send progress #4 fails.
        let flaky = FlakyPersist::new(storage, 4);
        let sdk = Sdk::new(instance.clone(), flaky, FixedClock::at(1_000));
        sdk.adopt_session(session("1"));

        let first_txn = block_on(sdk.enqueue_action(QueuedAction::PostStatus(draft("first"))))
            .expect("enqueue 1");
        block_on(sdk.enqueue_action(QueuedAction::PostStatus(draft("second")))).expect("enqueue 2");
        let report = block_on(sdk.flush_send_queue());
        assert_eq!(report.sent, 1);
        assert_eq!(report.remaining, 1);
        assert!(report.persist_failed);
        assert_eq!(
            *instance.posted_keys.borrow(),
            vec![Some(first_txn)],
            "only the first item was sent before persistence failed"
        );

        let reloaded = Sdk::new(
            instance.clone(),
            SharedPersist(Rc::clone(&persistence)),
            FixedClock::at(2_000),
        );
        reloaded.adopt_session(session("1"));
        assert_eq!(
            block_on(reloaded.restore_send_queue()).expect("restore"),
            2,
            "the in-flight marker and the second pending item are both restored"
        );
        assert!(reloaded.send_queue().wedged);
        let after = block_on(reloaded.flush_send_queue());
        assert_eq!(after.sent, 0);
        assert_eq!(after.remaining, 2);
        assert_eq!(
            instance.posted_keys.borrow().len(),
            1,
            "an interrupted send must not be blindly posted again after reload"
        );
    }

    #[test]
    fn restore_send_queue_discards_a_load_that_finished_after_account_switch() {
        let inner = Rc::new(MemoryPersistence::new());
        let seed = Sdk::new(
            TestInstance::default(),
            SharedPersist(Rc::clone(&inner)),
            FixedClock::at(1_000),
        );
        seed.adopt_session(session("acct-a"));
        block_on(seed.enqueue_action(QueuedAction::PostStatus(draft("belongs to acct-a"))))
            .expect("seed queue");

        let gate = Rc::new(Cell::new(false));
        let sdk = Sdk::new(
            TestInstance::default(),
            GatedPersist {
                inner: SharedPersist(Rc::clone(&inner)),
                gate: Rc::clone(&gate),
            },
            FixedClock::at(2_000),
        );
        sdk.adopt_session(session("acct-a"));
        let mut restore = core::pin::pin!(sdk.restore_send_queue());
        assert!(matches!(poll_once(restore.as_mut()), Poll::Pending));

        sdk.adopt_session(session("acct-b"));
        gate.set(true);
        let restored = match poll_once(restore.as_mut()) {
            Poll::Ready(result) => result.expect("restore result"),
            Poll::Pending => panic!("the gate was opened"),
        };
        assert_eq!(restored, 0);
        assert!(
            sdk.send_queue().items.is_empty(),
            "a stale account's queue must not land in the new session"
        );
    }
}
