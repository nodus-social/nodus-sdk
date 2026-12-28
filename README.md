# nodus-client-sdk

The client SDK for Nodus and the fediverse: one state machine, one shared model,
and protocol adapters for ActivityPub, Mastodon and Misskey. It knows nothing about
how a client looks.

The client is deliberately split in two:

| Project | Owns |
| --- | --- |
| `sdk` (this repository) | Session, timelines, feed, streaming status, cache policy, transport traits, the Mastodon domain types |
| `web` | Rendering that state, and turning user input into commands |
| `recommender` | Recommendations, sync, storage |

The web client renders SDK state and dispatches commands. It does not fetch, cache,
paginate or decide *what* to show — otherwise the same logic would exist twice (once
for the browser, once for the sync worker) and drift.

## Crates

| Crate | Purpose |
| --- | --- |
| `nodus-shared` | Wire contract with our recommendation API (`AccountFeed`, `EventBatch`, `Meta`, errors). No I/O, no async, compiles for `wasm32` and `x86_64`. |
| `nodus-client-core` | Implementation-agnostic model (`Actor`, `Post`, `Notification`, `Page`, …), the `InstanceApi`/`SyncApi` traits, and the command vocabulary. Mastodon's `Account`/`Status` names remain aliases. |
| `nodus-protocol` | Canonical Nodus client protocol, REST/WS/SSE transports (`NodusInstance<T>`, `NodusHttpInstance`, `NodusBrowserInstance`), capability negotiation, batch requests, state sync, and typed events. Empty default features keep state crates transport-free. |
| `nodus-mastodon` | Thin Mastodon REST compatibility adapter (`MastodonInstance<T>`) built on `nodus-protocol`, sanitizing Nodus-only params and falling back to local DOD filter/sort projections. |
| `nodus-misskey` | Thin Misskey API compatibility adapter (`MisskeyInstance<T>`, `MisskeyHttpInstance`, `MisskeyBrowserInstance`) built on `nodus-protocol::rest`. |
| `nodus-persist` | Cache port (`Persistence`, `CacheKey`), `MemoryPersistence`, and schema-versioned TTL-aware `VersionedPersistence<P>`. |
| `nodus-state` | Observable state tree (`AppState`, `Handle` with `batch`/`set_if_changed`/per-key subs, `VectorDiff`), `LinkedChunk`/`GapToken`, bounded LRU `CacheLimits`, `PaginationState`, `SendQueueState`, and `SyncIndicator`. |
| `nodus-runtime` | The state machine (`Sdk<I, D, P, C>`, `WeakSdk`), `SyncService`/`Driver`/`Scheduler` (with `OnlineState` and jittered backoff), and offline `SendQueue` runtime. |
| `nodus-client-sdk` | Nodus-first facade (`default = ["mastodon", "misskey"]`, `default-features = false` for Nodus-only), `AnyInstance::for_protocol`, and re-exports. |

## Nodus-first, with Mastodon & Misskey adapters

`nodus-protocol` is the **source of truth** for HTTP/WS/SSE transports, pagination,
error mapping, and every endpoint Nodus supports (including native and `wasm32`
`capabilities`, `batch`, `sync_root`, and `sync_diff`). Both `nodus-mastodon` and
`nodus-misskey` are thin compatibility adapters built on top of `nodus-protocol`
with zero functionality downgrade:

- **Nodus (`NodusInstance<T>`)**: full server-side SQL profile post/follow filtering, sorting, offset cursors, batch calls, state sync, and capabilities.
- **Mastodon (`MastodonInstance<T>`)**: strips Nodus-only query params (`only_replies`, `sort`, `offset:`) so plain Mastodon servers never return HTTP 400, and applies compact DOD local filter/sort fallback so callers keep working filters and sorting.
- **Misskey (`MisskeyInstance<T>`)**: reuses `nodus-protocol::rest` (`Token`, `DEFAULT_RETRY_AFTER_S`, `MAX_ERROR_BODY`, `Transport`) and exposes `Capabilities::misskey()`, `MisskeyHttpInstance`, and `MisskeyBrowserInstance`.
- **`AnyInstance<T>`**: always-compiled Nodus-first polymorphic transport (`AnyInstance::for_protocol(proto, instance, token, transport)`).

