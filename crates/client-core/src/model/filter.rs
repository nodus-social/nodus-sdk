//! Filters: what a reader asked never to see, or to see behind a warning.
//!
//! Mastodon applies filters on the server for timelines and notifications, but a client
//! that renders a thread from cached statuses must be able to answer the same question
//! itself — so the matching rule lives here, next to the data, rather than in a view.

use serde::{Deserialize, Serialize};

/// Where a filter applies. Mastodon calls these "contexts".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterContext {
    Home,
    Notifications,
    Public,
    Thread,
    Account,
    /// A context a newer instance added, e.g. one this client does not render yet.
    ///
    /// Kept rather than rejected: `/api/v2/filters` lists every context of every filter in
    /// one array, so one unfamiliar name would fail the whole filter list.
    #[serde(other)]
    Unknown,
}

impl FilterContext {
    /// Every context, in the order the API documents them.
    pub const ALL: [Self; 5] = [
        Self::Home,
        Self::Notifications,
        Self::Public,
        Self::Thread,
        Self::Account,
    ];

    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Notifications => "notifications",
            Self::Public => "public",
            Self::Thread => "thread",
            Self::Account => "account",
            // Never sent back: the server chose it, we only failed to recognise it.
            Self::Unknown => "unknown",
        }
    }

    /// What to call this in a sentence.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Home => "Home and lists",
            Self::Notifications => "Notifications",
            Self::Public => "Public timelines",
            Self::Thread => "Conversations",
            Self::Account => "Profiles",
            Self::Unknown => "Other",
        }
    }
}

impl core::fmt::Display for FilterContext {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What to do with a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterAction {
    /// Show the post behind a warning the reader can open.
    #[default]
    Warn,
    /// Drop the post entirely.
    Hide,
    /// Mastodon 4.4's spelling for "blur the media and hide the text until clicked".
    ///
    /// It is the stronger half of `warn` — the post is there, behind a click — so it
    /// renders as a warning rather than being dropped like `hide`.
    Blur,
    /// An action a newer instance added.
    ///
    /// Read as a warning: `warn` is the API's own default, and hiding a post this client
    /// does not understand would silently delete content the reader never filtered out.
    #[serde(other)]
    Unknown,
}

impl FilterAction {
    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Hide => "hide",
            Self::Blur => "blur",
            // Never sent back: the server chose it, we only failed to recognise it.
            Self::Unknown => "unknown",
        }
    }
}

/// One phrase a filter matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterKeyword {
    pub id: String,
    pub keyword: String,
    #[serde(default)]
    pub whole_word: bool,
}

/// A filter, as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filter {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub context: Vec<FilterContext>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub filter_action: FilterAction,
    #[serde(default)]
    pub keywords: Vec<FilterKeyword>,
}

impl Filter {
    /// Whether this filter was meant for `context`.
    pub fn applies_to(&self, context: FilterContext) -> bool {
        self.context.contains(&context)
    }

    /// Whether any of this filter's phrases occur in `text`.
    ///
    /// `text` should be the plain text of a post, not its HTML — markup would let a
    /// phrase match across a tag boundary and warn about something nobody wrote.
    pub fn matches(&self, text: &str) -> bool {
        let haystack = text.to_lowercase();
        self.keywords.iter().any(|keyword| {
            let needle = keyword.keyword.trim().to_lowercase();
            if needle.is_empty() {
                return false;
            }
            if keyword.whole_word {
                contains_word(&haystack, &needle)
            } else {
                haystack.contains(&needle)
            }
        })
    }
}

/// `needle` occurs in `haystack` with a non-word character on both sides.
fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(found) = haystack[start..].find(needle) {
        let at = start + found;
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        let bounded = |character: Option<char>| {
            character.is_none_or(|inner| !(inner.is_alphanumeric() || inner == '_'))
        };
        if bounded(before) && bounded(after) {
            return true;
        }
        let Some(ch) = haystack[at..].chars().next() else {
            break;
        };
        start = at + ch.len_utf8();
    }
    false
}

