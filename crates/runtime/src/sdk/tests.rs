//! State transitions: commands, caching, timelines, capabilities and offline queues.

use nodus_client_core::model::{
    Account, Announcement, Context, Conversation, Draft, FeaturedTag, Filter, List, LocalId,
    MarkerTimeline, Markers, Notification, Page, PageParams, Preferences, Relationship,
    SearchResults, Status,
};
use nodus_client_core::{InstanceApi, StreamKind};
use nodus_shared::Meta;
use nodus_state::{Command, TimelineRequest};

use nodus_persist::MemoryPersistence;

use crate::clock::{FixedClock, SystemClock};
use crate::sdk::Sdk;
use crate::shell::{Unavailable, UnavailableBackend};

/// A finished failure: the stub answers on the first poll, like the shell's.
fn fail<T>() -> core::future::Ready<Result<T, Unavailable>> {
    core::future::ready(Err(Unavailable))
}

fn sdk_with() -> Sdk<UnavailableBackend, MemoryPersistence, SystemClock> {
    Sdk::new(UnavailableBackend, MemoryPersistence::new(), SystemClock)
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

/// Serves prepared pages of statuses, and counts how many times it was asked.
struct Pages {
    calls: core::cell::Cell<usize>,
    scripted: Vec<Vec<Status>>,
    timeline_gates: GateQueue<Page<Status>>,
    meta_gates: GateQueue<Option<Meta>>,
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

/// A status whose author has `avatar`, for cache freshness checks.
fn status_with_avatar(id: &str, account_id: &str, avatar: &str) -> Status {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p>hello</p>",
        "visibility": "public",
        "account": {
            "id": account_id,
            "acct": format!("{account_id}@remote.test"),
            "display_name": "Someone",
            "avatar": avatar
        }
    }))
    .expect("a status the model accepts")
}

impl Pages {
    fn of_statuses(pages: Vec<Vec<Status>>) -> Self {
        Self {
            calls: core::cell::Cell::new(0),
            scripted: pages,
            timeline_gates: std::cell::RefCell::new(std::collections::VecDeque::new()),
            meta_gates: std::cell::RefCell::new(std::collections::VecDeque::new()),
        }
    }

    fn of(pages: Vec<Vec<&str>>) -> Self {
        Self::of_statuses(
            pages
                .into_iter()
                .map(|ids| ids.into_iter().map(status).collect())
                .collect(),
        )
    }
}

impl InstanceApi for Pages {
    fn meta(&self) -> impl core::future::Future<Output = Result<Option<Meta>, Self::Error>> {
        let gate = self.meta_gates.borrow_mut().pop_front();
        if let Some(slot) = gate {
            return Scripted::Pending(slot);
        }
        Scripted::Ready(Some(Ok(None)))
    }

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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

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

/// A first-page refresh merges new rows above scrolled history and never rewinds the
/// older-page cursor back to what page one returned.
#[test]
fn a_first_page_refresh_merges_head_and_preserves_the_deeper_cursor() {
    let instance = Pages::of(vec![vec!["1", "2"], vec!["3"], vec!["9", "1"]]);
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

    let request = TimelineRequest::Home;
    block_on(sdk.load_timeline(request.clone(), None, 20)).expect("newest page");
    block_on(sdk.load_timeline(request.clone(), Some("2"), 20)).expect("older page");
    assert_eq!(
        sdk.read_timeline(&request).1.as_deref(),
        Some("3"),
        "the older page moved the cursor deeper"
    );

    block_on(sdk.load_timeline(request.clone(), None, 20)).expect("head refresh");
    let (statuses, cursor) = sdk.read_timeline(&request);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["9", "1", "2", "3"],
        "new head rows merge above held history, deduping the overlap"
    );
    assert_eq!(
        cursor.as_deref(),
        Some("3"),
        "the max_id cursor stays on the deepest paged row"
    );
}

/// Deferred fetches share request deduplication but leave state for the bridge to apply
/// (used for working one page ahead and for buffered new-post heads).
#[test]
fn ensure_timeline_deferred_fetches_without_mutating_the_timeline() {
    let instance = Pages::of(vec![vec!["1", "2"]]);
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

    let fetched = block_on(sdk.ensure_timeline_deferred(TimelineRequest::Home, None, 20, 60_000))
        .expect("fetch succeeds")
        .expect("a page arrives");
    assert_eq!(
        fetched
            .0
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1", "2"]
    );
    assert_eq!(fetched.1.max_id.as_deref(), Some("2"));
    assert!(
        sdk.read_timeline(&TimelineRequest::Home).0.is_empty(),
        "the deferred fetch leaves visibility to the caller"
    );
}