Default `nodus-client-sdk` features enable both adapters (`default = ["mastodon", "misskey"]`)
so external client authors get full fediverse compatibility out of the box; pass
`default-features = false` for a lean Nodus-only build.

## State-machine maturity (`matrix-rust-sdk` parity)

- **`LinkedChunk` & `GapToken`**: `TimelinePage::merge_head` preserves scrolled history, stitches overlapping refreshes seamlessly, records explicit gaps when disjoint, and fills gaps via `Sdk::fill_timeline_gap`.
- **Bounded LRU caches**: `CacheLimits`, `LruIndex`, and `Sdk::evict_caches` cap unpinned pages, statuses, and accounts while pinning active timelines and open pages.
- **Coalesced reactive diffs**: `Handle::batch`, `Handle::set_if_changed`, `AppState::batch`, `Handle::subscribe_key`, `Handle::subscribe_key_diffs`, and `VectorDiff` prevent redundant whole-app repaints.
- **First-class pagination & dedup**: `PaginationState`, `Sdk::paginate_next`, and SDK-owned `in_flight_pages` / `in_flight_timelines` RAII drop guards eliminate duplicate bridge requests.
- **Persistent offline `SendQueue`**: `SendErrorKind` (`Transient`/`Permanent`), exponential backoff, `wedged` queue blocking, dependent-action parent rewriting (`parent_txn_id`), cascading `abort_with_dependents`, `unwedge`, flush concurrency guard, and remote-echo reconciliation.
- **Versioned cache & sync lifecycle**: `VersionedPersistence<P>` (`CacheEnvelope` schema version + TTL + corrupt eviction), `SyncService` + `OnlineState` + `jittered_backoff`, `SyncIndicator` show/hide hysteresis, and `WeakSdk` (`Sdk::downgrade`) to prevent `Rc` callback cycles.
- **Data-oriented projections**: compact `StatusIndexEntry` and bitflag `AccountIndexEntry` drive local filter/sort (`project_{status,account}_indices`) without cloning entities.

## Ports (traits) and generics

`Sdk` is generic over four ports, so the same logic runs in the browser, in native
tests, and in tooling:

```rust
pub struct Sdk<I, D, P, C> { /* ... */ }

//  I: InstanceApi — the Mastodon instance surface
//  D: Discovery   — our recommendation API
//  P: Persistence — cache (memory, IndexedDB, …)
//  C: Clock       — time, so tests are deterministic
```

| Port | Methods (summary) | wasm implementation | native implementation |
| --- | --- | --- | --- |
| `InstanceApi` | timelines, notifications, status/context, account, follow, post, delete | `gloo-net` (M1) | `reqwest` (M1, sync worker) |
| `Discovery` | `meta`, `feed`, `refresh`, `send_events`, `set_sync` | `gloo-net` (M1) | `reqwest` (M1) |
| `Persistence` | `load`, `store`, `remove`, `clear` over bytes | IndexedDB (M1) | memory / filesystem (tests) |
| `Clock` | `now_unix_millis` | system clock | `FixedClock` in tests |

Two ports for two planes on purpose: the instance is the user's data plane
(failures break timelines) and `Discovery` is our discovery plane (failures only
weaken the Feed tab). Keeping them separate is why
`SdkError::Instance` and `SdkError::Discovery` are distinct and why
`SdkError::is_discovery_only()` can exist.

[`InstanceApi`]: crates/client-core/src/api.rs
[`Sdk<I, D, P, C>`]: crates/client-sdk/src/sdk.rs
[`AppState`]: crates/client-sdk/src/state.rs
[`Command`]: crates/client-sdk/src/command.rs

## State model

State is a tree of `Handle<T>` — `Rc<RefCell<T>>` plus a subscriber list:

```text
AppState
├── capabilities: Handle<Capabilities>
├── session:      Handle<Option<Session>>                       // host, account id, acct, scopes — never the token
├── sync:         Handle<Option<SyncConsent>>
├── stream:       Handle<StreamState>                           // Disconnected | Connecting | Connected | Reconnecting{..} | Stopped
├── feed:         Handle<FeedState>                             // items, cursor, generated_at, degraded, dismissed
├── posts:        Handle<PostFeedState>
├── timelines:    Handle<HashMap<TimelineKey, TimelinePage>>    // status ids, cursor, LinkedChunk gaps
├── pages:        Handle<HashMap<PageKind, PageEntry>>
├── paginators:   Handle<HashMap<PageKind, PaginationState>>
├── statuses:     Handle<HashMap<String, Status>>               // LRU-bounded entity store
├── accounts:     Handle<HashMap<String, Account>>              // LRU-bounded entity store
└── send_queue:   Handle<SendQueueState>                        // persistent FIFO queue + local echoes
```

