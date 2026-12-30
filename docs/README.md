# Design documentation — SDK

Status: **draft** — written before implementation, expected to change as the
first vertical slice teaches us things. Each document carries its own status line.

`sdk` is a repository, not a service. It is both the **wire contract** between the
Nodus server and the client and the **source of truth for client state**: the
`/api/v1/meta` handshake, the instance surface transports implement, and the state
machine the web client renders.

| Crate | Purpose |
| --- | --- |
| `nodus-shared` | the shared wire contract (`Meta`, the error envelope, `CONTRACT_VERSION`). No I/O, no async, compiles for `wasm32` and `x86_64`. |
| `nodus-client-core` | protocol-neutral client model (`Status`, `Account`, `Notification`, `Page`, …), `InstanceApi`, and the action traits. |
| `nodus-protocol` | canonical Nodus REST/WS/SSE transport (`NodusInstance<T>`), capability negotiation, batch, state sync, and client-sync WS types. |
| `nodus-state` | observable state tree (`AppState`, `Handle`), `Command`, timelines, pagination, send queue, and sync indicator. |
| `nodus-runtime` | the client state machine `Sdk<I, P, C>`, `WeakSdk`, `SyncService`/`Driver`/`Scheduler`, the M0 shell and offline `SendQueue` runtime. |
| `nodus-client-sdk` | Nodus-first facade, `AnyInstance::for_protocol`, and re-exports. |
| `nodus-mastodon` / `nodus-misskey` | thin compatibility adapters built on `nodus-protocol`. |
| `nodus-persist` | cache port (`Persistence`, `CacheKey`), memory and schema-versioned wrappers. |

## Documents

| Doc | Contents |
| --- | --- |
| [01-scope.md](01-scope.md) | What belongs in each crate, what does not, the five invariants |
| [02-architecture.md](02-architecture.md) | The crates, the three ports, `Sdk<I, P, C>`, `Command`, the state tree |
| [03-contract.md](03-contract.md) | Contract versioning, coexistence, pinning via submodules, compatibility CI, failure modes |
| [04-roadmap.md](04-roadmap.md) | The SDK-facing slice of the milestones, and what is deferred |
| [05-ports.md](05-ports.md) | The ports, what a wrong implementation can and cannot break, and how to add one |
| [06-crates.md](06-crates.md) | Crate layout and feature gates |

## Where the rest of the design lives

```text
Nodus/            ← superproject: .devcontainer, .gitmodules, README
├── sdk/          nodus-client-sdk · docs/ ← you are here
└── web/          the Leptos client
```

- UI design — rendering, routes, sanitisation, quality budget, the parity
  matrix: [`web/docs/`](../../web/docs/README.md).

This repository is the seam between the server and the client: the wire format in
[03-contract.md](03-contract.md) is what the server serves and the client
consumes, and the state model in [02-architecture.md](02-architecture.md) is what
the client renders.

## Conventions

- Markdown, one H1 per file, numbered files, `Status:` line at the top.
- Cross-link with relative paths; never duplicate a table that lives elsewhere —
  link to it.
- Design changes land as a doc change first, then code.
- A statement about "the instance" means a third-party Mastodon-compatible server
  we do not control; treat its responses as untrusted input.
