//! The observed state tree.
//!
//! Everything here is plain data in a [`Handle`](crate::Handle): no methods that
//! reach the network, no framework types. Views read it, [`Command`]s change it.

use std::collections::HashMap;

use nodus_client_core::model::{Account, Status};
use nodus_protocol::Capabilities;

use crate::handle::Handle;
use crate::linked_chunk::{Chunk, GapToken, LinkedChunk};
use crate::page::{PageEntry, PageKind};

/// The signed-in account, as far as the client is concerned.
///
/// The access token is intentionally absent: it lives in the client's secret
/// storage and is handed to the transport on demand, never to a view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    /// Instance host, e.g. `mastodon.social`.
    pub host: String,
    /// Account id on that instance.
    pub account_id: String,
    /// `user@host`, for display.
    pub acct: String,
    /// Scopes the token was granted.
    pub scopes: Vec<String>,
}

/// Connection state of the instance streaming socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    /// No socket, and none wanted.
    Disconnected,
    /// Opening the socket.
    Connecting,
    /// Receiving events.
    Connected,
    /// Backing off before the next attempt.
    Reconnecting {
        /// Attempt number, starting at 1.
        attempt: u32,
    },
    /// Gave up: token revoked, or the host has been unreachable for too long.
    Stopped,
}

/// A timeline the client can display.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Timeline {
    /// Home timeline of the signed-in account.
    Home,
    /// Local timeline of the instance.
    Local,
    /// Federated timeline of the instance.
    Federated,
    /// A hashtag timeline; the tag is the key's second element.
    Tag,
    /// An account's posts, by account id.
    ///
    /// A profile's posts are a timeline like any other: caching them under the same
    /// mechanism is what lets a profile paint from state on a second visit.
    Account(String),
    /// A list's timeline, by list id.
    List(String),
}

/// A timeline the client was asked to load.
///
/// Carries the tag in the variant that needs one, so "tag timeline without a tag"
/// is unrepresentable instead of a runtime check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineRequest<'a> {
    /// Home timeline.
    Home,
    /// Local timeline.
    Local,
    /// Federated timeline.
    Federated,
    /// A hashtag timeline.
    Tag(&'a str),
    /// One account's posts.
    Account(&'a str),
    /// One list's posts.
    List(&'a str),
}

impl TimelineRequest<'_> {
    /// The state key this request loads into.
    #[must_use]
    pub fn key(&self) -> TimelineKey {
        match self {
            Self::Home => (Timeline::Home, None),
            Self::Local => (Timeline::Local, None),
            Self::Federated => (Timeline::Federated, None),
            Self::Tag(tag) => (Timeline::Tag, Some((*tag).to_owned())),
            Self::Account(id) => (Timeline::Account((*id).to_owned()), None),
            Self::List(id) => (Timeline::List((*id).to_owned()), None),
        }
    }
}

/// Key of a cached timeline: which timeline, and which tag for [`Timeline::Tag`].
pub type TimelineKey = (Timeline, Option<String>);

/// One page of a timeline.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TimelinePage {
    /// Status ids in display order.
    pub status_ids: Vec<String>,
    /// Cursor for older items (`max_id`).
    pub max_id: Option<String>,
    /// Explicit pagination gaps inserted when a head refresh does not overlap held history.
    #[serde(default)]
    pub gaps: Vec<GapToken>,
    /// When this page was fetched, in Unix milliseconds.
    ///
    /// A page without a timestamp cannot be judged stale, so it is stamped even when
    /// it came from the network seconds ago: freshness is data, not a guess.
    pub fetched_at: Option<i64>,
}

impl TimelinePage {
    /// Folds an older page into this one, keeping display order.
    ///
    /// Appending is a merge, never a replacement: a refresh must not drop pages the
    /// reader has already scrolled through, and duplicates are dropped by id so a
    /// paging hiccup cannot render the same status twice.
    pub fn append(&mut self, older: Self) {
        let before = self.status_ids.len();
        let mut known: std::collections::HashSet<String> =
            self.status_ids.iter().cloned().collect();
        self.status_ids.extend(
            older
                .status_ids
                .into_iter()
                .filter(|id| known.insert(id.clone())),
        );
        // An empty or all-duplicate continuation made no progress: keep the cursor
        // that got us here instead of rolling it back to the older page's empty end.
        if self.status_ids.len() > before {
            self.max_id = older.max_id;
        }
        let first_gap_id = self.gaps.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        for (index, gap) in older.gaps.into_iter().enumerate() {
            let id = first_gap_id + index as u64;
            let after = gap
                .after
                .filter(|anchor| self.status_ids.iter().any(|id| id == anchor))
                .or_else(|| self.status_ids.last().cloned());
            self.gaps.push(GapToken {
                id,
                max_id: gap.max_id,
                after,
            });
        }
    }

