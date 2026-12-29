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
    let without_scheme = if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("acct:"))
    {
        &trimmed[5..]
    } else {
        trimmed
    };
    without_scheme
        .strip_prefix('@')
        .unwrap_or(without_scheme)
        .split_once('@')
        .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
}

#[cfg(test)]
mod tests;