/// An `update` frame makes its status readable without any request.
#[test]
fn an_update_event_lands_in_the_entity_store() {
    let sdk = Sdk::new(
        Pages::of(vec![]),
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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

    let sdk = sdk_with();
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

/// Blocking an account removes its posts and every boost/quote wrapper around them
/// from timelines and non-timeline pages, while leaving the account and unrelated posts.
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers timelines, pages, wrappers, and idempotence"
)]
#[test]
fn blocking_an_account_prunes_its_statuses_and_wrappers_from_timelines_and_pages() {
    use nodus_state::Timeline;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
    sdk.dispatch(Command::AccountsUpserted {
        accounts: vec![account("blocked"), account("friend")],
    });

    let blocked_post = status_by("blocked-post", "blocked");
    let blocked_own_boost = boosted_status("blocked-boost-own", "blocked", "friend-orig", "friend");
    let boost_wrapper = boosted_status(
        "boost-of-blocked",
        "friend",
        "blocked-boost-target",
        "blocked",
    );
    let quote_wrapper = quoted_status(
        "quote-of-blocked",
        "friend",
        "blocked-quote-target",
        "blocked",
    );
    let nested_inner = quoted_status("nested-quote", "friend", "blocked-nested-target", "blocked");
    let mut nested_boost = status_by("nested-boost", "other-friend");
    nested_boost.reblog = Some(Box::new(nested_inner));
    let keep_friend = status_by("keep-friend", "friend");
    let keep_boost = boosted_status("keep-boost", "other-friend", "keep-friend", "friend");
    let keep_quote = quoted_status("keep-quote", "other-friend", "keep-friend", "friend");

    let home = vec![
        blocked_post.clone(),
        blocked_own_boost.clone(),
        boost_wrapper.clone(),
        quote_wrapper.clone(),
        nested_boost.clone(),
        keep_friend.clone(),
        keep_boost.clone(),
    ];
    sdk.adopt_page(Timeline::Home, None, home, Some("home-cursor".to_owned()));
    sdk.adopt_page(
        Timeline::Local,
        None,
        vec![blocked_post.clone(), keep_friend.clone()],
        None,
    );
    sdk.adopt_page(
        Timeline::Account("blocked".to_owned()),
        None,
        vec![blocked_post.clone(), blocked_own_boost.clone()],
        None,
    );
    sdk.adopt_page(
        Timeline::Account("friend".to_owned()),
        None,
        vec![boost_wrapper.clone(), keep_friend.clone()],
        None,
    );
    sdk.adopt_page(
        Timeline::List("list-1".to_owned()),
        None,
        vec![quote_wrapper.clone(), keep_quote.clone()],
        None,
    );

    sdk.adopt_items(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![
            blocked_post.clone(),
            boost_wrapper.clone(),
            keep_friend.clone(),
            keep_boost.clone(),
        ]),
        Some("bookmark-cursor".to_owned()),
    );
    let mut note_blocked = note("n-blocked");
    note_blocked.status = Some(blocked_post.clone());
    let mut note_wrapper = note("n-wrapper");
    note_wrapper.status = Some(boost_wrapper.clone());
    let mut note_keep = note("n-keep");
    note_keep.status = Some(keep_friend.clone());
    sdk.adopt_items(
        PageKind::Notifications,
        PageItems::Notifications(vec![
            note("n-follow"),
            note_blocked,
            note_wrapper,
            note_keep,
        ]),
        None,
    );
    sdk.adopt_items(
        PageKind::Conversations,
        PageItems::Conversations(vec![
            Conversation {
                id: "conv-blocked".to_owned(),
                unread: true,
                accounts: vec![account("friend")],
                last_status: Some(quote_wrapper.clone()),
            },
            Conversation {
                id: "conv-keep".to_owned(),
                unread: false,
                accounts: vec![account("friend")],
                last_status: Some(keep_friend.clone()),
            },
        ]),
        None,
    );
    sdk.adopt_items(
        PageKind::Search("blocked".to_owned()),
        PageItems::Search(Box::new(SearchResults {
            accounts: vec![account("blocked")],
            statuses: vec![
                blocked_post.clone(),
                boost_wrapper.clone(),
                keep_friend.clone(),
            ],
            hashtags: Vec::new(),
        })),
        None,
    );
    sdk.adopt_items(
        PageKind::Followers("friend".to_owned()),
        PageItems::Accounts(vec![account("blocked")]),
        None,
    );

    let status_bumps = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let sink = std::rc::Rc::clone(&status_bumps);
    let _status_sub = sdk
        .state()
        .statuses
        .subscribe(move || sink.set(sink.get() + 1));
    let timeline_bumps = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let sink = std::rc::Rc::clone(&timeline_bumps);
    let _timeline_sub = sdk
        .state()
        .timelines
        .subscribe(move || sink.set(sink.get() + 1));
    let page_bumps = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let sink = std::rc::Rc::clone(&page_bumps);
    let _page_sub = sdk
        .state()
        .pages
        .subscribe(move || sink.set(sink.get() + 1));

    sdk.dispatch(Command::AccountStatusesRemoved {
        account_id: "blocked".to_owned(),
    });

    assert!(status_bumps.get() > 0);
    assert!(timeline_bumps.get() > 0);
    assert!(page_bumps.get() > 0);

    for removed in [
        "blocked-post",
        "blocked-boost-own",
        "blocked-boost-target",
        "blocked-quote-target",
        "blocked-nested-target",
        "boost-of-blocked",
        "quote-of-blocked",
        "nested-boost",
        "nested-quote",
    ] {
        assert!(
            sdk.read_status(removed).is_none(),
            "{removed} must leave the entity store"
        );
    }
    for kept in ["keep-friend", "keep-boost", "keep-quote"] {
        assert!(
            sdk.read_status(kept).is_some(),
            "{kept} must stay in the entity store"
        );
    }
    assert!(
        sdk.read_account("blocked").is_some(),
        "the account entity stays so the profile can still be viewed and unblocked"
    );

    let (home_after, home_cursor) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        home_after
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep-friend", "keep-boost"]
    );
    assert_eq!(home_cursor.as_deref(), Some("home-cursor"));
    let (local_after, _) = sdk.read_timeline(&TimelineRequest::Local);
    assert_eq!(
        local_after
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep-friend"]
    );
    let (blocked_profile, _) = sdk.read_timeline(&TimelineRequest::Account("blocked"));
    assert_eq!(
        blocked_profile,
        Vec::new(),
        "blocked profile posts leave the timeline"
    );
    let (friend_profile, _) = sdk.read_timeline(&TimelineRequest::Account("friend"));
    assert_eq!(
        friend_profile
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep-friend"]
    );
    let (list_after, _) = sdk.read_timeline(&TimelineRequest::List("list-1"));
    assert_eq!(
        list_after
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep-quote"]
    );

    sdk.state().timelines.with(|timelines| {
        sdk.state().statuses.with(|statuses| {
            for page in timelines.values() {
                for id in &page.status_ids {
                    assert!(
                        statuses.contains_key(id),
                        "timeline id {id} must not be left dangling"
                    );
                }
            }
        });
    });

    let bookmarks = sdk
        .page(&PageKind::Bookmarks)
        .expect("bookmarks page stays");
    assert_eq!(bookmarks.cursor.as_deref(), Some("bookmark-cursor"));
    if let PageItems::Statuses(items) = bookmarks.items {
        assert_eq!(
            items
                .iter()
                .map(|status| status.id.as_str())
                .collect::<Vec<_>>(),
            vec!["keep-friend", "keep-boost"]
        );
    } else {
        panic!("expected statuses page");
    }
    let notifications = sdk
        .page(&PageKind::Notifications)
        .expect("notifications page stays");
    if let PageItems::Notifications(items) = notifications.items {
        assert_eq!(
            items
                .iter()
                .map(|note| note.id.as_str())
                .collect::<Vec<_>>(),
            vec!["n-follow", "n-keep"]
        );
    } else {
        panic!("expected notifications page");
    }
    let conversations = sdk
        .page(&PageKind::Conversations)
        .expect("conversations page stays");
    if let PageItems::Conversations(items) = conversations.items {
        assert_eq!(items.len(), 2);
        assert!(items[0].last_status.is_none());
        assert_eq!(
            items[1]
                .last_status
                .as_ref()
                .map(|status| status.id.as_str()),
            Some("keep-friend")
        );
    } else {
        panic!("expected conversations page");
    }
    let search = sdk
        .page(&PageKind::Search("blocked".to_owned()))
        .expect("search page stays");
    if let PageItems::Search(results) = search.items {
        assert_eq!(
            results
                .statuses
                .iter()
                .map(|status| status.id.as_str())
                .collect::<Vec<_>>(),
            vec!["keep-friend"]
        );
    } else {
        panic!("expected search page");
    }
    assert!(
        sdk.page(&PageKind::Followers("friend".to_owned()))
            .is_some(),
        "unrelated page keys stay"
    );

    let timelines_before = sdk.state().timelines.get();
    let pages_before = sdk.state().pages.get();
    let statuses_before = sdk.state().statuses.get();
    sdk.dispatch(Command::AccountStatusesRemoved {
        account_id: "blocked".to_owned(),
    });
    assert_eq!(sdk.state().timelines.get(), timelines_before);
    assert_eq!(sdk.state().pages.get(), pages_before);
    assert_eq!(sdk.state().statuses.get(), statuses_before);
}

/// A cleaned home timeline is what gets persisted, so a reload cannot restore the boost.
#[test]
fn blocking_an_account_rewrites_the_persisted_home_cache_without_its_boost() {
    let cache = SharedCache(std::rc::Rc::new(MemoryPersistence::new()));
    let first_sdk = Sdk::new(
        Pages::of_statuses(vec![vec![
            boosted_status("boost-blocked", "friend", "blocked-post", "blocked"),
            status("keep"),
        ]]),
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(signed_in_session());
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("initial cache");

    first_sdk.dispatch(Command::AccountStatusesRemoved {
        account_id: "blocked".to_owned(),
    });
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("rewrites clean cache");

    let second_sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
    second_sdk.adopt_session(signed_in_session());
    block_on(second_sdk.restore_home_timeline("remote.test"));

    let (restored, _) = second_sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        restored
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep"],
        "the restored home timeline must not bring the boost wrapper back"
    );
    assert!(second_sdk.read_status("boost-blocked").is_none());
    assert!(second_sdk.read_status("blocked-post").is_none());
}

