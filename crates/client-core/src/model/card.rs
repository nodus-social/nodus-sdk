//! Link preview cards attached to a status.
//!
//! Nodus builds these cards for links, accounts and statuses found in a post's content.
//! They keep Mastodon's `PreviewCard` fields so an ordinary client still paints the
//! title, description and image, and add `kind` to distinguish the nested `account` or
//! `status` forms. A plain Mastodon instance sends the Mastodon fields without `kind` or a
//! nested preview, so every member here defaults.

use serde::{Deserialize, Serialize};

use super::{Account, CustomEmoji, Visibility};

/// Which richer preview a status card carries.
///
/// Nodus emits `"link"` for an ordinary web, photo or video card, `"account"` when the
/// card embeds a public [`Account`], and `"status"` when it embeds a compact
/// [`PreviewStatus`]. The backend never puts `"photo"` or `"video"` in `kind`: those live
/// in Mastodon's `type` member, which [`PreviewCard::card_type`] keeps. A Mastodon card
/// omits `kind`, so an absent member decodes as [`PreviewCardKind::Link`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewCardKind {
    /// An ordinary web, photo or video preview; the backend's generic `kind`.
    #[default]
    Link,
    /// Reserved for a producer that puts an image preview in `kind`.
    ///
    /// Nodus keeps that distinction in `type` ([`PreviewCard::card_type`]) and leaves
    /// `kind` as [`PreviewCardKind::Link`].
    Photo,
    /// Reserved for a producer that puts a video preview in `kind`.
    ///
    /// Nodus keeps that distinction in `type` ([`PreviewCard::card_type`]) and leaves
    /// `kind` as [`PreviewCardKind::Link`].
    Video,
    /// A card that embeds a nested public account (`"account"`).
    Account,
    /// A card that embeds a compact public status preview (`"status"`).
    Status,
    /// A kind this client does not know, e.g. one a newer server adds.
    #[serde(other)]
    Unknown,
}

/// The preview card a status carries when it links somewhere.
///
/// All Mastodon card members are kept, including `type` renamed to [`PreviewCard::card_type`]
/// because `kind` already names the Nodus discriminator. `image`, `image_description` and
/// `blurhash` serialise as explicit `null` when absent, matching the server; the optional
/// nested previews and favicon are omitted when absent.
// Partial equality only: the nested account may carry picture shapes with a float aspect.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewCard {
    /// The link the card previews.
    #[serde(default)]
    pub url: String,
    /// Card title, plain text.
    #[serde(default)]
    pub title: String,
    /// Card description, plain text.
    #[serde(default)]
    pub description: String,
    /// Mastodon's card type: `link`, `photo`, `video` or `rich`; Nodus uses it for the
    /// photo/video distinction that `kind` leaves as a link.
    #[serde(default, rename = "type")]
    pub card_type: String,
    /// Author name, when the page declares one.
    #[serde(default)]
    pub author_name: String,
    /// Author URL, when the page declares one.
    #[serde(default)]
    pub author_url: String,
    /// Provider name, e.g. the site name.
    #[serde(default)]
    pub provider_name: String,
    /// Provider origin URL.
    #[serde(default)]
    pub provider_url: String,
    /// Embed HTML, when the provider offers one.
    #[serde(default)]
    pub html: String,
    /// Image width in pixels, `0` when unknown.
    #[serde(default)]
    pub width: u64,
    /// Image height in pixels, `0` when unknown.
    #[serde(default)]
    pub height: u64,
    /// Preview image URL, when there is one.
    #[serde(default)]
    pub image: Option<String>,
    /// Alt text for the preview image, when one is declared.
    #[serde(default)]
    pub image_description: Option<String>,
    /// Embed URL, when the card plays inline.
    #[serde(default)]
    pub embed_url: String,
    /// Blurhash of the preview image, for a placeholder before it loads.
    #[serde(default)]
    pub blurhash: Option<String>,
    /// The Nodus discriminator: `link`, `account` or `status`; absent on a Mastodon card.
    #[serde(default)]
    pub kind: PreviewCardKind,
    /// The public account a `"account"` card previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    /// The compact public status a `"status"` card previews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<PreviewStatus>,
    /// The page's favicon URL, when one was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
}

/// The compact public status embedded in a `"status"` card.
///
/// A sensitive previewed status omits `content` and `content_text` so a client cannot
/// paint the body outside the content warning; the surrounding card's description carries
/// the spoiler text instead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewStatus {
    /// Instance-local id.
    #[serde(default)]
    pub id: String,
    /// Canonical URI, when the status has one.
    #[serde(default)]
    pub uri: String,
    /// Permalink to the status.
    #[serde(default)]
    pub url: String,
    /// When it was posted, RFC 3339.
    #[serde(default)]
    pub created_at: String,
    /// HTML body, absent on a sensitive card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Plain-text body, absent on a sensitive card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_text: Option<String>,
    /// Content warning, plain text.
    #[serde(default)]
    pub spoiler_text: String,
    /// Whether the body stays behind the content warning.
    #[serde(default)]
    pub sensitive: bool,
    /// Visibility level; an unknown or absent spelling reads as public.
    #[serde(default = "public_visibility")]
    pub visibility: Visibility,
    /// Author of the previewed status.
    pub account: Account,
    /// Attachments the previewed status carries, capped by the instance; absent when the
    /// post has no media or its content stays behind a sensitive warning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_attachments: Vec<PreviewMedia>,
    /// Custom emoji the previewed status declares for its text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emojis: Vec<CustomEmoji>,
}

/// One attachment carried by a `"status"` preview card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewMedia {
    /// Mastodon's media kind: `image`, `gifv`, `video`, `audio` or `unknown`.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// The attachment itself.
    #[serde(default)]
    pub url: String,
    /// A small rendition shown in the preview.
    #[serde(default)]
    pub preview_url: String,
    /// Alt text, when the author wrote one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Blurhash placeholder, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blurhash: Option<String>,
    /// Whether the attachment itself is sensitive.
    #[serde(default)]
    pub sensitive: bool,
}

fn public_visibility() -> Visibility {
    Visibility::Public
}
