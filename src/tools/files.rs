//! Files and images in the turn's workspace.

use serde_json::{Value, json};

use super::{held, messages::locate, person, server, string};

use crate::{
    app::{App, Turn},
    discord::{Id, rest::File},
    image::{decode, fit_jpeg, image_type, shrink},
    text,
};

const ATTACHMENT_BYTES: u64 = 25 << 20;

pub(super) async fn attachment(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let id = string(input, "message_id").ok_or("message_id is required")?;
    let (channel, message) = locate(app, turn, id).await?;
    let fresh = app.rest.message(channel, message).await.map_err(|error| error.to_string())?;
    let wanted = string(input, "name");
    let mut saved = Vec::new();
    for file in crate::discord::cache::carried(&fresh).into_iter().filter(|file| wanted.is_none_or(|name| file.name == name)) {
        let Ok(bytes) = app.rest.download(&file.url, ATTACHMENT_BYTES).await else { continue };
        let path = format!("{}/attachments/{message}/{}", turn.root.display(), file.name.replace('/', "_"));
        app.note_posted(&bytes, &fresh.author.id.to_string());
        turn.workspace.write(path.as_bytes(), &bytes).await?;
        saved.push(path);
    }
    if saved.is_empty() {
        return Ok(json!({ "error": "That message has no matching file, custom emoji or sticker of 25 MB or less", "saved": saved }));
    }
    Ok(json!({ "saved": saved }))
}

pub(super) async fn avatar(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let user = person(app, turn, string(input, "user")).await?;
    let guild = server(app, turn)?;
    let id: Id = user.parse().map_err(|_| format!("Not a user id: {user}"))?;
    let member = app.rest.member(guild, id).await.map_err(|error| error.to_string())?;
    let url = crate::discord::cache::avatar_url(guild, &member).ok_or("Discord returned no user for that member")?;
    let bytes = app.rest.download(&url, ATTACHMENT_BYTES).await.map_err(|error| error.to_string())?;
    let path = format!("{}/avatars/{user}.png", turn.root.display());
    app.note_posted(&bytes, &user);
    turn.workspace.write(path.as_bytes(), &bytes).await?;
    Ok(json!({ "path": path, "user_id": user }))
}

pub(super) async fn image(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let images = app.images.as_ref().ok_or("Image generation is not set up")?;
    let prompt = string(input, "prompt").ok_or("prompt is required")?;
    let mut references = Vec::new();
    for path in input["images"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let bytes = workspace_file(turn, path).await?;
        unprotected(app, turn, &full_path(turn, path), &bytes).await?;
        // Image models take PNG, JPEG and WebP; a GIF goes as its first frame.
        let reference = match image_type(&bytes).ok_or(format!("{path} is not a PNG, JPEG, GIF or WebP image"))? {
            "image/gif" => ("image/png", shrink(&bytes, 4096)?),
            mime => (mime, bytes),
        };
        references.push((reference.0.to_owned(), reference.1));
    }
    let aspect = string(input, "aspect_ratio").filter(|aspect| crate::image::ASPECTS.contains(aspect));
    let (made, cost) = images.generate(prompt, &references, aspect, &turn.spend).await?;
    let stem = string(input, "name").map_or_else(|| format!("image-{}", crate::agent::now()), |name| name.replace(['/', '.'], "_"));
    let name = format!("{stem}.{}", made.extension);
    let path = format!("{}/images/{name}", turn.root.display());
    turn.workspace.write(path.as_bytes(), &made.bytes).await?;
    let replaced = {
        let mut files = turn.files.lock().expect("files lock");
        let mut generated = turn.generated.lock().expect("generated lock");
        let replaced = generated.take().filter(|earlier| {
            let before = files.len();
            files.retain(|file| &file.name != earlier);
            files.len() < before
        });
        files.push(File { bytes: made.bytes, name: name.clone(), spoiler: input["spoiler"] == true });
        *generated = Some(name.clone());
        replaced
    };
    let mut result = json!({ "attached": name, "path": path });
    if let Some(earlier) = replaced {
        result["replaced"] = json!(earlier);
    }
    if let Some(cost) = cost.usd() {
        result["cost_usd"] = json!((cost * 10_000.0).round() / 10_000.0);
    }
    Ok(result)
}

const IMAGE_BYTES: usize = 8 << 20;

fn full_path(turn: &Turn, path: &str) -> String {
    if path.starts_with('/') { path.to_owned() } else { format!("{}/{path}", turn.root.display()) }
}

async fn workspace_file(turn: &Turn, path: &str) -> Result<Vec<u8>, String> {
    turn.workspace.read(full_path(turn, path).as_bytes()).await?.ok_or(format!("No file at {path}"))
}

