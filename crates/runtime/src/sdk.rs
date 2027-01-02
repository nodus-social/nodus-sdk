//! The SDK itself: one generic state machine over three ports.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use web_time::Instant;

use nodus_client_core::StreamEvent;
use nodus_client_core::actions::{
    AccountActions, Browse, FilterActions, HighlightActions, ScheduleActions, Search as SearchApi,
};
use nodus_client_core::model::{
    Account, Context, FollowListQuery, FollowListView, List, LocalId, Notification, Page,
    PageParams, ProfilePostQuery, ProfilePostsView, Relationship, ScheduledStatus, SearchResults,
    Status,
};
use nodus_client_core::{InstanceApi, StreamKind};
use nodus_persist::{CacheKey, Persistence};
use nodus_protocol::Capabilities;
use nodus_state::merge::{Freshness, merge_account, merge_status};
use nodus_state::page::{PageEntry, PageItems, PageKind, PaginationState};
use nodus_state::{
    AppState, CacheLimits, CacheStats, Command, LruIndex, Session, StreamState, Timeline,
    TimelineKey, TimelinePage, TimelineRequest,
};

use nodus_client_core::model::Conversation;

use crate::clock::Clock;
use crate::driver::Driver;
use crate::error::SdkError;
use crate::reads::Reads;

mod search;

/// Timeline page size for a background refresh.
///
/// Smaller than a manual load: a tick exists to keep the newest page current, and
/// a user scrolling wants the next page on demand rather than a deeper prefetch
/// they may never read.
const TIMELINE_PAGE: u16 = 10;

/// What one background tick did.
///
/// Returned instead of an error because a refresh nobody asked for must not raise
/// a toast: the flags tell the caller what was attempted, and `failed` tells it
/// whether the cycle is one the driver has already backed off from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drive {
    /// One timeline page was requested.
    pub timeline: bool,
    /// The timeline request failed, so the driver recorded a failure.
    pub failed: bool,
}

impl Drive {
    /// Whether the tick did nothing, which is the common case.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        !self.timeline
    }
}

/// Classifies instance errors during capability negotiation.
///
/// A server without `/api/v1/meta` answers 404 or fails at the transport layer, and
/// that is the compatibility floor's cue to use the protocol baseline. Rejected tokens
/// and rate limits are different: masking them as "plain Mastodon" hides auth expiry
/// and retry timing from the caller.
pub trait CapabilityFailure {
    /// Whether this error must propagate instead of falling back to a baseline.
    fn should_propagate(&self) -> bool {
        false
    }
}

impl CapabilityFailure for nodus_client_core::Error {
    fn should_propagate(&self) -> bool {
        match self {
            Self::Unauthorized | Self::RateLimited { .. } => true,
            Self::Status { status, .. } => matches!(status, 401 | 403 | 429),
            Self::Decode(_)
            | Self::Transport(_)
            | Self::Unsupported(_)
            | Self::PreferenceRefused(_)
            | Self::MigrationRefused(_)
            | Self::UnsupportedCapability { .. } => false,
        }
    }
}

impl CapabilityFailure for crate::shell::Unavailable {}

/// Client-side state machine.
///
/// Generic over its three ports so the same logic runs in the browser, in native
/// tests, and in tooling:
///
/// * `I` — the instance ([`InstanceApi`]);
/// * `P` — the cache ([`Persistence`]);
/// * `C` — time ([`Clock`]).
///
/// Every method either performs one I/O step and then dispatches the matching
/// [`Command`], or is [`Sdk::dispatch`] itself. Views cannot reach the ports: they
/// only see [`Sdk::state`].
#[derive(Debug)]
pub struct Sdk<I, P, C> {
    pub(crate) instance: I,
    pub(crate) persistence: P,
    pub(crate) clock: C,
    pub(crate) state: AppState,
    /// Bumped whenever the signed-in account changes, so async work started
    /// under one session cannot land after sign-out or an account switch.
    pub(crate) session_epoch: Cell<u64>,
    cache_limits: CacheLimits,
    page_lru: RefCell<LruIndex<PageKind>>,
    status_lru: RefCell<LruIndex<String>>,
    account_lru: RefCell<LruIndex<String>>,
    /// Freshness stamps for applied statuses, when the source carried one.
    status_stamps: RefCell<HashMap<String, i64>>,
    /// Freshness stamps for applied accounts, when the source carried one.
    account_stamps: RefCell<HashMap<String, i64>>,
    in_flight_pages: RefCell<HashSet<(u64, PageKind, Option<String>)>>,
    in_flight_timelines: RefCell<HashSet<(u64, TimelineKey, Option<String>)>>,
    /// Page kinds whose last server answer said remote backfill is still pending.
    backfill_pending_pages: RefCell<HashSet<PageKind>>,
    /// Accounts blocked in this session; incoming statuses referencing them stay out.
    blocked_accounts: RefCell<HashSet<String>>,
    pub(crate) send_seq: Cell<u64>,
    pub(crate) flushing_send_queue: Cell<bool>,
}

/// Weak handle to a shared [`Sdk`], preventing strong-reference cycles in long-lived
/// browser callbacks (inspired by `matrix-sdk::WeakClient`).
pub struct WeakSdk<I, P, C>(std::rc::Weak<Sdk<I, P, C>>);

impl<I, P, C> Clone for WeakSdk<I, P, C> {
    fn clone(&self) -> Self {
        Self(std::rc::Weak::clone(&self.0))
    }
}

impl<I, P, C> std::fmt::Debug for WeakSdk<I, P, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WeakSdk")
            .field(&self.0.strong_count())
            .finish()
    }
}

impl<I, P, C> WeakSdk<I, P, C> {
    /// Upgrades to a strong [`std::rc::Rc<Sdk>`] if the SDK is still alive.
    #[must_use]
    pub fn upgrade(&self) -> Option<std::rc::Rc<Sdk<I, P, C>>> {
        self.0.upgrade()
    }
}

impl<I, P, C> Sdk<I, P, C> {
    /// Downgrades a shared SDK reference into a [`WeakSdk`].
    #[must_use]
    pub fn downgrade(this: &std::rc::Rc<Self>) -> WeakSdk<I, P, C> {
        WeakSdk(std::rc::Rc::downgrade(this))
    }

    /// Builds an SDK from its ports.
    pub fn new(instance: I, persistence: P, clock: C) -> Self {
        Self {
            instance,
            persistence,
            clock,
            state: AppState::default(),
            session_epoch: Cell::new(0),
            cache_limits: CacheLimits::default(),
            page_lru: RefCell::new(LruIndex::default()),
            status_lru: RefCell::new(LruIndex::default()),
            account_lru: RefCell::new(LruIndex::default()),
            status_stamps: RefCell::new(HashMap::new()),
            account_stamps: RefCell::new(HashMap::new()),
            in_flight_pages: RefCell::new(HashSet::new()),
            in_flight_timelines: RefCell::new(HashSet::new()),
            backfill_pending_pages: RefCell::new(HashSet::new()),
            blocked_accounts: RefCell::new(HashSet::new()),
            send_seq: Cell::new(0),
            flushing_send_queue: Cell::new(false),
        }
    }

    /// Overrides the bounded in-memory LRU cache limits.
    #[must_use]
    pub fn with_cache_limits(mut self, limits: CacheLimits) -> Self {
        self.cache_limits = limits;
        self
    }

    /// Current occupancy of the in-memory SDK caches.
    #[must_use]
    pub fn cache_stats(&self) -> CacheStats {
        CacheStats {
            pages: self.state.pages.with(std::collections::HashMap::len),
            timelines: self.state.timelines.with(std::collections::HashMap::len),
            statuses: self.state.statuses.with(std::collections::HashMap::len),
            accounts: self.state.accounts.with(std::collections::HashMap::len),
        }
    }

    /// Current [`PaginationState`] for one page key.
    #[must_use]
    pub fn pagination_state(&self, kind: &PageKind) -> PaginationState {
        self.state
            .paginators
            .with(|map| map.get(kind).cloned().unwrap_or_default())
    }

    /// The observable state; views subscribe to individual handles.
    #[must_use]
    pub fn state(&self) -> &AppState {
        &self.state
    }
}

