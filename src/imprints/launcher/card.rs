//! One Discord card for Imprints: lead with an optional result, not a game-specific template.

use nanocode_http::StatusCode as Status;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    db::Db,
    discord::Id,
    imprints::{
        db::Imprint,
        metadata::{self, Look},
        path_part, thumbnail,
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fields {
    title: Option<String>,
    headline: Option<String>,
    detail: Option<String>,
    image: Option<Art>,
    version: i32,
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
    image: Artwork,
    look: Look,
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

impl Card {
    pub(super) async fn read(db: &Db, imprint: &Imprint, fields: Fields) -> Result<Self, Status> {
        let version = fields.version;
        let Some(published) = db.imprint_card(&imprint.id, Some(version)).await.map_err(|_| Status::SERVICE_UNAVAILABLE)? else {
            return Err(Status::BAD_REQUEST);
        };
        let published = published.as_ref();
        let title = line(fields.title, 100, false)?.unwrap_or_else(|| published.map_or_else(|| metadata::title(&imprint.slug), |card| card.title.clone()));
        let headline = line(fields.headline, 100, false)?.filter(|h| !h.eq_ignore_ascii_case(&title));
        let detail =
            line(fields.detail, 400, true)?.filter(|d| !d.eq_ignore_ascii_case(&title) && !headline.as_ref().is_some_and(|h| h.eq_ignore_ascii_case(d)));
        let (path, alt) = if let Some(image) = fields.image {
            let alt = line(Some(image.alt), 160, false)?.ok_or(Status::BAD_REQUEST)?;
            let path = image.path.strip_prefix("./").unwrap_or(&image.path);
            if path.len() > 256 || !path.split('/').all(path_part) {
                return Err(Status::BAD_REQUEST);
            }
            let Some((_, data)) = db.imprint_file(&imprint.id, Some(version), path).await.map_err(|_| Status::SERVICE_UNAVAILABLE)? else {
                return Err(Status::BAD_REQUEST);
            };
            if !metadata::artwork(path, &data) {
                return Err(Status::BAD_REQUEST);
            }
            (path.to_owned(), alt)
        } else {
            (published.and_then(|card| card.cover.clone()).unwrap_or_else(|| thumbnail::PNG.to_owned()), title.clone())
        };
        let image = Artwork { path: format!("/_imprint/{}/v/{version}/{path}", imprint.id), alt };
        let look = thumbnail::look(&imprint.slug, published);
        Ok(Self { title, headline, detail, image, look, open: matches!(fields.action, Some(Action::Open)) })
    }

    pub(super) fn discord(&self, imprint: &Imprint, user: Option<Id>, nonce: &str) -> Value {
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
        blocks.push(json!({"type":12,"items":[{"media":{"url":format!("{}{}", super::WEB, self.image.path)},"description":self.image.alt}]}));
        if let Some(user) = user {
            blocks.push(json!({"type":10,"content":format!("-# Shared by <@{user}>")}));
        }
        let mut actions = crate::actions::open_row(imprint, true);
        if self.open && imprint.activity {
            actions["components"][0]["label"] = json!("Open");
        }
        blocks.push(actions);
        json!({
            "flags": crate::discord::components::FLAG,
            "components": [{"type":17, "accent_color": self.look.accent(), "components":blocks}],
            "allowed_mentions": { "parse": [] },
            "nonce": format!("is{nonce}"),
            "enforce_nonce": true,
        })
    }
}