    /// Merges a fresh head page at the front without wiping scrolled history.
    ///
    /// If `fresh` overlaps held ids, they stitch seamlessly. If disjoint and `fresh.max_id`
    /// is present, a [`GapToken`] is recorded so callers can fetch the missing window later.
    pub fn merge_head(&mut self, fresh: Self) -> Option<GapToken> {
        if self.status_ids.is_empty() && self.gaps.is_empty() {
            *self = fresh;
            return None;
        }
        let next_gap_id = self.gaps.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        let fresh_ids = fresh.status_ids;
        let anchor = fresh_ids.last().cloned();
        let candidate_gap = fresh.max_id.clone().map(|max_id| GapToken {
            id: next_gap_id,
            max_id,
            after: anchor,
        });
        let mut lc = self.to_linked();
        let inserted = lc.push_front_page(fresh_ids, candidate_gap);
        self.sync_from_linked(&lc);
        if let Some(fetched_at) = fresh.fetched_at {
            self.fetched_at = Some(
                self.fetched_at
                    .map_or(fetched_at, |held| held.max(fetched_at)),
            );
        }
        if inserted {
            return self.gaps.iter().find(|gap| gap.id == next_gap_id).cloned();
        }
        None
    }

    /// Prepends one live status id if it is not already present.
    pub fn prepend_live(&mut self, id: String) -> bool {
        if self.status_ids.iter().any(|held| held == &id) {
            return false;
        }
        for gap in &mut self.gaps {
            if gap.after.is_none() {
                gap.after = Some(id.clone());
            }
        }
        self.status_ids.insert(0, id);
        true
    }

    /// Resolves one recorded gap with fetched ids and an optional continuation cursor.
    ///
    /// Only the missing window at `gap_id` is spliced; scrolled chunks before and after
    /// keep their positions, duplicates are dropped, and a continuation token stays at
    /// the same position until the fetched page overlaps the chunk after the gap.
    pub fn fill_gap(
        &mut self,
        gap_id: u64,
        fetched: Vec<String>,
        next_cursor: Option<String>,
    ) -> bool {
        if !self.gaps.iter().any(|g| g.id == gap_id) {
            return false;
        }
        let next_gap_id = self.gaps.iter().map(|g| g.id).max().unwrap_or(gap_id) + 1;
        let continuation = next_cursor.map(|max_id| GapToken {
            id: next_gap_id,
            max_id,
            after: None,
        });
        let mut lc = self.to_linked();
        let resolved = lc.resolve_gap(|gap| gap.id == gap_id, fetched, continuation);
        if resolved {
            self.sync_from_linked(&lc);
        }
        resolved
    }

    /// Reconstructs the chunk sequence from the flat ids and positional gap anchors.
    fn to_linked(&self) -> LinkedChunk<String, GapToken> {
        if self.gaps.is_empty() {
            return LinkedChunk::from_items(self.status_ids.clone());
        }
        let mut positioned: Vec<(usize, usize, GapToken)> = self
            .gaps
            .iter()
            .enumerate()
            .map(|(order, gap)| {
                let boundary = gap
                    .after
                    .as_deref()
                    .and_then(|anchor| {
                        self.status_ids
                            .iter()
                            .position(|id| id == anchor)
                            .map(|index| index + 1)
                    })
                    .or_else(|| {
                        // Older persisted pages have no anchor: the common cursor is the
                        // last item of the chunk before the gap, so try it as a fallback.
                        self.status_ids
                            .iter()
                            .position(|id| id == &gap.max_id)
                            .map(|index| index + 1)
                            .filter(|_| gap.after.is_none())
                    })
                    .unwrap_or(0);
                (boundary, order, gap.clone())
            })
            .collect();
        positioned.sort_by_key(|(boundary, order, _)| (*boundary, *order));
        let mut chunks = Vec::new();
        let mut cursor = 0usize;
        for (boundary, _, mut gap) in positioned {
            let boundary = boundary.min(self.status_ids.len());
            if boundary > cursor {
                chunks.push(Chunk::Items(self.status_ids[cursor..boundary].to_vec()));
                cursor = boundary;
            }
            gap.after = boundary
                .checked_sub(1)
                .and_then(|index| self.status_ids.get(index).cloned());
            chunks.push(Chunk::Gap(gap));
        }
        if cursor < self.status_ids.len() {
            chunks.push(Chunk::Items(self.status_ids[cursor..].to_vec()));
        }
        LinkedChunk::from_chunks(chunks)
    }

