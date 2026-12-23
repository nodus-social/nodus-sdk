//! Deciding whether a search query needs remote resolution.
//!
//! A search page for a profile link or a fully qualified handle has to ask the
//! instance to fetch the remote account; a plain word or hashtag must stay a
//! local search so typing does not trigger remote fetches.

/// Whether `query` names a remote profile or handle the instance must resolve.
///
/// Mastodon only fetches an unknown remote account when `resolve` is set, so a
/// link (`https://host/@user`) or a `user@host` / `@user@host` handle asks for it.
/// Bare words and `#hashtag` queries do not: resolving them would turn
/// search-as-you-type into remote fetches with nothing to fetch.
pub(super) fn search_needs_resolve(query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.contains("://") {
        return true;
    }
    trimmed
        .strip_prefix('@')
        .unwrap_or(trimmed)
        .split_once('@')
        .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
}

#[cfg(test)]
mod tests;