impl<I, P, C> Sdk<I, P, C>
where
    P: Persistence,
{
    /// The cache port, for maintenance tasks such as clearing on sign-out.
    #[must_use]
    pub fn persistence(&self) -> &P {
        &self.persistence
    }

    /// Replaces or extends one page. Extending keeps the order a screen already drew.
    ///
    /// An older source (a cache restore or a stale continuation) never replaces a fresher
    /// page already in memory; only a newer fetch can do that.
    fn store_page(
        &self,
        kind: PageKind,
        items: PageItems,
        cursor: Option<String>,
        append: bool,
        fetched_at: i64,
    ) {
        self.page_lru.borrow_mut().touch(kind.clone());
        self.state.pages.update(|pages| {
            let entry = pages.entry(kind).or_default();
            let older = PageEntry {
                items,
                cursor,
                fetched_at: Some(fetched_at),
            };
            if append && entry.items.same_shape(&older.items) {
                entry.append(older);
                return;
            }
            if entry.fetched_at.is_some_and(|held_at| fetched_at < held_at) {
                return;
            }
            *entry = older;
        });
        self.evict_caches();
    }

    /// Applies fresh statuses through the canonical merge pipeline.
    ///
    /// Every status path — timelines, pages, stream events, and seed hydration — funnels
    /// through here so embedded authors, nested boosts/quotes, and duplicate ids share one
    /// non-destructive merge rule.
    pub fn apply_statuses(&self, statuses: Vec<Status>) {
        self.apply_statuses_inner(statuses, Freshness::Live, None);
    }

    /// Applies fresh accounts through the canonical merge pipeline.
    pub fn apply_accounts(&self, accounts: Vec<Account>) {
        self.apply_accounts_inner(accounts, Freshness::Live, None);
    }

    /// Applies statuses from an older or cached source: only missing entities and fields fill in.
    pub fn apply_cached_statuses(&self, statuses: Vec<Status>, fetched_at: Option<i64>) {
        self.apply_statuses_inner(statuses, Freshness::Cache, fetched_at);
    }

    /// Applies accounts from an older or cached source without overwriting richer held data.
    pub fn apply_cached_accounts(&self, accounts: Vec<Account>, fetched_at: Option<i64>) {
        self.apply_accounts_inner(accounts, Freshness::Cache, fetched_at);
    }

    /// Applies one non-timeline page: embedded entities are absorbed first, then the page is
    /// replaced or appended with freshness in mind.
    pub fn apply_page(
        &self,
        kind: PageKind,
        items: PageItems,
        cursor: Option<String>,
        append: bool,
        fetched_at: i64,
    ) {
        self.dispatch(Command::PageLoaded {
            kind,
            items,
            cursor,
            append,
            fetched_at,
        });
    }

    /// Applies one timeline page: statuses merge first, then the timeline page is stored.
    ///
    /// `fetched_at` is the source freshness stamp; an older page never replaces a newer
    /// held timeline, and an append keeps the already-drawn order and drops duplicates.
    ///
    /// A first-page refresh of an already-held timeline uses
    /// [`TimelinePage::merge_head`] so scrolled history and the older-page `max_id` cursor
    /// survive; only a cold (empty) timeline is populated by replacement.
    pub fn apply_timeline_page(
        &self,
        which: Timeline,
        tag: Option<String>,
        statuses: Vec<Status>,
        cursor: Option<String>,
        fetched_at: i64,
        append: bool,
    ) -> TimelinePage {
        let statuses = self.filter_blocked_statuses(statuses);
        let page = TimelinePage {
            status_ids: statuses.iter().map(|status| status.id.clone()).collect(),
            max_id: cursor,
            gaps: Vec::new(),
            fetched_at: Some(fetched_at),
        };
        let held_nonempty = self.state.timelines.with(|timelines| {
            timelines
                .get(&(which.clone(), tag.clone()))
                .is_some_and(|held| !held.status_ids.is_empty())
        });
        self.state.batch(|| {
            // Store the page before applying entities so its ids are pinned while
            // cache eviction runs; otherwise a small cache could evict a status the
            // just-stored timeline still references.
            if append {
                self.dispatch(Command::TimelineLoaded {
                    which,
                    tag,
                    page: page.clone(),
                    append: true,
                });
            } else if held_nonempty {
                self.dispatch(Command::TimelineHeadMerged {
                    which,
                    tag,
                    page: page.clone(),
                });
            } else {
                self.dispatch(Command::TimelineLoaded {
                    which,
                    tag,
                    page: page.clone(),
                    append: false,
                });
            }
            self.apply_statuses_inner(statuses, Freshness::Live, Some(fetched_at));
        });
        page
    }

    fn apply_accounts_inner(
        &self,
        accounts: Vec<Account>,
        freshness: Freshness,
        source_at: Option<i64>,
    ) {
        self.apply_accounts_inner_pinned(accounts, freshness, source_at, None);
    }

    fn apply_accounts_inner_pinned(
        &self,
        accounts: Vec<Account>,
        freshness: Freshness,
        source_at: Option<i64>,
        extra_pinned: Option<&HashSet<String>>,
    ) {
        if accounts.is_empty() {
            return;
        }
        self.state.batch(|| {
            {
                let mut lru = self.account_lru.borrow_mut();
                for account in &accounts {
                    lru.touch(account.id.clone());
                }
            }
            {
                let mut stamps = self.account_stamps.borrow_mut();
                self.state.accounts.update(|held| {
                    for account in accounts {
                        let id = account.id.clone();
                        let effective =
                            effective_freshness(freshness, source_at, stamps.get(&id).copied());
                        let next = match held.get(&id) {
                            Some(existing) => merge_account(existing.clone(), account, effective),
                            None => account,
                        };
                        held.insert(id.clone(), next);
                        if let Some(at) = source_at {
                            stamps
                                .entry(id)
                                .and_modify(|previous| *previous = (*previous).max(at))
                                .or_insert(at);
                        }
                    }
                });
            }
            self.evict_caches_with_account_pins(extra_pinned);
        });
    }

    fn apply_statuses_inner(
        &self,
        statuses: Vec<Status>,
        freshness: Freshness,
        source_at: Option<i64>,
    ) {
        let statuses = self.filter_blocked_statuses(statuses);
        if statuses.is_empty() {
            return;
        }
        self.state.batch(|| {
            let mut accounts = Vec::new();
            for status in &statuses {
                push_status_accounts_bounded(status, &mut accounts, 0);
            }
            if !accounts.is_empty() {
                let account_ids: HashSet<String> =
                    accounts.iter().map(|account| account.id.clone()).collect();
                self.apply_accounts_inner_pinned(
                    accounts,
                    freshness,
                    source_at,
                    Some(&account_ids),
                );
            }
            {
                let mut lru = self.status_lru.borrow_mut();
                for status in &statuses {
                    lru.touch(status.id.clone());
                }
            }
            {
                let mut stamps = self.status_stamps.borrow_mut();
                self.state.accounts.with(|accounts| {
                    self.state.statuses.update(|held| {
                        for status in statuses {
                            let _ = resolve_status_tree(
                                held,
                                accounts,
                                status,
                                freshness,
                                source_at,
                                &mut stamps,
                                0,
                            );
                        }
                    });
                });
            }
            self.evict_caches();
        });
    }

    /// Drops statuses authored by or embedding an account blocked this session.
    fn filter_blocked_statuses(&self, statuses: Vec<Status>) -> Vec<Status> {
        if self.blocked_accounts.borrow().is_empty() {
            return statuses;
        }
        let blocked = self.blocked_accounts.borrow();
        statuses
            .into_iter()
            .filter(|status| !status_references_blocked(status, &blocked, 0))
            .collect()
    }

    /// Whether `status` belongs to or embeds an account blocked this session.
    fn status_is_blocked(&self, status: &Status) -> bool {
        let blocked = self.blocked_accounts.borrow();
        !blocked.is_empty() && status_references_blocked(status, &blocked, 0)
    }

    /// Removes blocked-account status references from a page before it is stored.
    fn filter_blocked_page_items(&self, items: PageItems) -> PageItems {
        if self.blocked_accounts.borrow().is_empty() {
            return items;
        }
        let blocked = self.blocked_accounts.borrow();
        let mut entry = PageEntry {
            items,
            cursor: None,
            fetched_at: None,
        };
        entry.remove_statuses_where(|status| status_references_blocked(status, &blocked, 0));
        entry.items
    }

    fn merge_timeline_head_inner(
        &self,
        which: Timeline,
        tag: Option<String>,
        page: TimelinePage,
    ) -> Option<nodus_state::GapToken> {
        let mut created = None;
        self.state.timelines.update(|timelines| {
            let key = (which, tag);
            if let Some(held) = timelines.get_mut(&key) {
                let older_source = held
                    .fetched_at
                    .zip(page.fetched_at)
                    .is_some_and(|(held_at, incoming_at)| incoming_at < held_at);
                if older_source {
                    return;
                }
                created = held.merge_head(page);
            } else {
                timelines.insert(key, page);
            }
        });
        created
    }

    fn evict_caches(&self) {
        self.evict_caches_with_account_pins(None);
    }

    #[allow(clippy::too_many_lines)]
    fn evict_caches_with_account_pins(&self, extra_account_pins: Option<&HashSet<String>>) {
        let limits = self.cache_limits;
        let evicted_pages = self.state.pages.with(|pages| {
            if pages.len() <= limits.max_pages {
                return Vec::new();
            }
            let lru = self.page_lru.borrow();
            lru.evict_candidates(pages.keys().cloned(), limits.max_pages, |kind| {
                matches!(kind, PageKind::Notifications | PageKind::Conversations)
            })
        });
        if !evicted_pages.is_empty() {
            {
                let mut lru = self.page_lru.borrow_mut();
                for key in &evicted_pages {
                    lru.remove(key);
                }
            }
            {
                let mut backfill = self.backfill_pending_pages.borrow_mut();
                for key in &evicted_pages {
                    backfill.remove(key);
                }
            }
            self.state.pages.update(|pages| {
                for key in &evicted_pages {
                    pages.remove(key);
                }
            });
            self.state.paginators.update(|p| {
                for key in &evicted_pages {
                    p.remove(key);
                }
            });
        }

        let pinned_statuses: HashSet<String> = {
            let mut set = HashSet::new();
            self.state.timelines.with(|timelines| {
                for page in timelines.values() {
                    set.extend(page.status_ids.iter().cloned());
                }
            });
            let top_level: Vec<String> = set.iter().cloned().collect();
            self.state.statuses.with(|statuses| {
                for id in top_level {
                    if let Some(status) = statuses.get(&id) {
                        collect_status_ids(status, &mut set, 0);
                    }
                }
            });
            self.state.pages.with(|pages| {
                for entry in pages.values() {
                    collect_page_status_ids(&entry.items, &mut set);
                }
            });
            set
        };
        let evicted_statuses = self.state.statuses.with(|statuses| {
            if statuses.len() <= limits.max_statuses {
                return Vec::new();
            }
            let lru = self.status_lru.borrow();
            lru.evict_candidates(statuses.keys().cloned(), limits.max_statuses, |id| {
                pinned_statuses.contains(id)
            })
        });
        if !evicted_statuses.is_empty() {
            {
                let mut lru = self.status_lru.borrow_mut();
                for id in &evicted_statuses {
                    lru.remove(id);
                }
            }
            {
                let mut stamps = self.status_stamps.borrow_mut();
                for id in &evicted_statuses {
                    stamps.remove(id);
                }
            }
            self.state.statuses.update(|statuses| {
                for id in &evicted_statuses {
                    statuses.remove(id);
                }
            });
            self.prune_dangling_timeline_ids();
        }

        let pinned_accounts: HashSet<String> = {
            let mut set = HashSet::new();
            self.state.session.with(|session| {
                if let Some(session) = session {
                    set.insert(session.account_id.clone());
                }
            });
            self.state.statuses.with(|statuses| {
                for status in statuses.values() {
                    collect_status_account_ids(status, &mut set, 0);
                }
            });
            self.state.pages.with(|pages| {
                for entry in pages.values() {
                    collect_page_account_ids(&entry.items, &mut set);
                }
            });
            if let Some(extra) = extra_account_pins {
                set.extend(extra.iter().cloned());
            }
            set
        };
        let evicted_accounts = self.state.accounts.with(|accounts| {
            if accounts.len() <= limits.max_accounts {
                return Vec::new();
            }
            let lru = self.account_lru.borrow();
            lru.evict_candidates(accounts.keys().cloned(), limits.max_accounts, |id| {
                pinned_accounts.contains(id)
            })
        });
        if !evicted_accounts.is_empty() {
            {
                let mut lru = self.account_lru.borrow_mut();
                for id in &evicted_accounts {
                    lru.remove(id);
                }
            }
            {
                let mut stamps = self.account_stamps.borrow_mut();
                for id in &evicted_accounts {
                    stamps.remove(id);
                }
            }
            self.state.accounts.update(|accounts| {
                for id in &evicted_accounts {
                    accounts.remove(id);
                }
            });
        }
    }

    /// Drops timeline ids whose status entity was evicted so pages never hold holes.
    fn prune_dangling_timeline_ids(&self) {
        let available: HashSet<String> = self
            .state
            .statuses
            .with(|statuses| statuses.keys().cloned().collect());
        self.state.timelines.update(|timelines| {
            for page in timelines.values_mut() {
                page.status_ids.retain(|id| available.contains(id));
            }
        });
    }

    /// Applies a pure state change and notifies subscribers.
    ///
    /// This is the only mutation path. It is synchronous, so a view reacting to a
    /// click can change the UI on the same frame.
    /// Removes one account from a people page.
    fn drop_account(&self, kind: &PageKind, account: &str) {
        self.state.pages.update(|pages| {
            if let Some(entry) = pages.get_mut(kind) {
                if let PageItems::Accounts(held) = &mut entry.items {
                    held.retain(|known| known.id != account);
                }
            }
        });
    }

    /// Merges muted or read conversations into the stored page.
    ///
    /// Kept out of `dispatch` only because that match is already at clippy's line
    /// limit; the rule is unchanged — dispatch is the single mutation path.
    fn merge_conversations(&self, items: Vec<Conversation>) {
        let items = if self.blocked_accounts.borrow().is_empty() {
            items
        } else {
            let blocked = self.blocked_accounts.borrow();
            items
                .into_iter()
                .map(|mut item| {
                    if item
                        .last_status
                        .as_ref()
                        .is_some_and(|status| status_references_blocked(status, &blocked, 0))
                    {
                        item.last_status = None;
                    }
                    item
                })
                .collect()
        };
        self.state.pages.update(|pages| {
            if let Some(entry) = pages.get_mut(&PageKind::Conversations) {
                if let PageItems::Conversations(held) = &mut entry.items {
                    for item in items {
                        match held.iter_mut().find(|known| known.id == item.id) {
                            Some(slot) => *slot = item,
                            None => held.insert(0, item),
                        }
                    }
                }
            }
        });
    }

    /// Merges live notifications into the stored page, newest first.
    ///
    /// The batch is walked back to front so the first item listed stays at the front
    /// of the page; an id already held is replaced in place rather than duplicated.
    fn merge_notifications(&self, items: Vec<Notification>) {
        let items = if self.blocked_accounts.borrow().is_empty() {
            items
        } else {
            let blocked = self.blocked_accounts.borrow();
            items
                .into_iter()
                .filter(|item| {
                    item.status
                        .as_ref()
                        .is_none_or(|status| !status_references_blocked(status, &blocked, 0))
                })
                .collect()
        };
        self.state.pages.update(|pages| {
            if let Some(entry) = pages.get_mut(&PageKind::Notifications) {
                if let PageItems::Notifications(held) = &mut entry.items {
                    for item in items.into_iter().rev() {
                        match held.iter().position(|known| known.id == item.id) {
                            Some(slot) => held[slot] = item,
                            None => held.insert(0, item),
                        }
                    }
                }
            }
        });
    }

    /// Upserts statuses along with every embedded author account (including boosted authors).
    pub(crate) fn upsert_entities(&self, statuses: Vec<Status>, accounts: Vec<Account>) {
        self.state.batch(|| {
            if !accounts.is_empty() {
                self.apply_accounts_inner(accounts, Freshness::Live, None);
            }
            if !statuses.is_empty() {
                self.apply_statuses_inner(statuses, Freshness::Live, None);
            }
        });
    }

    /// Copies the statuses and accounts a page brought into the entity store.
    ///
    /// A search result and a follower list then show the same status the timeline shows,
    /// with the same favourite count, instead of a second copy taken at another moment.
    fn absorb_with(&self, items: &PageItems, freshness: Freshness, source_at: Option<i64>) {
        match items {
            PageItems::Statuses(statuses) => {
                self.apply_statuses_inner(statuses.clone(), freshness, source_at);
            }
            PageItems::Accounts(accounts) => {
                self.apply_accounts_inner(accounts.clone(), freshness, source_at);
            }
            PageItems::Notifications(notifications) => {
                let accounts = notifications
                    .iter()
                    .map(|note| note.account.clone())
                    .collect();
                let statuses = notifications
                    .iter()
                    .filter_map(|note| note.status.clone())
                    .collect();
                self.state.batch(|| {
                    self.apply_accounts_inner(accounts, freshness, source_at);
                    self.apply_statuses_inner(statuses, freshness, source_at);
                });
            }
            PageItems::Conversations(conversations) => {
                let accounts = conversations
                    .iter()
                    .flat_map(|conv| conv.accounts.iter().cloned())
                    .collect();
                let statuses = conversations
                    .iter()
                    .filter_map(|conv| conv.last_status.clone())
                    .collect();
                self.state.batch(|| {
                    self.apply_accounts_inner(accounts, freshness, source_at);
                    self.apply_statuses_inner(statuses, freshness, source_at);
                });
            }
            PageItems::Search(results) => {
                self.state.batch(|| {
                    self.apply_accounts_inner(results.accounts.clone(), freshness, source_at);
                    self.apply_statuses_inner(results.statuses.clone(), freshness, source_at);
                });
            }
            PageItems::Empty
            | PageItems::Scheduled(_)
            | PageItems::Filters(_)
            | PageItems::FeaturedTags(_) => {}
        }
    }

    /// Removes a deleted status from the entity store, timelines, and non-timeline pages.
    ///
    /// A boost wrapper embeds the boosted status, so it goes too: keeping the wrapper
    /// would leave the deleted post's content visible on a timeline that held it only
    /// as a boost.
    fn remove_status(&self, id: &str) {
        let removed: HashSet<String> = self.state.statuses.with(|held| {
            let mut removed = HashSet::from([id.to_owned()]);
            loop {
                let mut changed = false;
                for (held_id, status) in held {
                    if !removed.contains(held_id) && references_any_status(status, &removed, 0) {
                        removed.insert(held_id.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            removed
        });
        self.state.statuses.update(|held| {
            held.retain(|held_id, _| !removed.contains(held_id));
        });
        self.state.timelines.update(|pages| {
            for page in pages.values_mut() {
                page.status_ids.retain(|held| !removed.contains(held));
            }
        });
        self.state.pages.update(|pages| {
            for entry in pages.values_mut() {
                entry.remove_statuses_where(|status| references_any_status(status, &removed, 0));
            }
        });
        {
            let mut lru = self.status_lru.borrow_mut();
            for id in &removed {
                lru.remove(id);
            }
        }
        {
            let mut stamps = self.status_stamps.borrow_mut();
            for id in &removed {
                stamps.remove(id);
            }
        }
    }

    /// Removes every status authored by a blocked account, plus any boost or quote
    /// wrapper embedding one, from the entity store, timelines, and non-timeline pages.
    ///
    /// Wrappers are pruned to a fixed point so a boost of a quote of the account's post
    /// leaves too. The account entity stays: a blocked profile can still be opened and
    /// unblocked. Repeated dispatch finds nothing left and leaves the state unchanged.
    fn remove_account_statuses(&self, account_id: &str) {
        let removed: HashSet<String> = self.state.statuses.with(|held| {
            let mut removed = HashSet::new();
            loop {
                let mut changed = false;
                for (id, status) in held {
                    if !removed.contains(id)
                        && status_removed_for_account(status, account_id, &removed, 0)
                    {
                        removed.insert(id.clone());
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            removed
        });
        self.state.batch(|| {
            self.state.statuses.update(|held| {
                held.retain(|id, _| !removed.contains(id));
            });
            self.state.timelines.update(|timelines| {
                for page in timelines.values_mut() {
                    page.status_ids.retain(|id| !removed.contains(id));
                }
            });
            self.state.pages.update(|pages| {
                for entry in pages.values_mut() {
                    entry.remove_statuses_where(|status| {
                        status_removed_for_account(status, account_id, &removed, 0)
                    });
                }
            });
        });
        {
            let mut lru = self.status_lru.borrow_mut();
            for id in &removed {
                lru.remove(id);
            }
        }
        {
            let mut stamps = self.status_stamps.borrow_mut();
            for id in &removed {
                stamps.remove(id);
            }
        }
    }

    /// Forgets everything scoped to the current account, leaving the session
    /// handle itself to the caller so an account switch can replace it in the
    /// same transition.
    fn clear_session_state(&self) {
        // Capabilities belong to the session we just forgot.
        self.state.capabilities.set(Capabilities::mastodon());
        self.state.stream.set(StreamState::Disconnected);
        // Replace the maps rather than clearing them in place, so subscribers
        // see exactly one notification.
        self.page_lru.borrow_mut().clear();
        self.status_lru.borrow_mut().clear();
        self.account_lru.borrow_mut().clear();
        self.status_stamps.borrow_mut().clear();
        self.account_stamps.borrow_mut().clear();
        self.blocked_accounts.borrow_mut().clear();
        self.in_flight_pages.borrow_mut().clear();
        self.in_flight_timelines.borrow_mut().clear();
        self.backfill_pending_pages.borrow_mut().clear();
        self.flushing_send_queue.set(false);
        self.state.timelines.set(std::collections::HashMap::new());
        self.state.statuses.set(std::collections::HashMap::new());
        self.state.pages.set(std::collections::HashMap::new());
        self.state.paginators.set(std::collections::HashMap::new());
        self.state.accounts.set(std::collections::HashMap::new());
        self.state
            .send_queue
            .set(nodus_state::SendQueueState::default());
    }

    #[allow(clippy::too_many_lines)]
    pub fn dispatch(&self, command: Command) {
        match command {
            Command::StreamChanged(stream) => {
                // Reconnecting means events were missed, not that the pages are wrong: the
                // items stay readable and stop claiming to be current, so the next visit
                // refetches instead of showing a hole where a notification should be.
                if stream == StreamState::Connected {
                    self.state.pages.update(|pages| {
                        for kind in [PageKind::Notifications, PageKind::Conversations] {
                            if let Some(entry) = pages.get_mut(&kind) {
                                entry.fetched_at = None;
                            }
                        }
                    });
                }
                self.state.stream.set(stream);
            }
            Command::SignedIn(session) => {
                let account_changed = self.state.session.with(|current| {
                    current.as_ref().is_none_or(|current| {
                        current.host != session.host || current.account_id != session.account_id
                    })
                });
                if account_changed {
                    self.session_epoch.set(self.session_epoch.get() + 1);
                    self.clear_session_state();
                }
                self.state.session.set(Some(session));
            }
            Command::CapabilitiesLoaded(capabilities) => {
                self.state.capabilities.set(capabilities);
            }
            Command::SignedOut => {
                self.session_epoch.set(self.session_epoch.get() + 1);
                self.clear_session_state();
                self.state.session.set(None);
            }
            Command::ConversationsUpserted { items } => self.merge_conversations(items),
            Command::NotificationsUpserted { items } => self.merge_notifications(items),

            Command::PageAccountDropped { kind, account } => self.drop_account(&kind, &account),

            Command::PageStale { kind } => {
                self.state.pages.update(|pages| {
                    if let Some(entry) = pages.get_mut(&kind) {
                        entry.fetched_at = None;
                    }
                });
            }

            Command::PageLoaded {
                kind,
                items,
                cursor,
                append,
                fetched_at,
            } => {
                let items = self.filter_blocked_page_items(items);
                let held_at = self
                    .state
                    .pages
                    .with(|pages| pages.get(&kind).and_then(|entry| entry.fetched_at));
                let freshness = if append || held_at.is_some_and(|at| fetched_at < at) {
                    Freshness::Cache
                } else {
                    Freshness::Live
                };
                self.state.batch(|| {
                    self.store_page(kind, items.clone(), cursor, append, fetched_at);
                    self.absorb_with(&items, freshness, Some(fetched_at));
                });
            }

            Command::TimelineLoaded {
                which,
                tag,
                page,
                append,
            } => {
                self.state.timelines.update(|timelines| {
                    let key = (which, tag);
                    if append {
                        if let Some(held) = timelines.get_mut(&key) {
                            held.append(page);
                            return;
                        }
                    }
                    let older_source = timelines
                        .get(&key)
                        .and_then(|held| held.fetched_at)
                        .zip(page.fetched_at)
                        .is_some_and(|(held_at, incoming_at)| incoming_at < held_at);
                    if older_source {
                        return;
                    }
                    timelines.insert(key, page);
                });
            }
            Command::TimelineHeadMerged { which, tag, page } => {
                let _ = self.merge_timeline_head_inner(which, tag, page);
            }
            Command::TimelineGapFilled {
                which,
                tag,
                gap_id,
                status_ids,
                next_cursor,
            } => {
                self.state.timelines.update(|timelines| {
                    if let Some(held) = timelines.get_mut(&(which, tag)) {
                        held.fill_gap(gap_id, status_ids, next_cursor);
                    }
                });
            }
            Command::TimelineLivePrepended {
                which,
                tag,
                status_id,
            } => {
                self.state.timelines.update(|timelines| {
                    if let Some(held) = timelines.get_mut(&(which, tag)) {
                        held.prepend_live(status_id);
                    }
                });
            }
            Command::StatusesUpserted { statuses } => {
                self.apply_statuses_inner(statuses, Freshness::Live, None);
            }
            Command::AccountsUpserted { accounts } => {
                self.apply_accounts_inner(accounts, Freshness::Live, None);
            }
            Command::StatusRemoved(id) => self.remove_status(&id),
            Command::AccountStatusesRemoved { account_id } => {
                self.blocked_accounts
                    .borrow_mut()
                    .insert(account_id.clone());
                self.remove_account_statuses(&account_id);
            }
            Command::AccountStatusesRestored { account_id } => {
                self.blocked_accounts.borrow_mut().remove(&account_id);
            }
            Command::PaginationChanged { kind, state } => {
                self.state.paginators.update(|map| {
                    map.insert(kind, state);
                });
            }
            Command::SendQueueUpdated(queue) => {
                self.state.send_queue.set(queue);
            }
        }
    }
}

const MAX_EMBEDDED_DEPTH: u8 = 3;

/// How many boost/quote links a status removal walks when matching a blocked account.
///
/// Deeper chains stop rather than recurse without bound; the fixed point in
/// `remove_account_statuses` still removes wrappers whose inner id is already gone.
const MAX_ACCOUNT_STATUS_DEPTH: u8 = 16;

/// Whether a source stamp makes an otherwise live update older than what is held.
fn effective_freshness(
    requested: Freshness,
    source_at: Option<i64>,
    existing_at: Option<i64>,
) -> Freshness {
    if requested == Freshness::Cache {
        return Freshness::Cache;
    }
    match (source_at, existing_at) {
        (Some(source), Some(existing)) if source < existing => Freshness::Cache,
        _ => Freshness::Live,
    }
}

fn record_stamp(stamps: &mut HashMap<String, i64>, id: &str, source_at: Option<i64>) {
    if let Some(at) = source_at {
        stamps
            .entry(id.to_owned())
            .and_modify(|previous| *previous = (*previous).max(at))
            .or_insert(at);
    }
}

fn sync_status_accounts(status: &mut Status, accounts: &HashMap<String, Account>, depth: u8) {
    if let Some(stored) = accounts.get(&status.account.id) {
        status.account = stored.clone();
    }
    if depth >= MAX_EMBEDDED_DEPTH {
        return;
    }
    if let Some(reblog) = status.reblog.as_deref_mut() {
        sync_status_accounts(reblog, accounts, depth + 1);
    }
    if let Some(quote) = status.quote.as_deref_mut() {
        sync_status_accounts(quote, accounts, depth + 1);
    }
}

fn resolve_status_tree(
    held: &mut HashMap<String, Status>,
    accounts: &HashMap<String, Account>,
    mut status: Status,
    freshness: Freshness,
    source_at: Option<i64>,
    stamps: &mut HashMap<String, i64>,
    depth: u8,
) -> Status {
    if depth < MAX_EMBEDDED_DEPTH {
        if let Some(reblog) = status.reblog.take() {
            status.reblog = Some(Box::new(resolve_status_tree(
                held,
                accounts,
                *reblog,
                freshness,
                source_at,
                stamps,
                depth + 1,
            )));
        }
        if let Some(quote) = status.quote.take() {
            status.quote = Some(Box::new(resolve_status_tree(
                held,
                accounts,
                *quote,
                freshness,
                source_at,
                stamps,
                depth + 1,
            )));
        }
    }
    sync_status_accounts(&mut status, accounts, 0);
    let id = status.id.clone();
    let effective = effective_freshness(freshness, source_at, stamps.get(&id).copied());
    let mut merged = match held.get(&id) {
        Some(existing) => merge_status(existing.clone(), status, effective),
        None => status,
    };
    sync_status_accounts(&mut merged, accounts, 0);
    held.insert(id.clone(), merged.clone());
    record_stamp(stamps, &id, source_at);
    merged
}

fn push_status_accounts_bounded(status: &Status, accounts: &mut Vec<Account>, depth: u8) {
    accounts.push(status.account.clone());
    if depth >= MAX_EMBEDDED_DEPTH {
        return;
    }
    if let Some(reblog) = &status.reblog {
        push_status_accounts_bounded(reblog, accounts, depth + 1);
    }
    if let Some(quote) = &status.quote {
        push_status_accounts_bounded(quote, accounts, depth + 1);
    }
}

/// Whether `status` is `id` or embeds `id` through a boost or quote chain.
fn references_status(status: &Status, id: &str) -> bool {
    if status.id == id {
        return true;
    }
    references_status_depth(status, id, 0)
}

fn references_status_depth(status: &Status, id: &str, depth: u8) -> bool {
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return false;
    }
    let next = depth + 1;
    status
        .reblog
        .as_deref()
        .is_some_and(|inner| inner.id == id || references_status_depth(inner, id, next))
        || status
            .quote
            .as_deref()
            .is_some_and(|inner| inner.id == id || references_status_depth(inner, id, next))
}

/// Whether `status` is one of `removed`, or embeds one through boost/quote chains.
fn references_any_status(status: &Status, removed: &HashSet<String>, depth: u8) -> bool {
    if removed.contains(&status.id) {
        return true;
    }
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return false;
    }
    let next = depth + 1;
    status
        .reblog
        .as_deref()
        .is_some_and(|inner| references_any_status(inner, removed, next))
        || status
            .quote
            .as_deref()
            .is_some_and(|inner| references_any_status(inner, removed, next))
}

/// Collects every status id embedded in a page, including nested boost/quote posts.
fn collect_page_status_ids(items: &PageItems, out: &mut HashSet<String>) {
    match items {
        PageItems::Statuses(list) => {
            for status in list {
                collect_status_ids(status, out, 0);
            }
        }
        PageItems::Notifications(list) => {
            for note in list {
                if let Some(status) = &note.status {
                    collect_status_ids(status, out, 0);
                }
            }
        }
        PageItems::Conversations(list) => {
            for conversation in list {
                if let Some(status) = &conversation.last_status {
                    collect_status_ids(status, out, 0);
                }
            }
        }
        PageItems::Search(results) => {
            for status in &results.statuses {
                collect_status_ids(status, out, 0);
            }
        }
        PageItems::Empty
        | PageItems::Accounts(_)
        | PageItems::Scheduled(_)
        | PageItems::Filters(_)
        | PageItems::FeaturedTags(_) => {}
    }
}

fn collect_status_ids(status: &Status, out: &mut HashSet<String>, depth: u8) {
    out.insert(status.id.clone());
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return;
    }
    let next = depth + 1;
    if let Some(reblog) = &status.reblog {
        collect_status_ids(reblog, out, next);
    }
    if let Some(quote) = &status.quote {
        collect_status_ids(quote, out, next);
    }
}

/// Collects every account id a page displays, including authors of embedded posts.
fn collect_page_account_ids(items: &PageItems, out: &mut HashSet<String>) {
    match items {
        PageItems::Accounts(list) => {
            out.extend(list.iter().map(|account| account.id.clone()));
        }
        PageItems::Statuses(list) => {
            for status in list {
                collect_status_account_ids(status, out, 0);
            }
        }
        PageItems::Notifications(list) => {
            for note in list {
                out.insert(note.account.id.clone());
                if let Some(status) = &note.status {
                    collect_status_account_ids(status, out, 0);
                }
            }
        }
        PageItems::Conversations(list) => {
            for conversation in list {
                out.extend(
                    conversation
                        .accounts
                        .iter()
                        .map(|account| account.id.clone()),
                );
                if let Some(status) = &conversation.last_status {
                    collect_status_account_ids(status, out, 0);
                }
            }
        }
        PageItems::Search(results) => {
            out.extend(results.accounts.iter().map(|account| account.id.clone()));
            for status in &results.statuses {
                collect_status_account_ids(status, out, 0);
            }
        }
        PageItems::Empty
        | PageItems::Scheduled(_)
        | PageItems::Filters(_)
        | PageItems::FeaturedTags(_) => {}
    }
}

/// Last item id of a page, used as a fallback continuation cursor while backfill is pending.
fn page_items_last_id(items: &PageItems) -> Option<String> {
    match items {
        PageItems::Statuses(list) => list.last().map(|item| item.id.clone()),
        PageItems::Notifications(list) => list.last().map(|item| item.id.clone()),
        PageItems::Accounts(list) => list.last().map(|item| item.id.clone()),
        PageItems::Conversations(list) => list.last().map(|item| item.id.clone()),
        PageItems::Scheduled(list) => list.last().map(|item| item.id.clone()),
        PageItems::Filters(list) => list.last().map(|item| item.id.clone()),
        PageItems::FeaturedTags(list) => list.last().map(|item| item.id.clone()),
        PageItems::Empty | PageItems::Search(_) => None,
    }
}

fn collect_status_account_ids(status: &Status, out: &mut HashSet<String>, depth: u8) {
    out.insert(status.account.id.clone());
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return;
    }
    let next = depth + 1;
    if let Some(reblog) = &status.reblog {
        collect_status_account_ids(reblog, out, next);
    }
    if let Some(quote) = &status.quote {
        collect_status_account_ids(quote, out, next);
    }
}

/// Whether `status` is authored by or embeds an account blocked this session.
fn status_references_blocked(status: &Status, blocked: &HashSet<String>, depth: u8) -> bool {
    if blocked.contains(&status.account.id) {
        return true;
    }
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return false;
    }
    let next = depth + 1;
    status
        .reblog
        .as_deref()
        .is_some_and(|inner| status_references_blocked(inner, blocked, next))
        || status
            .quote
            .as_deref()
            .is_some_and(|inner| status_references_blocked(inner, blocked, next))
}

/// Whether `status` belongs to a blocked account or to a chain that embeds one.
///
/// A boost or quote wrapper is removed with the post it wraps: keeping the wrapper
/// would leave the blocked account's words on a timeline that held it only as a boost.
/// `removed` names ids already marked, so a wrapper around one of them goes too.
fn status_removed_for_account(
    status: &Status,
    account_id: &str,
    removed: &HashSet<String>,
    depth: u8,
) -> bool {
    if status.account.id == account_id || removed.contains(&status.id) {
        return true;
    }
    if depth >= MAX_ACCOUNT_STATUS_DEPTH {
        return false;
    }
    let next = depth + 1;
    status
        .reblog
        .as_deref()
        .is_some_and(|inner| status_removed_for_account(inner, account_id, removed, next))
        || status
            .quote
            .as_deref()
            .is_some_and(|inner| status_removed_for_account(inner, account_id, removed, next))
}

impl<I, P, C> Sdk<I, P, C>
where
    I: InstanceApi,
    P: Persistence,
    C: Clock,
{
    /// Current time, as the SDK sees it.
    #[must_use]
    pub fn now_unix_millis(&self) -> i64 {
        self.clock.now_unix_millis()
    }

    /// Runs whatever the scheduler says is due at `now`, and records the outcome.
    ///
    /// This is the body of the background loop: the host only has to call it when
    /// [`Driver::next_wake`] says to wake, then call it again. Errors are folded
    /// into the driver's failure count rather than returned, because a refresh the
    /// user did not ask for must not surface an error; `failed` marks the cycle for
    /// whoever wants to log it.
    pub async fn drive(&self, driver: &mut Driver, now: Instant) -> Drive {
        let signed_in = self.state.session.with(Option::is_some);
        let mut report = Drive::default();
        if !signed_in {
            return report;
        }

        let plan = driver.plan(now);
        let epoch = self.session_epoch.get();
        let mut timeline_ok = false;

        if plan.load_timeline {
            report.timeline = true;
            driver.record_attempt(now);
            if self
                .load_timeline(TimelineRequest::Home, None, TIMELINE_PAGE)
                .await
                .is_ok()
            {
                timeline_ok = true;
            } else {
                report.failed = true;
            }
            if self.session_epoch.get() != epoch {
                return report;
            }
        }

        if !report.is_empty() {
            driver.record_cycle(now, timeline_ok, report.failed);
        }

        report
    }

    /// Adopts a session the browser already holds.
    ///
    /// The record in `localStorage` is a claim, not a fact: it says which account
    /// this browser was signed in as, and the token it carries is what the instance
    /// checks on the next request. Adopting it before that check is what keeps the
    /// first paint signed in — the alternative is a sign-in screen for as long as
    /// `verify_credentials` takes, on every reload.
    ///
    /// A record the instance rejects signs the browser out through the normal path:
    /// the request fails with `Unauthorized`, and the caller clears the record.
    pub fn adopt_session(&self, session: Session) {
        self.dispatch(Command::SignedIn(session));
    }

    /// Validates the token, then stores the session.
    pub async fn sign_in(
        &self,
        host: &str,
        token_scopes: Vec<String>,
    ) -> Result<Session, SdkError<I::Error>> {
        let account = self
            .instance
            .verify_credentials()
            .await
            .map_err(SdkError::Instance)?;
        let session = Session {
            host: host.to_owned(),
            account_id: account.id,
            acct: account.acct,
            scopes: token_scopes,
        };
        self.dispatch(Command::SignedIn(session.clone()));
        Ok(session)
    }

    /// Ends the session: clears state and cached data.
    ///
    /// Token revocation stays with the caller, which owns the token.
    pub async fn sign_out(&self) -> Result<(), SdkError<I::Error>> {
        self.dispatch(Command::SignedOut);
        self.persistence
            .clear()
            .await
            .map_err(SdkError::Persistence)
    }

    async fn fetch_timeline_page_raw(
        &self,
        request: &TimelineRequest<'_>,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<(Vec<Status>, TimelinePage), SdkError<<I as InstanceApi>::Error>> {
        let params = cursor.map_or_else(
            || PageParams::first(limit),
            |cursor| PageParams::after(cursor, limit),
        );
        let page = match request {
            TimelineRequest::Tag(tag) => self.instance.tag_timeline(tag, params).await,
            TimelineRequest::Account(id) => {
                self.instance
                    .account_statuses(&nodus_client_core::LocalId(id.to_string()), params)
                    .await
            }
            TimelineRequest::List(id) => self.instance.list_timeline(id, params).await,
            TimelineRequest::Home => self.instance.timeline(StreamKind::User, params).await,
            TimelineRequest::Local => self.instance.timeline(StreamKind::Local, params).await,
            TimelineRequest::Federated => {
                self.instance.timeline(StreamKind::Federated, params).await
            }
        }
        .map_err(SdkError::Instance)?;
        let fetched_at = self.clock.now_unix_millis();
        let timeline_page = TimelinePage {
            status_ids: page.items.iter().map(|status| status.id.clone()).collect(),
            max_id: page.next_max_id,
            gaps: Vec::new(),
            fetched_at: Some(fetched_at),
        };
        Ok((page.items, timeline_page))
    }

    /// Loads one page of a timeline and applies it.
    ///
    /// `cursor` is the previous page's [`TimelinePage::next_cursor`]; `None` loads
    /// the newest page.
    pub async fn load_timeline(
        &self,
        request: TimelineRequest<'_>,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<TimelinePage, SdkError<<I as InstanceApi>::Error>> {
        let epoch = self.session_epoch.get();
        let (statuses, page) = self
            .fetch_timeline_page_raw(&request, cursor, limit)
            .await?;
        if self.session_epoch.get() != epoch {
            return Ok(page);
        }
        let fetched_at = page
            .fetched_at
            .unwrap_or_else(|| self.clock.now_unix_millis());
        let (which, tag) = request.key();
        // A cursor means "older than what I hold", so it extends the page; no cursor means
        // "the newest", so the unified pipeline upserts entities and merges the head while
        // preserving any deeper history and cursor the reader already paged to.
        Ok(self.apply_timeline_page(
            which,
            tag,
            statuses,
            page.max_id.clone(),
            fetched_at,
            cursor.is_some(),
        ))
    }

    /// Refreshes the newest page of a timeline and merges it into held history,
    /// recording a [`GapToken`](nodus_state::GapToken) if disjoint.
    pub async fn refresh_timeline_merging(
        &self,
        request: TimelineRequest<'_>,
        limit: u16,
    ) -> Result<Option<nodus_state::GapToken>, SdkError<<I as InstanceApi>::Error>> {
        let params = PageParams::first(limit);
        let epoch = self.session_epoch.get();
        let page = match &request {
            TimelineRequest::Tag(tag) => self.instance.tag_timeline(tag, params).await,
            TimelineRequest::Account(id) => {
                self.instance
                    .account_statuses(&nodus_client_core::LocalId(id.to_string()), params)
                    .await
            }
            TimelineRequest::List(id) => self.instance.list_timeline(id, params).await,
            TimelineRequest::Home => self.instance.timeline(StreamKind::User, params).await,
            TimelineRequest::Local => self.instance.timeline(StreamKind::Local, params).await,
            TimelineRequest::Federated => {
                self.instance.timeline(StreamKind::Federated, params).await
            }
        }
        .map_err(SdkError::Instance)?;
        if self.session_epoch.get() != epoch {
            return Ok(None);
        }
        let fetched_at = self.clock.now_unix_millis();
        let timeline_page = TimelinePage {
            status_ids: page.items.iter().map(|status| status.id.clone()).collect(),
            max_id: page.next_max_id.clone(),
            gaps: Vec::new(),
            fetched_at: Some(fetched_at),
        };
        let (which, tag) = request.key();
        let gap = self.state.batch(|| {
            self.apply_statuses_inner(page.items, Freshness::Live, Some(fetched_at));
            self.merge_timeline_head_inner(which, tag, timeline_page)
        });
        Ok(gap)
    }

    /// Fetches items inside one recorded timeline gap and stitches them back into the timeline.
    pub async fn fill_timeline_gap(
        &self,
        request: TimelineRequest<'_>,
        gap_id: u64,
        limit: u16,
    ) -> Result<bool, SdkError<<I as InstanceApi>::Error>> {
        let key = request.key();
        let Some(max_id) = self.state.timelines.with(|timelines| {
            timelines
                .get(&key)
                .and_then(|page| page.gaps.iter().find(|g| g.id == gap_id))
                .map(|g| g.max_id.clone())
        }) else {
            return Ok(false);
        };
        let params = PageParams::after(&max_id, limit);
        let epoch = self.session_epoch.get();
        let page = match &request {
            TimelineRequest::Tag(tag) => self.instance.tag_timeline(tag, params).await,
            TimelineRequest::Account(id) => {
                self.instance
                    .account_statuses(&nodus_client_core::LocalId(id.to_string()), params)
                    .await
            }
            TimelineRequest::List(id) => self.instance.list_timeline(id, params).await,
            TimelineRequest::Home => self.instance.timeline(StreamKind::User, params).await,
            TimelineRequest::Local => self.instance.timeline(StreamKind::Local, params).await,
            TimelineRequest::Federated => {
                self.instance.timeline(StreamKind::Federated, params).await
            }
        }
        .map_err(SdkError::Instance)?;
        if self.session_epoch.get() != epoch {
            return Ok(false);
        }
        let status_ids: Vec<String> = page.items.iter().map(|status| status.id.clone()).collect();
        let fetched_at = self.clock.now_unix_millis();
        let (which, tag) = key;
        self.state.batch(|| {
            self.apply_statuses_inner(page.items, Freshness::Live, Some(fetched_at));
            self.dispatch(Command::TimelineGapFilled {
                which,
                tag,
                gap_id,
                status_ids,
                next_cursor: page.next_max_id,
            });
        });
        Ok(true)
    }

    fn should_prepend_home(&self, status: &nodus_client_core::model::Status) -> bool {
        self.state.timelines.with(|timelines| {
            let Some(held) = timelines.get(&(Timeline::Home, None)) else {
                return false;
            };
            if held.status_ids.iter().any(|id| id == &status.id) {
                return false;
            }
            let head_key = held.status_ids.first().and_then(|head_id| {
                self.state.statuses.with(|statuses| {
                    statuses
                        .get(head_id)
                        .map(|held| (held.created_at.clone(), held.id.clone()))
                })
            });
            let key = |id: &str, created_at: &str| {
                (created_millis(created_at).unwrap_or(0), id.to_owned())
            };
            match head_key {
                Some((created_at, id)) => {
                    key(&status.id, &status.created_at) > key(&id, &created_at)
                }
                None => true,
            }
        })
    }

    /// Applies one streaming event to state.
    ///
    /// The reducer lives here, not in the socket transport, because state is the only
    /// thing that can make an event visible: a status that arrives on the socket must
    /// land in the same entity store a page reads, or the screen holding it cannot
    /// repaint.
    ///
    /// Returns whether the event changed anything, so a caller can skip a notification
    /// for a frame that said nothing new.
    pub fn apply(&self, event: &StreamEvent) -> bool {
        match event {
            StreamEvent::Update(status) | StreamEvent::StatusUpdate(status) => {
                let status_val = (**status).clone();
                if self.status_is_blocked(&status_val) {
                    return false;
                }
                let is_update = matches!(event, StreamEvent::Update(_));
                let fetched_at = self.clock.now_unix_millis();
                self.state.batch(|| {
                    self.apply_statuses_inner(
                        vec![status_val.clone()],
                        Freshness::Live,
                        Some(fetched_at),
                    );
                    let reconciled = self.state.send_queue.with(|q| {
                        let mut copy = q.clone();
                        copy.reconcile_remote_echo(&status_val).map(|_| copy)
                    });
                    if let Some(updated) = reconciled {
                        self.dispatch(Command::SendQueueUpdated(updated));
                    }
                    if is_update {
                        // Only a genuinely newer new post joins the head; edits and
                        // background repairs of old posts never reorder the feed.
                        let should_prepend = self.should_prepend_home(&status_val);
                        if should_prepend {
                            self.dispatch(Command::TimelineLivePrepended {
                                which: Timeline::Home,
                                tag: None,
                                status_id: status_val.id,
                            });
                        }
                    }
                });
                true
            }
            StreamEvent::Delete(id) => {
                let known = self
                    .state
                    .statuses
                    .with(|held| held.values().any(|status| references_status(status, id)));
                self.dispatch(Command::StatusRemoved(id.clone()));
                known
            }
            StreamEvent::Notification(note) => {
                if note
                    .status
                    .as_ref()
                    .is_some_and(|status| self.status_is_blocked(status))
                {
                    return false;
                }
                let statuses = note.status.iter().cloned().collect();
                let fetched_at = self.clock.now_unix_millis();
                self.state.batch(|| {
                    self.apply_accounts_inner(
                        vec![note.account.clone()],
                        Freshness::Live,
                        Some(fetched_at),
                    );
                    self.apply_statuses_inner(statuses, Freshness::Live, Some(fetched_at));
                    self.dispatch(Command::NotificationsUpserted {
                        items: vec![(**note).clone()],
                    });
                });
                true
            }
            StreamEvent::Conversation(thread) => {
                let statuses = thread.last_status.iter().cloned().collect();
                let fetched_at = self.clock.now_unix_millis();
                self.state.batch(|| {
                    self.apply_accounts_inner(
                        thread.accounts.clone(),
                        Freshness::Live,
                        Some(fetched_at),
                    );
                    self.apply_statuses_inner(statuses, Freshness::Live, Some(fetched_at));
                    self.dispatch(Command::ConversationsUpserted {
                        items: vec![(**thread).clone()],
                    });
                });
                true
            }
            StreamEvent::FiltersChanged => {
                self.dispatch(Command::PageStale {
                    kind: PageKind::Filters,
                });
                true
            }
            StreamEvent::Unknown(_) => false,
        }
    }

    /// Parses and applies one socket frame.
    ///
    /// The convenience a socket sink needs: `if sdk.apply_frame(raw) { … }`.
    pub fn apply_frame(&self, frame: &str) -> bool {
        StreamEvent::parse(frame).is_some_and(|event| self.apply(&event))
    }

    /// What the client already holds for a timeline, newest first.
    ///
    /// A pure read: no request, no clock, no side effect. Views render this, which is
    /// what makes a navigation free when the SDK has the page — and a status missing
    /// from the entity store simply drops out rather than rendering as a hole.
    #[must_use]
    pub fn read_timeline(&self, request: &TimelineRequest<'_>) -> (Vec<Status>, Option<String>) {
        let key = request.key();
        let ids = self
            .state
            .timelines
            .with(|timelines| timelines.get(&key).cloned())
            .unwrap_or_default();
        let statuses = self.state.statuses.with(|held| {
            ids.status_ids
                .iter()
                .filter_map(|id| held.get(id).cloned())
                .collect()
        });
        (statuses, ids.max_id)
    }

    /// Adopt a page the *server* fetched.
    ///
    /// The SSR host paints the first page and hands it to the client in the document, so
    /// the client must not fetch it again: dispatching it as a loaded page is what makes
    /// the first client render show content instead of a spinner. The timestamp is the
    /// moment of adoption, which is honest — the data is as new as this document.
    pub fn adopt_page(
        &self,
        which: Timeline,
        tag: Option<String>,
        statuses: Vec<Status>,
        cursor: Option<String>,
    ) {
        let fetched_at = self.clock.now_unix_millis();
        let _ = self.apply_timeline_page(which, tag, statuses, cursor, fetched_at, false);
    }

    /// Adopt a page whose items are not statuses: the server painted it, and the store should
    /// hold what the reader is already looking at.
    ///
    /// Same contract as [`Self::adopt_page`]: this is the server's answer, not a guess, so it
    /// carries a timestamp and the screen's `held` check stops asking.
    pub fn adopt_items(&self, kind: PageKind, items: PageItems, cursor: Option<String>) {
        self.apply_page(kind, items, cursor, false, self.clock.now_unix_millis());
    }

    /// A stored page, as the last fetch left it.
    #[must_use]
    pub fn page(&self, kind: &PageKind) -> Option<PageEntry> {
        let found = self.state.pages.with(|pages| pages.get(kind).cloned());
        if found.is_some() {
            self.page_lru.borrow_mut().touch(kind.clone());
        }
        found
    }

    /// Adopts a guest/public page into the shared LRU-bounded store and updates its
    /// [`PaginationState`] so signed-in and anonymous views share one state machine.
    pub fn adopt_public_page(
        &self,
        kind: PageKind,
        items: PageItems,
        cursor: Option<String>,
        append: bool,
    ) {
        let next_state = if cursor.is_some() {
            PaginationState::Idle
        } else {
            PaginationState::HitEnd
        };
        let fetched_at = self.clock.now_unix_millis();
        self.state.batch(|| {
            self.apply_page(kind.clone(), items, cursor, append, fetched_at);
            self.dispatch(Command::PaginationChanged {
                kind,
                state: next_state,
            });
        });
    }

    /// When the newest page of a timeline was fetched.
    #[must_use]
    pub fn timeline_fetched_at(&self, request: &TimelineRequest<'_>) -> Option<i64> {
        let key = request.key();
        self.state
            .timelines
            .with(|timelines| timelines.get(&key).and_then(|page| page.fetched_at))
    }

    /// One status the client holds, if any (also matches remote permalink tails).
    #[must_use]
    pub fn read_status(&self, id: &str) -> Option<Status> {
        let trimmed = id.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        let found = self.state.statuses.with(|held| {
            held.get(trimmed).cloned().or_else(|| {
                let suffix = format!("/{trimmed}");
                held.values()
                    .find(|status| {
                        status
                            .url
                            .as_deref()
                            .is_some_and(|url| url.trim_end_matches('/').ends_with(&suffix))
                    })
                    .cloned()
            })
        });
        if let Some(ref status) = found {
            self.status_lru.borrow_mut().touch(status.id.clone());
        }
        found
    }

    /// One account the client holds, if any.
    #[must_use]
    pub fn read_account(&self, id: &str) -> Option<Account> {
        let found = self.state.accounts.with(|held| held.get(id).cloned());
        if found.is_some() {
            self.account_lru.borrow_mut().touch(id.to_owned());
        }
        found
    }

    /// One account matched by handle (`name` at `host`), with bare local names matching
    /// only when `local_host` equals `host` case-insensitively.
    #[must_use]
    pub fn read_account_by_handle(
        &self,
        host: &str,
        name: &str,
        local_host: Option<&str>,
    ) -> Option<Account> {
        let wanted_host = host.trim().to_ascii_lowercase();
        let wanted_name = name.trim().trim_start_matches('@').to_ascii_lowercase();
        if wanted_host.is_empty() || wanted_name.is_empty() {
            return None;
        }
        let wanted_full = format!("{wanted_name}@{wanted_host}");
        let local_matches = local_host.is_some_and(|mine| {
            mine.trim()
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .split(':')
                .next()
                .unwrap_or("")
                .eq_ignore_ascii_case(&wanted_host)
        });
        self.state.accounts.with(|held| {
            held.values()
                .find(|acct| {
                    let norm = acct
                        .acct
                        .trim()
                        .trim_start_matches('@')
                        .to_ascii_lowercase();
                    norm == wanted_full
                        || (local_matches && !norm.contains('@') && norm == wanted_name)
                })
                .cloned()
        })
    }

    /// Loads a timeline only if what the client holds is missing or stale.
    ///
    /// `ttl_ms` is how long a page is trusted. `Ok(None)` means "nothing to do": the
    /// caller renders [`read_timeline`](Self::read_timeline) immediately, so a
    /// navigation paints from state and never waits on the network.
    async fn ensure_timeline_fetched(
        &self,
        request: &TimelineRequest<'_>,
        cursor: Option<&str>,
        limit: u16,
        ttl_ms: i64,
    ) -> Result<Option<(Vec<Status>, TimelinePage)>, SdkError<I::Error>> {
        struct TimelineFlightGuard<'a> {
            set: &'a RefCell<HashSet<(u64, TimelineKey, Option<String>)>>,
            key: (u64, TimelineKey, Option<String>),
        }
        impl Drop for TimelineFlightGuard<'_> {
            fn drop(&mut self) {
                self.set.borrow_mut().remove(&self.key);
            }
        }
        if cursor.is_none() {
            let fresh = self
                .timeline_fetched_at(request)
                .is_some_and(|at| self.clock.now_unix_millis().saturating_sub(at) < ttl_ms);
            let status_ids = self.state.timelines.with(|timelines| {
                timelines
                    .get(&request.key())
                    .map(|page| page.status_ids.clone())
            });
            let held = status_ids.is_some_and(|ids| {
                !ids.is_empty()
                    && self
                        .state
                        .statuses
                        .with(|statuses| ids.iter().all(|id| statuses.contains_key(id)))
            });
            if fresh && held {
                return Ok(None);
            }
        }
        let epoch = self.session_epoch.get();
        let flight_key = (epoch, request.key(), cursor.map(ToOwned::to_owned));
        if !self
            .in_flight_timelines
            .borrow_mut()
            .insert(flight_key.clone())
        {
            return Ok(None);
        }
        let _guard = TimelineFlightGuard {
            set: &self.in_flight_timelines,
            key: flight_key,
        };
        let (statuses, mut page) = self.fetch_timeline_page_raw(request, cursor, limit).await?;
        if self.session_epoch.get() != epoch {
            return Ok(None);
        }
        let statuses = self.filter_blocked_statuses(statuses);
        page.status_ids = statuses.iter().map(|status| status.id.clone()).collect();
        Ok(Some((statuses, page)))
    }

    /// Fetches a timeline page only if stale without applying it to state.
    ///
    /// The caller decides when the fetched rows, head merge, preload cache or scroll
    /// buffer become visible; request deduplication still lives here.
    pub async fn ensure_timeline_deferred(
        &self,
        request: TimelineRequest<'_>,
        cursor: Option<&str>,
        limit: u16,
        ttl_ms: i64,
    ) -> Result<Option<(Vec<Status>, TimelinePage)>, SdkError<I::Error>> {
        self.ensure_timeline_fetched(&request, cursor, limit, ttl_ms)
            .await
    }

    pub async fn ensure_timeline(
        &self,
        request: TimelineRequest<'_>,
        cursor: Option<&str>,
        limit: u16,
        ttl_ms: i64,
    ) -> Result<Option<TimelinePage>, SdkError<I::Error>> {
        let fetched = self
            .ensure_timeline_fetched(&request, cursor, limit, ttl_ms)
            .await?;
        let Some((statuses, page)) = fetched else {
            return Ok(None);
        };
        let fetched_at = page
            .fetched_at
            .unwrap_or_else(|| self.clock.now_unix_millis());
        let (which, tag) = request.key();
        let _ = self.apply_timeline_page(
            which,
            tag,
            statuses,
            page.max_id.clone(),
            fetched_at,
            cursor.is_some(),
        );
        Ok(Some(page))
    }

    /// Reads what this server can do and records it.
    ///
    /// Called once per session, before the first screen that could use an extension.
    /// A missing endpoint or offline server records the Mastodon surface, so every
    /// call site has an answer instead of an `Option` it must branch on. Rejected
    /// tokens and rate limits are not recorded as a fallback; use
    /// [`Self::load_capabilities_with_fallback`] to observe those errors.
    pub async fn load_capabilities(&self) -> Capabilities
    where
        I::Error: CapabilityFailure,
    {
        match self
            .load_capabilities_with_fallback(Capabilities::mastodon())
            .await
        {
            Ok(capabilities) => capabilities,
            Err(_) => self.state.capabilities.get(),
        }
    }

    /// Loads `/api/v1/meta` capabilities, falling back to `fallback` (e.g.
    /// [`Capabilities::mastodon()`] or [`Capabilities::misskey()`]) when the peer
    /// does not serve Nodus's meta endpoint or the network is unavailable.
    ///
    /// Auth failures and rate limits are returned as errors instead of being recorded
    /// as a Mastodon baseline, so callers can sign out or honour the retry delay.
    pub async fn load_capabilities_with_fallback(
        &self,
        fallback: Capabilities,
    ) -> Result<Capabilities, SdkError<I::Error>>
    where
        I::Error: CapabilityFailure,
    {
        let epoch = self.session_epoch.get();
        let capabilities = match self.instance.meta().await {
            Ok(Some(meta)) => Capabilities::from_parts(meta.contract, &meta.features),
            Err(error) if error.should_propagate() => return Err(SdkError::Instance(error)),
            Ok(None) | Err(_) => fallback,
        };
        if self.session_epoch.get() != epoch {
            return Ok(capabilities);
        }
        self.dispatch(Command::CapabilitiesLoaded(capabilities.clone()));
        Ok(capabilities)
    }

    /// The signed-in account's id, when there is a session.
    fn session_account_id(&self) -> Option<String> {
        self.state
            .session
            .with(|session| session.as_ref().map(|session| session.account_id.clone()))
    }

    /// Whether the home timeline this client holds outranks `cached_fetched_at`.
    ///
    /// A held, non-empty timeline is the one on screen (or the SSR paint just adopted),
    /// so a cache from an earlier session must not replace it. An empty page still
    /// competes by timestamp, so a newer empty fetch is not rolled back to older posts.
    fn home_timeline_blocks_restore(&self, cached_fetched_at: Option<i64>) -> bool {
        self.state.timelines.with(|timelines| {
            timelines
                .get(&(Timeline::Home, None))
                .is_some_and(|current| {
                    if !current.status_ids.is_empty() {
                        return true;
                    }
                    match (current.fetched_at, cached_fetched_at) {
                        (Some(current_at), Some(cached_at)) => current_at >= cached_at,
                        (Some(_), None) => true,
                        (None, _) => false,
                    }
                })
        })
    }

    /// Warm-starts the signed-in account's home timeline from the cache.
    ///
    /// Does nothing while signed out: cached home timelines are account-private,
    /// so there is no owner to restore them for. Failures are swallowed: a cold
    /// cache is not an error, and the network request that follows will fill it.
    ///
    /// A home timeline already held (such as the SSR island adopted before this runs)
    /// is never replaced by an older cached copy, and cached entities only fill gaps:
    /// statuses or authors already held are left as they are, so a stale avatar cannot
    /// overwrite a fresher one.
    pub async fn restore_home_timeline(&self, host: &str) {
        let held_home = self.state.timelines.with(|timelines| {
            timelines
                .get(&(Timeline::Home, None))
                .is_some_and(|page| !page.status_ids.is_empty())
        });
        if held_home {
            return;
        }
        let Some(account_id) = self.session_account_id() else {
            return;
        };
        let epoch = self.session_epoch.get();
        let timeline_key = CacheKey::Timeline {
            host: host.to_owned(),
            account_id: account_id.clone(),
            which: Timeline::Home,
            tag: None,
        };
        let cached_page = match self.persistence.load(&timeline_key).await {
            Ok(Some(bytes)) => serde_json::from_slice::<TimelinePage>(&bytes).ok(),
            _ => None,
        };
        if self.session_epoch.get() != epoch {
            return;
        }
        let cached_at = cached_page.as_ref().and_then(|page| page.fetched_at);
        if self.home_timeline_blocks_restore(cached_at) {
            return;
        }

        let statuses_key = CacheKey::Statuses {
            host: host.to_owned(),
            account_id,
        };
        if let Ok(Some(bytes)) = self.persistence.load(&statuses_key).await {
            if self.session_epoch.get() != epoch {
                return;
            }
            if self.home_timeline_blocks_restore(cached_at) {
                return;
            }
            if let Ok(statuses) = serde_json::from_slice::<Vec<Status>>(&bytes) {
                // Cache restore only fills gaps: entities already held keep their fresher
                // avatar/display/content fields, while missing ones are restored.
                self.apply_cached_statuses(statuses, cached_at);
            }
        }
        if self.session_epoch.get() != epoch {
            return;
        }
        let Some(mut page) = cached_page else {
            return;
        };
        if self.home_timeline_blocks_restore(cached_at) {
            return;
        }
        // A large cached status set may have been capped during restore; keep only ids
        // whose status entity actually survived so the timeline never renders holes.
        let available: HashSet<String> = self
            .state
            .statuses
            .with(|held| held.keys().cloned().collect());
        page.status_ids.retain(|id| available.contains(id));
        self.dispatch(Command::TimelineLoaded {
            which: Timeline::Home,
            tag: None,
            page,
            // The held page was absent or older, so the cached page is the newest
            // state available for this account.
            append: false,
        });
    }

    /// Persists the signed-in account's home timeline, so the next boot renders
    /// before the network. Does nothing while signed out.
    pub async fn cache_home_timeline(&self, host: &str) -> Result<(), SdkError<I::Error>> {
        let Some(account_id) = self.session_account_id() else {
            return Ok(());
        };
        let epoch = self.session_epoch.get();
        let page = self
            .state
            .timelines
            .with(|timelines| timelines.get(&(Timeline::Home, None)).cloned());
        let Some(page) = page else {
            return Ok(());
        };
        let statuses: Vec<Status> = self.state.statuses.with(|held| {
            page.status_ids
                .iter()
                .filter_map(|id| held.get(id).cloned())
                .collect()
        });
        let statuses_bytes = serde_json::to_vec(&statuses).map_err(|error| {
            SdkError::Persistence(crate::error::PersistenceError::Serde(error.to_string()))
        })?;
        let page_bytes = serde_json::to_vec(&page).map_err(|error| {
            SdkError::Persistence(crate::error::PersistenceError::Serde(error.to_string()))
        })?;
        let statuses_key = CacheKey::Statuses {
            host: host.to_owned(),
            account_id: account_id.clone(),
        };
        let timeline_key = CacheKey::Timeline {
            host: host.to_owned(),
            account_id,
            which: Timeline::Home,
            tag: None,
        };
        if self.session_epoch.get() != epoch {
            return Ok(());
        }
        self.persistence
            .store(&statuses_key, statuses_bytes)
            .await
            .map_err(SdkError::Persistence)?;
        if self.session_epoch.get() != epoch {
            let _ = self.persistence.remove(&statuses_key).await;
            return Ok(());
        }
        self.persistence
            .store(&timeline_key, page_bytes)
            .await
            .map_err(SdkError::Persistence)?;
        if self.session_epoch.get() != epoch {
            let _ = self.persistence.remove(&statuses_key).await;
            let _ = self.persistence.remove(&timeline_key).await;
        }
        Ok(())
    }
}

