# AGENTS.md — nodus-sdk

Client SDK workspace (Rust **edition 2024**). Owns shared wire models, Mastodon/Misskey/Nodus adapters, and the `AppState` & `Command` state machine. Renders no UI and owns no server DB.

## Key Rules & Invariants

- **Push order**: always push `nodus-sdk` **before** `recommender`, `nodus-backend`, and `web` (downstream CI checks out `sdk@main`).
- **Warnings & CI**: `warnings = { level = "deny", priority = -1 }` in `Cargo.toml` and `RUSTFLAGS: -D warnings` in `.github/workflows/ci.yml`.
- **Rust 1.101 lint hygiene**: keep `#[cfg(test)] mod tests` at the **bottom** of source files (`clippy::items_after_test_module`).
- **Version tags only**: pin GitHub Actions and Docker base images to verified latest version tags (never commit hashes or `@sha256:` digests) with `Swatinem/rust-cache`.
- **Media dimensions**: `crates/client-core/src/model/interaction.rs` parses `meta.original.{width,height}` with fallback to `meta.small.{width,height}` (float/0/negative-safe).
- **Nested status indexing**: `crates/runtime/src/sdk.rs` indexes nested `reblog` and `quote` statuses and authors on upsert.

## Local Checks

```bash
cargo fmt --all -- --check
RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
