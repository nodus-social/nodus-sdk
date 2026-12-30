# 02 — Architecture

Status: draft · Last revised: 2026-11-07

The state machine and the ports it runs on. The crate split is below; the
boundary rules are in [01-scope.md](01-scope.md), and the wire contract is in
[03-contract.md](03-contract.md).

## Crate layout

| Crate | Owns | Depends on |
| --- | --- | --- |
| `nodus-shared` | `Meta`, contract versions, and the shared API error envelope | — |
| `nodus-client-core` | canonical domain model (`Status`, `Account`, `Page`, `LocalId`, …), traits (`InstanceApi`, `SyncApi`, `Streaming`), action traits, profile query models, and compact DOD projections (`StatusIndexEntry`, `AccountIndexEntry`) | `shared`, `serde`, `serde_json`, `thiserror`, `url` |
| `nodus-protocol` | canonical Nodus client & extensions: `/api/v1/meta` capabilities, `batch`, `sync_root`, `sync_diff` (native + `wasm32`), typed events, and **one** REST/WS/SSE implementation (`NodusInstance<T>`) over `Transport` (`HttpInstance` / `NodusHttpInstance` with `native`, `BrowserInstance` / `NodusBrowserInstance` with `wasm`). Default features are empty. | `client-core`, `shared`, `serde`, `serde_json`, `url`, `thiserror`, optional `reqwest` / `gloo-net`+`web-sys` |
| `nodus-mastodon` | thin Mastodon compatibility adapter (`MastodonInstance<T>`) over `nodus-protocol`, sanitizing Nodus-only params and falling back to local DOD filter/sort | `client-core`, `nodus-protocol` |
| `nodus-misskey` | thin Misskey compatibility adapter (`MisskeyInstance<T>`) reusing `nodus-protocol::rest` (`Token`, retry/body constants, `Transport`) | `client-core`, `nodus-protocol` |
| `nodus-persist` | cache port (`Persistence`, `CacheKey`, `PersistenceError`), `MemoryPersistence`, and schema-versioned TTL-aware `VersionedPersistence<P>` | `state`, `serde` |
| `nodus-state` | observable state tree (`AppState`, `Handle` with `batch`/`set_if_changed`/per-key subs, `VectorDiff`), `LinkedChunk`/`GapToken`, `CacheLimits`/`LruIndex`, `PaginationState`, `SendQueueState`, `SyncIndicator`, `Command` | `client-core`, `nodus-protocol`, `serde` |
| `nodus-runtime` | the state machine `Sdk<I, P, C>`, `WeakSdk`, `SyncService`/`Driver`/`Scheduler` (`OnlineState`, `jittered_backoff`), `Clock`, offline `SendQueue` runtime, M0 shell (`Unavailable*`), `SdkError` | `state`, `client-core`, `persist`, `nodus-protocol` |
| `nodus-client-sdk` | Nodus-first facade (`default = ["mastodon", "misskey"]`), `AnyInstance::for_protocol`, and re-exports | `runtime`, `state`, `persist`, `nodus-protocol`, `shared`, optional `mastodon`/`misskey` |

The arrows point one way:

```text
nodus-client-sdk (facade) ──▶ nodus-runtime ──▶ nodus-state
        │                    ├──▶ nodus-persist ──▶ nodus-state
        │                    └──▶ nodus-client-core ◀── nodus-protocol ◀── nodus-shared
        ├──▶ nodus-protocol (canonical Nodus REST/WS/SSE + extensions)
        ├──▶ nodus-mastodon ──▶ nodus-protocol (thin compat adapter)
        └──▶ nodus-misskey  ──▶ nodus-protocol (thin compat adapter)
```

`persist` → `state` (not the other way) because `CacheKey::Timeline` names a
`Timeline`: the cache key vocabulary has to see the state vocabulary, while state
never sees the cache.

The rule that makes the split hold: **a crate that reads or owns state never talks
to the network.** `state` and `persist` have no HTTP dependency, so a `wasm32`
surface and a native build share exactly the same state code. The
`#[cfg(feature = "wasm")]` / `#[cfg(target_arch = "wasm32")]` switches live in
`nodus-protocol` (and the thin adapters) — the crates that actually choose a
transport.

