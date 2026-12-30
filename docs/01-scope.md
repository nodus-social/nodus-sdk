# 01 — Scope

Status: draft · Last revised: 2026-11-06 (decisions D10, D13, D14)

What belongs in this repository, what belongs in a consumer, and the rules that
keep the split from quietly collapsing. The architecture these constraints produce
is in [02-architecture.md](02-architecture.md).

## The three layers, one question

The contract and the client state live together because they are one question
asked at three layers:

- `nodus-shared`: the handshake and error envelope shared with the server;
- `nodus-client-core`: what *an instance* returns to both the sync worker and the
  browser;
- `nodus-client-sdk`: what the client *does* with both — session, timelines,
  streaming, cache policy.

The last one is the reason this repository is not a passive "contract". If state
lived in the client crate, the browser would own the only copy of pagination,
cache-expiry and optimistic-update rules, and the sync worker would grow a second
copy. Splitting state out is what lets the web client stay a renderer.

It also keeps the SDK honest: it must compile for `wasm32` *and* `x86_64` with no
framework dependency, so anything web-only cannot sneak in.

## What belongs in each crate

| Crate | Owns | Does not own |
| --- | --- | --- |
| `nodus-shared` | `Meta`, `CONTRACT_VERSION`, `MIN_CONTRACT_VERSION`, and the shared error envelope | HTTP, retries, any I/O |
| `nodus-client-core` | the instance domain model and `InstanceApi` / `Streaming`, action traits, instance and app-registration helpers | a chosen transport in the default build |
| `nodus-client-sdk` | `AppState`, `Command`, `Sdk<I, P, C>`, `Handle`, the three port traits, `SdkError` | rendering, routing, token custody |

Anything that would make one consumer's code the other's problem does not belong
here. The client renders what the server gives it; it owns no ranking or scoring.

## The client-side boundary

What the SDK owns, and therefore what the web client must not re-implement:

- session lifecycle (sign-in, sign-out, cache clear);
- timeline paging and cache policy (soft TTL, page caps);
- streaming socket state and reconnect bookkeeping;
- optimistic updates and their rollback.

What it explicitly does not do:

- ranking, scoring or candidate generation;
- rendering, sanitisation, routing, keyboard handling (web);
- token custody: the token is handed to a transport, never stored in `AppState`.

## The five invariants

These are the rules a change to `nodus-client-sdk` is reviewed against.

1. **One mutation path.** Views call `Sdk::dispatch(Command)`. There is no other
   way to change state, so "what can happen" is one enum, and every transition is
   testable without a browser.
2. **No framework types.** `Handle` is deliberately not a Leptos signal: this
   crate must compile for native tests. `web/crates/web/src/state/bridge.rs`
   adapts a handle to a revision signal in about forty lines.
3. **No tokens in state.** The token lives in the client's secret storage and is
   handed to the transport; a view that could read it is a view that could leak
   it. `Session` carries host, account id, `acct` and scopes — nothing else.
4. **No ranking math.** Ordering comes from the server. The client paginates and
   displays — not score.
5. **No I/O in `dispatch`.** It is synchronous, so a click can change the UI on
   the same frame.

## Deliberately not here

- **Ranking, similarity, candidate generation.** Those are server-side concerns;
  the client renders ordered results.
- **HTTP in the state crates.** `nodus-state` and `nodus-runtime` declare traits;
  the concrete `reqwest` / `gloo-net` transports live in `nodus-protocol`.
- **Framework types.** No Leptos, no `web-sys`, no DOM in the state machine.
- **Tokens in state.** See invariant 3.
- **A rendered UI, routes, or styles.** Those are
  [`web/docs/`](../../web/docs/README.md).

## Relationship to the Mastodon API

`nodus-client-core` models the parts of the instance API the client and the worker
both use. It is not a complete Mastodon client: missing endpoints are added when a
consumer needs one, in the same additive spirit (a new trait method with a
default-free requirement is a breaking change for 1.0, which is why the SDK stays
below 1.0 until the M3 parity matrix closes).
