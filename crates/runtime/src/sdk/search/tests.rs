//! Unit tests for the remote-resolution rule.

use super::search_needs_resolve;

#[test]
fn links_and_qualified_handles_need_resolution() {
    for query in [
        "https://misskey.io/@coffee_oishii",
        "http://localhost:3000/@someone",
        "  https://example.social/users/alice  ",
        "alice@remote.test",
        "@alice@remote.test",
        "  @alice@remote.test  ",
    ] {
        assert!(search_needs_resolve(query), "expected {query:?} to resolve");
    }
}

#[test]
fn bare_words_and_hashtags_stay_local() {
    for query in [
        "rust",
        "#rust",
        "coffee_oishii",
        "  rust  ",
        "",
        "@alice",
        "alice@",
        "@alice@",
        "@@remote.test",
    ] {
        assert!(
            !search_needs_resolve(query),
            "expected {query:?} not to resolve"
        );
    }
}