/// Late page/stream upserts cannot bring a blocked account's posts or wrappers back until unblocked.
#[test]
fn blocked_account_suppresses_late_upserts_and_stream_updates_until_restored() {
    use nodus_client_core::StreamEvent;
    use nodus_state::Timeline;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
    let blocked_post = status_by("blocked-post", "blocked");
    let blocked_own_boost = boosted_status("blocked-boost-own", "blocked", "friend-orig", "friend");
    let boost_wrapper = boosted_status(
        "boost-of-blocked",
        "friend",
        "blocked-boost-target",
        "blocked",
    );
    let quote_wrapper = quoted_status(
        "quote-of-blocked",
        "friend",
        "blocked-quote-target",
        "blocked",
    );
    let keep = status_by("keep", "friend");

    sdk.dispatch(Command::AccountStatusesRemoved {
        account_id: "blocked".to_owned(),
    });
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![
            blocked_post.clone(),
            blocked_own_boost.clone(),
            boost_wrapper.clone(),
            quote_wrapper.clone(),
            keep.clone(),
        ],
    });

    for dropped in [
        "blocked-post",
        "blocked-boost-own",
        "boost-of-blocked",
        "quote-of-blocked",
    ] {
        assert!(
            sdk.read_status(dropped).is_none(),
            "{dropped} must not reappear from an upsert"
        );
    }
    assert!(sdk.read_status("keep").is_some());

    assert!(!sdk.apply(&StreamEvent::Update(Box::new(blocked_post.clone()))));
    assert!(!sdk.apply(&StreamEvent::Update(Box::new(boost_wrapper.clone()))));
    assert!(sdk.apply(&StreamEvent::Update(Box::new(keep.clone()))));
    assert!(sdk.read_status("blocked-post").is_none());
    assert!(sdk.read_status("boost-of-blocked").is_none());

    let mut blocked_note = note("blocked-note");
    blocked_note.status = Some(blocked_post.clone());
    assert!(!sdk.apply(&StreamEvent::Notification(Box::new(blocked_note))));

    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![blocked_post.clone(), boost_wrapper.clone(), keep.clone()],
        None,
    );
    let (home, _) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        home.iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["keep"],
        "late pages drop blocked statuses and wrappers"
    );
    sdk.adopt_items(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![blocked_post.clone(), keep.clone()]),
        None,
    );
    let bookmarks = sdk.page(&PageKind::Bookmarks).expect("bookmarks page");
    if let PageItems::Statuses(items) = bookmarks.items {
        assert_eq!(
            items
                .iter()
                .map(|status| status.id.as_str())
                .collect::<Vec<_>>(),
            vec!["keep"],
            "late status pages drop blocked entries"
        );
    } else {
        panic!("expected bookmarks statuses");
    }

    sdk.dispatch(Command::AccountStatusesRestored {
        account_id: "blocked".to_owned(),
    });
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![blocked_post, boost_wrapper],
    });
    assert!(sdk.read_status("blocked-post").is_some());
    assert!(sdk.read_status("boost-of-blocked").is_some());
}

#[test]
fn blocked_account_suppression_clears_on_sign_out() {
    let sdk = sdk_with();
    let blocked_post = status_by("blocked-post", "blocked");
    sdk.dispatch(Command::AccountStatusesRemoved {
        account_id: "blocked".to_owned(),
    });
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![blocked_post.clone()],
    });
    assert!(sdk.read_status("blocked-post").is_none());

    sdk.dispatch(Command::SignedOut);
    sdk.dispatch(Command::StatusesUpserted {
        statuses: vec![blocked_post],
    });
    assert!(
        sdk.read_status("blocked-post").is_some(),
        "sign-out ends the session-scoped block suppression"
    );
}