/// A filter being created or edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterDraft {
    pub title: String,
    pub context: Vec<FilterContext>,
    pub filter_action: FilterAction,
    /// Seconds until expiry, as the API wants it.
    pub expires_in: Option<String>,
    pub keywords: Vec<String>,
    pub whole_word: bool,
}

impl FilterDraft {
    /// A new filter that matches everywhere and warns rather than hides.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            context: FilterContext::ALL.to_vec(),
            filter_action: FilterAction::Warn,
            expires_in: None,
            keywords: Vec::new(),
            whole_word: false,
        }
    }

    /// Restrict the filter to these contexts.
    #[must_use]
    pub fn contexts(mut self, context: Vec<FilterContext>) -> Self {
        self.context = context;
        self
    }

    /// Choose between warning and hiding.
    #[must_use]
    pub fn action(mut self, action: FilterAction) -> Self {
        self.filter_action = action;
        self
    }

    /// Set the phrases this filter matches.
    #[must_use]
    pub fn keywords(mut self, keywords: Vec<String>) -> Self {
        self.keywords = keywords;
        self
    }

    /// Require whole words only.
    #[must_use]
    pub fn whole_word(mut self, whole_word: bool) -> Self {
        self.whole_word = whole_word;
        self
    }
}

/// A filter as instances before 4.0 keep it: one phrase, not a list of keywords.
///
/// The v1 shape is still served by every instance, and an older one serves nothing else,
/// so a client that can only read v2 shows an empty filter list against it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterV1 {
    pub id: String,
    #[serde(default)]
    pub phrase: String,
    #[serde(default)]
    pub context: Vec<FilterContext>,
    #[serde(default)]
    pub expires_at: Option<String>,
    /// v1's name for "hide instead of warn".
    #[serde(default)]
    pub irreversible: bool,
    #[serde(default)]
    pub whole_word: bool,
}

impl FilterV1 {
    /// Whether this filter was meant for `context`.
    #[must_use]
    pub fn applies_to(&self, context: FilterContext) -> bool {
        self.context.contains(&context)
    }

    /// The v2 spelling of this filter's action.
    ///
    /// v1 has only `irreversible`, so a filter written there reads as `Hide` when it is
    /// set and `Warn` otherwise; that is the whole of the field's meaning.
    #[must_use]
    pub const fn action(&self) -> FilterAction {
        if self.irreversible {
            FilterAction::Hide
        } else {
            FilterAction::Warn
        }
    }

    /// Whether this filter's phrase occurs in `text`.
    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        let haystack = text.to_lowercase();
        let needle = self.phrase.trim().to_lowercase();
        if needle.is_empty() {
            return false;
        }
        if self.whole_word {
            contains_word(&haystack, &needle)
        } else {
            haystack.contains(&needle)
        }
    }
}

/// A v1 filter being created or edited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterV1Draft {
    pub phrase: String,
    pub context: Vec<FilterContext>,
    /// Seconds until expiry, as the API wants it.
    pub expires_in: Option<String>,
    pub irreversible: bool,
    pub whole_word: bool,
}

impl FilterV1Draft {
    /// A filter matching everywhere, warning rather than hiding.
    #[must_use]
    pub fn new(phrase: impl Into<String>) -> Self {
        Self {
            phrase: phrase.into(),
            context: FilterContext::ALL.to_vec(),
            expires_in: None,
            irreversible: false,
            whole_word: false,
        }
    }

    /// Restrict the filter to these contexts.
    #[must_use]
    pub fn contexts(mut self, context: Vec<FilterContext>) -> Self {
        self.context = context;
        self
    }

    /// Choose between warning and hiding.
    #[must_use]
    pub const fn action(mut self, action: FilterAction) -> Self {
        self.irreversible = matches!(action, FilterAction::Hide);
        self
    }

