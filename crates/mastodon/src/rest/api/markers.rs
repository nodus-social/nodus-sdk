//! Reading positions, over the REST transport.

use std::collections::BTreeMap;

use crate::actions::MarkerActions;
use crate::model::{MarkerTimeline, MarkerUpdate, Markers};
use crate::rest::{RestInstance, Transport};
use crate::{Error, Result};

/// One timeline's new position, in the JSON object `POST /api/v1/markers` takes.
#[derive(serde::Serialize)]
struct MarkerBody<'a> {
    last_read_id: &'a str,
    /// Left out rather than written as `null`: the server types the version as an
    /// optional integer and reads an omitted one as "the instance decides".
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
}

impl<T: Transport> MarkerActions for RestInstance<T> {
    type Error = Error;

    async fn markers(&self, timelines: &[MarkerTimeline]) -> Result<Markers> {
        let mut url = self.url("/api/v1/markers")?;
        {
            let mut pairs = url.query_pairs_mut();
            for timeline in timelines {
                pairs.append_pair("timeline[]", timeline.as_str());
            }
        }
        self.fetch(self.get(url)).await
    }

    async fn save_markers(&self, updates: &[MarkerUpdate]) -> Result<Markers> {
        let url = self.url("/api/v1/markers")?;
        // The body is one object keyed by timeline — a `BTreeMap<String, MarkerInput>` on
        // the server — which no form encoding can spell, so it travels as JSON.
        let body: BTreeMap<&str, MarkerBody<'_>> = updates
            .iter()
            .map(|update| {
                (
                    update.timeline.as_str(),
                    MarkerBody {
                        last_read_id: &update.last_read_id,
                        version: update.version,
                    },
                )
            })
            .collect();
        let body = serde_json::to_vec(&body).map_err(|error| Error::Decode(error.to_string()))?;
        self.fetch(self.post_body(url, "application/json", body))
            .await
    }
}