/// A live notification must be visible even while the held page is still within its TTL.
#[test]
fn a_live_notification_prepends_to_a_fresh_notifications_page() {
    use nodus_client_core::StreamEvent;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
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

#[test]
fn signing_out_clears_all_private_state() {
    use nodus_protocol::Capabilities;
    use nodus_state::page::{PageItems, PageKind};
    use nodus_state::{Session, StreamState, Timeline};

    let sdk = sdk_with();
    sdk.adopt_session(Session {
        host: "remote.test".to_owned(),
        account_id: "self-1".to_owned(),
        acct: "someone@remote.test".to_owned(),
        scopes: vec!["read".to_owned(), "write".to_owned()],
    });
    sdk.dispatch(Command::CapabilitiesLoaded(Capabilities::from_parts(
        "0.2.0",
        &["batch".to_owned(), "pages".to_owned()],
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

    block_on(sdk.sign_out()).expect("sign out succeeds");

    let state = sdk.state();
    assert_eq!(state.capabilities.get(), Capabilities::mastodon());
    assert!(state.session.get().is_none());
    assert_eq!(state.stream.get(), StreamState::Disconnected);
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

fn status_by(id: &str, author: &str) -> Status {
    let mut status = status(id);
    status.account = account(author);
    status
}

fn quoted_status(id: &str, quoter: &str, quoted_id: &str, author: &str) -> Status {
    let mut inner = status(quoted_id);
    inner.account = account(author);
    let mut outer = status(id);
    outer.account = account(quoter);
    outer.quote = Some(Box::new(inner));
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

#[test]
fn timeline_request_list_fetches_list_timeline_and_upserts_reblog_accounts() {
    let instance = RichInstance {
        list_statuses: vec![boosted_status("boost-1", "booster-1", "orig-1", "author-1")],
        ..RichInstance::default()
    };
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

    block_on(sdk.load_list_page("list-7", None, 20)).expect("list page succeeds");

    assert!(sdk.read_account("booster-2").is_some());
    assert!(sdk.read_account("author-2").is_some());
    assert!(sdk.read_status("boost-2").is_some());
}

#[test]
fn status_removed_prunes_non_timeline_pages() {
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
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
fn apply_handles_reblog_accounts_conversations_and_filters_changed() {
    use nodus_client_core::StreamEvent;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();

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

    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));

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
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(signed_in_session());
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    // Second session (reload within TTL) restores from persistence and runs ensure_timeline.
    let second_instance = Pages::of(vec![vec!["9"]]);
    let second_sdk = Sdk::new(second_instance, cache, FixedClock::at(5_000));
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
fn restore_home_timeline_keeps_a_fresh_adopted_home_page_and_its_avatars() {
    use nodus_state::Timeline;

    let cache = SharedCache(std::rc::Rc::new(MemoryPersistence::new()));

    let first_sdk = Sdk::new(
        Pages::of_statuses(vec![vec![
            status_with_avatar("1", "account-1", "/media/default-avatar.png"),
            status_with_avatar("cached-only", "account-cached", "/media/default-avatar.png"),
        ]]),
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(signed_in_session());
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    let fresh = status_with_avatar("1", "account-1", "https://remote.test/media/avatar-1.png");
    let second_sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
    second_sdk.adopt_session(signed_in_session());
    second_sdk.adopt_page(Timeline::Home, None, vec![fresh], None);

    block_on(second_sdk.restore_home_timeline("remote.test"));

    let (restored, cursor) = second_sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        restored
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1"],
        "the adopted home page stays on screen after restore"
    );
    assert_eq!(
        cursor, None,
        "the cached page cursor must not replace the adopted page"
    );
    assert_eq!(
        second_sdk
            .read_account("account-1")
            .map(|account| account.avatar),
        Some("https://remote.test/media/avatar-1.png".to_owned()),
        "stale cached statuses must not overwrite the fresher avatar"
    );
    assert!(
        second_sdk.read_status("cached-only").is_none(),
        "stale cached statuses are not merged into a fresh home page"
    );
}

#[test]
fn restore_home_timeline_merges_cached_statuses_without_replacing_a_fresher_avatar() {
    let cache = SharedCache(std::rc::Rc::new(MemoryPersistence::new()));

    let first_sdk = Sdk::new(
        Pages::of_statuses(vec![vec![status_with_avatar(
            "1",
            "account-1",
            "/media/default-avatar.png",
        )]]),
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(signed_in_session());
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    let second_sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
    second_sdk.adopt_session(signed_in_session());
    let fresh_account = Account {
        id: "account-1".to_owned(),
        acct: "account-1@remote.test".to_owned(),
        avatar: "https://remote.test/media/avatar-1.png".to_owned(),
        ..status_with_avatar("1", "account-1", "/media/default-avatar.png").account
    };
    second_sdk.dispatch(Command::AccountsUpserted {
        accounts: vec![fresh_account],
    });

    block_on(second_sdk.restore_home_timeline("remote.test"));

    let (restored, _) = second_sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        restored
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["1"],
        "a cold home timeline still restores from cache"
    );
    assert_eq!(
        second_sdk
            .read_account("account-1")
            .map(|account| account.avatar),
        Some("https://remote.test/media/avatar-1.png".to_owned()),
        "merging cached statuses must keep the fresher held account avatar"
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
fn drive_does_not_run_when_signed_out() {
    let sdk = Sdk::new(
        Pages::of(vec![vec!["1"]]),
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
fn drive_and_next_wake_respect_exponential_retry_backoff_on_outage() {
    use crate::scheduler::RETRY_BASE;
    use std::time::Duration;

    let sdk = Sdk::new(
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

#[test]
fn signing_in_as_another_account_clears_previous_account_state() {
    use nodus_protocol::Capabilities;
    use nodus_state::page::{PageItems, PageKind};
    use nodus_state::{StreamState, Timeline};

    let sdk = sdk_with();
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-a")));
    sdk.dispatch(Command::CapabilitiesLoaded(Capabilities::from_parts(
        "0.2.0",
        &["batch".to_owned(), "pages".to_owned()],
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
    // Switch accounts on the same host without an intermediate sign-out.
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-b")));

    let state = sdk.state();
    assert_eq!(
        state.session.get().map(|session| session.account_id),
        Some("acct-b".to_owned())
    );
    assert_eq!(state.capabilities.get(), Capabilities::mastodon());
    assert_eq!(state.stream.get(), StreamState::Disconnected);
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

    let sdk = sdk_with();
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
        cache.clone(),
        FixedClock::at(1_000),
    );
    first_sdk.adopt_session(session_on("remote.test", "acct-a"));
    block_on(first_sdk.load_timeline(TimelineRequest::Home, None, 20)).expect("initial load");
    block_on(first_sdk.cache_home_timeline("remote.test")).expect("cache home timeline");

    let second_sdk = Sdk::new(
        Pages::of(vec![vec!["9"]]),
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

    let third_sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        nodus_state::PaginationState::Idle,
        "sign-out resets the loading paginator"
    );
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
fn sign_out_mid_capabilities_load_discards_capabilities() {
    let instance = Pages::of(Vec::new());
    let slot: GateSlot<Result<Option<Meta>, Unavailable>> = pending_slot();
    instance.meta_gates.borrow_mut().push_back(slot.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.load_capabilities());
    poll_pending(loading.as_mut());
    block_on(sdk.sign_out()).expect("sign out succeeds");
    *slot.borrow_mut() = Some(Ok(Some(Meta {
        api: "v1".to_owned(),
        contract: nodus_shared::CONTRACT_VERSION.to_owned(),
        min_contract: nodus_shared::CONTRACT_VERSION.to_owned(),
        features: vec!["batch".to_owned()],
    })));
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
fn status_upsert_indexes_nested_quote_and_reblog_and_their_authors() {
    let sdk = Sdk::new(
        UnavailableBackend,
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
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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

#[test]
fn pending_backfill_page_does_not_hit_end_and_keeps_its_cursor() {
    use nodus_state::PaginationState;
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let first: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let second: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(first.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(second.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    // First page settles with a continuation cursor.
    let mut initial = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 10, 0));
    poll_pending(initial.as_mut());
    *first.borrow_mut() = Some(Ok(
        Page::new(vec![note("n1")]).with_next(Some("cursor-1".to_owned()))
    ));
    assert!(poll_ready(initial.as_mut()).expect("first page resolves"));
    assert_eq!(
        sdk.page(&PageKind::Notifications)
            .and_then(|entry| entry.cursor),
        Some("cursor-1".to_owned())
    );

    // The continuation answers pending with no next link: not HitEnd, cursor retained.
    let mut more =
        core::pin::pin!(sdk.ensure_page(PageKind::Notifications, Some("cursor-1"), 10, 0));
    poll_pending(more.as_mut());
    *second.borrow_mut() = Some(Ok(Page::new(Vec::new())
        .with_next(None)
        .with_backfill_pending(true)));
    assert!(poll_ready(more.as_mut()).expect("pending continuation resolves"));
    assert_ne!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::HitEnd,
        "pending backfill must not permanently end pagination"
    );
    assert_eq!(
        sdk.page(&PageKind::Notifications)
            .and_then(|entry| entry.cursor),
        Some("cursor-1".to_owned()),
        "the resume cursor survives a pending empty continuation"
    );
}

fn rich_status(id: &str, account_id: &str, avatar: &str, content: &str) -> Status {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": content,
        "visibility": "public",
        "favourites_count": 4,
        "account": {
            "id": account_id,
            "acct": format!("{account_id}@remote.test"),
            "display_name": "Alice",
            "avatar": avatar
        }
    }))
    .expect("a status the model accepts")
}

#[test]
fn live_status_upsert_keeps_richer_held_fields_and_syncs_the_author() {
    let sdk = sdk_with();
    sdk.apply_statuses(vec![rich_status(
        "s1",
        "account-1",
        "https://remote.test/media/alice.png",
        "<p>rich body</p>",
    )]);

    let sparse: Status = serde_json::from_value(serde_json::json!({
        "id": "s1",
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p></p>",
        "visibility": "public",
        "account": {
            "id": "account-1",
            "acct": "account-1@remote.test",
            "display_name": "",
            "avatar": "/media/default-avatar.png"
        }
    }))
    .expect("sparse status");
    sdk.apply_statuses(vec![sparse]);

    let held = sdk.read_status("s1").expect("status stays readable");
    assert_eq!(held.content, "<p>rich body</p>");
    assert_eq!(held.account.avatar, "https://remote.test/media/alice.png");
    assert_eq!(held.account.display_name, "Alice");
    assert_eq!(
        sdk.read_account("account-1").map(|account| account.avatar),
        Some("https://remote.test/media/alice.png".to_owned())
    );
}

#[test]
fn an_older_timestamped_source_does_not_overwrite_newer_entities_or_pages() {
    use nodus_state::Timeline;

    let sdk = sdk_with();
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![rich_status(
            "s1",
            "account-1",
            "https://remote.test/media/fresh.png",
            "<p>fresh</p>",
        )],
        Some("c-fresh".to_owned()),
        5_000,
        false,
    );

    let older = rich_status(
        "s1",
        "account-1",
        "https://remote.test/media/older.png",
        "<p>older</p>",
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![older],
        Some("c-old".to_owned()),
        1_000,
        false,
    );

    let held = sdk.read_status("s1").expect("status");
    assert_eq!(held.content, "<p>fresh</p>");
    assert_eq!(held.account.avatar, "https://remote.test/media/fresh.png");
    let (statuses, cursor) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(statuses.len(), 1);
    assert_eq!(
        cursor.as_deref(),
        Some("c-fresh"),
        "a head refresh preserves the held older-page cursor"
    );

    sdk.apply_statuses(vec![rich_status(
        "s1",
        "account-1",
        "https://remote.test/media/newest.png",
        "<p>newest</p>",
    )]);
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![rich_status(
            "s1",
            "account-1",
            "https://remote.test/media/newest.png",
            "<p>newest</p>",
        )],
        Some("c-newest".to_owned()),
        6_000,
        false,
    );
    let updated = sdk.read_status("s1").expect("status");
    assert_eq!(updated.content, "<p>newest</p>");
    assert_eq!(
        sdk.read_timeline(&TimelineRequest::Home).1.as_deref(),
        Some("c-fresh"),
        "merging a newer head keeps the cursor the deeper history ended on"
    );
}

#[test]
fn applying_an_older_page_only_fills_missing_entities() {
    use nodus_state::Timeline;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
    sdk.apply_page(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![rich_status(
            "fresh",
            "account-1",
            "https://remote.test/media/fresh.png",
            "<p>fresh</p>",
        )]),
        None,
        false,
        5_000,
    );

    sdk.apply_page(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![
            rich_status(
                "fresh",
                "account-1",
                "https://remote.test/media/older.png",
                "<p>older</p>",
            ),
            rich_status(
                "cached-only",
                "account-2",
                "https://remote.test/media/cached.png",
                "<p>cached</p>",
            ),
        ]),
        Some("cursor-old".to_owned()),
        false,
        1_000,
    );

    let page = sdk.page(&PageKind::Bookmarks).expect("bookmarks page");
    assert_eq!(
        page.cursor, None,
        "older cursor must not replace the newer page"
    );
    if let PageItems::Statuses(items) = page.items {
        assert_eq!(
            items.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["fresh"]
        );
    } else {
        panic!("expected statuses page");
    }
    let fresh = sdk.read_status("fresh").expect("fresh status");
    assert_eq!(fresh.content, "<p>fresh</p>");
    assert_eq!(fresh.account.avatar, "https://remote.test/media/fresh.png");
    assert!(
        sdk.read_status("cached-only").is_some(),
        "older page still fills missing entities"
    );
    let _ = Timeline::Home;
}

#[test]
fn page_loaded_absorbs_embedded_entities_directly() {
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
    let results = SearchResults {
        accounts: vec![account("search-account")],
        statuses: vec![boosted_status(
            "search-status",
            "search-booster",
            "search-orig",
            "search-author",
        )],
        hashtags: Vec::new(),
    };
    sdk.dispatch(Command::PageLoaded {
        kind: PageKind::Search("query".to_owned()),
        items: PageItems::Search(Box::new(results)),
        cursor: None,
        append: false,
        fetched_at: 1_000,
    });

    assert!(sdk.read_account("search-account").is_some());
    assert!(sdk.read_account("search-booster").is_some());
    assert!(sdk.read_account("search-author").is_some());
    assert!(sdk.read_status("search-status").is_some());
}

#[test]
fn cached_status_restore_preserves_richer_existing_status_content() {
    use nodus_persist::{CacheKey, Persistence};
    use nodus_state::{Timeline, TimelinePage};

    let cache = MemoryPersistence::new();
    let cached_status = rich_status(
        "s1",
        "account-1",
        "https://remote.test/media/cached.png",
        "<p>cached body</p>",
    );
    let cached_page = TimelinePage {
        status_ids: vec!["s1".to_owned()],
        max_id: None,
        gaps: Vec::new(),
        fetched_at: Some(1_000),
    };
    block_on(cache.store(
        &CacheKey::Statuses {
            host: "remote.test".to_owned(),
            account_id: "self-1".to_owned(),
        },
        serde_json::to_vec(&[cached_status]).expect("serialize statuses"),
    ))
    .expect("store statuses");
    block_on(cache.store(
        &CacheKey::Timeline {
            host: "remote.test".to_owned(),
            account_id: "self-1".to_owned(),
            which: Timeline::Home,
            tag: None,
        },
        serde_json::to_vec(&cached_page).expect("serialize page"),
    ))
    .expect("store page");

    let sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
    sdk.adopt_session(signed_in_session());
    sdk.apply_statuses(vec![rich_status(
        "s1",
        "account-1",
        "https://remote.test/media/live.png",
        "<p>live body</p>",
    )]);
    block_on(sdk.restore_home_timeline("remote.test"));

    let status = sdk.read_status("s1").expect("restored status");
    assert_eq!(status.content, "<p>live body</p>");
    assert_eq!(status.account.avatar, "https://remote.test/media/live.png");
    assert_eq!(
        sdk.read_timeline(&TimelineRequest::Home).0.len(),
        1,
        "the cached home page still restores its ids"
    );
}

#[test]
fn fill_timeline_gap_splices_a_head_gap_without_moving_it_to_the_front() {
    use nodus_state::Timeline;

    let sdk = Sdk::new(
        Pages::of(vec![vec!["28", "20"]]),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("20"), status("19")],
        Some("19".to_owned()),
        1_000,
        false,
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("30"), status("29")],
        Some("29".to_owned()),
        2_000,
        false,
    );
    let gap_id = sdk
        .state()
        .timelines
        .with(|timelines| {
            timelines
                .get(&(Timeline::Home, None))
                .and_then(|page| page.gaps.first().map(|gap| gap.id))
        })
        .expect("disjoint head records a gap");

    assert!(
        block_on(sdk.fill_timeline_gap(TimelineRequest::Home, gap_id, 20))
            .expect("gap fetch succeeds")
    );
    let (statuses, cursor) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["30", "29", "28", "20", "19"]
    );
    assert_eq!(
        cursor.as_deref(),
        Some("19"),
        "older cursor stays untouched"
    );
    assert!(
        sdk.state().timelines.with(|timelines| {
            timelines
                .get(&(Timeline::Home, None))
                .is_some_and(|page| page.gaps.is_empty())
        }),
        "overlap with the older chunk closes the gap"
    );
}

#[test]
fn fill_timeline_gap_handles_middle_and_multiple_gaps_with_continuation() {
    use nodus_state::Timeline;

    let sdk = Sdk::new(
        Pages::of(vec![vec!["18"], vec!["17", "10"]]),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("10"), status("9")],
        Some("9".to_owned()),
        1_000,
        false,
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("20"), status("19")],
        Some("19".to_owned()),
        2_000,
        false,
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("30"), status("29")],
        Some("29".to_owned()),
        3_000,
        false,
    );
    let gaps = sdk.state().timelines.with(|timelines| {
        timelines
            .get(&(Timeline::Home, None))
            .map(|page| page.gaps.clone())
            .unwrap_or_default()
    });
    assert_eq!(gaps.len(), 2);
    let middle = gaps
        .iter()
        .find(|gap| gap.max_id == "19")
        .expect("middle gap cursor");

    assert!(
        block_on(sdk.fill_timeline_gap(TimelineRequest::Home, middle.id, 20))
            .expect("middle gap fetch succeeds")
    );
    let after_first = sdk.read_timeline(&TimelineRequest::Home).0;
    assert_eq!(
        after_first
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["30", "29", "20", "19", "18", "10", "9"]
    );
    let continuation = sdk
        .state()
        .timelines
        .with(|timelines| {
            timelines
                .get(&(Timeline::Home, None))
                .and_then(|page| page.gaps.iter().find(|gap| gap.max_id == "18").cloned())
        })
        .expect("continuation gap stays inside the middle window");
    assert_eq!(continuation.after.as_deref(), Some("18"));

    assert!(
        block_on(sdk.fill_timeline_gap(TimelineRequest::Home, continuation.id, 20))
            .expect("continuation fetch succeeds")
    );
    let after_second = sdk.read_timeline(&TimelineRequest::Home).0;
    assert_eq!(
        after_second
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["30", "29", "20", "19", "18", "17", "10", "9"]
    );
    assert_eq!(
        sdk.state().timelines.with(|timelines| timelines
            .get(&(Timeline::Home, None))
            .map(|page| page.gaps.len())),
        Some(1),
        "closing the middle gap leaves the head gap untouched"
    );
}

#[test]
fn stale_continuation_resets_its_loading_paginator_to_idle() {
    use nodus_state::PaginationState;
    use nodus_state::page::{PageItems, PageKind};

    let mut instance = RichInstance::default();
    let page_two_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let refresh_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(page_two_slot.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(refresh_slot.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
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
    assert!(poll_ready(refresh.as_mut()).expect("refresh resolves"));

    *page_two_slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("old-2")]).with_next(Some("cursor-2".to_owned()))
    ));
    assert!(!poll_ready(page_two.as_mut()).expect("continuation resolves"));

    // The refresh left the paginator Idle; the stale continuation must not latch LoadingMore.
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::Idle
    );
}

#[test]
fn account_switch_keeps_new_session_in_flight_markers_until_their_own_guard_drops() {
    use nodus_state::TimelineRequest;
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let old_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let new_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let duplicate_slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(old_slot.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(new_slot.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(duplicate_slot.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut old_request = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 20, 0));
    poll_pending(old_request.as_mut());

    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-b")));
    let mut new_request = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 20, 0));
    poll_pending(new_request.as_mut());

    *old_slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("old")]).with_next(Some("old-2".to_owned()))
    ));
    assert!(!poll_ready(old_request.as_mut()).expect("old request resolves"));
    assert_eq!(
        sdk.in_flight_pages.borrow().len(),
        1,
        "the old session's guard must not remove the new session's in-flight key"
    );

    // While the new request is still pending, a duplicate is deduplicated rather than
    // inserting a second copy of the same (epoch, kind, cursor) key.
    assert!(
        !block_on(sdk.ensure_page(PageKind::Notifications, None, 20, 0))
            .expect("duplicate is ignored")
    );
    *new_slot.borrow_mut() = Some(Ok(
        Page::new(vec![note("new")]).with_next(Some("new-2".to_owned()))
    ));
    assert!(poll_ready(new_request.as_mut()).expect("new request resolves"));
    assert!(sdk.in_flight_pages.borrow().is_empty());

    // Same compare-and-remove for timeline guards.
    let instance = Pages::of(Vec::new());
    let timeline_old: GateSlot<Result<Page<Status>, Unavailable>> = pending_slot();
    let timeline_new: GateSlot<Result<Page<Status>, Unavailable>> = pending_slot();
    instance
        .timeline_gates
        .borrow_mut()
        .push_back(timeline_old.clone());
    instance
        .timeline_gates
        .borrow_mut()
        .push_back(timeline_new.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));
    let mut old_timeline = core::pin::pin!(sdk.ensure_timeline(TimelineRequest::Home, None, 20, 0));
    poll_pending(old_timeline.as_mut());
    sdk.dispatch(Command::SignedIn(session_on("remote.test", "acct-b")));
    let mut new_timeline = core::pin::pin!(sdk.ensure_timeline(TimelineRequest::Home, None, 20, 0));
    poll_pending(new_timeline.as_mut());

    *timeline_old.borrow_mut() = Some(Ok(
        Page::new(vec![status("old-session")]).with_next(Some("old-2".to_owned()))
    ));
    assert!(
        poll_ready(old_timeline.as_mut())
            .expect("old timeline resolves")
            .is_none()
    );
    assert_eq!(
        sdk.in_flight_timelines.borrow().len(),
        1,
        "the old session's timeline guard must not remove the new key"
    );
    *timeline_new.borrow_mut() = Some(Ok(
        Page::new(vec![status("new-session")]).with_next(Some("new-2".to_owned()))
    ));
    assert!(
        poll_ready(new_timeline.as_mut())
            .expect("new timeline resolves")
            .is_some()
    );
    assert!(sdk.in_flight_timelines.borrow().is_empty());
}