/// A workspace image as a data: URI, shrunk to fit within side x side pixels as a PNG.
/// A GIF stays as it is so its animation survives. An image someone protected is refused.
pub(super) async fn image_uri(app: &App, turn: &Turn, path: &str, side: u32) -> Result<String, String> {
    let bytes = workspace_file(turn, path).await?;
    unprotected(app, turn, path, &bytes).await?;
    let mime = image_type(&bytes).ok_or(format!("{path} is not a PNG, JPEG, GIF or WebP image"))?;
    let (mime, bytes) = match mime {
        "image/gif" => (mime, bytes),
        _ => ("image/png", shrink(&bytes, side)?),
    };
    if bytes.len() > IMAGE_BYTES {
        return Err(format!("{path} is larger than 8 MB"));
    }
    Ok(format!("data:{mime};base64,{}", text::base64(&bytes)))
}

/// The largest upload Discord takes from a bot in a server without boosts, less some room.
const UPLOAD_BYTES: usize = 19 << 20;

/// Crops part of a workspace image (as fractions of its width and height) and enlarges it,
/// so a small detail can be looked at with Read.
pub(super) async fn crop_image(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let path = string(input, "path").ok_or("path is required")?;
    let bytes = workspace_file(turn, path).await?;
    // A crop of someone's image is still theirs.
    let owner = poster(app, turn, path, &bytes).await;
    let part = |key: &str, default: f64| input[key].as_f64().unwrap_or(default).clamp(0.0, 1.0);
    let (left, top, width, height) = (part("left", 0.0), part("top", 0.0), part("width", 0.5), part("height", 0.5));
    let cropped = nanocode_executor::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let decoded = decode(&bytes)?;
        let (full_width, full_height) = (f64::from(decoded.width()), f64::from(decoded.height()));
        let x = ((left * full_width) as u32).min(decoded.width().saturating_sub(1));
        let y = ((top * full_height) as u32).min(decoded.height().saturating_sub(1));
        let w = ((width * full_width) as u32).clamp(1, decoded.width() - x);
        let h = ((height * full_height) as u32).clamp(1, decoded.height() - y);
        let mut part = decoded.crop_imm(x, y, w, h);
        if part.width().max(part.height()) < CROP_SIDE {
            part = part.resize(CROP_SIDE, CROP_SIDE, image::imageops::FilterType::Lanczos3);
        }
        let mut out = std::io::Cursor::new(Vec::new());
        part.write_to(&mut out, image::ImageFormat::Png).map_err(|error| error.to_string())?;
        Ok(out.into_inner())
    })
    .await
    .map_err(|error| error.to_string())??;
    let file = path.rsplit('/').next().unwrap_or("image");
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let out = format!(
        "{}/crops/{stem}-{}-{}-{}-{}.png",
        turn.root.display(),
        (left * 100.0) as u32,
        (top * 100.0) as u32,
        (width * 100.0) as u32,
        (height * 100.0) as u32
    );
    if let Some(owner) = owner {
        app.note_posted(&cropped, &owner);
    }
    turn.workspace.write(out.as_bytes(), &cropped).await?;
    Ok(json!({ "path": out, "bytes": cropped.len() }))
}

/// How large a crop is drawn, so a small detail becomes readable.
const CROP_SIDE: u32 = 1024;

/// Who posted a workspace image imp saved: read from where it was saved, else from its bytes (a copy or crop).
async fn poster(app: &App, turn: &Turn, path: &str, bytes: &[u8]) -> Option<String> {
    let root = turn.root.display().to_string();
    let relative = path.strip_prefix(root.as_str()).unwrap_or(path);
    let by_path = match crate::memory::posted(relative) {
        Some(crate::memory::Posted::Message(id)) => app.db().author(&turn.guild.to_string(), &id).await.ok().flatten().map(|message| message.author_id),
        Some(crate::memory::Posted::Avatar(user)) => Some(user),
        None => None,
    };
    by_path.or_else(|| app.posted_by(bytes))
}

/// Refuses an image posted by someone who protected their art.
async fn unprotected(app: &App, turn: &Turn, path: &str, bytes: &[u8]) -> Result<(), String> {
    let owner = poster(app, turn, path, bytes).await;
    match held(app, turn, owner.as_deref(), crate::memory::Kind::ProtectArt).await {
        Some(refusal) => Err(refusal.into()),
        None => Ok(()),
    }
}