    /// Require whole words only.
    #[must_use]
    pub const fn whole_word(mut self, whole_word: bool) -> Self {
        self.whole_word = whole_word;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(action: FilterAction, keywords: &[(&str, bool)]) -> Filter {
        Filter {
            id: "1".into(),
            title: "test".into(),
            context: vec![FilterContext::Home],
            expires_at: None,
            filter_action: action,
            keywords: keywords
                .iter()
                .map(|(keyword, whole)| FilterKeyword {
                    id: "k".into(),
                    keyword: (*keyword).into(),
                    whole_word: *whole,
                })
                .collect(),
        }
    }

    #[test]
    fn a_phrase_matches_without_case() {
        let filter = filter(FilterAction::Warn, &[("Wordle", false)]);
        assert!(filter.matches("everyone is playing wordle again"));
    }

    #[test]
    fn a_whole_word_does_not_match_inside_a_longer_one() {
        let filter = filter(FilterAction::Warn, &[("cat", true)]);
        assert!(!filter.matches("concatenate"));
        assert!(filter.matches("a cat, sitting"));
        assert!(filter.matches("cat"));
        assert!(filter.matches("the cat's toy"));
    }

    #[test]
    fn a_whole_word_finds_overlapping_match_after_non_boundary_prefix() {
        let filter = filter(FilterAction::Warn, &[("a#a", true)]);
        assert!(filter.matches("xa#a#a"));
        assert!(filter.matches("éa#a#a"));
        assert!(!filter.matches("xa#a#ax"));
    }

    #[test]
    fn an_empty_phrase_matches_nothing() {
        let filter = filter(FilterAction::Warn, &[("   ", false)]);
        assert!(!filter.matches("anything at all"));
    }

    #[test]
    fn a_filter_only_applies_to_its_own_contexts() {
        let filter = filter(FilterAction::Hide, &[("spoiler", false)]);
        assert!(filter.applies_to(FilterContext::Home));
        assert!(!filter.applies_to(FilterContext::Public));
    }

    #[test]
    fn the_default_action_is_a_warning() {
        assert_eq!(FilterAction::default(), FilterAction::Warn);
    }

    #[test]
    fn a_v1_filter_reads_irreversible_as_hide() {
        let filter: FilterV1 =
            serde_json::from_str(r#"{"id":"1","phrase":"spoiler","irreversible":true}"#)
                .expect("v1 filter");
        assert_eq!(filter.action(), FilterAction::Hide);
        assert!(filter.matches("a spoiler"));
    }

    #[test]
    fn a_v1_draft_writes_the_action_as_irreversible() {
        assert!(
            FilterV1Draft::new("x")
                .action(FilterAction::Hide)
                .irreversible
        );
        assert!(
            !FilterV1Draft::new("x")
                .action(FilterAction::Warn)
                .irreversible
        );
    }

    #[test]
    fn mastodon_44_blur_reads_as_a_warning() {
        // 4.4 added `blur`, which the client had never heard of; the filter list must
        // still decode and the post must stay visible behind its warning.
        let filter: Filter = serde_json::from_str(
            r#"{"id":"4","title":"Spoilers","context":["home"],"filter_action":"blur","keywords":[{"id":"k","keyword":"spoiler"}]}"#,
        )
        .expect("a blur filter is a legal payload");
        assert_eq!(filter.filter_action, FilterAction::Blur);
        assert_eq!(FilterAction::Blur.as_str(), "blur");
        assert_eq!(
            judge(
                std::slice::from_ref(&filter),
                "a spoiler",
                FilterContext::Home
            ),
            Verdict::Warn("Spoilers".to_owned())
        );
    }

    #[test]
    fn an_unfamiliar_action_or_context_does_not_fail_the_filter_list() {
        // An instance may add a context or action before this client knows it; neither
        // may take the rest of `/api/v2/filters` down with it.
        let filter: Filter = serde_json::from_str(
            r#"{"id":"5","title":"Future","context":["home","carrier_pigeon"],"filter_action":"quarantine","keywords":[]}"#,
        )
        .expect("unknown names are a legal payload");
        assert_eq!(
            filter.context,
            vec![FilterContext::Home, FilterContext::Unknown]
        );
        assert!(filter.applies_to(FilterContext::Home));
        // The context this client never asks about is the only one the filter does not
        // claim, so an unfamiliar name widens nothing the reader sees.
        assert!(!filter.applies_to(FilterContext::Public));
        assert_eq!(filter.filter_action, FilterAction::Unknown);
        assert_eq!(FilterContext::Unknown.as_str(), "unknown");
    }
}

/// What the saved filters say about one post.
///
/// Lives beside the matcher rather than in a view because every renderer must reach the
/// same conclusion: a thread assembled from cache and a timeline served from a page all
/// have to answer "does this reader want to see this?" identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No filter matched.
    Visible,
    /// A filter matched and asked for a warning; the string names it.
    Warn(String),
    /// A filter matched and asked for the post to disappear.
    Hidden,
}

/// Judges one post's text against the filters meant for `context`.
///
/// A matched filter wins over an unmatched one, and a hide wins over a warn: if any
/// filter says "never show me this", another filter's milder opinion must not override it.
/// The text judged is the post's plain text plus its content warning, never the HTML — a
/// phrase must not match across a tag boundary that nobody typed.
#[must_use]
pub fn judge(filters: &[Filter], text: &str, context: FilterContext) -> Verdict {
    let mut warned: Option<String> = None;
    for filter in filters {
        if !filter.applies_to(context) || !filter.matches(text) {
            continue;
        }
        match filter.filter_action {
            FilterAction::Hide => return Verdict::Hidden,
            FilterAction::Warn | FilterAction::Blur | FilterAction::Unknown => {
                warned.get_or_insert_with(|| filter.title.clone());
            }
        }
    }
    warned.map_or(Verdict::Visible, Verdict::Warn)
}

#[cfg(test)]
mod verdict_tests {
    use super::{Filter, FilterAction, FilterContext, FilterKeyword, Verdict, judge};