#[test]
fn pending_first_page_backfill_does_not_stick_pagination() {
    use nodus_state::PaginationState;
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let first: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let second: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(first.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(second.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut initial = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 10, 0));
    poll_pending(initial.as_mut());
    *first.borrow_mut() = Some(Ok(Page::new(vec![note("n1")])
        .with_next(None)
        .with_backfill_pending(true)));
    assert!(poll_ready(initial.as_mut()).expect("first page resolves"));
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::Idle
    );
    assert_eq!(
        sdk.page(&PageKind::Notifications)
            .and_then(|entry| entry.cursor),
        Some("n1".to_owned()),
        "a pending first page derives its continuation cursor from its last item"
    );

    let mut next = core::pin::pin!(sdk.paginate_next(PageKind::Notifications, 10));
    poll_pending(next.as_mut());
    *second.borrow_mut() = Some(Ok(Page::new(vec![note("n2")]).with_next(None)));
    assert!(poll_ready(next.as_mut()).expect("next page resolves"));
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::HitEnd
    );
}

#[test]
fn pending_empty_first_page_can_be_retried_by_paginate_next() {
    use nodus_state::PaginationState;
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let first: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    let second: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(first.clone());
    instance
        .notification_gates
        .get_mut()
        .push_back(second.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut initial = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 10, 0));
    poll_pending(initial.as_mut());
    *first.borrow_mut() = Some(Ok(Page::new(Vec::new())
        .with_next(None)
        .with_backfill_pending(true)));
    assert!(poll_ready(initial.as_mut()).expect("empty first page resolves"));
    assert!(sdk.page(&PageKind::Notifications).is_some());

    let mut retry = core::pin::pin!(sdk.paginate_next(PageKind::Notifications, 10));
    poll_pending(retry.as_mut());
    *second.borrow_mut() = Some(Ok(
        Page::new(vec![note("n1")]).with_next(Some("cursor-1".to_owned()))
    ));
    assert!(poll_ready(retry.as_mut()).expect("pending first page retries"));
    assert_eq!(
        sdk.pagination_state(&PageKind::Notifications),
        PaginationState::Idle
    );
    assert_eq!(
        sdk.page(&PageKind::Notifications)
            .and_then(|entry| entry.cursor),
        Some("cursor-1".to_owned())
    );
}

