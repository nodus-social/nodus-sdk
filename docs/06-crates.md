# Crate layout

The repository follows a single Nodus-first dependency direction: `nodus-protocol`
owns the canonical HTTP/WS/SSE transports and Nodus endpoints, compatibility adapters
(`nodus-mastodon`, `nodus-misskey`) build on top of `nodus-protocol`, and no crate
depends on a UI framework.

```text
Clients (web, mobile, desktop, bots)
        │
        ▼
nodus-client-sdk  ──►  nodus-runtime  ──►  nodus-state  ──►  nodus-shared
        │                  │
        │                  ├──► nodus-persist
        │                  └──► nodus-discovery
        │
        └──► nodus-protocol (canonical Nodus REST/WS/SSE + extensions; default features empty)
                   ▲       ▲
                   │       │
            nodus-mastodon  nodus-misskey   (thin adapters; zero downgrade)
                   │       │
                   └───┬───┘
                       ▼
                nodus-client-core   (model, traits, commands, DOD projections)
```

| Crate | Depends on | Responsibility |
| --- | --- | --- |
| `nodus-shared` | nothing | Wire contract for the Nodus recommendation API. |
| `nodus-client-core` | serde, url | Canonical client model (`Account`, `Status`, `Emoji`, `Media`), `InstanceApi`, `SyncApi`, profile query models, compact DOD index projections (`StatusIndexEntry`, `AccountIndexEntry`). |
| `nodus-protocol` | client-core, url, optional reqwest / gloo-net+web-sys | Canonical Nodus client (`NodusInstance<T>`, `NodusHttpInstance`, `NodusBrowserInstance`), pagination/error primitives, `capabilities`/`batch`/`sync_root`/`sync_diff` (native + `wasm32`), typed events. Empty default features. |
| `nodus-mastodon` | client-core, nodus-protocol | Thin Mastodon adapter (`MastodonInstance<T>`): sanitizes Nodus-only params (`only_replies`, `sort`, `offset:`) and falls back to local DOD filter/sort projections. |
| `nodus-misskey` | client-core, nodus-protocol | Thin Misskey adapter (`MisskeyInstance<T>`, `MisskeyHttpInstance`, `MisskeyBrowserInstance`) reusing `nodus-protocol::rest` (`Token`, retry/body constants, `Transport`). |
| `nodus-state` | client-core, nodus-protocol, shared | Observed state tree (`AppState`, `Handle` batching/key-subs, `VectorDiff`), `LinkedChunk`/`GapToken`, `CacheLimits`/`LruIndex`, `PaginationState`, `SendQueueState`, `SyncIndicator`. |
| `nodus-runtime` | state, persist, discovery | `Sdk<I, D, P, C>`, `WeakSdk`, `SyncService`/`Driver`/`Scheduler` (with `OnlineState` and jittered backoff), offline `SendQueue` runtime, and shells. |
| `nodus-client-sdk` | runtime, nodus-protocol, optional adapters | Nodus-first facade exporting `AnyInstance::for_protocol` and re-exporting transports/adapters. |
| `nodus-discovery` | state, shared | Nodus recommendation API transport. |
| `nodus-persist` | state, serde | Cache port (`Persistence`, `CacheKey`), `MemoryPersistence`, and schema-versioned TTL-aware `VersionedPersistence<P>`. |

## Feature gates

`nodus-client-sdk` defaults to **both** compatibility adapters so external client
authors get full Nodus + Mastodon + Misskey support out of the box:

```toml
# Full Nodus + Mastodon + Misskey (default)
nodus-client-sdk = { path = "../sdk/crates/client-sdk" }

# Lean Nodus-only build
nodus-client-sdk = { path = "../sdk/crates/client-sdk", default-features = false }
```

- `default = ["mastodon", "misskey"]`.
- `mastodon`: enables `nodus-mastodon` and `AnyInstance::Mastodon` / `nodus_client_sdk::mastodon`.
- `misskey`: enables `nodus-misskey` and `AnyInstance::Misskey` / `nodus_client_sdk::misskey`.
- `native`: enables `reqwest` and `nodus-protocol/native` (`HttpInstance`, `NodusHttpInstance`, `NodusClient`).
- `wasm`: enables `nodus-protocol/wasm` (`BrowserInstance`, `NodusBrowserInstance`).

`nodus-protocol` itself has **empty default features** so `nodus-state` and
`nodus-runtime` never pull in `reqwest` or `web-sys`.

## Why `nodus-client-core` and not `nodus-core`

The recommender already uses `nodus-core` for its own domain/ranking types. Keeping
the client package distinct (`nodus-client-core`) means a single process can link
both without two crates claiming the same Rust crate name.

Server-side `ActivityPub` and federation primitives live in the sibling
`nodus-server-sdk` repository, not here.