    /// Writes a chunk sequence back to `status_ids` and anchored `gaps`.
    fn sync_from_linked(&mut self, lc: &LinkedChunk<String, GapToken>) {
        let mut status_ids = Vec::new();
        let mut gaps = Vec::new();
        let mut last_item: Option<String> = None;
        for chunk in lc.chunks() {
            match chunk {
                Chunk::Items(items) => {
                    if let Some(tail) = items.last() {
                        last_item = Some(tail.clone());
                    }
                    status_ids.extend(items.iter().cloned());
                }
                Chunk::Gap(gap) => {
                    let mut gap = gap.clone();
                    gap.after.clone_from(&last_item);
                    gaps.push(gap);
                }
            }
        }
        self.status_ids = status_ids;
        self.gaps = gaps;
    }

    /// The cursor to request the next (older) page.
    #[must_use]
    pub fn next_cursor(&self) -> Option<&str> {
        self.max_id.as_deref()
    }
}

/// Everything the client knows, as observed handles.
///
/// Cheap to clone (`Rc` inside). Each field is its own [`Handle`], so a view can
/// observe one field without re-rendering on unrelated changes.
#[derive(Debug, Clone)]
pub struct AppState {
    /// What this server can do: the answer to `/api/v1/meta`, once per session.
    ///
    /// Recorded in state rather than asked at each call site, so a screen can decide
    /// its path synchronously while it renders instead of negotiating mid-view.
    pub capabilities: Handle<Capabilities>,
    /// Signed-in account, `None` when signed out.
    pub session: Handle<Option<Session>>,
    /// Streaming socket state.
    pub stream: Handle<StreamState>,
    /// Timeline pages, keyed by timeline and tag.
    pub timelines: Handle<HashMap<TimelineKey, TimelinePage>>,
    /// Statuses by id: the single copy every screen renders.
    ///
    /// Pages hold ids, entities hold content. One status favourited in a thread is
    /// therefore favourited in every timeline that shows it, without any screen
    /// copying it, and a `delete` event removes it everywhere at once.
    pub statuses: Handle<HashMap<String, Status>>,
    /// Non-timeline pages: notifications, messages, saved posts, people, search.
    pub pages: Handle<HashMap<PageKind, PageEntry>>,
    /// Pagination state per page key (`Idle`, `LoadingFirstPage`, `LoadingMore`, `HitEnd`, `Error`).
    pub paginators: Handle<HashMap<PageKind, crate::page::PaginationState>>,
    /// Accounts by id, for the same reason.
    pub accounts: Handle<HashMap<String, Account>>,
    /// Persistent offline send queue and optimistic local echoes.
    pub send_queue: Handle<crate::send_queue::SendQueueState>,
}

impl AppState {
    /// Coalesces notifications across the core entity and page handles during `f`.
    pub fn batch<R>(&self, f: impl FnOnce() -> R) -> R {
        self.statuses.batch(|| {
            self.accounts.batch(|| {
                self.pages.batch(|| {
                    self.timelines
                        .batch(|| self.paginators.batch(|| self.send_queue.batch(f)))
                })
            })
        })
    }

    /// Subscribes to updates of a single timeline key.
    pub fn subscribe_timeline<F>(&self, key: TimelineKey, callback: F) -> crate::Subscription
    where
        F: Fn() + 'static,
    {
        self.timelines.subscribe_key(key, callback)
    }

    /// Subscribes to minimal [`crate::VectorDiff`] patches for a single timeline's status ids.
    pub fn subscribe_timeline_diffs<F>(&self, key: TimelineKey, callback: F) -> crate::Subscription
    where
        F: Fn(Vec<crate::VectorDiff<String>>) + 'static,
    {
        self.timelines
            .subscribe_key_diffs(key, |page| page.status_ids.clone(), callback)
    }