pub(super) async fn fetch_url(turn: &Turn, input: &Value) -> Result<Value, String> {
    let url = string(input, "url").ok_or("url is required")?;
    let fetched = crate::fetch::fetch(url).await?;
    let from_link = fetched.url.split(['?', '#']).next().unwrap_or_default().rsplit('/').next().unwrap_or_default().to_owned();
    let mut name: String = string(input, "name")
        .map(str::to_owned)
        .unwrap_or(from_link)
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') { character } else { '_' })
        .take(80)
        .collect();
    name = name.trim_start_matches('.').to_owned();
    if name.is_empty() {
        name = format!("download-{}", crate::agent::now());
    }
    // An image saved without its extension still opens as what it is.
    if !name.contains('.')
        && let Some(extension) = image_type(&fetched.bytes).and_then(|kind| kind.strip_prefix("image/"))
    {
        name = format!("{name}.{}", if extension == "jpeg" { "jpg" } else { extension });
    }
    let path = format!("{}/downloads/{name}", turn.root.display());
    turn.workspace.write(path.as_bytes(), &fetched.bytes).await?;
    crate::log(json!({ "event": "fetch.saved", "bytes": fetched.bytes.len(), "request": turn.request }));
    Ok(json!({ "path": path, "bytes": fetched.bytes.len(), "type": fetched.kind }))
}

pub(super) async fn attach(turn: &Turn, input: &Value) -> Result<Value, String> {
    let path = string(input, "path").ok_or("path is required")?;
    let mut bytes = workspace_file(turn, path).await?;
    let mut name = string(input, "name").map(str::to_owned).unwrap_or_else(|| path.rsplit('/').next().unwrap_or("file").to_owned());
    // Discord shows an SVG as a download, so it goes out as the PNG it draws.
    if path.to_ascii_lowercase().ends_with(".svg") {
        bytes = svg_png(turn, &full_path(turn, path), bytes).await?;
        name = format!("{}.png", name.strip_suffix(".svg").or_else(|| name.strip_suffix(".SVG")).unwrap_or(&name));
    }
    let mut size_mm = None;
    if let Some(height) = input["height_mm"].as_f64() {
        let made = nanocode_executor::spawn_blocking(move || crate::mesh::stl(&bytes, height as f32)).await.map_err(|error| error.to_string())??;
        (bytes, size_mm) = (made.bytes, Some(made.size.map(|side| (f64::from(side) * 10.0).round() / 10.0)));
        name = format!("{}.stl", name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem));
    }
    // Discord refuses bot uploads over 20 MiB: an image that big goes out as a smaller JPEG.
    if bytes.len() > UPLOAD_BYTES && image_type(&bytes).is_some_and(|kind| kind != "image/gif") {
        let original = bytes.len();
        bytes = nanocode_executor::spawn_blocking(move || fit_jpeg(&bytes, UPLOAD_BYTES)).await.map_err(|error| error.to_string())??;
        name = format!("{}.jpg", name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem));
        crate::log(json!({ "event": "attach.shrunk", "from": original, "to": bytes.len() }));
    }
    let size = bytes.len();
    let spoiler = input["spoiler"] == true;
    let mut files = turn.files.lock().expect("files lock");
    // generate_image attaches its result already; the same bytes go out once.
    if let Some(same) = files.iter_mut().find(|file| file.bytes == bytes) {
        same.spoiler |= spoiler;
        // Attaching generate_image's latest result on purpose keeps it: a later redo won't replace it.
        let mut generated = turn.generated.lock().expect("generated lock");
        if generated.as_deref() == Some(same.name.as_str()) {
            *generated = None;
        }
        return Ok(json!({ "attached": same.name, "bytes": size, "note": "Already attached to this reply; a later generate_image won't replace it" }));
    }
    files.push(File { bytes, name: name.clone(), spoiler });
    let mut result = json!({ "attached": name, "bytes": size });
    if let Some(size_mm) = size_mm {
        result["size_mm"] = json!(size_mm);
    }
    Ok(result)
}

/// Draws a workspace SVG as a PNG, with the workspace images it links (relative to the SVG).
async fn svg_png(turn: &Turn, full: &str, svg: Vec<u8>) -> Result<Vec<u8>, String> {
    let directory = full.rsplit_once('/').map_or("", |(directory, _)| directory);
    let mut linked = std::collections::HashMap::new();
    for href in crate::render::linked(&String::from_utf8_lossy(&svg)) {
        let at = if href.starts_with('/') { href.clone() } else { format!("{directory}/{href}") };
        if let Ok(Some(found)) = turn.workspace.read(at.as_bytes()).await
            && found.len() <= IMAGE_BYTES
        {
            linked.insert(href, found);
        }
    }
    nanocode_executor::spawn_blocking(move || crate::render::png(&svg, linked)).await.map_err(|error| error.to_string())?
}