    fn filter(action: FilterAction, keyword: &str, context: FilterContext) -> Filter {
        Filter {
            id: "1".to_owned(),
            title: "Spoilers".to_owned(),
            context: vec![context],
            expires_at: None,
            filter_action: action,
            keywords: vec![FilterKeyword {
                id: "1".to_owned(),
                keyword: keyword.to_owned(),
                whole_word: false,
            }],
        }
    }

    #[test]
    fn a_matching_hide_removes_the_post() {
        let filters = [filter(FilterAction::Hide, "spoiler", FilterContext::Home)];
        assert_eq!(
            judge(&filters, "a spoiler", FilterContext::Home),
            Verdict::Hidden
        );
    }

    #[test]
    fn a_hide_beats_a_warn() {
        let filters = [
            filter(FilterAction::Warn, "spoiler", FilterContext::Home),
            filter(FilterAction::Hide, "spoiler", FilterContext::Home),
        ];
        assert_eq!(
            judge(&filters, "a spoiler", FilterContext::Home),
            Verdict::Hidden
        );
    }

    #[test]
    fn a_warn_names_its_filter_and_a_foreign_context_is_ignored() {
        let filters = [filter(FilterAction::Warn, "spoiler", FilterContext::Thread)];
        assert_eq!(
            judge(&filters, "a spoiler", FilterContext::Thread),
            Verdict::Warn("Spoilers".to_owned())
        );
        assert_eq!(
            judge(&filters, "a spoiler", FilterContext::Home),
            Verdict::Visible
        );
    }

    #[test]
    fn an_unmatched_post_is_visible() {
        let filters = [filter(FilterAction::Hide, "spoiler", FilterContext::Home)];
        assert_eq!(
            judge(&filters, "nothing to see", FilterContext::Home),
            Verdict::Visible
        );
    }
}
