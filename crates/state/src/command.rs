//! The vocabulary of state changes.
//!
//! A [`Command`] is the only way state changes. Views never mutate
//! [`AppState`](crate::AppState) directly, which keeps "what can happen" in one
//! enum instead of spread across components, and makes the transitions testable
//! without a browser.

use nodus_client_core::model::{Account, Conversation, Notification, Status};
use nodus_protocol::Capabilities;

use crate::page::{PageItems, PageKind, PaginationState};
use crate::send_queue::SendQueueState;
use crate::state::{Session, StreamState, Timeline, TimelinePage};

/// A change the client wants applied.
///
/// Commands that are pure state transitions are handled by
/// `Sdk::dispatch` in `nodus-runtime` today. Commands that need I/O are
/// applied by the corresponding `async` method on the SDK — the enum stays the
/// single description of the resulting state changes either way.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The streaming socket changed state.
    StreamChanged(StreamState),

    /// The server described its capabilities (the `/api/v1/meta` answer).
    CapabilitiesLoaded(Capabilities),

    /// A signed-in session was established.
    SignedIn(Session),

    /// The session ended; clear everything scoped to it.
    SignedOut,

    /// A timeline page arrived.
    /// A page arrived from the instance: notifications, messages, people, saved, search.
    PageLoaded {
        kind: PageKind,
        items: PageItems,
        cursor: Option<String>,
        append: bool,
        /// When the instance answered, in Unix milliseconds.
        fetched_at: i64,
    },
    /// Merge conversations into the stored page, keeping their place.
    ///
    /// Muting and reading are answered one conversation at a time; replacing the page
    /// would drop the rest, and a local copy in the screen would be the second source
    /// of truth this store exists to remove.
    ConversationsUpserted { items: Vec<Conversation> },
    /// Merge live notifications into the stored page, newest first.
    ///
    /// A streaming notification arrives while a fresh page is held, so without this
    /// the page would hide it until its TTL expired; upserting by id keeps the screen
    /// current without dropping older notifications.
    NotificationsUpserted { items: Vec<Notification> },
    /// Drop one account from a people page.
    ///
    /// Unmuting is answered with nothing, so the row has to leave the stored page by
    /// name; refetching to find out would show the account that was just unmuted.
    PageAccountDropped { kind: PageKind, account: String },
    /// Marks a page as no longer trustworthy, so the next visit refetches it.
    ///
    /// The items stay: an offline or reconnecting client can still show what it had,
    /// it just cannot claim the page is current.
    PageStale { kind: PageKind },
    TimelineLoaded {
        /// Which timeline.
        which: Timeline,
        /// Hashtag for [`Timeline::Tag`].
        tag: Option<String>,
        /// The page.
        page: TimelinePage,
        /// Whether it extends the page already held or replaces it.
        append: bool,
    },

    /// Merges a fresh head page into a timeline without wiping scrolled history,
    /// recording a [`GapToken`](crate::GapToken) if disjoint.
    TimelineHeadMerged {
        /// Which timeline.
        which: Timeline,
        /// Hashtag for [`Timeline::Tag`].
        tag: Option<String>,
        /// The newly fetched head page.
        page: TimelinePage,
    },

    /// Fills one previously recorded gap inside a timeline.
    TimelineGapFilled {
        /// Which timeline.
        which: Timeline,
        /// Hashtag for [`Timeline::Tag`].
        tag: Option<String>,
        /// Identifier of the resolved gap.
        gap_id: u64,
        /// Fetched status ids.
        status_ids: Vec<String>,
        /// Continuation cursor if more items remain inside the gap.
        next_cursor: Option<String>,
    },

    /// Prepends one live status id to a held timeline, ignoring duplicates.
    TimelineLivePrepended {
        /// Which timeline.
        which: Timeline,
        /// Hashtag for [`Timeline::Tag`].
        tag: Option<String>,
        /// Live status id.
        status_id: String,
    },

    /// Statuses arrived (page body, thread, or a `status.update` event).
    ///
    /// Upsert, never replace: a status already on screen must keep its identity so
    /// scroll position and focus survive the update.
    StatusesUpserted {
        /// The statuses, in any order.
        statuses: Vec<Status>,
    },

    /// Accounts arrived (page embeds, or an author the client had not seen).
    AccountsUpserted {
        /// The accounts, in any order.
        accounts: Vec<Account>,
    },

    /// A status was deleted, by its author or by a moderator.
    ///
    /// The id leaves every page as well as the entity store: a page that kept it would
    /// render a hole, and a hole is worse than a shorter page.
    StatusRemoved(String),

    /// Every status authored by an account left the store because the viewer blocked it.
    ///
    /// The account entity itself stays, so the blocked profile can still be opened and
    /// unblocked. A status authored by the account and any boost or quote wrapper
    /// embedding it are removed together, from timelines and non-timeline pages alike.
    AccountStatusesRemoved {
        /// Account whose statuses should leave the store.
        account_id: String,
    },

    /// The viewer unblocked an account, so later statuses from it are accepted again.
    ///
    /// Previously removed statuses stay absent until a page or stream brings them back.
    AccountStatusesRestored {
        /// Account whose status suppression should be lifted.
        account_id: String,
    },

    /// A page's [`PaginationState`] changed.
    PaginationChanged {
        /// Page key whose pagination state updated.
        kind: PageKind,
        /// New pagination state.
        state: PaginationState,
    },

    /// The persistent offline send queue changed.
    SendQueueUpdated(SendQueueState),
}