impl<I, P, C> Sdk<I, P, C>
where
    // Every action trait reports through the instance's own error: one error type per
    // transport, so a caller matches on `SdkError` rather than on several failure shapes.
    I: InstanceApi
        + Browse<Error = <I as InstanceApi>::Error>
        + AccountActions<Error = <I as InstanceApi>::Error>
        + SearchApi<Error = <I as InstanceApi>::Error>
        + ScheduleActions<Error = <I as InstanceApi>::Error>
        + FilterActions<Error = <I as InstanceApi>::Error>
        + HighlightActions<Error = <I as InstanceApi>::Error>,
    P: Persistence,
    C: Clock,
{
    /// Loads one list's posts into the timeline store.
    ///
    /// A list timeline is a timeline, so it lives where every other one does: `/lists`
    /// keeps no copy of its own and a revisit paints from state.
    ///
    /// # Errors
    ///
    /// Fails when the instance refuses the request; whatever the store already held is
    /// left alone.
    pub async fn load_list_page(
        &self,
        id: &str,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<TimelinePage, SdkError<<I as InstanceApi>::Error>> {
        self.load_timeline(TimelineRequest::List(id), cursor, limit)
            .await
    }

    /// Updates a page's paginator only while this request still owns its loading slot.
    fn settle_pagination(
        &self,
        kind: &PageKind,
        expected: &PaginationState,
        next: PaginationState,
    ) {
        if self.pagination_state(kind) == *expected {
            self.dispatch(Command::PaginationChanged {
                kind: kind.clone(),
                state: next,
            });
        }
    }

    /// Loads a page unless the one held answers the question.
    ///
    /// Returns whether the page was applied. An older page is only *appended* when the
    /// cursor asked for is the cursor the held page ended on: after an offline spell the
    /// instance's ordering may have moved, and appending across the gap would splice two
    /// ranges together with a hole in the middle. The held cursor is re-checked after the
    /// request resolves, so a page fetched against a cursor that a newer refresh replaced
    /// is discarded instead of clobbering the refreshed page.
    /// Loads the next page for `kind`, respecting [`PaginationState`] (`HitEnd` / in-flight).
    pub async fn paginate_next(
        &self,
        kind: PageKind,
        limit: u16,
    ) -> Result<bool, SdkError<<I as InstanceApi>::Error>> {
        let state = self.pagination_state(&kind);
        if state.is_loading() || matches!(state, PaginationState::HitEnd) {
            return Ok(false);
        }
        let held = self.page(&kind);
        let cursor = held.as_ref().and_then(|entry| entry.cursor.clone());
        if cursor.is_none() && held.is_some() {
            let backfill_pending = self.backfill_pending_pages.borrow().contains(&kind);
            if backfill_pending {
                // A first page whose remote backfill is still pending has no cursor
                // yet; re-ask for the first page instead of latching forever.
                return self.ensure_page(kind, None, limit, 0).await;
            }
            self.dispatch(Command::PaginationChanged {
                kind,
                state: PaginationState::HitEnd,
            });
            return Ok(false);
        }
        self.ensure_page(kind, cursor.as_deref(), limit, 0).await
    }

    pub async fn ensure_page(
        &self,
        kind: PageKind,
        cursor: Option<&str>,
        limit: u16,
        ttl_ms: i64,
    ) -> Result<bool, SdkError<<I as InstanceApi>::Error>> {
        struct FlightGuard<'a> {
            set: &'a RefCell<HashSet<(u64, PageKind, Option<String>)>>,
            key: (u64, PageKind, Option<String>),
        }
        impl Drop for FlightGuard<'_> {
            fn drop(&mut self) {
                self.set.borrow_mut().remove(&self.key);
            }
        }
        let now = self.clock.now_unix_millis();
        let held = self.page(&kind);
        if cursor.is_none()
            && held
                .as_ref()
                .is_some_and(|entry| entry.is_fresh(now, ttl_ms) && entry.items != PageItems::Empty)
        {
            return Ok(false);
        }

        let epoch = self.session_epoch.get();
        let flight_key = (epoch, kind.clone(), cursor.map(ToOwned::to_owned));
        if !self.in_flight_pages.borrow_mut().insert(flight_key.clone()) {
            return Ok(false);
        }
        let _guard = FlightGuard {
            set: &self.in_flight_pages,
            key: flight_key,
        };

        let loading_state = if cursor.is_some() {
            PaginationState::LoadingMore
        } else {
            PaginationState::LoadingFirstPage
        };
        self.dispatch(Command::PaginationChanged {
            kind: kind.clone(),
            state: loading_state.clone(),
        });

        let params = match cursor {
            Some(cursor) => PageParams::after(cursor, limit),
            None => PageParams::first(limit),
        };
        let previous_cursor = self.page(&kind).and_then(|entry| entry.cursor);
        let (items, next, backfill_pending) = match self.fetch_page_items(&kind, params).await {
            Ok(answer) => answer,
            Err(error) => {
                if self.session_epoch.get() == epoch {
                    self.settle_pagination(
                        &kind,
                        &loading_state,
                        PaginationState::Error(error.to_string()),
                    );
                }
                return Err(error);
            }
        };
        if self.session_epoch.get() != epoch {
            // A session change already cleared or replaced page state; never touch it.
            return Ok(false);
        }
        let continued = match (self.page(&kind), cursor) {
            (Some(entry), Some(cursor)) => entry.cursor.as_deref() == Some(cursor),
            _ => false,
        };
        if cursor.is_some() && !continued {
            self.settle_pagination(&kind, &loading_state, PaginationState::Idle);
            return Ok(false);
        }
        // Pending backfill is not the end: preserve the asking/held cursor (or derive a
        // first continuation from the last item) and leave the paginator retryable.
        let next = if backfill_pending && next.is_none() {
            cursor
                .map(ToOwned::to_owned)
                .or(previous_cursor)
                .or_else(|| page_items_last_id(&items))
        } else {
            next
        };
        if backfill_pending {
            self.backfill_pending_pages
                .borrow_mut()
                .insert(kind.clone());
        } else {
            self.backfill_pending_pages.borrow_mut().remove(&kind);
        }
        let next_state = if next.is_some() || backfill_pending {
            PaginationState::Idle
        } else {
            PaginationState::HitEnd
        };
        self.state.batch(|| {
            self.apply_page(kind.clone(), items, next, continued, now);
            self.dispatch(Command::PaginationChanged {
                kind,
                state: next_state,
            });
        });
        Ok(true)
    }

    /// One request per page kind; the shape of the answer decides the variant.
    /// One directory page, with its offset cursor.
    ///
    /// The directory is the only list Mastodon pages by offset, so the cursor is how many
    /// accounts have been read so far rather than a post id. A short page is the end:
    /// the instance sends a bare array with no "there is more" flag.
    async fn directory_page(
        &self,
        local: bool,
        params: PageParams,
    ) -> Result<(PageItems, Option<String>), SdkError<<I as InstanceApi>::Error>> {
        let offset: u32 = params
            .max_id
            .as_deref()
            .and_then(|cursor| cursor.parse().ok())
            .unwrap_or(0);
        let accounts = InstanceApi::directory(&self.instance, local, offset)
            .await
            .map_err(SdkError::Instance)?;
        let read = u32::try_from(accounts.len()).unwrap_or(u32::MAX);
        let next = if read >= <I as Browse>::DIRECTORY_PAGE {
            Some((offset + read).to_string())
        } else {
            None
        };
        Ok((PageItems::Accounts(accounts), next))
    }

    /// The two settings lists, which arrive whole.
    ///
    /// Mastodon pages neither, so the cursor is always `None` and a refresh replaces the
    /// page rather than appending to it.
    async fn settings_items(
        &self,
        kind: &PageKind,
    ) -> Result<(PageItems, Option<String>), SdkError<<I as InstanceApi>::Error>> {
        let answer = if matches!(kind, PageKind::Filters) {
            let items = InstanceApi::filters(&self.instance)
                .await
                .map_err(SdkError::Instance)?;
            (PageItems::Filters(items), None)
        } else {
            // Featured tags are public on an account, but this page is "mine": the
            // session names whose profile the settings screen is editing.
            let account = self
                .state
                .session
                .get()
                .map(|session| session.account_id)
                .ok_or(SdkError::NotSignedIn)?;
            let items =
                InstanceApi::featured_tags(&self.instance, &nodus_client_core::LocalId(account))
                    .await
                    .map_err(SdkError::Instance)?;
            (PageItems::FeaturedTags(items), None)
        };
        Ok(answer)
    }

    #[allow(clippy::too_many_lines)]
    async fn fetch_page_items(
        &self,
        kind: &PageKind,
        params: PageParams,
    ) -> Result<(PageItems, Option<String>, bool), SdkError<<I as InstanceApi>::Error>> {
        let answer = match kind {
            PageKind::Notifications => {
                let page = self
                    .instance
                    .notifications(params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Notifications(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Conversations => {
                let page = InstanceApi::conversations(&self.instance, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Conversations(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Favourites => {
                let page = InstanceApi::favourites(&self.instance, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Statuses(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Bookmarks => {
                let page = InstanceApi::bookmarks(&self.instance, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Statuses(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Followers(id) => {
                let page = self
                    .instance
                    .followers(&nodus_client_core::LocalId(id.clone()), params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Following(id) => {
                let page = self
                    .instance
                    .following(&nodus_client_core::LocalId(id.clone()), params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::AccountStatuses(id, query) => {
                let page = self
                    .instance
                    .account_statuses_query(&LocalId(id.clone()), query, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Statuses(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::FollowersFiltered(id, query) => {
                let page = self
                    .instance
                    .followers_query(&LocalId(id.clone()), query, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::FollowingFiltered(id, query) => {
                let page = self
                    .instance
                    .following_query(&LocalId(id.clone()), query, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Mutes => {
                let page = InstanceApi::mutes(&self.instance, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Blocks => {
                let page = InstanceApi::blocks(&self.instance, params)
                    .await
                    .map_err(SdkError::Instance)?;
                (
                    PageItems::Accounts(page.items),
                    page.next_max_id,
                    page.backfill_pending,
                )
            }
            PageKind::Scheduled => {
                let items = self
                    .instance
                    .scheduled()
                    .await
                    .map_err(SdkError::Instance)?;
                (PageItems::Scheduled(items), None, false)
            }
            PageKind::Search(query) => {
                let resolve = search::search_needs_resolve(query);
                let results = InstanceApi::search(&self.instance, query, resolve)
                    .await
                    .map_err(SdkError::Instance)?;
                (PageItems::Search(Box::new(results)), None, false)
            }
            PageKind::Directory(local) => {
                let (items, next) = self.directory_page(*local, params).await?;
                (items, next, false)
            }
            PageKind::Filters | PageKind::FeaturedTags => {
                let (items, next) = self.settings_items(kind).await?;
                (items, next, false)
            }
            PageKind::PublicAccountStatuses { .. } | PageKind::PublicFollowList { .. } => {
                (PageItems::Empty, None, false)
            }
        };
        Ok(answer)
    }

    /// Matrix-style UI projection for a profile's Posts tab.
    ///
    /// Reads the account's real `statuses_count` for the count label, uses the cached
    /// default timeline when `query` is default, and otherwise reads the query-keyed
    /// [`PageKind::AccountStatuses`] page (falling back to the cached default timeline
    /// when a non-Nodus server filters locally).
    #[must_use]
    pub fn read_profile_posts(
        &self,
        id: &str,
        query: ProfilePostQuery,
        server_driven: bool,
    ) -> ProfilePostsView {
        let total = self.read_account(id).map(|account| account.statuses_count);
        if query.is_default() {
            let (items, next_cursor) = self.read_timeline(&TimelineRequest::Account(id));
            return ProfilePostsView::project(items, total, next_cursor, query, true);
        }
        if server_driven {
            let kind = PageKind::AccountStatuses(id.to_owned(), query);
            if let Some(entry) = self.page(&kind)
                && let PageItems::Statuses(items) = entry.items
            {
                return ProfilePostsView::project(items, total, entry.cursor, query, true);
            }
            return ProfilePostsView::project(Vec::new(), total, None, query, true);
        }
        let (items, next_cursor) = self.read_timeline(&TimelineRequest::Account(id));
        ProfilePostsView::project(items, total, next_cursor, query, false)
    }

    /// Matrix-style UI projection for an account's Followers or Following list.
    #[must_use]
    pub fn read_follow_list(
        &self,
        id: &str,
        followers: bool,
        query: &FollowListQuery,
        server_driven: bool,
        relationships: &std::collections::HashMap<String, Relationship>,
        local_host: &str,
    ) -> FollowListView {
        let total = self.read_account(id).map(|account| {
            if followers {
                account.followers_count
            } else {
                account.following_count
            }
        });
        let kind = if server_driven || query.is_default() {
            PageKind::follow_list(id.to_owned(), followers, query)
        } else if followers {
            PageKind::Followers(id.to_owned())
        } else {
            PageKind::Following(id.to_owned())
        };
        let (items, next_cursor) = match self.page(&kind) {
            Some(PageEntry {
                items: PageItems::Accounts(items),
                cursor,
                ..
            }) => (items, cursor),
            _ => (Vec::new(), None),
        };
        let peers = std::collections::HashSet::new();
        FollowListView::project(
            items,
            total,
            next_cursor,
            query,
            server_driven,
            relationships,
            &peers,
            local_host,
            "",
        )
    }
}

#[cfg(test)]
mod tests;

impl<I, P, C> Reads for Sdk<I, P, C>
where
    I: InstanceApi
        + Browse<Error = <I as InstanceApi>::Error>
        + SearchApi<Error = <I as InstanceApi>::Error>
        + ScheduleActions<Error = <I as InstanceApi>::Error>,
{
    type Error = <I as InstanceApi>::Error;

    // The store is the browser's answer; this trait is the *wire* answer, so the SDK
    // implements it exactly as the headless client does. That is the point of one trait:
    // the server's first paint and a browser screen describe the same reads, and a page
    // that works on one is not a different code path on the other.
    async fn home(&self, params: PageParams) -> Result<Page<Status>, Self::Error> {
        self.instance.timeline(StreamKind::User, params).await
    }

    async fn notifications(&self, params: PageParams) -> Result<Page<Notification>, Self::Error> {
        self.instance.notifications(params).await
    }

    async fn status(&self, id: &str) -> Result<Status, Self::Error> {
        self.instance.status(id).await
    }

    async fn timeline(
        &self,
        kind: StreamKind,
        params: PageParams,
    ) -> Result<Page<Status>, Self::Error> {
        self.instance.timeline(kind, params).await
    }

    async fn context(&self, id: &str) -> Result<Context, Self::Error> {
        self.instance.status_context(id).await
    }

    async fn account(&self, id: &str) -> Result<Account, Self::Error> {
        self.instance.account(&LocalId(id.to_owned())).await
    }

    async fn account_statuses(
        &self,
        id: &str,
        params: PageParams,
    ) -> Result<Page<Status>, Self::Error> {
        self.instance
            .account_statuses(&LocalId(id.to_owned()), params)
            .await
    }

    async fn conversations(&self, params: PageParams) -> Result<Page<Conversation>, Self::Error> {
        InstanceApi::conversations(&self.instance, params).await
    }

    async fn favourites(&self, params: PageParams) -> Result<Page<Status>, Self::Error> {
        InstanceApi::favourites(&self.instance, params).await
    }

    async fn bookmarks(&self, params: PageParams) -> Result<Page<Status>, Self::Error> {
        InstanceApi::bookmarks(&self.instance, params).await
    }

    async fn lists(&self) -> Result<Vec<List>, Self::Error> {
        InstanceApi::lists(&self.instance).await
    }

    async fn scheduled(&self) -> Result<Vec<ScheduledStatus>, Self::Error> {
        self.instance.scheduled().await
    }

    async fn directory(&self, local_only: bool, offset: u32) -> Result<Vec<Account>, Self::Error> {
        InstanceApi::directory(&self.instance, local_only, offset).await
    }

    async fn search(&self, query: &str, resolve: bool) -> Result<SearchResults, Self::Error> {
        InstanceApi::search(&self.instance, query, resolve).await
    }
}

/// Milliseconds since the Unix epoch for an RFC 3339 timestamp, or `0` when unreadable.
fn created_millis(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> { raw.get(from..to)?.parse().ok() };
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut millis = (days * 86_400 + hour * 3_600 + minute * 60 + second) * 1_000;
    let mut index = 19usize;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let mut fraction = 0i64;
        for pos in 0..3 {
            let digit = bytes
                .get(start + pos)
                .map_or(0, |byte| i64::from(byte - b'0'));
            fraction = fraction * 10 + digit;
        }
        millis += fraction;
    }
    if matches!(bytes.get(index), Some(b'+' | b'-')) {
        let sign = if bytes[index] == b'-' { 1 } else { -1 };
        let rest = raw.get(index + 1..)?;
        let (hours, minutes) = rest.split_once(':')?;
        let hours: i64 = hours.get(..2)?.parse().ok()?;
        let minutes: i64 = minutes.get(..2)?.parse().ok()?;
        millis += sign * (hours * 60 + minutes) * 60_000;
    }
    Some(millis)
}
