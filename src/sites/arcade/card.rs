//! One Discord card for Imprints: lead with an optional result, not a game-specific template.

use base64::Engine as _;
use nanocode_http::StatusCode as Status;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    db::Db,
    discord::Id,
    sites::{BASE64, db::Site, path_part},
};

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Input {
    Text(String),
    Card(Fields),
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fields {
    title: Option<String>,
    headline: Option<String>,
    detail: Option<String>,
    image: Option<Art>,
    version: Option<i32>,
    action: Option<Action>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Art {
    path: String,
    alt: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Open,
    Play,
}

#[derive(Serialize)]
pub(super) struct Artwork {
    path: String,
    alt: String,
}

#[derive(Serialize)]
pub(super) struct Card {
    title: String,
    headline: Option<String>,
    detail: Option<String>,
    image: Option<Artwork>,
    #[serde(skip)]
    open: bool,
}

fn line(value: Option<String>, max: usize, multiline: bool) -> Result<Option<String>, Status> {
    let Some(value) = value else { return Ok(None) };
    let trimmed = value.trim();
    if trimmed.encode_utf16().count() > max || trimmed.chars().any(|c| c.is_control() && !(multiline && c == '\n')) {
        return Err(Status::BAD_REQUEST);
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

fn title(slug: &str) -> String {
    slug.split('-').filter(|part| !part.is_empty()).map(|part| format!("{}{}", part[..1].to_ascii_uppercase(), &part[1..])).collect::<Vec<_>>().join(" ")
}

impl Card {
    pub(super) async fn read(db: &Db, site: &Site, input: Option<Input>) -> Result<Self, Status> {
        let fields = match input {
            None => Fields::default(),
            Some(Input::Text(text)) => Fields { detail: Some(text), ..Fields::default() },
            Some(Input::Card(fields)) => fields,
        };
        let title = line(fields.title, 100, false)?.unwrap_or_else(|| title(&site.slug));
        let headline = line(fields.headline, 100, false)?.filter(|h| !h.eq_ignore_ascii_case(&title));
        let detail =
            line(fields.detail, 400, true)?.filter(|d| !d.eq_ignore_ascii_case(&title) && !headline.as_ref().is_some_and(|h| h.eq_ignore_ascii_case(d)));
        let image = if let Some(image) = fields.image {
            let alt = line(Some(image.alt), 160, false)?.ok_or(Status::BAD_REQUEST)?;
            let path = image.path.strip_prefix("./").unwrap_or(&image.path);
            let version = fields.version.filter(|n| *n > 0).ok_or(Status::BAD_REQUEST)?;
            if path.len() > 256 || !path.split('/').all(path_part) {
                return Err(Status::BAD_REQUEST);
            }
            let ext = path.rsplit_once('.').map(|(_, ext)| ext).ok_or(Status::BAD_REQUEST)?;
            if !matches!(ext, "png" | "jpg" | "jpeg" | "webp") {
                return Err(Status::BAD_REQUEST);
            }
            let Some((_, data)) = db.site_file(&site.id, Some(version), path).await.map_err(|_| Status::SERVICE_UNAVAILABLE)? else {
                return Err(Status::BAD_REQUEST);
            };
            if data.len() > 512 * 1024 * 4 / 3 + 2 {
                return Err(Status::PAYLOAD_TOO_LARGE);
            }
            let image = BASE64.decode(data).map_err(|_| Status::BAD_REQUEST)?;
            let good = match ext {
                "png" => image.starts_with(b"\x89PNG\r\n\x1a\n"),
                "jpg" | "jpeg" => image.starts_with(b"\xff\xd8\xff"),
                _ => image.starts_with(b"RIFF") && image.get(8..12) == Some(b"WEBP"),
            };
            if !good || image.len() > 512 * 1024 {
                return Err(Status::BAD_REQUEST);
            }
            Some(Artwork { path: format!("/_game/{}/v/{version}/{path}", site.id), alt })
        } else {
            None
        };
        Ok(Self { title, headline, detail, image, open: matches!(fields.action, Some(Action::Open)) })
    }

    pub(super) fn discord(&self, site: &Site, user: Option<Id>, nonce: &str) -> Value {
        // Each component owns its formatting; neither titles nor results can add another card heading.
        let literal = |text: &str| {
            let mut out = String::new();
            for c in text.chars() {
                if "\\*_~`|#>[]".contains(c) {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        };
        let mut blocks = vec![json!({"type":10,"content":format!("**{}**", literal(&self.title))})];
        if let Some(headline) = &self.headline {
            blocks.push(json!({"type":10,"content":format!("# {}", literal(headline))}));
        }
        if let Some(detail) = &self.detail {
            blocks.push(json!({"type":10,"content":literal(detail)}));
        }
        if let Some(image) = &self.image {
            blocks.push(json!({"type":12,"items":[{"media":{"url":format!("{}{}", super::WEB, image.path)},"description":image.alt}]}));
        }
        if let Some(user) = user {
            blocks.push(json!({"type":10,"content":format!("-# Shared by <@{user}>")}));
        }
        let mut actions = crate::actions::open_site_row(site, true);
        if self.open && site.activity {
            actions["components"][0]["label"] = json!("Open");
        }
        blocks.push(actions);
        json!({
            "flags": crate::discord::components::FLAG,
            "components": [{"type":17, "accent_color": 0xC4A9F2, "components":blocks}],
            "allowed_mentions": { "parse": [] },
            "nonce": format!("is{nonce}"),
            "enforce_nonce": true,
        })
    }
}
