use std::collections::BTreeMap;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{BASE64, db::LibraryEntry, path_part};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Voice {
    Block,
    Round,
    Book,
    Pixel,
}

/// Three colors and a typeface, shared by an Imprint's tile, its cover, its share card and the frame around it.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Look {
    pub paper: String,
    pub ink: String,
    pub pop: String,
    pub voice: Voice,
}

impl Look {
    fn readable(&self) -> bool {
        let (Some(paper), Some(ink), Some(_)) = (luminance(&self.paper), luminance(&self.ink), luminance(&self.pop)) else { return false };
        (paper.max(ink) + 0.05) / (paper.min(ink) + 0.05) >= 4.5
    }

    /// Whether the page is dark text on light paper, so /imp.css should be too.
    pub fn light(&self) -> bool {
        luminance(&self.paper) > luminance(&self.ink)
    }

    /// The color down the side of its Discord card.
    pub fn accent(&self) -> Option<u32> {
        rgb(&self.pop)
    }

    /// An Imprint without a look keeps the same one, picked from its name.
    pub fn from_seed(seed: u32) -> Self {
        let (paper, ink, pop, voice) = [
            ("#ff6a3d", "#2b0d05", "#ffe08a", Voice::Block),
            ("#8fd0ff", "#0b2540", "#ffffff", Voice::Round),
            ("#1d1b4b", "#ffe9a8", "#ffc93c", Voice::Pixel),
            ("#f3ead7", "#26301f", "#e2533a", Voice::Book),
            ("#ffa8c9", "#4a0b2c", "#fff2a8", Voice::Round),
            ("#b9e27c", "#1c3208", "#fffbe6", Voice::Book),
            ("#ffcf33", "#3b2600", "#fff6d1", Voice::Block),
        ][(seed % 7) as usize];
        Self { paper: paper.into(), ink: ink.into(), pop: pop.into(), voice }
    }
}

/// The value of a #rrggbb color.
fn rgb(color: &str) -> Option<u32> {
    let digits = color.strip_prefix('#').filter(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))?;
    u32::from_str_radix(digits, 16).ok()
}