#[test]
fn timeline_append_does_not_roll_back_cursor_on_an_empty_older_page() {
    let instance = Pages::of(vec![vec!["1", "2"], vec![]]);
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    let request = TimelineRequest::Home;
    block_on(sdk.load_timeline(request.clone(), None, 20)).expect("first page");
    block_on(sdk.load_timeline(request.clone(), Some("2"), 20)).expect("empty older page");
    assert_eq!(
        sdk.read_timeline(&request).1.as_deref(),
        Some("2"),
        "an empty continuation must not clear the held cursor"
    );
}

#[test]
fn eviction_and_sign_out_clear_stamps_and_backfill_markers() {
    use nodus_state::CacheLimits;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = Sdk::new(
        RichInstance::default(),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    )
    .with_cache_limits(CacheLimits {
        max_pages: 1,
        max_statuses: 1,
        max_accounts: 1,
    });
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    sdk.apply_cached_statuses(vec![status("s1")], Some(100));
    sdk.apply_cached_statuses(vec![status("s2")], Some(200));
    assert!(sdk.read_status("s1").is_none());
    assert!(
        !sdk.status_stamps.borrow().contains_key("s1"),
        "evicted statuses drop their freshness stamp"
    );
    assert!(sdk.status_stamps.borrow().contains_key("s2"));

    let account_sdk = Sdk::new(
        RichInstance::default(),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    )
    .with_cache_limits(CacheLimits {
        max_pages: 1,
        max_statuses: 1,
        max_accounts: 1,
    });
    account_sdk.adopt_session(session_on("remote.test", "acct-a"));
    account_sdk.apply_cached_accounts(vec![account("a1")], Some(100));
    account_sdk.apply_cached_accounts(vec![account("a2")], Some(200));
    assert!(account_sdk.read_account("a1").is_none());
    assert!(!account_sdk.account_stamps.borrow().contains_key("a1"));
    assert!(account_sdk.account_stamps.borrow().contains_key("a2"));

    sdk.adopt_items(PageKind::Filters, PageItems::Filters(Vec::new()), None);
    sdk.backfill_pending_pages
        .borrow_mut()
        .insert(PageKind::Filters);
    sdk.adopt_items(PageKind::Mutes, PageItems::Accounts(Vec::new()), None);
    assert!(
        !sdk.backfill_pending_pages
            .borrow()
            .contains(&PageKind::Filters),
        "evicting a page clears its pending backfill marker"
    );

    sdk.backfill_pending_pages
        .borrow_mut()
        .insert(PageKind::Blocks);
    block_on(sdk.sign_out()).expect("sign out");
    assert!(sdk.backfill_pending_pages.borrow().is_empty());
}

