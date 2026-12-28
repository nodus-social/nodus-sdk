# AGENTS.md — nodus-sdk

Client SDK workspace (Rust **edition 2024**, MSRV **1.85**). Nodus-first HTTP/WS/SSE client (`nodus-protocol`), thin Mastodon/Misskey compatibility adapters, and the `AppState` & `Command` state machine. Renders no UI and owns no server DB.

## Key Rules & Invariants

- **Nodus-first hierarchy**: `crates/nodus` (`nodus-protocol`) is the canonical source of truth for REST/WS/SSE transports (`NodusInstance<T>`, `NodusHttpInstance`, `NodusBrowserInstance`, native + `wasm32` `capabilities`/`batch`/`sync_root`/`sync_diff`). Keep its default features **empty** so `nodus-state` and `nodus-runtime` never pull in `reqwest` or `web-sys`.
- **Thin adapters, zero downgrade**: `crates/mastodon` (`nodus-mastodon`) and `crates/misskey` (`nodus-misskey`) build on top of `nodus-protocol`. `nodus-client-sdk` sets `default = ["mastodon", "misskey"]` so external client authors get all three protocols via `AnyInstance::for_protocol`; `default-features = false` provides a lean Nodus-only build.
- **Push order**: always push `nodus-sdk` **before** `recommender`, `nodus-backend`, and `web` (downstream CI checks out `sdk@main`).
- **Warnings, MSRV & CI**: `warnings = { level = "deny", priority = -1 }` and `missing_debug_implementations = "deny"` in `Cargo.toml`, `RUSTFLAGS: -D warnings` in `.github/workflows/ci.yml`, `clippy::pedantic = "warn"`. Do **not** use `Option::map_or_default` (MSRV 1.85) or `if cond { return false; } true` (Rust 1.100 `clippy::needless_bool`).
- **Rust 1.101 lint hygiene**: keep `#[cfg(test)] mod tests` at the **bottom** of source files (`clippy::items_after_test_module`).
- **Version tags only**: pin GitHub Actions and Docker base images to verified latest version tags (never commit hashes or `@sha256:` digests) with `Swatinem/rust-cache`.
- **Media dimensions**: `crates/client-core/src/model/interaction.rs` parses `meta.original.{width,height}` with fallback to `meta.small.{width,height}` (float/0/negative-safe).
- **Nested status indexing**: `crates/runtime/src/sdk.rs` indexes nested `reblog` and `quote` statuses and authors on upsert inside `AppState::batch`.

## Local Checks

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