## One state machine, one instance plane

```text
                    ┌──────────────────────────────┐
   browser input ──▶│  Sdk::dispatch(Command)      │──▶ AppState (Handles)
                    └──────────────────────────────┘         │
                              ▲                              │ subscribe
        async methods ────────┘                              ▼
   sign_in / load_timeline / …                          views render state
        │
        └────────────────── InstanceApi ──▶ the user's instance
                                    ▲
                              Streaming
```

`InstanceApi` is the single data-plane port. Capability negotiation goes through
`InstanceApi::meta()`, which returns the server's `/api/v1/meta` document when it
publishes one and `None` on plain Mastodon/Misskey servers (the SDK then applies
that protocol's baseline).

## The three ports

`Sdk` is generic over three ports, so the same logic runs in the browser, in native
tests, and in tooling:

```rust
pub struct Sdk<I, P, C> {
    instance: I,
    persistence: P,
    clock: C,
    state: AppState,
}

//  I: InstanceApi — the instance surface
//  P: Persistence — cache (memory, IndexedDB, …)
//  C: Clock       — time, so tests are deterministic
```

| Port | Methods | wasm implementation | native implementation |
| --- | --- | --- | --- |
| `InstanceApi` | reads, writes, and `meta` | `gloo-net` (M1) | `reqwest` (M1, sync worker) |
| `Persistence` | `load`, `store`, `remove`, `clear` over bytes | IndexedDB (M1) | memory / filesystem (tests) |
| `Clock` | `now_unix_millis` | system clock | `FixedClock` in tests |

Details that constrain implementations:

- The trait methods return `impl Future` rather than being `async fn`, so the
  returned future stays nameable and the browser and native transports satisfy the
  same declaration without `async-trait` boxing.
- `InstanceApi::Error` is the transport's own error type; the SDK maps it into
  `SdkError::Instance` at its boundary, so an implementation never translates into
  an enum it does not own.
- `Streaming` is a separate trait in `nodus-client-core` with one method,
  `subscribe(kind)`. Streaming is optional — the sync worker polls, the browser
  streams, tests do neither — so it is not a method on `InstanceApi`. The
  implementation owns reconnection; the SDK only observes `StreamState`.
- `Persistence` values cross the port as bytes, so the port does not know every
  cached type and adapters do not know `serde`. Keys are coarse (`CacheKey`:
  `Timeline { host, account_id, which, tag }`, `Statuses { host, account_id }`,
  `Notifications { host, account_id }`, `Accounts { host }`, `Emoji { host }`,
  `Drafts { host, account_id }`, `SendQueue { host, account_id }`), so an adapter
  can evict a whole class without scanning.
- The M0 shell wires the ports to stand-ins: `shell_sdk()` returns
  `Sdk<UnavailableBackend, MemoryPersistence, SystemClock>`, and `Unavailable`
  fails every call with `no transport wired yet (M0 shell)` so a view that depends
  on network data fails loudly instead of rendering nothing.

## `Command` is the only mutation path

`Sdk::dispatch(Command)` is synchronous and is the single way state changes. The
enum is the complete vocabulary:

| Variant | Effect |
| --- | --- |
| `StreamChanged(StreamState)` | sets the streaming socket state |
| `CapabilitiesLoaded(Capabilities)` | records the `/api/v1/meta` answer |
| `SignedIn(Session)` | stores the session; when `(host, account_id)` changes, bumps the session epoch and clears session-scoped state |
| `SignedOut` | bumps the session epoch and clears session, capabilities, stream, timelines, statuses, pages and accounts (one notification each field) |
| `TimelineLoaded { which, tag, page, append }` | inserts/replaces or appends one page keyed by `(which, tag)` |
| `TimelineHeadMerged { which, tag, page }` | merges a fresh head page without wiping scrolled history, recording a `GapToken` if disjoint |
| `TimelineGapFilled { which, tag, gap_id, status_ids, next_cursor }` | fills a previously recorded gap and stitches adjacent chunks |
| `TimelineLivePrepended { which, tag, status_id }` | prepends a live status id to a held timeline, skipping duplicates |
| `PageLoaded { kind, items, cursor, append, fetched_at }` | replaces or extends a non-timeline page |
| `PaginationChanged { kind, state }` | updates `PaginationState` (`Idle`, `LoadingFirstPage`, `LoadingMore`, `HitEnd`, `Error`) |
| `SendQueueUpdated(SendQueueState)` | replaces the persistent offline send queue and optimistic local echoes |

Every async loader captures the session epoch before awaiting and discards its
completion if the account changed meanwhile; `ensure_page` also re-checks the held
page's cursor after awaiting, so a continuation fetched against a replaced cursor
cannot clobber a refreshed page.

## The state tree

State is a tree of `Handle<T>` — `Rc<RefCell<T>>` plus a subscriber list:

```text
AppState
├── capabilities: Handle<Capabilities>
├── session:      Handle<Option<Session>>                       // host, account id, acct, scopes — never the token
├── stream:       Handle<StreamState>                           // Disconnected | Connecting | Connected | Reconnecting{attempt} | Stopped
├── timelines:    Handle<HashMap<TimelineKey, TimelinePage>>    // status ids, max_id, LinkedChunk gaps
├── pages:        Handle<HashMap<PageKind, PageEntry>>
├── paginators:   Handle<HashMap<PageKind, PaginationState>>
├── statuses:     Handle<HashMap<String, Status>>               // LRU-bounded entity store
├── accounts:     Handle<HashMap<String, Account>>              // LRU-bounded entity store
└── send_queue:   Handle<SendQueueState>                        // persistent FIFO queue + local echoes
```

- `TimelineKey` is `(Timeline, Option<String>)`, where `Timeline` is `Home`,
  `Local`, `Federated`, `Tag`, `Account(String)` or `List(String)`;
  `TimelineRequest::<'_>::key()` builds it, so "tag timeline without a tag" is
  unrepresentable rather than a runtime check.
- `TimelinePage` holds `status_ids`, `max_id`, and `gaps: Vec<GapToken>` — ids,
  cursors, and gap markers backed by `LinkedChunk`, never status bodies. Bodies
  live in the LRU-bounded `statuses` store (`CacheLimits`).
- `Handle<T>` supports `batch` (RAII notification coalescing across multi-step
  updates), `set_if_changed`, `subscribe_key`, and `subscribe_key_diffs`
  (`VectorDiff`), avoiding whole-app invalidations. `AppState::batch` coalesces
  across `statuses`, `accounts`, `pages`, `timelines`, `paginators`, and
  `send_queue`.
- `WeakSdk` (`Sdk::downgrade`) breaks `Rc<Sdk>` cycles inside long-lived browser
  callbacks (stream sinks, timers), while `SyncService` + `Driver` + `SyncIndicator`
  coordinate offline pauses, jittered exponential backoff, auth-expiry halts, and
  show/hide indicator hysteresis.
- `Session` deliberately has no token field: the token lives in the client's
  secret storage and is handed to the transport on demand.

## Errors

`SdkError<I>` carries the instance transport error unchanged:

| Variant | Meaning |
| --- | --- |
| `Instance(I)` | the instance rejected or failed the request |
| `Persistence(PersistenceError)` | the cache failed (`Unavailable`, `Corrupt`, `Serde`) |
| `NotSignedIn` | the operation needs a session and there is none |

The contract version rules are in [03-contract.md](03-contract.md).

## Why this compiles for both targets

Nothing in `nodus-state`, `nodus-persist` or `nodus-runtime` depends on `reqwest`,
`web-sys`, `gloo-net` or a runtime. The wasm build injects HTTP (`BrowserInstance`)
and IndexedDB; the native test build injects scripted doubles; the state machine
and its transitions are identical in both. Only `nodus-protocol` and the thin
adapters carry a `cfg(feature = "wasm")` / `cfg(target_arch = "wasm32")` switch.
That is the property the `wasm32` CI check protects — see
[03-contract.md](03-contract.md#compatibility-ci).