#[test]
fn pinned_search_and_conversation_content_survives_cache_eviction() {
    use nodus_state::CacheLimits;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = Sdk::new(
        RichInstance::default(),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    )
    .with_cache_limits(CacheLimits {
        max_pages: 8,
        max_statuses: 1,
        max_accounts: 1,
    });
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let search_status = boosted_status(
        "search-wrapper",
        "search-booster",
        "search-orig",
        "search-author",
    );
    let conversation_status = status_by("conv-status", "conv-author");
    sdk.adopt_items(
        PageKind::Search("q".to_owned()),
        PageItems::Search(Box::new(SearchResults {
            accounts: vec![account("conv-author")],
            statuses: vec![search_status],
            hashtags: Vec::new(),
        })),
        None,
    );
    sdk.adopt_items(
        PageKind::Conversations,
        PageItems::Conversations(vec![Conversation {
            id: "conv".to_owned(),
            unread: false,
            accounts: vec![account("conv-author")],
            last_status: Some(conversation_status),
        }]),
        None,
    );
    sdk.apply_statuses(vec![status("unpinned-new")]);

    assert!(sdk.read_status("search-wrapper").is_some());
    assert!(sdk.read_status("search-orig").is_some());
    assert!(sdk.read_status("conv-status").is_some());
    assert!(sdk.read_account("search-booster").is_some());
    assert!(sdk.read_account("search-author").is_some());
    assert!(sdk.read_account("conv-author").is_some());
    assert!(
        sdk.read_status("unpinned-new").is_none(),
        "eviction still bounds an unpinned status"
    );
}

#[test]
fn timeline_capacity_keeps_applied_head_ids_resolving() {
    use nodus_state::CacheLimits;
    use nodus_state::Timeline;

    let sdk = Sdk::new(
        RichInstance::default(),
        MemoryPersistence::new(),
        FixedClock::at(1_000),
    )
    .with_cache_limits(CacheLimits {
        max_pages: 8,
        max_statuses: 2,
        max_accounts: 8,
    });
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("s1"), status("s2")],
        Some("s2".to_owned()),
        1_000,
        false,
    );
    sdk.apply_timeline_page(
        Timeline::Home,
        None,
        vec![status("s3")],
        Some("s3".to_owned()),
        2_000,
        false,
    );
    let (statuses, cursor) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["s3", "s1", "s2"],
        "every stored timeline id must resolve to a status entity"
    );
    assert_eq!(cursor.as_deref(), Some("s2"));
}

#[test]
fn deleting_a_quoted_or_deep_boosted_status_removes_every_wrapper() {
    use nodus_state::Timeline;
    use nodus_state::page::{PageItems, PageKind};

    let sdk = sdk_with();
    let quoted_inner = status_by("quoted-inner", "author-q");
    let quoted_wrapper = quoted_status("quoted-wrapper", "quoter", "quoted-inner", "author-q");

    let deep_inner = status_by("deep-inner", "author-d");
    let mut deep_middle = status_by("deep-middle", "middle-d");
    deep_middle.reblog = Some(Box::new(deep_inner.clone()));
    let mut deep_outer = status_by("deep-outer", "outer-d");
    deep_outer.reblog = Some(Box::new(deep_middle));
    let keep = status("keep");

    sdk.adopt_page(
        Timeline::Home,
        None,
        vec![
            quoted_wrapper.clone(),
            quoted_inner.clone(),
            deep_outer.clone(),
            deep_inner.clone(),
            keep.clone(),
        ],
        None,
    );
    sdk.adopt_items(
        PageKind::Bookmarks,
        PageItems::Statuses(vec![quoted_wrapper, deep_outer, keep.clone()]),
        None,
    );

    let frame = serde_json::json!({"event": "delete", "payload": "quoted-inner"}).to_string();
    assert!(sdk.apply_frame(&frame));
    assert!(sdk.read_status("quoted-wrapper").is_none());
    assert!(sdk.read_status("quoted-inner").is_none());
    assert!(sdk.read_status("deep-outer").is_some());
    if let Some(PageItems::Statuses(items)) =
        sdk.page(&PageKind::Bookmarks).map(|entry| entry.items)
    {
        assert_eq!(
            items.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["deep-outer", "keep"]
        );
    } else {
        panic!("expected bookmarks statuses");
    }

    let frame = serde_json::json!({"event": "delete", "payload": "deep-inner"}).to_string();
    assert!(sdk.apply_frame(&frame));
    assert!(sdk.read_status("deep-outer").is_none());
    assert!(sdk.read_status("deep-inner").is_none());
    let (home, _) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        home.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec!["keep"]
    );
    if let Some(PageItems::Statuses(items)) =
        sdk.page(&PageKind::Bookmarks).map(|entry| entry.items)
    {
        assert_eq!(
            items.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["keep"]
        );
    } else {
        panic!("expected bookmarks statuses");
    }
}