/// WCAG relative luminance of a #rrggbb color.
fn luminance(color: &str) -> Option<f64> {
    let rgb = rgb(color)?;
    let channel = |shift: u32| {
        let value = f64::from((rgb >> shift) & 0xff) / 255.0;
        if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    Some(0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Card {
    pub title: String,
    summary: String,
    pub cover: Option<String>,
    pub look: Option<Look>,
}

const ARTWORK_BYTES: usize = 512 * 1024;

/// Whether a published file is a PNG, JPEG or WebP, as its name says, small enough for a cover or a card.
pub(super) fn artwork(path: &str, encoded: &str) -> bool {
    let kind = match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => return false,
    };
    encoded.len() <= ARTWORK_BYTES * 4 / 3 + 2
        && BASE64.decode(encoded).is_ok_and(|bytes| bytes.len() <= ARTWORK_BYTES && crate::image::image_type(&bytes) == Some(kind))
}

/// A share's poster, drawn by the launcher as a JPEG. Three quarters of a megabyte holds a detailed one.
pub(super) fn poster(encoded: &str) -> Option<Vec<u8>> {
    BASE64.decode(encoded).ok().filter(|bytes| bytes.len() <= 768 * 1024 && crate::image::image_type(bytes) == Some("image/jpeg"))
}

pub(super) fn read(files: &BTreeMap<String, String>) -> Result<String, String> {
    let Some(encoded) = files.get("imprint.json") else { return Ok(String::new()) };
    if encoded.len() > 5_464 {
        return Err("imprint.json must be at most 4 KiB.".into());
    }
    let raw = BASE64.decode(encoded).map_err(|_| "Can't read imprint.json.")?;
    if raw.len() > 4096 {
        return Err("imprint.json must be at most 4 KiB.".into());
    }
    let mut card: Card = serde_json::from_slice(&raw)
        .map_err(|_| "Use title, summary, and an optional cover and look (paper, ink, pop, and voice: block, round, book or pixel) in imprint.json.")?;
    let clean = |text: &str, max| !text.is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control);
    card.title = card.title.trim().to_owned();
    card.summary = card.summary.trim().to_owned();
    if !clean(&card.title, 60) || !clean(&card.summary, 140) {
        return Err("Use a title up to 60 characters and a summary up to 140 characters, each on one line.".into());
    }
    if card.look.as_ref().is_some_and(|look| !look.readable()) {
        return Err("Write look colors as #rrggbb, with enough contrast to read ink on paper (4.5:1).".into());
    }
    if let Some(path) = &card.cover {
        let published = path.len() <= 160 && path.split('/').all(path_part) && files.get(path).is_some_and(|encoded| artwork(path, encoded));
        if !published {
            return Err("Use a published PNG, JPEG or WebP under 512 KiB for the cover.".into());
        }
    }
    serde_json::to_string(&card).map_err(|e| e.to_string())
}

pub(super) fn title(slug: &str) -> String {
    slug.split('-')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            chars.next().unwrap_or_default().to_uppercase().to_string() + chars.as_str()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn listing(entry: &LibraryEntry, activity_origin: bool) -> Value {
    let card = entry.metadata.as_ref();
    let title = card.map(|card| card.title.clone()).unwrap_or_else(|| title(&entry.imprint.slug));
    let path = card.and_then(|card| card.cover.as_deref()).unwrap_or(super::thumbnail::FILE);
    let url = super::url(&entry.imprint);
    let cover = if activity_origin { format!("/_imprint/{}/v/{}/{path}", entry.imprint.id, entry.version) } else { format!("{url}v/{}/{path}", entry.version) };
    let mut view = json!({ "name": entry.imprint.slug, "title": title, "summary": card.map(|card| &card.summary),
      "cover":cover, "look": super::thumbnail::look(&entry.imprint.slug, card), "activity": entry.imprint.activity, "updated": entry.updated, "url": url });
    if let Some(tile) = &entry.tile {
        let face = tile.face.as_ref().map(|player| format!("/_imprint/{}/_imp/avatar/{player}", entry.imprint.id));
        view["tile"] = json!({ "text": tile.text, "face": face });
    }
    if activity_origin {
        view["id"] = json!(entry.imprint.id);
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_manifest_rejects_external_or_unsupported_artwork() {
        let mut files = BTreeMap::new();
        assert_eq!(read(&files).unwrap(), "");
        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":" Paper   Planes ","summary":"Fold and fly."}"#));
        let parsed: Value = serde_json::from_str(&read(&files).unwrap()).unwrap();
        assert_eq!(parsed["title"], "Paper   Planes");
        files.insert("cover.webp".into(), BASE64.encode(b"RIFFabcdWEBP"));
        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":"Planes","summary":"Fly.","cover":"cover.webp"}"#));
        let parsed: Value = serde_json::from_str(&read(&files).unwrap()).unwrap();
        assert_eq!(parsed["cover"], "cover.webp");

        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":"Planes","summary":"Fly.","cover":"https://elsewhere.test/art.png"}"#));
        assert!(read(&files).is_err());
        assert_eq!(title("paper-planes"), "Paper Planes");
    }

    #[test]
    fn a_poster_is_a_jpeg_of_limited_size() {
        let jpeg = |len: usize| BASE64.encode([&[0xFF, 0xD8, 0xFF][..], &vec![0; len - 3]].concat());
        assert!(poster(&jpeg(768 * 1024)).is_some());
        assert!(poster(&jpeg(768 * 1024 + 1)).is_none());
        assert!(poster(&BASE64.encode(b"<svg/>")).is_none() && poster("not base64!").is_none());
    }

    #[test]
    fn a_look_needs_real_colors_a_known_voice_and_readable_text() {
        let with = |look: &str| {
            let card = format!(r#"{{"title":"Planes","summary":"Fly.","look":{look}}}"#);
            read(&BTreeMap::from([("imprint.json".to_owned(), BASE64.encode(card))]))
        };
        let parsed: Value = serde_json::from_str(&with(r##"{"paper":"#8fd0ff","ink":"#0b2540","pop":"#ffffff","voice":"round"}"##).unwrap()).unwrap();
        assert_eq!(parsed["look"]["voice"], "round");
        for look in [
            r##"{"paper":"#8fd0ff","ink":"#ffffff","pop":"#0b2540","voice":"round"}"##,
            r##"{"paper":"red","ink":"#0b2540","pop":"#ffffff","voice":"round"}"##,
            r##"{"paper":"#8fd0ff","ink":"#0b2540","pop":"#fff\"/>","voice":"round"}"##,
            r##"{"paper":"#8fd0ff","ink":"#0b2540","pop":"#ffffff","voice":"comic"}"##,
        ] {
            assert!(with(look).is_err(), "{look}");
        }
        assert!((0..7).all(|seed| Look::from_seed(seed).readable()));
        let look = |paper: &str, ink: &str| Look { paper: paper.into(), ink: ink.into(), pop: "#c8452f".into(), voice: Voice::Book };
        assert!(look("#f4e9cf", "#33241a").light() && !look("#1d1b4b", "#ffe9a8").light());
        assert_eq!(look("#f4e9cf", "#33241a").accent(), Some(0xC8452F));
    }
}
