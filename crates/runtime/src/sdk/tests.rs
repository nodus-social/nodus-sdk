//! Sync consent is state like any other: a command, not a view-local flag.

use nodus_client_core::model::{
    Account, Announcement, Context, Conversation, Draft, FeaturedTag, Filter, List, LocalId,
    MarkerTimeline, Markers, Notification, Page, PageParams, Preferences, Relationship,
    SearchResults, Status,
};
use nodus_client_core::{InstanceApi, StreamKind};
use nodus_shared::{AccountFeed, EventBatch, MeResponse, Meta, PostFeed, SyncSettings};
use nodus_state::{Command, Discovery, SyncConsent, TimelineRequest};

use nodus_persist::MemoryPersistence;

use crate::clock::{FixedClock, SystemClock};
use crate::sdk::Sdk;
use crate::shell::{Unavailable, UnavailableBackend};

/// Answers `me` with a fixed consent and fails everything else.
struct Consented(SyncConsent);

/// A finished failure: the stub answers on the first poll, like the shell's.
fn fail<T>() -> core::future::Ready<Result<T, Unavailable>> {
    core::future::ready(Err(Unavailable))
}

impl Discovery for Consented {
    type Error = Unavailable;

    fn meta(&self) -> impl core::future::Future<Output = Result<Meta, Self::Error>> {
        fail::<Meta>()
    }

    fn me(&self) -> impl core::future::Future<Output = Result<MeResponse, Self::Error>> {
        let consent = self.0;
        core::future::ready(Ok(MeResponse {
            acct: "someone@remote.test".to_owned(),
            instance_host: "remote.test".to_owned(),
            sync_enabled: consent.enabled,
            telemetry_opt_in: consent.telemetry_opt_in,
            contract: nodus_shared::CONTRACT_VERSION.to_owned(),
        }))
    }

    fn feed(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        fail::<AccountFeed>()
    }

    fn posts(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<PostFeed, Self::Error>> {
        fail::<PostFeed>()
    }

    fn refresh(
        &self,
        _feed_id: &str,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        fail::<AccountFeed>()
    }

    fn send_events(
        &self,
        _batch: &EventBatch,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn set_sync(
        &self,
        _enable: bool,
        _telemetry_opt_in: bool,
    ) -> impl core::future::Future<Output = Result<SyncSettings, Self::Error>> {
        fail::<SyncSettings>()
    }
}

fn sdk_with(
    consent: SyncConsent,
) -> Sdk<UnavailableBackend, Consented, MemoryPersistence, SystemClock> {
    Sdk::new(
        UnavailableBackend,
        Consented(consent),
        MemoryPersistence::new(),
        SystemClock,
    )
}

/// Polls once: every future here is ready on the first poll.
fn block_on<F: core::future::Future>(future: F) -> F::Output {
    use core::task::{Context, Poll, Waker};
    let mut future = core::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the port under test never pends"),
    }
}

/// A response slot a test fills to complete an in-flight request.
type GateSlot<T> = std::rc::Rc<std::cell::RefCell<Option<T>>>;

/// In-order response slots for requests a stub answers one at a time.
type GateQueue<T> =
    std::cell::RefCell<std::collections::VecDeque<GateSlot<Result<T, Unavailable>>>>;

fn pending_slot<T>() -> GateSlot<T> {
    std::rc::Rc::new(std::cell::RefCell::new(None))
}

/// A request future that stays pending until the test puts an answer in its slot.
enum Scripted<T> {
    Ready(Option<T>),
    Pending(GateSlot<T>),
}

impl<T: Unpin> core::future::Future for Scripted<T> {
    type Output = T;

    fn poll(
        self: core::pin::Pin<&mut Self>,
        _context: &mut core::task::Context<'_>,
    ) -> core::task::Poll<T> {
        use core::task::Poll;
        match self.get_mut() {
            Self::Ready(value) => Poll::Ready(value.take().expect("polled after completion")),
            Self::Pending(slot) => slot.borrow_mut().take().map_or(Poll::Pending, Poll::Ready),
        }
    }
}

/// Polls an in-flight request once, expecting it to still be waiting on its gate.
fn poll_pending<F: core::future::Future>(future: core::pin::Pin<&mut F>) {
    use core::task::{Context, Poll, Waker};
    let mut context = Context::from_waker(Waker::noop());
    assert!(
        matches!(future.poll(&mut context), Poll::Pending),
        "request must wait on its gate"
    );
}

/// Completes an in-flight request once its gate has an answer.
fn poll_ready<F: core::future::Future>(future: core::pin::Pin<&mut F>) -> F::Output {
    use core::task::{Context, Poll, Waker};
    let mut context = Context::from_waker(Waker::noop());
    match future.poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("request still pending after its gate was filled"),
    }
}

#[test]
fn the_server_is_what_answers_whether_sync_is_on() {
    let sdk = sdk_with(SyncConsent {
        enabled: true,
        telemetry_opt_in: false,
    });
    assert!(
        sdk.state().sync.get().is_none(),
        "nothing is known before the server answers"
    );

    let consent = block_on(sdk.load_sync_consent()).expect("me answers");

    assert!(consent.enabled);
    assert_eq!(
        sdk.state().sync.get().map(|consent| consent.enabled),
        Some(true),
        "the answer is state, not a local flag"
    );
}

#[test]
fn set_sync_records_the_settings_the_server_reported() {
    let cases = [
        // Sync off with telemetry kept: the server preserves the telemetry consent.
        (
            (false, true),
            SyncSettings {
                sync_enabled: false,
                telemetry_opt_in: true,
            },
        ),
        // The answer can be narrower than the request: telemetry was never on, so
        // recording the request would claim a consent the server does not hold.
        (
            (false, true),
            SyncSettings {
                sync_enabled: false,
                telemetry_opt_in: false,
            },
        ),
        // Sync on: the consent recorded is the one the server confirmed.
        (
            (true, true),
            SyncSettings {
                sync_enabled: true,
                telemetry_opt_in: true,
            },
        ),
    ];
    for ((enable, telemetry_opt_in), answer) in cases {
        let discovery = GatedDiscovery::default();
        let slot: GateSlot<Result<SyncSettings, Unavailable>> = pending_slot();
        *slot.borrow_mut() = Some(Ok(answer));
        discovery.set_sync.borrow_mut().push_back(slot);
        let sdk = Sdk::new(
            UnavailableBackend,
            discovery,
            MemoryPersistence::new(),
            FixedClock::at(1_000),
        );
        sdk.adopt_session(session_on("remote.test", "acct-a"));

        block_on(sdk.set_sync(enable, telemetry_opt_in)).expect("the server accepted it");

        assert_eq!(
            sdk.state().sync.get(),
            Some(SyncConsent {
                enabled: answer.sync_enabled,
                telemetry_opt_in: answer.telemetry_opt_in,
            }),
            "the recorded consent is the server's answer for ({enable}, {telemetry_opt_in})"
        );
    }
}

#[test]
fn signing_out_forgets_the_consent() {
    let sdk = sdk_with(SyncConsent {
        enabled: true,
        telemetry_opt_in: true,
    });
    block_on(sdk.load_sync_consent()).expect("me answers");

    sdk.dispatch(Command::SignedOut);

    assert_eq!(sdk.state().sync.get(), None);
}

/// Serves prepared pages of statuses, and counts how many times it was asked.
struct Pages {
    calls: core::cell::Cell<usize>,
    scripted: Vec<Vec<Status>>,
    timeline_gates: GateQueue<Page<Status>>,
}

/// A status with only the fields the timeline logic reads.
fn status(id: &str) -> Status {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p>hello</p>",
        "visibility": "public",
        "account": {
            "id": format!("account-{id}"),
            "acct": "someone@remote.test",
            "display_name": "Someone"
        }
    }))
    .expect("a status the model accepts")
}

impl Pages {
    fn of(pages: Vec<Vec<&str>>) -> Self {
        Self {
            calls: core::cell::Cell::new(0),
            scripted: pages
                .into_iter()
                .map(|ids| ids.into_iter().map(status).collect())
                .collect(),
            timeline_gates: std::cell::RefCell::new(std::collections::VecDeque::new()),
        }
    }
}

impl InstanceApi for Pages {
    fn credential_account(
        &self,
    ) -> impl core::future::Future<
        Output = Result<nodus_client_core::CredentialAccount, <Self as InstanceApi>::Error>,
    > {
        core::future::ready(Err(Unavailable))
    }

    type Error = Unavailable;

