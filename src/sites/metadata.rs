use std::collections::BTreeMap;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{BASE64, db::CatalogEntry, path_part};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Game,
    Tool,
    Guide,
    Site,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Card {
    title: String,
    summary: String,
    kind: Kind,
    cover: Option<String>,
}

const COVER_BYTES: usize = 512 * 1024;

pub(super) fn read(files: &BTreeMap<String, String>) -> Result<String, String> {
    let Some(encoded) = files.get("imprint.json") else { return Ok(String::new()) };
    if encoded.len() > 5_464 {
        return Err("imprint.json must be at most 4 KiB.".into());
    }
    let raw = BASE64.decode(encoded).map_err(|_| "Can't read imprint.json.")?;
    if raw.len() > 4096 {
        return Err("imprint.json must be at most 4 KiB.".into());
    }
    let mut card: Card =
        serde_json::from_slice(&raw).map_err(|_| "Use title, summary, kind (game, tool, guide or site), and an optional cover in imprint.json.")?;
    let clean = |text: &str, max| !text.is_empty() && text.chars().count() <= max && !text.chars().any(char::is_control);
    card.title = card.title.trim().to_owned();
    card.summary = card.summary.trim().to_owned();
    if !clean(&card.title, 60) || !clean(&card.summary, 140) {
        return Err("Use a title up to 60 characters and a summary up to 140 characters, each on one line.".into());
    }
    if let Some(path) = &card.cover {
        let ext = path.rsplit_once('.').map(|(_, ext)| ext).unwrap_or_default();
        let image = if path.len() <= 160 && path.split('/').all(path_part) && matches!(ext, "png" | "jpg" | "jpeg" | "webp") {
            files.get(path).filter(|encoded| encoded.len() <= COVER_BYTES * 4 / 3 + 2).and_then(|encoded| BASE64.decode(encoded).ok())
        } else {
            None
        };
        let valid = image.as_deref().is_some_and(|image| {
            image.len() <= COVER_BYTES
                && match ext {
                    "png" => image.starts_with(b"\x89PNG\r\n\x1a\n"),
                    "jpg" | "jpeg" => image.starts_with(b"\xff\xd8\xff"),
                    _ => image.starts_with(b"RIFF") && image.get(8..12) == Some(b"WEBP"),
                }
        });
        if !valid {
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

pub(super) fn listing(entry: &CatalogEntry, activity_origin: bool) -> Value {
    let card = entry.metadata.as_ref();
    let title = card.map(|card| card.title.clone()).unwrap_or_else(|| title(&entry.site.slug));
    let kind = card.map(|card| card.kind).unwrap_or(if entry.site.activity { Kind::Game } else { Kind::Site });
    let cover = card.and_then(|card| card.cover.as_ref()).map(|cover| {
        if activity_origin {
            format!("/_game/{}/v/{}/{cover}", entry.site.id, entry.version)
        } else {
            format!("{}v/{}/{cover}", super::url(&entry.site), entry.version)
        }
    });
    let mut view = json!({ "name": entry.site.slug, "title": title, "summary": card.map(|card| &card.summary), "kind":kind,
      "cover":cover, "activity": entry.site.activity, "updated": entry.updated });
    if activity_origin {
        view["id"] = json!(entry.site.id);
    } else {
        view["url"] = json!(super::url(&entry.site));
        view["version"] = json!(entry.version);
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
        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":" Paper   Planes ","summary":"Fold and fly.","kind":"game"}"#));
        let parsed: Value = serde_json::from_str(&read(&files).unwrap()).unwrap();
        assert_eq!(parsed["title"], "Paper   Planes");
        files.insert("cover.webp".into(), BASE64.encode(b"RIFFabcdWEBP"));
        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":"Planes","summary":"Fly.","kind":"game","cover":"cover.webp"}"#));
        let parsed: Value = serde_json::from_str(&read(&files).unwrap()).unwrap();
        assert_eq!(parsed["cover"], "cover.webp");

        files.insert("imprint.json".into(), BASE64.encode(br#"{"title":"Planes","summary":"Fly.","kind":"game","cover":"https://elsewhere.test/art.png"}"#));
        assert!(read(&files).is_err());
        assert_eq!(title("paper-planes"), "Paper Planes");
    }
}