Rules that keep it honest:

1. **One mutation path.** Views call `Sdk::dispatch(Command)`. There is no other
   way to change state, so "what can happen" is one enum, and every transition is
   testable without a browser.
2. **No framework types.** `Handle` is deliberately not a Leptos signal: this crate
   must compile for native tests. `web/crates/web/src/state/bridge.rs` adapts a
   handle to a revision signal in about forty lines.
3. **No tokens in state.** The token lives in the client's secret storage and is
   handed to the transport; a view that could read it is a view that could leak it.
4. **No ranking math.** Ordering comes from the server. The client may dismiss,
   paginate and explain — not score.
5. **No I/O in `dispatch`.** It is synchronous, so a click can change the UI on the
   same frame.

## How consumers depend on this repository

The three projects are submodules of one superproject (`Nodus`), so this
checkout always sits at `../sdk` relative to `recommender` and `web`. Consumers use
plain path dependencies:

```toml
nodus-shared      = { path = "../sdk/crates/shared",      version = "0.1.0" }
nodus-protocol    = { path = "../sdk/crates/nodus",       version = "0.1.0" } # add features = ["native"] or ["wasm"]
nodus-client-sdk  = { path = "../sdk/crates/client-sdk",  version = "0.1.0" } # default = ["mastodon", "misskey"]
```

Why paths and not `git = "https://…"`:

* the superproject pins the exact commit of this repository (a gitlink), so a
  `Cargo.lock` plus a gitlink is one reproducible state, not two;
* no second copy of the sources in `~/.cargo/git`, so `clippy` in the SDK and
  `clippy` in the client see the same files;
* edits across the boundary (SDK change + client change) are one commit set instead
  of an unmerged pair waiting on a push;
* offline builds and CI caching stay simple.

Git dependencies become the right answer when an *external* consumer appears that
is not part of this superproject; see [03-contract.md](docs/03-contract.md) for the
pinning and versioning rules that already cover that case.

## Building

```bash
cargo fmt --all -- --check
RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets -- -D warnings
RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets --all-features -- -D warnings
RUSTFLAGS="-D warnings" cargo clippy -p nodus-client-sdk --no-default-features --all-targets -- -D warnings
RUSTFLAGS="-D warnings" cargo clippy -p nodus-protocol --features wasm --target wasm32-unknown-unknown -- -D warnings
RUSTFLAGS="-D warnings" cargo clippy -p nodus-mastodon --features wasm --target wasm32-unknown-unknown -- -D warnings
RUSTFLAGS="-D warnings" cargo clippy -p nodus-misskey --features wasm --target wasm32-unknown-unknown -- -D warnings
cargo test --workspace --all-features
```

The `wasm32` check matters: this repository is compiled for both targets, and a
dependency that only builds on one of them is a bug. The `--features native` commands
matter too: the native probe in `nodus-client-sdk` sits behind a non-default feature,
so without them its code and tests are compiled and run by nothing.

## Status

M0 (this commit): state, commands, ports, error model, and the pure state
transitions, with tests. Transports, streaming, IndexedDB and the sync of feed
impressions arrive in M1/M2; see [docs/04-roadmap.md](docs/04-roadmap.md).

See [docs/03-contract.md](docs/03-contract.md) for the contract and versioning
rules, [docs/02-architecture.md](docs/02-architecture.md) for the state model, and
[`web/docs/03-data-layer.md`](../web/docs/03-data-layer.md) for how the client uses
the ports.

## Trademark

Nodus is not affiliated with, endorsed by, or sponsored by Mastodon GmbH.
"Mastodon" is a trademark of Mastodon GmbH and is used in this repository only
to describe compatibility; it is deliberately absent from the crate name
(`nodus-client-core`, not `mastodon-*`). See
[`recommender/docs/11-trademark.md`](../recommender/docs/11-trademark.md).