#[test]
fn capability_load_propagates_unauthorized_and_rate_limited_but_falls_back_for_missing_or_offline()
{
    use nodus_protocol::{
        Capabilities, Error, HttpRequest, HttpResponse, Instance, NodusInstance, Transport,
    };

    #[derive(Clone)]
    enum ProbeTransport {
        Status {
            status: u16,
            retry_after_s: Option<u32>,
        },
        Offline,
    }

    impl Transport for ProbeTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> impl core::future::Future<Output = nodus_protocol::Result<HttpResponse>> {
            match self {
                Self::Status {
                    status,
                    retry_after_s,
                } => core::future::ready(Ok(HttpResponse {
                    status: *status,
                    retry_after_s: *retry_after_s,
                    link: None,
                    backfill_pending: false,
                    body: Vec::new(),
                })),
                Self::Offline => core::future::ready(Err(Error::Transport("offline".to_owned()))),
            }
        }
    }

    fn sdk_for(
        transport: ProbeTransport,
    ) -> Sdk<NodusInstance<ProbeTransport>, MemoryPersistence, FixedClock> {
        let instance = Instance::parse("https://nodus.example").expect("instance");
        Sdk::new(
            NodusInstance::with_transport(&instance, "token", transport),
            MemoryPersistence::new(),
            FixedClock::at(1_000),
        )
    }

    let unauthorized = sdk_for(ProbeTransport::Status {
        status: 401,
        retry_after_s: None,
    });
    let result = block_on(unauthorized.load_capabilities_with_fallback(Capabilities::misskey()));
    assert!(
        matches!(
            result,
            Err(crate::error::SdkError::Instance(
                nodus_protocol::Error::Unauthorized
            ))
        ),
        "401 must not be masked as a Mastodon baseline"
    );
    assert_eq!(
        unauthorized.state().capabilities.get(),
        Capabilities::mastodon(),
        "a rejected capability load must not overwrite held capabilities"
    );

    let limited = sdk_for(ProbeTransport::Status {
        status: 429,
        retry_after_s: Some(7),
    });
    let result = block_on(limited.load_capabilities_with_fallback(Capabilities::misskey()));
    assert!(
        matches!(
            result,
            Err(crate::error::SdkError::Instance(
                nodus_protocol::Error::RateLimited { retry_after_s: 7 }
            ))
        ),
        "429 must propagate its retry delay"
    );

    let missing = sdk_for(ProbeTransport::Status {
        status: 404,
        retry_after_s: None,
    });
    assert_eq!(
        block_on(missing.load_capabilities_with_fallback(Capabilities::misskey()))
            .expect("404 falls back"),
        Capabilities::misskey()
    );
    assert_eq!(missing.state().capabilities.get(), Capabilities::misskey());

    let offline = sdk_for(ProbeTransport::Offline);
    assert_eq!(
        block_on(offline.load_capabilities_with_fallback(Capabilities::misskey()))
            .expect("network errors fall back"),
        Capabilities::misskey()
    );
    assert_eq!(offline.state().capabilities.get(), Capabilities::misskey());
}

#[test]
fn live_status_updates_preserve_sparse_viewer_state_but_authoritative_edits_clear_structure() {
    let sdk = sdk_with();
    let rich: Status = serde_json::from_value(serde_json::json!({
        "id": "s-rich",
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p>rich body</p>",
        "visibility": "public",
        "favourites_count": 5,
        "favourited": true,
        "bookmarked": true,
        "viewer_reaction": "🔥",
        "media_attachments": [{"id": "m1", "url": "https://remote.test/m1.png", "type": "image"}],
        "tags": [{"name": "rust", "url": "https://remote.test/tags/rust"}],
        "poll": {"id": "p1", "options": [{"title": "A", "votes_count": 1}]},
        "card": {"url": "https://remote.test/card", "title": "Card"},
        "quote": {
            "id": "s-quote",
            "created_at": "2026-11-07T00:00:00.000Z",
            "content": "<p>quoted</p>",
            "visibility": "public",
            "account": {"id": "quoted-author", "acct": "quoted@remote.test", "display_name": "Quoted"}
        },
        "account": {"id": "author", "acct": "author@remote.test", "display_name": "Author"}
    }))
    .expect("rich status");
    sdk.apply_statuses(vec![rich]);

    let sparse: Status = serde_json::from_value(serde_json::json!({
        "id": "s-rich",
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p></p>",
        "visibility": "public",
        "account": {"id": "author", "acct": "author@remote.test", "display_name": "Author"}
    }))
    .expect("sparse status");
    sdk.apply_statuses(vec![sparse]);
    let held = sdk.read_status("s-rich").expect("status");
    assert!(held.favourited && held.bookmarked);
    assert_eq!(held.favourites_count, 5);
    assert_eq!(held.viewer_reaction.as_deref(), Some("🔥"));
    assert_eq!(held.media_attachments.len(), 1);
    assert_eq!(held.tags.len(), 1);
    assert!(held.poll.is_some());
    assert!(held.card.is_some());
    assert!(held.quote.is_some());

    let edited: Status = serde_json::from_value(serde_json::json!({
        "id": "s-rich",
        "created_at": "2026-11-07T00:00:00.000Z",
        "content": "<p>edited body</p>",
        "visibility": "public",
        "edited_at": "2026-11-07T03:00:00.000Z",
        "account": {"id": "author", "acct": "author@remote.test", "display_name": "Author"}
    }))
    .expect("edited status");
    sdk.apply_statuses(vec![edited]);
    let edited_held = sdk.read_status("s-rich").expect("edited status");
    assert_eq!(edited_held.content, "<p>edited body</p>");
    assert_eq!(edited_held.media_attachments.len(), 0);
    assert_eq!(edited_held.tags.len(), 0);
    assert!(edited_held.poll.is_none());
    assert!(edited_held.card.is_none());
    assert!(edited_held.quote.is_none());
}

#[test]
fn restore_home_timeline_prunes_cached_ids_without_status_entities() {
    use nodus_persist::{CacheKey, Persistence};
    use nodus_state::{Timeline, TimelinePage};

    let cache = MemoryPersistence::new();
    let cached_page = TimelinePage {
        status_ids: vec!["cached".to_owned(), "missing".to_owned()],
        max_id: Some("missing".to_owned()),
        gaps: Vec::new(),
        fetched_at: Some(1_000),
    };
    block_on(
        cache.store(
            &CacheKey::Statuses {
                host: "remote.test".to_owned(),
                account_id: "self-1".to_owned(),
            },
            serde_json::to_vec(&[rich_status(
                "cached",
                "account-cached",
                "https://remote.test/media/cached.png",
                "<p>cached</p>",
            )])
            .expect("serialize statuses"),
        ),
    )
    .expect("store statuses");
    block_on(cache.store(
        &CacheKey::Timeline {
            host: "remote.test".to_owned(),
            account_id: "self-1".to_owned(),
            which: Timeline::Home,
            tag: None,
        },
        serde_json::to_vec(&cached_page).expect("serialize page"),
    ))
    .expect("store page");

    let sdk = Sdk::new(Pages::of(Vec::new()), cache, FixedClock::at(5_000));
    sdk.adopt_session(signed_in_session());
    block_on(sdk.restore_home_timeline("remote.test"));
    let (statuses, _) = sdk.read_timeline(&TimelineRequest::Home);
    assert_eq!(
        statuses
            .iter()
            .map(|status| status.id.as_str())
            .collect::<Vec<_>>(),
        vec!["cached"],
        "cached ids without a status entity cannot leave a hole in the timeline"
    );
}

#[test]
fn page_fetch_error_sets_error_pagination_state_for_retry() {
    use nodus_state::PaginationState;
    use nodus_state::page::PageKind;

    let mut instance = RichInstance::default();
    let slot: GateSlot<Result<Page<Notification>, Unavailable>> = pending_slot();
    instance
        .notification_gates
        .get_mut()
        .push_back(slot.clone());
    let sdk = Sdk::new(instance, MemoryPersistence::new(), FixedClock::at(1_000));
    sdk.adopt_session(session_on("remote.test", "acct-a"));

    let mut loading = core::pin::pin!(sdk.ensure_page(PageKind::Notifications, None, 10, 0));
    poll_pending(loading.as_mut());
    *slot.borrow_mut() = Some(Err(Unavailable));
    assert!(poll_ready(loading.as_mut()).is_err());
    let state = sdk.pagination_state(&PageKind::Notifications);
    assert!(
        matches!(state, PaginationState::Error(_)),
        "a failed page must leave Error, not LoadingFirstPage"
    );
}
