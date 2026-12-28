//! Filters over the REST transport.

use crate::actions::FilterActions;
use crate::model::{Filter, FilterAction, FilterContext, FilterDraft};
use crate::rest::{RestInstance, Transport};
use crate::{Error, Result};

impl<T: Transport> FilterActions for RestInstance<T> {
    type Error = Error;

    async fn filters(&self) -> Result<Vec<Filter>> {
        let url = self.url("/api/v2/filters")?;
        self.fetch(self.get(url)).await
    }

    async fn create_filter(&self, draft: &FilterDraft) -> Result<Filter> {
        let url = self.url("/api/v2/filters")?;
        let body = draft_json(draft)?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }

    async fn update_filter(&self, id: &str, draft: &FilterDraft) -> Result<Filter> {
        let url = self.url_segments(&["api", "v2", "filters", id])?;
        let body = draft_json(draft)?;
        self.fetch(self.put_body(url, body)).await
    }

    async fn delete_filter(&self, id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v2", "filters", id])?;
        // The body of a delete is empty, so it cannot be decoded as the deleted object.
        self.send_empty(self.delete(url)).await
    }
}

/// One phrase in the JSON body a v2 filter write carries.
#[derive(serde::Serialize)]
struct KeywordBody<'a> {
    keyword: &'a str,
    whole_word: bool,
}

/// The JSON body a v2 filter create or update sends.
///
/// Nodus reads the phrases as `keywords`; Mastodon reads the same list as
/// `keywords_attributes`. Sending both lets one request set phrases on either server,
/// and each ignores the name it does not know. `expires_in` is a JSON integer, which is
/// what both servers deserialize it as, rather than the text a form could only carry.
#[derive(serde::Serialize)]
struct FilterBody<'a> {
    title: &'a str,
    context: &'a [FilterContext],
    filter_action: FilterAction,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in: Option<i64>,
    keywords: &'a [KeywordBody<'a>],
    keywords_attributes: &'a [KeywordBody<'a>],
}

/// The JSON body the v2 filter endpoints expect.
///
/// Each phrase is an object carrying its own `whole_word` rather than one flag at the
/// top level, because that is the shape the API parses; a phrase containing a comma is
/// therefore safe too, where joining the list on a comma would split it in two.
fn draft_json(draft: &FilterDraft) -> Result<Vec<u8>> {
    let keywords: Vec<KeywordBody<'_>> = draft
        .keywords
        .iter()
        .map(|keyword| KeywordBody {
            keyword,
            whole_word: draft.whole_word,
        })
        .collect();
    // The draft holds the seconds as text because the form encoding could only carry
    // text; the JSON body wants the integer. An empty value means "no expiry", the same
    // reading the server gives it.
    let expires_in = match draft.expires_in.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(seconds) => Some(seconds.parse::<i64>().map_err(|_| {
            Error::Decode(format!("expires_in must be whole seconds: {seconds:?}"))
        })?),
    };
    let body = FilterBody {
        title: &draft.title,
        context: &draft.context,
        filter_action: draft.filter_action,
        expires_in,
        keywords: &keywords,
        keywords_attributes: &keywords,
    };
    serde_json::to_vec(&body).map_err(|error| Error::Decode(error.to_string()))
}
