//! Featured tags and instance rules over the REST transport.

use crate::actions::HighlightActions;
use crate::model::{FeaturedTag, LocalId, Rule};
use crate::rest::{RestInstance, Transport};
use crate::{Error, Result};

impl<T: Transport> HighlightActions for RestInstance<T> {
    type Error = Error;

    async fn featured_tags(&self, id: &LocalId) -> Result<Vec<FeaturedTag>> {
        let url = self.url_segments(&["api", "v1", "accounts", &id.0, "featured_tags"])?;
        self.fetch(self.get(url)).await
    }

    async fn feature_tag(&self, name: &str) -> Result<FeaturedTag> {
        let url = self.url("/api/v1/featured_tags")?;
        // The endpoint reads a `Json<FeatureTagForm>` body, so the name goes as a JSON
        // object; a form-encoded name is refused with 415.
        let body = serde_json::json!({ "name": name.trim_start_matches('#') });
        let request = self.post_body(url, "application/json", body.to_string().into_bytes());
        self.fetch(request).await
    }

    async fn unfeature_tag(&self, id: &str) -> Result<()> {
        let url = self.url_segments(&["api", "v1", "featured_tags", id])?;
        // The answer is an empty body, so decoding it as an object would turn a
        // successful removal into a parse failure.
        self.send_empty(self.delete(url)).await
    }

    async fn rules(&self) -> Result<Vec<Rule>> {
        let url = self.url("/api/v1/instance/rules")?;
        self.fetch(self.get(url)).await
    }
}