    /// Subscribes to updates of a single non-timeline page key.
    pub fn subscribe_page<F>(&self, kind: PageKind, callback: F) -> crate::Subscription
    where
        F: Fn() + 'static,
    {
        self.pages.subscribe_key(kind, callback)
    }

    /// Subscribes to updates of a single status entity.
    pub fn subscribe_status<F>(&self, id: String, callback: F) -> crate::Subscription
    where
        F: Fn() + 'static,
    {
        self.statuses.subscribe_key(id, callback)
    }

    /// Subscribes to updates of a single account entity.
    pub fn subscribe_account<F>(&self, id: String, callback: F) -> crate::Subscription
    where
        F: Fn() + 'static,
    {
        self.accounts.subscribe_key(id, callback)
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            capabilities: Handle::new(Capabilities::mastodon()),
            session: Handle::new(None),
            stream: Handle::new(StreamState::Disconnected),
            pages: Handle::new(HashMap::new()),
            paginators: Handle::new(HashMap::new()),
            timelines: Handle::new(HashMap::new()),
            statuses: Handle::new(HashMap::new()),
            accounts: Handle::new(HashMap::new()),
            send_queue: Handle::new(crate::send_queue::SendQueueState::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(ids: &[&str], max_id: Option<&str>, fetched_at: Option<i64>) -> TimelinePage {
        TimelinePage {
            status_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            max_id: max_id.map(str::to_owned),
            gaps: Vec::new(),
            fetched_at,
        }
    }

    #[test]
    fn timeline_append_drops_duplicates_including_within_the_older_page() {
        let mut held = page(&["1", "2"], Some("2"), Some(100));
        held.append(page(&["2", "3", "3", "4"], Some("4"), Some(50)));
        assert_eq!(held.status_ids, vec!["1", "2", "3", "4"]);
        assert_eq!(held.max_id.as_deref(), Some("4"));
        assert_eq!(held.fetched_at, Some(100), "head freshness is kept");
    }

    #[test]
    fn timeline_merge_head_dedups_and_keeps_the_newest_timestamp() {
        let mut held = page(&["2", "3"], Some("3"), Some(100));
        let gap = held.merge_head(page(&["1", "2"], Some("2"), Some(200)));
        assert!(gap.is_none(), "overlapping head stitches without a gap");
        assert_eq!(held.status_ids, vec!["1", "2", "3"]);
        assert_eq!(held.fetched_at, Some(200));
        assert_eq!(
            held.max_id.as_deref(),
            Some("3"),
            "a head refresh keeps the deeper older-page cursor"
        );
    }

    #[test]
    fn timeline_merge_head_records_a_gap_when_disjoint_and_keeps_the_held_cursor() {
        let mut held = page(&["2", "1"], Some("1"), Some(100));
        let gap = held.merge_head(page(&["10", "9"], Some("9"), Some(200)));
        let gap = gap.expect("disjoint head records the missing window");
        assert_eq!(gap.max_id, "9");
        assert_eq!(held.gaps.len(), 1);
        assert_eq!(held.status_ids, vec!["10", "9", "2", "1"]);
        assert_eq!(held.max_id.as_deref(), Some("1"));
        assert_eq!(held.fetched_at, Some(200));
    }

    #[test]
    fn timeline_merge_head_with_empty_ids_only_stamps_freshness() {
        let mut held = page(&["2", "1"], Some("1"), Some(100));
        let gap = held.merge_head(page(&[], None, Some(200)));
        assert!(gap.is_none());
        assert_eq!(held.status_ids, vec!["2", "1"]);
        assert_eq!(held.max_id.as_deref(), Some("1"));
        assert_eq!(held.fetched_at, Some(200));
    }

    #[test]
    fn timeline_prepend_live_is_deduplicated() {
        let mut held = page(&["2"], None, Some(10));
        assert!(held.prepend_live("1".to_owned()));
        assert!(!held.prepend_live("1".to_owned()));
        assert_eq!(held.status_ids, vec!["1", "2"]);
    }

    #[test]
    fn timeline_append_keeps_cursor_when_older_page_makes_no_progress() {
        let mut held = page(&["1", "2"], Some("2"), Some(100));
        held.append(page(&[], None, Some(50)));
        assert_eq!(held.max_id.as_deref(), Some("2"));
        held.append(page(&["2"], None, Some(50)));
        assert_eq!(held.max_id.as_deref(), Some("2"));
        held.append(page(&["3"], None, Some(50)));
        assert_eq!(held.max_id, None, "navigation to a real final page ends");
    }

    #[test]
    fn fill_gap_splices_at_the_gap_position_not_the_head() {
        // Head ["10","9"], gap with max_id "9", older history ["2","1"].
        let mut held = page(&["10", "9", "2", "1"], Some("1"), Some(100));
        held.gaps.push(GapToken {
            id: 1,
            max_id: "9".to_owned(),
            after: Some("9".to_owned()),
        });
        assert!(held.fill_gap(
            1,
            vec!["8".to_owned(), "9".to_owned(), "7".to_owned()],
            None
        ));
        assert_eq!(held.status_ids, vec!["10", "9", "8", "7", "2", "1"]);
        assert_eq!(held.gaps.len(), 0);
        assert_eq!(held.max_id.as_deref(), Some("1"));
    }

    #[test]
    fn fill_gap_keeps_a_middle_gap_and_continuation_positional_across_multiple_gaps() {
        // Three loaded chunks: ["30","29"], GAP 1, ["20","19"], GAP 2, ["10","9"].
        let mut held = page(&["30", "29", "20", "19", "10", "9"], Some("9"), Some(100));
        held.gaps.push(GapToken {
            id: 1,
            max_id: "29".to_owned(),
            after: Some("29".to_owned()),
        });
        held.gaps.push(GapToken {
            id: 2,
            max_id: "19".to_owned(),
            after: Some("19".to_owned()),
        });

        // Resolve gap 1 partially; continuation stays between fetched ["28"] and "20".
        assert!(held.fill_gap(1, vec!["28".to_owned()], Some("28".to_owned())));
        assert_eq!(
            held.status_ids,
            vec!["30", "29", "28", "20", "19", "10", "9"]
        );
        assert_eq!(
            held.gaps.iter().map(|g| g.id).collect::<Vec<_>>(),
            vec![3, 2]
        );
        assert_eq!(held.gaps[0].after.as_deref(), Some("28"));
        assert_eq!(held.gaps[0].max_id, "28");

        // Resolve gap 2 without overlapping the chunk after it; it stays put.
        assert!(held.fill_gap(2, vec!["18".to_owned()], Some("18".to_owned())));
        assert_eq!(
            held.status_ids,
            vec!["30", "29", "28", "20", "19", "18", "10", "9"]
        );
        let second = held
            .gaps
            .iter()
            .find(|g| g.max_id == "18")
            .expect("continuation");
        assert_eq!(second.after.as_deref(), Some("18"));

        // Continuing the first gap to the chunk after it closes without a new gap.
        let first_cont = held
            .gaps
            .iter()
            .find(|g| g.after.as_deref() == Some("28"))
            .unwrap()
            .id;
        assert!(held.fill_gap(
            first_cont,
            vec!["27".to_owned(), "20".to_owned(), "19".to_owned()],
            Some("27".to_owned())
        ));
        assert_eq!(
            held.status_ids,
            vec!["30", "29", "28", "27", "20", "19", "18", "10", "9"]
        );
        assert!(held.gaps.iter().all(|g| g.max_id != "27"));
    }

    #[test]
    fn fill_gap_dedups_against_held_and_keeps_lead_anchor() {
        let mut held = page(&["10", "9", "2", "1"], Some("1"), Some(100));
        held.gaps.push(GapToken {
            id: 1,
            max_id: "9".to_owned(),
            after: Some("9".to_owned()),
        });
        // Fetched overlaps only the preceding head chunk; the hole is not closed yet.
        assert!(held.fill_gap(
            1,
            vec!["9".to_owned(), "8".to_owned(), "8".to_owned()],
            Some("8".to_owned())
        ));
        assert_eq!(held.status_ids, vec!["10", "9", "8", "2", "1"]);
        assert_eq!(held.gaps.len(), 1);
        assert_eq!(held.gaps[0].max_id, "8");
        assert_eq!(held.gaps[0].after.as_deref(), Some("8"));
    }
}