    fn verify_credentials(
        &self,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn timeline(
        &self,
        _kind: StreamKind,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        let gate = self.timeline_gates.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        let index = self.calls.get();
        self.calls.set(index + 1);
        let items = self.scripted.get(index).cloned().unwrap_or_default();
        let next = items.last().map(|status| status.id.clone());
        Scripted::Ready(Some(Ok(Page::new(items).with_next(next))))
    }

    fn tag_timeline(
        &self,
        _tag: &str,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn list_timeline(
        &self,
        _list_id: &str,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn status(&self, _id: &str) -> impl core::future::Future<Output = Result<Status, Self::Error>> {
        fail::<Status>()
    }

    fn status_context(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<Context, Self::Error>> {
        fail::<Context>()
    }

    fn notifications(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Notification>, Self::Error>> {
        fail::<Page<Notification>>()
    }

    fn account(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn account_lookup(
        &self,
        _acct: &str,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn account_followers(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn account_following(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn account_statuses(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn relationship(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn follow(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn unfollow(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn post_status(
        &self,
        _draft: &Draft,
    ) -> impl core::future::Future<Output = Result<Status, Self::Error>> {
        fail::<Status>()
    }

    fn delete_status(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn featured_tags(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Vec<FeaturedTag>, Self::Error>> {
        fail::<Vec<FeaturedTag>>()
    }

    fn bookmarks(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn favourites(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn conversations(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Conversation>, Self::Error>> {
        fail::<Page<Conversation>>()
    }

    fn lists(&self) -> impl core::future::Future<Output = Result<Vec<List>, Self::Error>> {
        fail::<Vec<List>>()
    }

    fn follow_requests(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        fail::<Vec<Account>>()
    }

    fn mutes(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn blocks(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn preferences(&self) -> impl core::future::Future<Output = Result<Preferences, Self::Error>> {
        fail::<Preferences>()
    }

    fn filters(&self) -> impl core::future::Future<Output = Result<Vec<Filter>, Self::Error>> {
        fail::<Vec<Filter>>()
    }

    fn markers(
        &self,
        _timelines: &[MarkerTimeline],
    ) -> impl core::future::Future<Output = Result<Markers, Self::Error>> {
        fail::<Markers>()
    }

    fn announcements(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<Announcement>, Self::Error>> {
        fail::<Vec<Announcement>>()
    }

    fn directory(
        &self,
        _local_only: bool,
        _offset: u32,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        fail::<Vec<Account>>()
    }

    fn search(
        &self,
        _query: &str,
        _resolve: bool,
    ) -> impl core::future::Future<Output = Result<SearchResults, Self::Error>> {
        fail::<SearchResults>()
    }
}

/// One request, one page, and the page is readable without another request.
#[test]
fn a_loaded_page_is_readable_without_asking_again() {
    let instance = Pages::of(vec![vec!["1", "2"]]);
    instance.calls.set(0);
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    let request = TimelineRequest::Home;
    block_on(sdk.ensure_timeline(request.clone(), None, 20, 60_000)).expect("a page arrives");

    let (statuses, cursor) = sdk.read_timeline(&request);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.clone())
            .collect::<Vec<_>>(),
        vec!["1".to_owned(), "2".to_owned()],
    );
    assert_eq!(cursor.as_deref(), Some("2"));
}

/// Inside its TTL a held page is not fetched again.
#[test]
fn ensure_timeline_trusts_a_page_inside_its_ttl() {
    let instance = Pages::of(vec![vec!["1"], vec!["9"]]);
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    let request = TimelineRequest::Home;
    block_on(sdk.ensure_timeline(request.clone(), None, 20, 60_000)).expect("first page");
    let second = block_on(sdk.ensure_timeline(request.clone(), None, 20, 60_000)).expect("read");

    assert!(second.is_none(), "nothing was stale, so nothing was asked");
    assert_eq!(sdk.read_timeline(&request).0.len(), 1);
}

/// A cursor adds to what is held instead of replacing it.
#[test]
fn an_older_page_is_appended_not_substituted() {
    let instance = Pages::of(vec![vec!["1", "2"], vec!["3"]]);
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    let request = TimelineRequest::Home;
    block_on(sdk.load_timeline(request.clone(), None, 20)).expect("newest page");
    block_on(sdk.load_timeline(request.clone(), Some("2"), 20)).expect("older page");

    let ids: Vec<String> = sdk
        .read_timeline(&request)
        .0
        .into_iter()
        .map(|status| status.id)
        .collect();
    assert_eq!(ids, vec!["1".to_owned(), "2".to_owned(), "3".to_owned()]);
}

/// An `update` frame makes its status readable without any request.
#[test]
fn an_update_event_lands_in_the_entity_store() {
    let sdk = Sdk::new(
        Pages::of(vec![]),
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    let frame = serde_json::json!({
        "event": "update",
        "payload": serde_json::to_string(&status("7")).expect("a status serialises"),
    })
    .to_string();

    assert!(sdk.apply_frame(&frame), "an update changes state");
    assert!(
        sdk.read_status("7").is_some(),
        "the status is held by id, so any page can render it"
    );
}

/// A `delete` frame removes the status and its id from every held page.
#[test]
fn a_delete_event_leaves_no_hole_in_a_page() {
    let instance = Pages::of(vec![vec!["1", "2"]]);
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    let request = TimelineRequest::Home;
    block_on(sdk.ensure_timeline(request.clone(), None, 20, 60_000)).expect("a page arrives");

    let frame = serde_json::json!({"event": "delete", "payload": "1"}).to_string();
    assert!(
        sdk.apply_frame(&frame),
        "a delete of a held status changes state"
    );

    let (statuses, _) = sdk.read_timeline(&request);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.clone())
            .collect::<Vec<_>>(),
        vec!["2".to_owned()],
        "the deleted id leaves the page rather than rendering as a hole",
    );
}

/// A boost wrapper embeds the deleted post, so the wrapper goes too.
#[test]
fn a_delete_event_prunes_boost_wrappers_of_the_deleted_post() {
    use nodus_state::Timeline;

    let sdk = sdk_with(SyncConsent::default());
    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![
            boosted_status("boost-1", "booster-1", "orig-1", "author-1"),
            status("keep"),
        ],
        None,
    );

    let frame = serde_json::json!({"event": "delete", "payload": "orig-1"}).to_string();
    assert!(
        sdk.apply_frame(&frame),
        "removing a boost is a change even when the original was never held"
    );

    assert!(sdk.read_status("orig-1").is_none());
    assert!(sdk.read_status("boost-1").is_none());
    let (statuses, _) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep"],
        "the wrapper id leaves the timeline along with the deleted post"
    );
}

/// A live notification must be visible even while the held page is still within its TTL.
#[test]
fn a_live_notification_prepends_to_a_fresh_notifications_page() {
    use nodus_client_core::StreamEvent;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with(SyncConsent::default());
    sdk.adopt_items(
        PageKind::Notifications,
        PageItems::Notifications(vec![note("older")]),
        Some("cursor-1".to_owned()),
    );

    let mut live = note("live");
    live.account = account("live-actor");
    live.status = Some(status("live-status"));
    assert!(sdk.apply(&StreamEvent::Notification(Box::new(live.clone()))));
    assert!(
        sdk.apply(&StreamEvent::Notification(Box::new(live))),
        "a repeat of the same notification replaces it in place"
    );

    assert!(sdk.read_account("live-actor").is_some());
    assert!(sdk.read_status("live-status").is_some());
    let page = sdk
        .page(&PageKind::Notifications)
        .expect("notifications page");
    assert!(
        page.fetched_at.is_some(),
        "a live notification does not stale the page it joined"
    );
    if let PageItems::Notifications(items) = page.items {
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["live", "older"]
        );
    } else {
        panic!("expected notifications page");
    }
}

fn sample_dm_conversation() -> (Status, nodus_client_core::model::Conversation) {
    let dm_status: Status = serde_json::from_value(serde_json::json!({
        "id": "dm-1",
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p>secret dm</p>",
        "visibility": "direct",
        "account": {
            "id": "acct-dm",
            "acct": "alice@remote.test",
            "display_name": "Alice"
        }
    }))
    .expect("dm status");
    let conversation = serde_json::from_value(serde_json::json!({
        "id": "conv-1",
        "unread": true,
        "accounts": [dm_status.account.clone()],
        "last_status": dm_status.clone()
    }))
    .expect("conversation");
    (dm_status, conversation)
}

fn sample_feeds() -> (AccountFeed, PostFeed) {
    let account_feed = serde_json::from_value(serde_json::json!({
        "feed_id": "af-1",
        "generated_at": "2026-11-07T00:00:00Z",
        "contract": "0.1.0",
        "model_version": 1,
        "similarity_age_hours": 1.0,
        "items": [{
            "item_id": 10,
            "account": {
                "id": "bob-1",
                "acct": "bob@remote.test",
                "display_name": "Bob",
                "avatar_url": ""
            },
            "reason": { "code": "followed_by_similar_users" }
        }]
    }))
    .expect("account feed");
    let post_feed = serde_json::from_value(serde_json::json!({
        "feed_id": "pf-1",
        "generated_at": "2026-11-07T00:00:00Z",
        "contract": "0.1.0",
        "model_version": 1,
        "items": [{
            "item_id": 20,
            "status_id": "p-20",
            "status_remote_id": "p-20",
            "account_acct": "bob@remote.test",
            "account_remote_id": "bob-1",
            "account_display_name": "Bob",
            "account_avatar_url": "",
            "text": "<p>recommended</p>",
            "published_at": "2026-11-07T00:00:00Z",
            "favourites_count": 0,
            "reblogs_count": 0,
            "replies_count": 0,
            "instance_host": "remote.test",
            "reason": { "code": "followed_by_similar_users" }
        }]
    }))
    .expect("post feed");
    (account_feed, post_feed)
}

#[test]
fn signing_out_clears_all_private_state() {
    use nodus_protocol::Capabilities;
    use nodus_state::page::{PageItems, PageKind};
    use nodus_state::{Session, StreamState, Timeline};

    let sdk = sdk_with(SyncConsent {
        enabled: true,
        telemetry_opt_in: true,
    });
    block_on(sdk.load_sync_consent()).expect("me answers");
    sdk.adopt_session(Session {
        host: "remote.test".to_owned(),
        account_id: "self-1".to_owned(),
        acct: "someone@remote.test".to_owned(),
        scopes: vec!["read".to_owned(), "write".to_owned()],
    });
    sdk.dispatch(Command::CapabilitiesLoaded(Capabilities::from_parts(
        "0.2.0",
        &["batch".to_owned(), "events".to_owned()],
    )));
    sdk.dispatch(Command::StreamChanged(StreamState::Connected));

    let (dm_status, conversation) = sample_dm_conversation();
    sdk.dispatch(Command::AccountsUpserted {
        accounts: vec![dm_status.account.clone()],
    });
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![dm_status],
    });
    sdk.adopt_items(
        PageKind::Conversations,
        PageItems::Conversations(vec![conversation]),
        Some("conv-cursor".to_owned()),
    );
    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![status("home-1")],
        Some("home-cursor".to_owned()),
    );

    let (account_feed, post_feed) = sample_feeds();
    sdk.dispatch(Command::FeedLoaded(account_feed));
    sdk.dispatch(Command::PostsLoaded {
        feed: post_feed,
        append: false,
    });

    block_on(sdk.sign_out()).expect("sign out succeeds");

    let state = sdk.state();
    assert_eq!(state.capabilities.get(), Capabilities::mastodon());
    assert!(state.session.get().is_none());
    assert!(state.sync.get().is_none());
    assert_eq!(state.stream.get(), StreamState::Disconnected);
    assert_eq!(state.feed.get().items, Vec::new());
    assert_eq!(state.posts.get().items, Vec::new());
    assert!(state.posts.get().feed_id.is_none());
    assert!(state.timelines.with(std::collections::HashMap::is_empty));
    assert!(sdk.read_status("dm-1").is_none());
    assert!(state.statuses.with(std::collections::HashMap::is_empty));
    assert!(
        state
            .pages
            .with(|pages| pages.get(&PageKind::Conversations).is_none())
    );
    assert!(state.pages.with(std::collections::HashMap::is_empty));
    assert!(sdk.read_account("acct-dm").is_none());
    assert!(state.accounts.with(std::collections::HashMap::is_empty));
}

fn account(id: &str) -> Account {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "acct": format!("{id}@remote.test"),
        "display_name": id
    }))
    .expect("valid account")
}

fn boosted_status(id: &str, booster: &str, original_id: &str, author: &str) -> Status {
    let mut inner = status(original_id);
    inner.account = account(author);
    let mut outer = status(id);
    outer.account = account(booster);
    outer.reblog = Some(Box::new(inner));
    outer
}

/// Mock instance that distinguishes home, list, and browse endpoints.
struct RichInstance {
    timeline_calls: core::cell::Cell<usize>,
    list_calls: core::cell::RefCell<Vec<String>>,
    list_statuses: Vec<Status>,
    favourites_statuses: Vec<Status>,
    notifications: Vec<Notification>,
    notification_gates: GateQueue<Page<Notification>>,
    conversations: Vec<nodus_client_core::model::Conversation>,
    search_calls: core::cell::RefCell<Vec<(String, bool)>>,
    search_results: nodus_client_core::model::SearchResults,
}

impl Default for RichInstance {
    fn default() -> Self {
        Self {
            timeline_calls: core::cell::Cell::new(0),
            list_calls: core::cell::RefCell::new(Vec::new()),
            list_statuses: Vec::new(),
            favourites_statuses: Vec::new(),
            notifications: Vec::new(),
            notification_gates: std::cell::RefCell::new(std::collections::VecDeque::new()),
            conversations: Vec::new(),
            search_calls: core::cell::RefCell::new(Vec::new()),
            search_results: nodus_client_core::model::SearchResults::default(),
        }
    }
}

struct FeedProbe {
    calls: core::cell::Cell<usize>,
    fail: core::cell::Cell<bool>,
}

impl FeedProbe {
    fn new(fail: bool) -> Self {
        Self {
            calls: core::cell::Cell::new(0),
            fail: core::cell::Cell::new(fail),
        }
    }
}

impl InstanceApi for RichInstance {
    type Error = Unavailable;

    fn verify_credentials(
        &self,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn credential_account(
        &self,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::CredentialAccount, Self::Error>>
    {
        fail::<nodus_client_core::CredentialAccount>()
    }

    fn timeline(
        &self,
        _kind: StreamKind,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        self.timeline_calls.set(self.timeline_calls.get() + 1);
        core::future::ready(Ok(Page::new(vec![status("home-only")])))
    }

    fn tag_timeline(
        &self,
        _tag: &str,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn list_timeline(
        &self,
        list_id: &str,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        self.list_calls.borrow_mut().push(list_id.to_owned());
        core::future::ready(Ok(Page::new(self.list_statuses.clone())))
    }

    fn status(&self, _id: &str) -> impl core::future::Future<Output = Result<Status, Self::Error>> {
        fail::<Status>()
    }

    fn status_context(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<Context, Self::Error>> {
        fail::<Context>()
    }

    fn notifications(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Notification>, Self::Error>> {
        let gate = self.notification_gates.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Ok(Page::new(self.notifications.clone()))))
    }

    fn account(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn account_lookup(
        &self,
        _acct: &str,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }

    fn account_followers(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn account_following(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn account_statuses(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn relationship(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn follow(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn unfollow(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn post_status(
        &self,
        _draft: &Draft,
    ) -> impl core::future::Future<Output = Result<Status, Self::Error>> {
        fail::<Status>()
    }

    fn delete_status(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn featured_tags(
        &self,
        id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Vec<FeaturedTag>, Self::Error>> {
        <Self as nodus_client_core::actions::HighlightActions>::featured_tags(self, id)
    }

    fn bookmarks(
        &self,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        <Self as nodus_client_core::actions::Browse>::bookmarks(self, params)
    }

    fn favourites(
        &self,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        <Self as nodus_client_core::actions::Browse>::favourites(self, params)
    }

    fn conversations(
        &self,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Conversation>, Self::Error>> {
        <Self as nodus_client_core::actions::Browse>::conversations(self, params)
    }

    fn lists(&self) -> impl core::future::Future<Output = Result<Vec<List>, Self::Error>> {
        <Self as nodus_client_core::actions::Browse>::lists(self)
    }

    fn follow_requests(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        <Self as nodus_client_core::actions::AccountActions>::follow_requests(self)
    }

    fn mutes(
        &self,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        <Self as nodus_client_core::actions::AccountActions>::mutes(self, params)
    }

    fn blocks(
        &self,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        <Self as nodus_client_core::actions::AccountActions>::blocks(self, params)
    }

    fn preferences(&self) -> impl core::future::Future<Output = Result<Preferences, Self::Error>> {
        fail::<Preferences>()
    }

    fn filters(&self) -> impl core::future::Future<Output = Result<Vec<Filter>, Self::Error>> {
        <Self as nodus_client_core::actions::FilterActions>::filters(self)
    }

    fn markers(
        &self,
        _timelines: &[MarkerTimeline],
    ) -> impl core::future::Future<Output = Result<Markers, Self::Error>> {
        fail::<Markers>()
    }

    fn announcements(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<Announcement>, Self::Error>> {
        fail::<Vec<Announcement>>()
    }

    fn directory(
        &self,
        local_only: bool,
        offset: u32,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        <Self as nodus_client_core::actions::Browse>::directory(self, local_only, offset)
    }

    fn search(
        &self,
        query: &str,
        resolve: bool,
    ) -> impl core::future::Future<Output = Result<SearchResults, Self::Error>> {
        <Self as nodus_client_core::actions::Search>::search(self, query, resolve)
    }
}

impl nodus_client_core::actions::Browse for RichInstance {
    type Error = Unavailable;

    fn favourites(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        core::future::ready(Ok(Page::new(self.favourites_statuses.clone())))
    }

    fn bookmarks(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        fail::<Page<Status>>()
    }

    fn conversations(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<
        Output = Result<Page<nodus_client_core::model::Conversation>, Self::Error>,
    > {
        core::future::ready(Ok(Page::new(self.conversations.clone())))
    }

    fn mark_conversation_read(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn directory(
        &self,
        _local_only: bool,
        _offset: u32,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        fail::<Vec<Account>>()
    }

    fn suggestions(
        &self,
        _limit: u16,
    ) -> impl core::future::Future<Output = Result<Vec<nodus_client_core::model::Suggestion>, Self::Error>>
    {
        fail::<Vec<nodus_client_core::model::Suggestion>>()
    }

    fn mute_conversation(
        &self,
        _id: &str,
        _muted: bool,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::Conversation, Self::Error>>
    {
        fail::<nodus_client_core::model::Conversation>()
    }

    fn lists(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<nodus_client_core::model::List>, Self::Error>>
    {
        fail::<Vec<nodus_client_core::model::List>>()
    }

    fn create_list(
        &self,
        _title: &str,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::List, Self::Error>>
    {
        fail::<nodus_client_core::model::List>()
    }

    fn rename_list(
        &self,
        _id: &str,
        _title: &str,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::List, Self::Error>>
    {
        fail::<nodus_client_core::model::List>()
    }

    fn delete_list(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn add_to_list(
        &self,
        _list_id: &str,
        _accounts: &[LocalId],
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn remove_from_list(
        &self,
        _list_id: &str,
        _accounts: &[LocalId],
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn list_accounts(
        &self,
        _list_id: &str,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        fail::<Vec<Account>>()
    }

    fn list_timeline(
        &self,
        list_id: &str,
        params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Status>, Self::Error>> {
        <Self as InstanceApi>::list_timeline(self, list_id, params)
    }
}

impl nodus_client_core::actions::AccountActions for RichInstance {
    type Error = Unavailable;

    fn mute(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn unmute(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn block(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn unblock(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn relationships(
        &self,
        _ids: &[LocalId],
    ) -> impl core::future::Future<Output = Result<Vec<Relationship>, Self::Error>> {
        fail::<Vec<Relationship>>()
    }

    fn followers(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn following(
        &self,
        _id: &LocalId,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn mutes(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn blocks(
        &self,
        _params: PageParams,
    ) -> impl core::future::Future<Output = Result<Page<Account>, Self::Error>> {
        fail::<Page<Account>>()
    }

    fn follow_requests(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<Account>, Self::Error>> {
        fail::<Vec<Account>>()
    }

    fn authorize_follow_request(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<Relationship, Self::Error>> {
        fail::<Relationship>()
    }

    fn reject_follow_request(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn update_profile(
        &self,
        _update: &nodus_client_core::model::ProfileUpdate,
    ) -> impl core::future::Future<Output = Result<Account, Self::Error>> {
        fail::<Account>()
    }
}

impl nodus_client_core::actions::Search for RichInstance {
    type Error = Unavailable;

    fn search(
        &self,
        query: &str,
        resolve: bool,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::SearchResults, Self::Error>>
    {
        self.search_calls
            .borrow_mut()
            .push((query.to_owned(), resolve));
        core::future::ready(Ok(self.search_results.clone()))
    }
}

impl nodus_client_core::actions::ScheduleActions for RichInstance {
    type Error = Unavailable;

    fn scheduled(
        &self,
    ) -> impl core::future::Future<
        Output = Result<Vec<nodus_client_core::model::ScheduledStatus>, Self::Error>,
    > {
        fail::<Vec<nodus_client_core::model::ScheduledStatus>>()
    }

    fn schedule(
        &self,
        _draft: &Draft,
        _scheduled_at: &str,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::ScheduledStatus, Self::Error>>
    {
        fail::<nodus_client_core::model::ScheduledStatus>()
    }

    fn cancel_scheduled(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }
}

impl nodus_client_core::actions::FilterActions for RichInstance {
    type Error = Unavailable;

    fn filters(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<nodus_client_core::model::Filter>, Self::Error>>
    {
        fail::<Vec<nodus_client_core::model::Filter>>()
    }

    fn create_filter(
        &self,
        _draft: &nodus_client_core::model::FilterDraft,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::Filter, Self::Error>>
    {
        fail::<nodus_client_core::model::Filter>()
    }

    fn update_filter(
        &self,
        _id: &str,
        _draft: &nodus_client_core::model::FilterDraft,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::Filter, Self::Error>>
    {
        fail::<nodus_client_core::model::Filter>()
    }

    fn delete_filter(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }
}

impl nodus_client_core::actions::HighlightActions for RichInstance {
    type Error = Unavailable;

    fn featured_tags(
        &self,
        _id: &LocalId,
    ) -> impl core::future::Future<
        Output = Result<Vec<nodus_client_core::model::FeaturedTag>, Self::Error>,
    > {
        fail::<Vec<nodus_client_core::model::FeaturedTag>>()
    }

    fn feature_tag(
        &self,
        _name: &str,
    ) -> impl core::future::Future<Output = Result<nodus_client_core::model::FeaturedTag, Self::Error>>
    {
        fail::<nodus_client_core::model::FeaturedTag>()
    }

    fn unfeature_tag(
        &self,
        _id: &str,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn rules(
        &self,
    ) -> impl core::future::Future<Output = Result<Vec<nodus_client_core::model::Rule>, Self::Error>>
    {
        fail::<Vec<nodus_client_core::model::Rule>>()
    }
}

struct PagedDiscovery {
    page1: AccountFeed,
    page2: AccountFeed,
}

impl Discovery for PagedDiscovery {
    type Error = Unavailable;

    fn meta(&self) -> impl core::future::Future<Output = Result<Meta, Self::Error>> {
        fail::<Meta>()
    }

    fn me(&self) -> impl core::future::Future<Output = Result<MeResponse, Self::Error>> {
        fail::<MeResponse>()
    }

    fn feed(
        &self,
        cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        let answer = if cursor.is_some() {
            self.page2.clone()
        } else {
            self.page1.clone()
        };
        core::future::ready(Ok(answer))
    }

    fn posts(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<PostFeed, Self::Error>> {
        fail::<PostFeed>()
    }

    fn refresh(
        &self,
        _feed_id: &str,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        fail::<AccountFeed>()
    }

    fn send_events(
        &self,
        _batch: &EventBatch,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn set_sync(
        &self,
        _enable: bool,
        _telemetry_opt_in: bool,
    ) -> impl core::future::Future<Output = Result<SyncSettings, Self::Error>> {
        fail::<SyncSettings>()
    }
}

impl Discovery for FeedProbe {
    type Error = Unavailable;

    fn meta(&self) -> impl core::future::Future<Output = Result<Meta, Self::Error>> {
        fail::<Meta>()
    }

    fn me(&self) -> impl core::future::Future<Output = Result<MeResponse, Self::Error>> {
        fail::<MeResponse>()
    }

    fn feed(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        self.calls.set(self.calls.get() + 1);
        if self.fail.get() {
            core::future::ready(Err(Unavailable))
        } else {
            let (account_feed, _) = sample_feeds();
            core::future::ready(Ok(account_feed))
        }
    }

    fn posts(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<PostFeed, Self::Error>> {
        fail::<PostFeed>()
    }

    fn refresh(
        &self,
        _feed_id: &str,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        fail::<AccountFeed>()
    }

    fn send_events(
        &self,
        _batch: &EventBatch,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        fail::<()>()
    }

    fn set_sync(
        &self,
        _enable: bool,
        _telemetry_opt_in: bool,
    ) -> impl core::future::Future<Output = Result<SyncSettings, Self::Error>> {
        fail::<SyncSettings>()
    }
}

#[test]
fn timeline_request_list_fetches_list_timeline_and_upserts_reblog_accounts() {
    let instance = RichInstance {
        list_statuses: vec![boosted_status("boost-1", "booster-1", "orig-1", "author-1")],
        ..RichInstance::default()
    };
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    block_on(sdk.load_timeline(TimelineRequest::List("list-42"), None, 20))
        .expect("list timeline succeeds");

    let (list_statuses, _) = sdk.read_timeline(&TimelineRequest::List("list-42"));
    assert_eq!(
        list_statuses
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        vec!["boost-1"]
    );
    assert_eq!(sdk.read_timeline(&TimelineRequest::Home).0, Vec::new());
    assert!(sdk.read_account("booster-1").is_some());
    assert!(
        sdk.read_account("author-1").is_some(),
        "reblogged status author must also be upserted"
    );
}

#[test]
fn load_list_page_upserts_accounts_including_reblog_authors() {
    let instance = RichInstance {
        list_statuses: vec![boosted_status("boost-2", "booster-2", "orig-2", "author-2")],
        ..RichInstance::default()
    };
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    block_on(sdk.load_list_page("list-7", None, 20)).expect("list page succeeds");

    assert!(sdk.read_account("booster-2").is_some());
    assert!(sdk.read_account("author-2").is_some());
    assert!(sdk.read_status("boost-2").is_some());
}

#[test]
fn status_removed_prunes_non_timeline_pages() {
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with(SyncConsent::default());
    sdk.adopt_items(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![status("keep"), status("gone")]),
        None,
    );
    sdk.adopt_items(
        PageKind::Notifications,
        PageItems::Notifications(vec![Notification {
            id: "n1".to_owned(),
            kind: nodus_client_core::model::NotificationKind::Mention,
            created_at: "2026-11-07T00:00:00.000Z".to_owned(),
            account: account("acct-n1"),
            status: Some(status("gone")),
        }]),
        None,
    );

    sdk.dispatch(Command::StatusRemoved("gone".to_owned()));

    let bookmarks = sdk.page(&PageKind::Bookmarks).expect("bookmarks page");
    if let PageItems::Statuses(items) = bookmarks.items {
        assert_eq!(
            items.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["keep"]
        );
    } else {
        panic!("expected statuses page");
    }
    let notes = sdk
        .page(&PageKind::Notifications)
        .expect("notifications page");
    if let PageItems::Notifications(items) = notes.items {
        assert_eq!(items, Vec::new());
    } else {
        panic!("expected notifications page");
    }
}

#[test]
fn load_feed_with_cursor_extends_and_keeps_feed_id() {
    let (mut page1, _) = sample_feeds();
    page1.next_cursor = Some("c1".to_owned());
    let mut page2 = page1.clone();
    page2.feed_id = "af-2".to_owned();
    page2.next_cursor = None;
    page2.items[0].item_id = 11;
    page2.items[0].account.id = "carol-1".to_owned();

    let sdk = Sdk::new(
        UnavailableBackend,
        PagedDiscovery { page1, page2 },
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    block_on(sdk.load_feed(None)).expect("first page");
    block_on(sdk.load_feed(Some("c1"))).expect("second page");

    let feed = sdk.state().feed.get();
    assert_eq!(feed.feed_id.as_deref(), Some("af-1"));
    assert_eq!(
        feed.items.iter().map(|i| i.item_id).collect::<Vec<_>>(),
        vec![10, 11]
    );
    assert_eq!(feed.next_cursor, None);
}

#[test]
fn apply_handles_reblog_accounts_conversations_and_filters_changed() {
    use nodus_client_core::StreamEvent;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with(SyncConsent::default());

    let boosted = boosted_status("s1", "booster", "s0", "reblog-author");
    assert!(sdk.apply(&StreamEvent::Update(Box::new(boosted))));
    assert!(sdk.read_account("booster").is_some());
    assert!(sdk.read_account("reblog-author").is_some());

    let (dm_status, mut conversation) = sample_dm_conversation();
    sdk.adopt_items(
        PageKind::Conversations,
        PageItems::Conversations(vec![conversation.clone()]),
        None,
    );
    conversation.unread = false;
    conversation.accounts.push(account("extra-participant"));
    let updated_dm = boosted_status("dm-2", "alice-dm", "dm-orig", "dm-orig-author");
    conversation.last_status = Some(updated_dm);
    assert!(sdk.apply(&StreamEvent::Conversation(Box::new(conversation))));

    assert!(sdk.read_account("extra-participant").is_some());
    assert!(sdk.read_account("dm-orig-author").is_some());
    assert!(sdk.read_status("dm-2").is_some());
    let conv_page = sdk
        .page(&PageKind::Conversations)
        .expect("conversations page");
    if let PageItems::Conversations(items) = conv_page.items {
        assert!(!items[0].unread);
        assert_eq!(
            items[0].last_status.as_ref().map(|s| s.id.as_str()),
            Some("dm-2")
        );
    } else {
        panic!("expected conversations page");
    }
    let _ = dm_status;

    sdk.adopt_items(PageKind::Filters, PageItems::Filters(Vec::new()), None);
    assert!(
        sdk.page(&PageKind::Filters)
            .and_then(|e| e.fetched_at)
            .is_some()
    );
    assert!(sdk.apply(&StreamEvent::FiltersChanged));
    assert!(
        sdk.page(&PageKind::Filters)
            .and_then(|e| e.fetched_at)
            .is_none()
    );
}

#[test]
fn absorb_upserts_accounts_and_statuses_for_browse_pages() {
    use nodus_state::page::PageKind;

    let instance = RichInstance {
        favourites_statuses: vec![boosted_status(
            "fav-1",
            "fav-booster",
            "fav-orig",
            "fav-author",
        )],
        notifications: vec![Notification {
            id: "note-1".to_owned(),
            kind: nodus_client_core::model::NotificationKind::Reblog,
            created_at: "2026-11-07T00:00:00.000Z".to_owned(),
            account: account("note-actor"),
            status: Some(boosted_status(
                "note-status",
                "note-booster",
                "note-orig",
                "note-orig-author",
            )),
        }],
        conversations: vec![nodus_client_core::model::Conversation {
            id: "conv-absorb".to_owned(),
            unread: true,
            accounts: vec![account("conv-peer")],
            last_status: Some(status("conv-last")),
        }],
        search_results: nodus_client_core::model::SearchResults {
            accounts: vec![account("search-acct")],
            statuses: vec![boosted_status(
                "search-status",
                "search-status-author",
                "search-orig",
                "search-orig-author",
            )],
            hashtags: Vec::new(),
        },
        ..RichInstance::default()
    };

    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    block_on(sdk.ensure_page(PageKind::Favourites, None, 20, 60_000)).expect("favourites");
    assert!(sdk.read_account("fav-booster").is_some());
    assert!(sdk.read_account("fav-author").is_some());
    assert!(sdk.read_status("fav-1").is_some());

    block_on(sdk.ensure_page(PageKind::Notifications, None, 20, 60_000)).expect("notifications");
    assert!(sdk.read_account("note-actor").is_some());
    assert!(sdk.read_account("note-orig-author").is_some());
    assert!(sdk.read_status("note-status").is_some());

    block_on(sdk.ensure_page(PageKind::Conversations, None, 20, 60_000)).expect("conversations");
    assert!(sdk.read_account("conv-peer").is_some());
    assert!(sdk.read_status("conv-last").is_some());

    block_on(sdk.ensure_page(PageKind::Search("rust".to_owned()), None, 20, 60_000))
        .expect("search");
    assert!(sdk.read_account("search-acct").is_some());
    assert!(sdk.read_account("search-status-author").is_some());
    assert!(sdk.read_account("search-orig-author").is_some());
    assert!(sdk.read_status("search-status").is_some());
}

#[test]
fn search_page_resolves_links_and_handles_but_not_bare_words() {
    use nodus_state::page::PageKind;

    let sdk = Sdk::new(
        RichInstance::default(),
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );

    block_on(sdk.ensure_page(
        PageKind::Search("https://misskey.io/@coffee_oishii".to_owned()),
        None,
        20,
        60_000,
    ))
    .expect("link search");
    block_on(sdk.ensure_page(PageKind::Search("rust".to_owned()), None, 20, 60_000))
        .expect("bare-word search");

    assert_eq!(
        *sdk.instance.search_calls.borrow(),
        vec![
            ("https://misskey.io/@coffee_oishii".to_owned(), true),
            ("rust".to_owned(), false),
        ]
    );
}

fn signed_in_session() -> nodus_state::Session {
    nodus_state::Session {
        host: "remote.test".to_owned(),
        account_id: "self-1".to_owned(),
        acct: "someone@remote.test".to_owned(),
        scopes: vec!["read".to_owned()],
    }
}

#[derive(Clone)]
struct SharedCache(std::rc::Rc<MemoryPersistence>);

impl nodus_persist::Persistence for SharedCache {
    fn load(
        &self,
        key: &nodus_persist::CacheKey,
    ) -> impl core::future::Future<Output = Result<Option<Vec<u8>>, nodus_persist::PersistenceError>>
    {
        self.0.load(key)
    }

    fn store(
        &self,
        key: &nodus_persist::CacheKey,
        value: Vec<u8>,
    ) -> impl core::future::Future<Output = Result<(), nodus_persist::PersistenceError>> {
        self.0.store(key, value)
    }

    fn remove(
        &self,
        key: &nodus_persist::CacheKey,
    ) -> impl core::future::Future<Output = Result<(), nodus_persist::PersistenceError>> {
        self.0.remove(key)
    }

    fn clear(
        &self,
    ) -> impl core::future::Future<Output = Result<(), nodus_persist::PersistenceError>> {
        self.0.clear()
    }
}

#[test]
fn restore_home_timeline_restores_statuses_so_reload_within_ttl_is_not_blank() {
    let cache = SharedCache(std::rc::Rc::new(MemoryPersistence::new()));

    // First session loads Home and caches it.
    let first_sdk = Sdk::new(
        Pages::of(vec![vec!["1", "2"]]),
        Consented(SyncConsent::default()),
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(signed_in_session());
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    // Second session (reload within TTL) restores from persistence and runs ensure_timeline.
    let second_instance = Pages::of(vec![vec!["9"]]);
    let second_sdk = Sdk::new(
        second_instance,
        Consented(SyncConsent::default()),
        cache,
        FixedClock::at(5_000),
    );
    second_sdk.adopt_session(signed_in_session());
    block_on(second_sdk.restore_home_timeline("remote.test"));

    let (restored, _) = second_sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        restored
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "2"],
        "warm-started home timeline must render cached statuses instead of a blank list",
    );

    let ensured = block_on(second_sdk.ensure_timeline(TimelineRequest::Home, None, 20, 60_000))
        .expect("ensure succeeds");
    assert!(
        ensured.is_none(),
        "restored timeline with statuses within TTL should not refetch",
    );
}

#[test]
fn ensure_timeline_refetches_when_page_is_fresh_but_statuses_are_missing() {
    use nodus_persist::{CacheKey, Persistence};
    use nodus_state::{Timeline, TimelinePage};

    let cache = MemoryPersistence::new();
    let stale_only_ids = TimelinePage {
        status_ids: vec!["1".to_owned(), "2".to_owned()],
        max_id: Some("2".to_owned()),
        gaps: Vec::new(),
        fetched_at: Some(1_000),
    };
    block_on(cache.store(
        &CacheKey::Timeline {
            host: "remote.test".to_owned(),
            account_id: "self-1".to_owned(),
            which: Timeline::Home,
            tag: None,
        },
        serde_json::to_vec(&stale_only_ids).expect("serialize page"),
    ))
    .expect("store timeline page");

    let sdk = Sdk::new(
        Pages::of(vec![vec!["1", "2"]]),
        Consented(SyncConsent::default()),
        cache,
        FixedClock::at(5_000),
    );
    sdk.adopt_session(signed_in_session());
    block_on(sdk.restore_home_timeline("remote.test"));

    let ensured = block_on(sdk.ensure_timeline(TimelineRequest::Home, None, 20, 60_000))
        .expect("ensure refetches when entity store lacks statuses");
    assert!(
        ensured.is_some(),
        "must fetch from network when timeline ids are missing from statuses store",
    );
    assert_eq!(sdk.read_timeline(&TimelineRequest::Home).0.len(), 2);
}

#[test]
fn drive_does_not_refresh_feed_when_signed_out() {
    let sdk = Sdk::new(
        Pages::of(vec![vec!["1"]]),
        FeedProbe::new(false),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    let mut driver = crate::driver::Driver::new();
    let now = web_time::Instant::now();

    let report = block_on(sdk.drive(&mut driver, now));

    assert_eq!(report, crate::sdk::Drive::default());
    assert!(driver.budget().last_attempt.is_none());
}

#[test]
fn drive_refreshes_feed_at_ten_minutes_despite_five_minute_timeline_refreshes() {
    use crate::scheduler::{FEED_STALE, TIMELINE_STALE};
    use std::time::Duration;

    let sdk = Sdk::new(
        Pages::of(vec![vec!["1"], vec!["2"], vec!["3"]]),
        FeedProbe::new(false),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(signed_in_session());
    let mut driver = crate::driver::Driver::new();
    let t0 = web_time::Instant::now();

    // Boot: both timeline and feed load.
    let first = block_on(sdk.drive(&mut driver, t0));
    assert!(first.timeline);
    assert!(first.feed);

    // At +5m: timeline refreshes, feed is still fresh.
    let t5 = t0 + TIMELINE_STALE;
    let second = block_on(sdk.drive(&mut driver, t5));
    assert!(second.timeline);
    assert!(!second.feed);

    // At +10m: both timeline (5m since +5m) and feed (10m since t0) must refresh.
    let t10 = t0 + FEED_STALE;
    let third = block_on(sdk.drive(&mut driver, t10));
    assert!(third.timeline);
    assert!(
        third.feed,
        "5m timeline refresh must not starve the 10m feed refresh",
    );

    // Also verify 5m+1s is not enough for feed if timeline refreshed at 5m.
    let t11 = t10 + Duration::from_secs(1);
    let fourth = block_on(sdk.drive(&mut driver, t11));
    assert!(!fourth.timeline);
    assert!(!fourth.feed);
}

#[test]
fn drive_and_next_wake_respect_exponential_retry_backoff_on_outage() {
    use crate::scheduler::RETRY_BASE;
    use std::time::Duration;

    let sdk = Sdk::new(
        UnavailableBackend,
        UnavailableBackend,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(signed_in_session());
    let mut driver = crate::driver::Driver::new();
    driver.record_stream(crate::scheduler::StreamPhase::Connected);
    let t0 = web_time::Instant::now();

    // First failure at t0 -> failures = 1, retry_in = 4s.
    let first = block_on(sdk.drive(&mut driver, t0));
    assert!(first.failed);
    assert_eq!(driver.budget().failures, 1);

    // At +1s (MIN_ATTEMPT_GAP), backoff (4s) has NOT elapsed.
    let t1 = t0 + Duration::from_secs(1);
    assert_eq!(
        driver.next_wake(t1),
        Some(Duration::from_secs(3)),
        "must wait remaining retry backoff instead of returning Duration::ZERO at 1s",
    );
    let at_1s = block_on(sdk.drive(&mut driver, t1));
    assert!(
        at_1s.is_empty(),
        "must not retry after 1s while 4s backoff is active",
    );

    // At +4s (RETRY_BASE * 2^1), retry is due again -> fails again (failures = 2, retry_in = 8s).
    let t4 = t0 + RETRY_BASE * 2;
    assert_eq!(driver.next_wake(t4), Some(Duration::ZERO));
    let at_4s = block_on(sdk.drive(&mut driver, t4));
    assert!(at_4s.failed);
    assert_eq!(driver.budget().failures, 2);

    // At t4 + 4s, still waiting for 8s backoff.
    let t4_plus_4 = t4 + Duration::from_secs(4);
    assert_eq!(driver.next_wake(t4_plus_4), Some(Duration::from_secs(4)));
    assert!(block_on(sdk.drive(&mut driver, t4_plus_4)).is_empty());
}

/// Discovery stub whose individual requests can stay in flight until the test
/// answers them, so stale completions can be exercised deterministically.
#[derive(Default)]
struct GatedDiscovery {
    feed: GateQueue<AccountFeed>,
    refresh: GateQueue<AccountFeed>,
    posts: GateQueue<PostFeed>,
    me: GateQueue<MeResponse>,
    meta: GateQueue<Meta>,
    set_sync: GateQueue<SyncSettings>,
}

impl Discovery for GatedDiscovery {
    type Error = Unavailable;

    fn meta(&self) -> impl core::future::Future<Output = Result<Meta, Self::Error>> {
        let gate = self.meta.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn feed(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        let gate = self.feed.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn refresh(
        &self,
        _feed_id: &str,
    ) -> impl core::future::Future<Output = Result<AccountFeed, Self::Error>> {
        let gate = self.refresh.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn posts(
        &self,
        _cursor: Option<&str>,
    ) -> impl core::future::Future<Output = Result<PostFeed, Self::Error>> {
        let gate = self.posts.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn send_events(
        &self,
        _batch: &EventBatch,
    ) -> impl core::future::Future<Output = Result<(), Self::Error>> {
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn me(&self) -> impl core::future::Future<Output = Result<MeResponse, Self::Error>> {
        let gate = self.me.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }

    fn set_sync(
        &self,
        _enable: bool,
        _telemetry_opt_in: bool,
    ) -> impl core::future::Future<Output = Result<SyncSettings, Self::Error>> {
        let gate = self.set_sync.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Err(Unavailable)))
    }
}

fn session_on(host: &str, account_id: &str) -> nodus_state::Session {
    nodus_state::Session {
        host: host.to_owned(),
        account_id: account_id.to_owned(),
        acct: format!("{account_id}@{host}"),
        scopes: vec!["read".to_owned()],
    }
}

fn note(id: &str) -> Notification {
    Notification {
        id: id.to_owned(),
        kind: nodus_client_core::model::NotificationKind::Mention,
        created_at: "2026-11-07T00:00:00.000Z".to_owned(),
        account: account("note-actor"),
        status: None,
    }
}

fn met_response(sync_enabled: bool, telemetry_opt_in: bool) -> MeResponse {
    MeResponse {
        acct: "someone@remote.test".to_owned(),
        instance_host: "remote.test".to_owned(),
        sync_enabled,
        telemetry_opt_in,
        contract: nodus_shared::CONTRACT_VERSION.to_owned(),
    }
}

#[test]
fn signing_in_as_another_account_clears_previous_account_state() {
    use nodus_protocol::Capabilities;
    use nodus_state::page::{PageItems, PageKind};
    use nodus_state::{StreamState, Timeline};

    let sdk = sdk_with(SyncConsent::default());
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-a")));
    sdk.dispatch(Command::SyncChanged(SyncConsent {
        enabled: true,
        telemetry_opt_in: true,
    }));
    sdk.dispatch(Command::CapabilitiesLoaded(Capabilities::from_parts(
        "0.2.0",
        &["batch".to_owned(), "events".to_owned()],
    )));
    sdk.dispatch(Command::StreamChanged(StreamState::Connected));

    let (dm_status, conversation) = sample_dm_conversation();
    sdk.dispatch(Command::AccountsUpserted {
        accounts: vec![dm_status.account.clone()],
    });
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![dm_status],
    });
    sdk.adopt_items(
        PageKind::Conversations,
        PageItems::Conversations(vec![conversation]),
        Some("conv-cursor".to_owned()),
    );
    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![status("home-1")],
        Some("home-cursor".to_owned()),
    );
    let (account_feed, post_feed) = sample_feeds();
    sdk.dispatch(Command::FeedLoaded(account_feed));
    sdk.dispatch(Command::PostsLoaded {
        feed: post_feed,
        append: false,
    });

    // Switch accounts on the same host without an intermediate sign-out.
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-b")));

    let state = sdk.state();
    assert_eq!(
        state.session.get().map(|session| session.account_id),
        Some("acct-b".to_owned())
    );
    assert_eq!(state.capabilities.get(), Capabilities::mastodon());
    assert!(state.sync.get().is_none());
    assert_eq!(state.stream.get(), StreamState::Disconnected);
    assert_eq!(state.feed.get().items, Vec::new());
    assert_eq!(state.posts.get().items, Vec::new());
    assert!(state.timelines.with(std::collections::HashMap::is_empty));
    assert!(state.statuses.with(std::collections::HashMap::is_empty));
    assert!(state.pages.with(std::collections::HashMap::is_empty));
    assert!(state.accounts.with(std::collections::HashMap::is_empty));
    assert!(sdk.read_status("dm-1").is_none());
    assert!(sdk.read_account("acct-dm").is_none());
}

#[test]
fn re_adopting_the_same_account_keeps_session_state() {
    use nodus_state::Timeline;

    let sdk = sdk_with(SyncConsent::default());
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-a")));
    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![status("home-1")],
        Some("home-cursor".to_owned()),
    );

    sdk.dispatch(Command::SignedIn(nodus_state::Session {
        host: "remote.test".to_owned(),
        account_id: "acct-a".to_owned(),
        acct: "acct-a@remote.test".to_owned(),
        scopes: vec!["read".to_owned(), "write".to_owned()],
    }));

    let (statuses, cursor) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["home-1"],
        "a fresh token for the same account must not clear the held timeline"
    );
    assert_eq!(cursor.as_deref(), Some("home-cursor"));
}

#[test]
fn restore_home_timeline_does_not_restore_another_accounts_cache_on_the_same_host() {
    let cache = SharedCache(std::rc::Rc::new(MemoryPersistence::new()));

    let first_sdk = Sdk::new(
        Pages::of(vec![vec!["1", "2"]]),
        Consented(SyncConsent::default()),
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(session_on("remote.test", "acct-a"));
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    let second_sdk = Sdk::new(
        Pages::of(vec![vec!["9"]]),
        Consented(SyncConsent::default()),
        cache.clone(),
        FixedClock::at(5_000),
    );
    second_sdk.adopt_session(session_on("remote.test", "acct-b"));
    block_on(second_sdk.restore_home_timeline("remote.test"));

    let (restored_for_b, _) = second_sdk.read_timeline(&TimelineRequest::Home);
    assert!(
        restored_for_b.is_empty(),
        "account B on the same host must not warm-start from account A's private timeline"
    );
    assert!(second_sdk.read_status("1").is_none());
    assert!(second_sdk.read_status("2").is_none());

    let third_sdk = Sdk::new(
        Pages::of(Vec::new()),
        Consented(SyncConsent::default()),
        cache,
        FixedClock::at(5_000),
    );
    third_sdk.adopt_session(session_on("remote.test", "acct-a"));
    block_on(third_sdk.restore_home_timeline("remote.test"));
    let (restored_for_a, _) = third_sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        restored_for_a
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "2"],
        "account A still restores its own cache"
    );
}

#[test]
fn sign_out_mid_timeline_fetch_discards_the_response() {
    let mut instance = Pages::of(Vec::new());
    let slot: GateSlot<Result<Page<Status>, Unavailable>> = pending_slot();
    instance.timeline_gates.get_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_timeline(TimelineRequest::Home, None, 20));
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(
        Page::new(vec![status("private")]).with_next(Some("2".to_owned()))
    ));
    let fetched = poll_ready(loading.as_mut()).expect("request itself succeeded");
    assert_eq!(fetched.status_ids, vec!["private".to_owned()]);

    let state = sdk.state();
    assert!(state.session.get().is_none());
    assert!(state.timelines.with(std::collections::HashMap::is_empty));
    assert!(state.statuses.with(std::collections::HashMap::is_empty));
    assert!(state.accounts.with(std::collections::HashMap::is_empty));
    assert_eq!(sdk.read_timeline(&TimelineRequest::Home).0, Vec::new());
}

#[test]
fn account_switch_mid_timeline_fetch_discards_previous_account_response() {
    let mut instance = Pages::of(Vec::new());
    let slot: GateSlot<Result<Page<Status>, Unavailable>> = pending_slot();
    instance.timeline_gates.get_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_timeline(TimelineRequest::Home, None, 20));
    poll_pending(loading.as_mut());
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-b")));
    *slot.borrow_mut() = Some(Ok(
        Page::new(vec![status("account-a-private")]).with_next(None)
    ));
    poll_ready(loading.as_mut()).expect("request itself succeeded");

    let state = sdk.state();
    assert_eq!(
        state.session.get().map(|session| session.account_id),
        Some("acct-b".to_owned())
    );
    assert!(state.timelines.with(std::collections::HashMap::is_empty));
    assert!(state.statuses.with(std::collections::HashMap::is_empty));
    assert!(state.accounts.with(std::collections::HashMap::is_empty));
}

#[test]
fn sign_out_mid_page_fetch_discards_the_page() {
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 20, 60_000));
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("private-note")]).with_next(Some("n2".to_owned()))
    ));
    let applied = poll_ready(loading.as_mut()).expect("request itself succeeded");
    assert!(!applied, "a page completed after sign-out is not applied");

    assert!(sdk.page(&PageKind::Notifications).is_none());
    assert!(
        sdk.state()
            .accounts
            .with(std::collections::HashMap::is_empty)
    );
    assert!(sdk.state().pages.with(std::collections::HashMap::is_empty));
}

#[test]
fn stale_page_two_continuation_does_not_clobber_refreshed_page_one() {
    use nodus_state::page::{PageItems, PageKind};

    let mut instance = RichInstance::default();
    let page_two_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let refresh_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    // Requests pop gates in call order: page two asks first, then the refresh.
    instance
        .notification_gates
        .get_mut()
        .push_back(page_two_slot.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(refresh_slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));
    sdk.adopt_items(
        PageKind::Notifications,
        PageItems::Notifications(vec![note("first")]),
        Some("cursor-1".to_owned()),
    );

    let mut page_two =
        core::pin::pin!(sdk.ensure_page(PageKind::Notifications, Some("cursor-1"), 20, 0));
    poll_pending(page_two.as_mut());
    let mut refresh = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 20, 0));
    poll_pending(refresh.as_mut());

    *refresh_slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("new-1")]).with_next(Some("cursor-new".to_owned()))
    ));
    assert!(
        poll_ready(refresh.as_mut()).expect("refresh resolves"),
        "the refresh applies"
    );

    *page_two_slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("old-2")]).with_next(Some("cursor-2".to_owned()))
    ));
    let applied = poll_ready(page_two.as_mut()).expect("continuation resolves");
    assert!(
        !applied,
        "a continuation fetched against a replaced cursor is discarded"
    );

    let held = sdk.page(&PageKind::Notifications).expect("held page");
    assert_eq!(
        held.cursor.as_deref(),
        Some("cursor-new"),
        "cursor must stay on the refreshed page"
    );
    match held.items {
        PageItems::Notifications(items) => {
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["new-1"],
                "stale page two must not be appended to or replace the refresh"
            );
        }
        other => panic!("expected notifications, got {other:?}"),
    }
}

#[test]
fn page_continuation_still_appends_when_its_cursor_is_current() {
    use nodus_state::page::{PageItems, PageKind};

    let mut instance = RichInstance::default();
    let slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));
    sdk.adopt_items(
        PageKind::Notifications,
        PageItems::Notifications(vec![note("first")]),
        Some("cursor-1".to_owned()),
    );

    let mut page_two =
        core::pin::pin!(sdk.ensure_page(PageKind::Notifications, Some("cursor-1"), 20, 0));
    poll_pending(page_two.as_mut());
    *slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("second")]).with_next(Some("cursor-2".to_owned()))
    ));
    assert!(poll_ready(page_two.as_mut()).expect("continuation resolves"));

    let held = sdk.page(&PageKind::Notifications).expect("held page");
    assert_eq!(held.cursor.as_deref(), Some("cursor-2"));
    match held.items {
        PageItems::Notifications(items) => assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        ),
        other => panic!("expected notifications, got {other:?}"),
    }
}

#[test]
fn sign_out_mid_feed_load_discards_the_feed() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<AccountFeed, Unavailable>> = pending_slot();
    discovery.feed.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_feed(None));
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    let (account_feed, _) = sample_feeds();
    *slot.borrow_mut() = Some(Ok(account_feed));
    poll_ready(loading.as_mut()).expect("request itself succeeded");

    assert_eq!(sdk.state().feed.get().items, Vec::new());
    assert!(sdk.state().feed.get().feed_id.is_none());
}

#[test]
fn sign_out_mid_feed_refresh_discards_the_feed() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<AccountFeed, Unavailable>> = pending_slot();
    discovery.refresh.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.refresh_feed("af-old"));
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    let (account_feed, _) = sample_feeds();
    *slot.borrow_mut() = Some(Ok(account_feed));
    poll_ready(loading.as_mut()).expect("request itself succeeded");

    assert_eq!(sdk.state().feed.get().items, Vec::new());
    assert!(sdk.state().feed.get().feed_id.is_none());
}

#[test]
fn sign_out_mid_posts_load_discards_the_posts() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<PostFeed, Unavailable>> = pending_slot();
    discovery.posts.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_posts(None));
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    let (_, post_feed) = sample_feeds();
    *slot.borrow_mut() = Some(Ok(post_feed));
    poll_ready(loading.as_mut()).expect("request itself succeeded");

    assert_eq!(sdk.state().posts.get().items, Vec::new());
    assert!(sdk.state().posts.get().feed_id.is_none());
}

#[test]
fn sign_out_mid_sync_consent_load_discards_the_consent() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<MeResponse, Unavailable>> = pending_slot();
    discovery.me.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_sync_consent());
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(met_response(true, true)));
    poll_ready(loading.as_mut()).expect("request itself succeeded");

    assert_eq!(sdk.state().sync.get(), None);
}

#[test]
fn sign_out_mid_capabilities_load_discards_capabilities() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<Meta, Unavailable>> = pending_slot();
    discovery.meta.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_capabilities());
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(Meta {
        api: "v1".to_owned(),
        contract: nodus_shared::CONTRACT_VERSION.to_owned(),
        min_contract: nodus_shared::CONTRACT_VERSION.to_owned(),
        features: vec!["batch".to_owned()],
    }));
    let capabilities = poll_ready(loading.as_mut());
    assert!(
        capabilities.knows_extensions(),
        "the returned answer is the server's, not stale state"
    );
    assert_eq!(
        sdk.state().capabilities.get(),
        nodus_protocol::Capabilities::mastodon(),
        "signed-out capabilities stay the default"
    );
}

#[test]
fn sign_out_mid_sync_toggle_discards_the_consent() {
    let discovery = GatedDiscovery::default();
    let slot: GateSlot<Result<SyncSettings, Unavailable>> = pending_slot();
    discovery.set_sync.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(
        UnavailableBackend,
        discovery,
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut toggling = core::pin::pin!(sdk.set_sync(true, true));
    poll_pending(toggling.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(SyncSettings {
        sync_enabled: true,
        telemetry_opt_in: true,
    }));
    poll_ready(toggling.as_mut()).expect("request itself succeeded");

    assert_eq!(sdk.state().sync.get(), None);
}

#[test]
fn status_upsert_indexes_nested_quote_and_reblog_and_their_authors() {
    let sdk = Sdk::new(
        UnavailableBackend,
        GatedDiscovery::default(),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    let mut quoted_author = account("quote-author");
    quoted_author.acct = "QuoteAuthor@remote.example".to_owned();
    quoted_author.display_name = "Quoted Author".to_owned();
    let mut quoted = status("q-1");
    quoted.account = quoted_author;
    quoted.url = Some("https://remote.example/notes/abc999".to_owned());

    let mut reblog_author = account("boost-author");
    reblog_author.acct = "booster".to_owned();
    let mut inner = status("inner-1");
    inner.account = reblog_author;

    let mut outer = status("outer-1");
    outer.quote = Some(Box::new(quoted));
    outer.reblog = Some(Box::new(inner));

    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![outer],
    });

    assert_eq!(sdk.read_status("q-1").map(|s| s.id), Some("q-1".to_owned()));
    assert_eq!(
        sdk.read_status("abc999").map(|s| s.id),
        Some("q-1".to_owned())
    );
    assert_eq!(
        sdk.read_status("inner-1").map(|s| s.id),
        Some("inner-1".to_owned())
    );
    assert_eq!(
        sdk.read_account_by_handle("remote.example", "quoteauthor", None)
            .map(|a| a.id),
        Some("quote-author".to_owned())
    );
    assert_eq!(
        sdk.read_account_by_handle("local.example", "booster", Some("local.example"))
            .map(|a| a.id),
        Some("boost-author".to_owned())
    );
    assert!(
        sdk.read_account_by_handle("other.example", "booster", Some("local.example"))
            .is_none()
    );
}

#[test]
fn lru_eviction_bounds_unpinned_pages_and_statuses() {
    use nodus_state::CacheLimits;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = Sdk::new(
        RichInstance::default(),
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    )
    .with_cache_limits(CacheLimits {
        max_pages: 2,
        max_statuses: 2,
        max_accounts: 2,
    });
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    sdk.adopt_items(PageKind::Mutes, PageItems::Accounts(Vec::new()), None);
    sdk.adopt_items(PageKind::Blocks, PageItems::Accounts(Vec::new()), None);
    // Touch Mutes so Blocks becomes oldest.
    let _ = sdk.page(&PageKind::Mutes);
    sdk.adopt_items(PageKind::Filters, PageItems::Filters(Vec::new()), None);

    assert!(sdk.page(&PageKind::Mutes).is_some());
    assert!(sdk.page(&PageKind::Filters).is_some());
    assert!(sdk.page(&PageKind::Blocks).is_none());

    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![status("s1"), status("s2")],
    });
    let _ = sdk.read_status("s1");
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![status("s3")],
    });
    assert!(sdk.read_status("s1").is_some());
    assert!(sdk.read_status("s3").is_some());
    assert!(sdk.read_status("s2").is_none());
}

#[test]
fn paginator_transitions_and_deduplicates_in_flight_requests() {
    use nodus_state::PaginationState;
    use nodus_state::page::{PageItems, PageKind};

    let mut instance = RichInstance::default();
    let slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(slot.clone());
    let sdk = Sdk::new(
        instance,
        Consented(SyncConsent::default()),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut first = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 10, 0));
    poll_pending(first.as_mut());
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::LoadingFirstPage
    );
    // Concurrent duplicate request is deduplicated inside the SDK.
    assert!(!block_on(sdk.ensure_page(PageKind::Notifications, None, 10, 0)).expect("dedup"));

    *slot.borrow_mut() = Some(Ok(Page::new(vec![note("n1")]).with_next(None)));
    assert!(poll_ready(first.as_mut()).expect("page 1 resolves"));
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::HitEnd
    );
    assert!(sdk.page(&PageKind::Notifications).is_some());
    if let Some(PageItems::Notifications(items)) =
        sdk.page(&PageKind::Notifications).map(|e| e.items)
    {
        assert_eq!(items.len(), 1);
    }
}
