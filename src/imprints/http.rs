use std::{sync::Arc, time::Duration};

use base64::Engine as _;
use nanocode_executor::{TcpListener, sleep, timeout};
use nanocode_http::{
    Method, StatusCode as Status,
    server::{self, Incoming, Outgoing, Reply, Request},
    types::HeaderValue,
};
use nanocode_sync::Semaphore;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{BASE64, DOMAIN, label, launcher, origin, path_part, thumbnail};
use crate::{agent::now, app::App, discord::gateway};

const LANDING: &str = include_str!("../../apps/home/public/index.html");
const SCRIPT: &str = include_str!("imp.js");
const UI_CSS: &str = include_str!("../../packages/ui/imp.css");
const UI_TOKENS: &str = include_str!("../../packages/ui/tokens.json");
const BODY_MAX: usize = 16 * 1024;

pub async fn listen(app: Arc<App>, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| format!("Web listener: {e}"))?;
    let slots = Arc::new(Semaphore::new(16));
    nanocode_executor::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                sleep(Duration::from_secs(1)).await;
                continue;
            };
            let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
            let app = Arc::clone(&app);
            nanocode_executor::spawn(async move {
                let _permit = permit;
                let options = server::Options { header_read_timeout: Some(Duration::from_secs(5)) };
                let serve = server::serve(Box::new(stream), options, |request| handle(Arc::clone(&app), request));
                let _ = timeout(Duration::from_secs(20), serve).await;
            });
        }
    });
    Ok(())
}

fn reply(status: Status, kind: &'static str, body: Vec<u8>) -> Reply {
    let mut out = Reply::new(status, if body.is_empty() { Outgoing::Empty } else { Outgoing::Full(body.into()) });
    for (key, value) in [
        ("content-type", kind),
        ("x-content-type-options", "nosniff"),
        ("x-robots-tag", "noindex, nofollow"),
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
        // No cookies/storage, even for two Imprints that share a server subdomain.
        ("content-security-policy", "sandbox allow-scripts allow-pointer-lock; frame-ancestors 'none'; object-src 'none'; base-uri 'none'"),
        // Pages run in an opaque origin. Assets/modules are public; API state requires an explicit bearer grant.
        ("access-control-allow-origin", "*"),
        ("connection", "close"),
    ] {
        out.headers.insert(key, HeaderValue::from_static(value));
    }
    out
}

pub(super) fn typed(status: Status, kind: &'static str, body: impl Into<Vec<u8>>) -> Reply {
    reply(status, kind, body.into())
}

pub(super) fn failure(status: Status, why: &'static str) -> Reply {
    typed(status, "text/plain; charset=utf-8", why)
}

pub(super) fn missing() -> Reply {
    failure(Status::NOT_FOUND, "Not found")
}

pub(super) fn json_reply(value: &Value) -> Reply {
    typed(Status::OK, "application/json", value.to_string())
}

enum Host<'a> {
    Root,
    Server(&'a str),
}

fn host(s: &str) -> Option<Host<'_>> {
    if s == DOMAIN {
        return Some(Host::Root);
    }
    let sub = s.strip_suffix(DOMAIN)?.strip_suffix('.')?;
    label(sub).then_some(Host::Server(sub))
}

#[derive(Debug, PartialEq, Eq)]
enum Route<'a> {
    File { slug: &'a str, version: Option<i32>, file: &'a str },
    Redirect,
    Cover { slug: &'a str, version: i32, png: bool },
    State { slug: &'a str },
    Error { slug: &'a str, version: i32 },
}

fn route(path: &str) -> Option<Route<'_>> {
    let path = path.strip_prefix('/')?;
    let (slug, rest) = path.split_once('/').unwrap_or((path, ""));
    if !label(slug) {
        return None;
    }
    if !path.contains('/') {
        return Some(Route::Redirect);
    }
    if rest == "_imp/state" {
        return Some(Route::State { slug });
    }
    if let Some(version) = rest.strip_prefix("_imp/error/") {
        return Some(Route::Error { slug, version: version_number(version)? });
    }
    let (version, file) = if let Some(rest) = rest.strip_prefix("v/") {
        let (number, file) = rest.split_once('/').unwrap_or((rest, ""));
        let version = version_number(number)?;
        if !rest.contains('/') {
            return Some(Route::Redirect);
        }
        (Some(version), file)
    } else {
        (None, rest)
    };
    if let Some(version) = version.filter(|_| file == thumbnail::FILE || file == thumbnail::PNG) {
        return Some(Route::Cover { slug, version, png: file == thumbnail::PNG });
    }
    let file = if file.is_empty() { "index.html" } else { file };
    (file.len() < 1024 && file.split('/').all(path_part) && file.split('/').next() != Some("_imp")).then_some(Route::File { slug, version, file })
}

fn version_number(s: &str) -> Option<i32> {
    let version = s.parse::<i32>().ok()?;
    (version > 0 && s == version.to_string()).then_some(version)
}

async fn handle(app: Arc<App>, request: Request) -> Reply {
    match serve(&app, request).await {
        Ok(reply) => reply,
        Err(_) => failure(Status::SERVICE_UNAVAILABLE, "Imprints are temporarily unavailable"),
    }
}

async fn serve(app: &Arc<App>, request: Request) -> Result<Reply, String> {
    let Some(name) = request.headers.get("host").and_then(|h| h.to_str().ok()) else { return Ok(missing()) };
    let name = name.to_owned();
    let Some(host) = host(&name) else { return Ok(missing()) };
    let path = request.target.split('?').next().unwrap_or_default().to_owned();
    let read = request.method == Method::GET || request.method == Method::HEAD;
    if read {
        if let Some(asset) = ui_asset(&path) {
            return Ok(asset);
        }
        if matches!(host, Host::Root) {
            // scripts/watch.sh reads it. A database that can't answer fails the request.
            if path == "/health" {
                app.db().ping().await?;
                return Ok(if gateway::connected() {
                    typed(Status::OK, "text/plain", "ok\n")
                } else {
                    failure(Status::SERVICE_UNAVAILABLE, "Discord is disconnected\n")
                });
            }
            if path == "/hex" {
                return Ok(redirect(&request, Status::PERMANENT_REDIRECT, "/hex/"));
            }
            if let Some(asset) = home_asset(&path).or_else(|| design_asset(&path)) {
                return Ok(asset);
            }
        }
    }
    if launcher::enabled(app) && launcher::WEB.strip_prefix("https://") == Some(&name) {
        return launcher::serve(app, request).await;
    }
    if read && path == "/robots.txt" {
        // Allow crawlers to fetch the noindex header, rather than making them index URL-only entries.
        return Ok(typed(Status::OK, "text/plain", "User-agent: *\nDisallow:\n"));
    }
    let Host::Server(subdomain) = host else {
        return Ok(if read && path == "/" { typed(Status::OK, "text/html; charset=utf-8", LANDING) } else { missing() });
    };
    if read {
        let Some((_, current)) = app.db().imprint_server(subdomain).await? else { return Ok(missing()) };
        if current != subdomain {
            // The name may change, so nothing should remember where the id led.
            return Ok(redirect(&request, Status::TEMPORARY_REDIRECT, &format!("{}{path}", origin(&current))));
        }
        if path == "/" && launcher::enabled(app) {
            return Ok(launcher::web::library_shell(subdomain));
        }
    }
    let Some(route) = path.strip_prefix("/i").and_then(route) else { return Ok(missing()) };
    serve_imprint(app, request, &path, route, Source::Server(subdomain)).await
}

fn redirect(request: &Request, status: Status, location: &str) -> Reply {
    let target = match request.target.split_once('?') {
        Some((_, query)) => format!("{location}?{query}"),
        None => location.to_owned(),
    };
    let Ok(location) = HeaderValue::from_str(&target) else { return failure(Status::BAD_REQUEST, "Invalid address") };
    let mut reply = failure(status, "Continue");
    reply.headers.insert("location", location);
    reply
}

enum Source<'a> {
    Server(&'a str),
    Mounted(&'a super::db::Imprint),
}

impl Source<'_> {
    async fn resolve(&self, app: &App, slug: &str) -> Result<Option<super::db::Imprint>, String> {
        match self {
            Self::Server(subdomain) => app.db().imprint_route(subdomain, slug).await,
            Self::Mounted(imprint) => Ok(Some((*imprint).clone())),
        }
    }
}

async fn serve_imprint(app: &App, request: Request, path: &str, route: Route<'_>, source: Source<'_>) -> Result<Reply, String> {
    let db = app.db();
    let read = request.method == Method::GET || request.method == Method::HEAD;
    Ok(match route {
        Route::Redirect if read => redirect(&request, Status::PERMANENT_REDIRECT, &format!("{path}/")),
        Route::Cover { slug, version, png } if read => {
            let Some(imprint) = source.resolve(app, slug).await? else { return Ok(missing()) };
            let Some(card) = db.imprint_card(&imprint.id, Some(version)).await? else { return Ok(missing()) };
            let svg = thumbnail::render(&imprint.slug, card.as_ref());
            let mut response = if png {
                let drawn = nanocode_executor::spawn_blocking(move || crate::render::png(svg.as_bytes(), Default::default())).await;
                typed(Status::OK, "image/png", drawn.map_err(|error| error.to_string())??)
            } else {
                typed(Status::OK, "image/svg+xml", svg)
            };
            response.headers.insert("cache-control", HeaderValue::from_static("public, max-age=86400"));
            response
        }
        Route::File { slug, version, file } if read => {
            let Some(imprint) = source.resolve(app, slug).await? else { return Ok(missing()) };
            let id = &imprint.id;
            if matches!(source, Source::Server(_)) && imprint.activity && file == "index.html" {
                if !launcher::enabled(app) || !launcher::imprint_id(id) {
                    return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord sign-in is unavailable right now"));
                }
                return Ok(launcher::web::shell(id, version));
            }
            let Some((version, encoded)) = db.imprint_file(id, version, file).await? else { return Ok(missing()) };
            let bytes = BASE64.decode(encoded).map_err(|e| e.to_string())?;
            let mime = content_type(file);
            if mime.starts_with("text/html") {
                let look = db.imprint_card(id, Some(version)).await?.flatten().and_then(|card| card.look);
                typed(Status::OK, mime, with_helper(bytes, version, look.is_some_and(|look| look.light())))
            } else {
                reply(Status::OK, mime, bytes)
            }
        }
        Route::State { slug } if request.method == Method::OPTIONS => {
            if source.resolve(app, slug).await?.is_none() {
                return Ok(missing());
            }
            let mut response = reply(Status::NO_CONTENT, "text/plain", Vec::new());
            response.headers.insert("access-control-allow-methods", HeaderValue::from_static("POST"));
            response.headers.insert("access-control-allow-headers", HeaderValue::from_static("authorization, content-type"));
            response.headers.insert("access-control-max-age", HeaderValue::from_static("600"));
            response
        }
        Route::State { slug } if request.method == Method::POST => {
            let Some(imprint) = source.resolve(app, slug).await? else { return Ok(missing()) };
            let id = &imprint.id;
            let player = request
                .headers
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.strip_prefix("Bearer "))
                .and_then(|token| app.imprints.get()?.authorized_player(token, id, now() / 1000));
            let Some(player) = player else {
                return Ok(failure(Status::UNAUTHORIZED, "Open from Discord to use shared state"));
            };
            let op: State = match read_json(request.body).await {
                Ok(op) => op,
                Err(status) => return Ok(failure(status, "Invalid state operation")),
            };
            match op {
                State::Get { key } if state_key(&key) => json_reply(&db.imprint_state(id, Some(&key)).await?),
                State::List => json_reply(&db.imprint_state(id, None).await?),
                State::Set { key, value } if state_key(&key) && value.to_string().len() <= 4096 => {
                    if !db.set_imprint_state(id, &key, &value.to_string()).await? {
                        return Ok(failure(Status::CONFLICT, "This Imprint has reached its 64-key state limit"));
                    }
                    json_reply(&json!(true))
                }
                State::LoadProgress => json_reply(&db.imprint_progress(id, player).await?),
                State::SaveProgress { value } if value.to_string().len() <= 4096 => {
                    if !db.set_imprint_progress(id, player, &value).await? {
                        return Ok(failure(Status::CONFLICT, "This Imprint has reached its 64-player save limit"));
                    }
                    json_reply(&json!(true))
                }
                State::Tile { value } => {
                    let text = value.as_deref().unwrap_or_default().trim();
                    if text.chars().count() > 48 || text.chars().any(char::is_control) {
                        return Ok(failure(Status::BAD_REQUEST, "Use one line of up to 48 characters for the tile"));
                    }
                    db.set_imprint_tile(id, player, text, now()).await?;
                    json_reply(&json!(true))
                }
                _ => failure(Status::BAD_REQUEST, "Use a short key and up to 4096 bytes of JSON"),
            }
        }
        Route::Error { slug, version } if request.method == Method::POST => {
            let Some(imprint) = source.resolve(app, slug).await? else { return Ok(missing()) };
            let id = &imprint.id;
            let report: BrowserError = match read_json(request.body).await {
                Ok(report) => report,
                Err(status) => return Ok(failure(status, "Invalid error report")),
            };
            let message: String = report.message.chars().filter(|c| !c.is_control()).take(240).collect();
            if !message.is_empty() {
                db.report_imprint_error(id, version, &message).await?;
            }
            reply(Status::NO_CONTENT, "text/plain", Vec::new())
        }
        _ => missing(),
    })
}

pub(super) async fn mounted(app: &App, request: Request) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default().to_owned();
    let Some((id, rest)) = path.strip_prefix("/_imprint/").and_then(|path| path.split_once('/')) else { return Ok(missing()) };
    if !launcher::imprint_id(id) {
        return Ok(missing());
    }
    let Some((_, imprint)) = app.db().imprint_open(id).await? else { return Ok(missing()) };
    if let Some(player) = rest.strip_prefix("_imp/avatar/") {
        if !matches!(request.method, Method::GET | Method::HEAD) || !launcher::player_id(player) {
            return Ok(missing());
        }
        let Some((_, image)) = app.db().imprint_avatar(id, player).await? else { return Ok(missing()) };
        let bytes = BASE64.decode(image).map_err(|error| error.to_string())?;
        let mut response = reply(Status::OK, "image/png", bytes);
        response.headers.insert("cache-control", HeaderValue::from_static("private, max-age=300"));
        return Ok(response);
    }
    let relative = format!("/imprint/{rest}");
    let Some(route) = route(&relative) else { return Ok(missing()) };
    let mut response = serve_imprint(app, request, &path, route, Source::Mounted(&imprint)).await?;
    // Only this mount supports framing. Generated code remains opaque and cannot access the launcher.
    let web_ancestor = super::origin(&imprint.subdomain);
    response.headers.insert("content-security-policy", HeaderValue::from_str(&format!(
        "sandbox allow-scripts allow-pointer-lock; frame-ancestors {} https://discord.com https://*.discord.com https://*.discordsays.com {web_ancestor}; object-src 'none'; base-uri 'none'",
        launcher::WEB
    )).expect("validated Imprint origin"));
    Ok(response)
}

fn ui_asset(path: &str) -> Option<Reply> {
    Some(match path {
        "/imp.js" => typed(Status::OK, "text/javascript; charset=utf-8", SCRIPT),
        "/imp.d.ts" => typed(Status::OK, "text/plain; charset=utf-8", include_str!("imp.d.ts")),
        "/imp.css" => typed(Status::OK, "text/css; charset=utf-8", UI_CSS),
        "/imp-inter-latin.woff2" => typed(Status::OK, "font/woff2", include_bytes!("../../packages/ui/imp-inter-latin.woff2").as_slice()),
        "/imp-block-latin.woff2" => typed(Status::OK, "font/woff2", include_bytes!("../../packages/ui/imp-block-latin.woff2").as_slice()),
        "/imp-round-latin.woff2" => typed(Status::OK, "font/woff2", include_bytes!("../../packages/ui/imp-round-latin.woff2").as_slice()),
        "/imp-book-latin.woff2" => typed(Status::OK, "font/woff2", include_bytes!("../../packages/ui/imp-book-latin.woff2").as_slice()),
        "/imp-pixel-latin.woff2" => typed(Status::OK, "font/woff2", include_bytes!("../../packages/ui/imp-pixel-latin.woff2").as_slice()),
        "/imp-tokens.json" => typed(Status::OK, "application/json", UI_TOKENS),
        _ => return None,
    })
}

fn home_asset(path: &str) -> Option<Reply> {
    let (mime, body) = match path {
        "/home.css" => ("text/css; charset=utf-8", include_str!("../../apps/home/public/home.css")),
        "/home.mjs" => ("text/javascript; charset=utf-8", include_str!("../../apps/home/public/home.mjs")),
        _ => return None,
    };
    Some(typed(Status::OK, mime, body))
}

fn design_asset(path: &str) -> Option<Reply> {
    let (mime, body) = match path {
        "/hex/" => ("text/html; charset=utf-8", include_str!("../../apps/hex/public/index.html")),
        "/hex/viewer.css" => ("text/css; charset=utf-8", include_str!("../../apps/hex/public/viewer.css")),
        "/hex/viewer.mjs" => ("text/javascript; charset=utf-8", include_str!("../../apps/hex/public/viewer.mjs")),
        "/hex/imp-mark.svg" => ("image/svg+xml", include_str!("../../apps/hex/public/imp-mark.svg")),
        "/hex/chart-dark.svg" => ("image/svg+xml", include_str!("../../apps/hex/public/chart-dark.svg")),
        "/hex/chart-light.svg" => ("image/svg+xml", include_str!("../../apps/hex/public/chart-light.svg")),
        _ => return None,
    };
    Some(typed(Status::OK, mime, body))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum State {
    Get { key: String },
    Set { key: String, value: Value },
    List,
    LoadProgress,
    SaveProgress { value: Value },
    Tile { value: Option<String> },
}

#[derive(Deserialize)]
struct BrowserError {
    message: String,
}

pub(super) fn state_key(key: &str) -> bool {
    key.len() <= 64 && path_part(key)
}

pub(super) async fn read_json<T: DeserializeOwned>(body: Incoming) -> Result<T, Status> {
    read_json_within(body, BODY_MAX, Duration::from_secs(3)).await
}

pub(super) async fn read_json_within<T: DeserializeOwned>(mut body: Incoming, max: usize, wait: Duration) -> Result<T, Status> {
    let data = timeout(wait, async {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.chunk().await.map_err(|_| Status::BAD_REQUEST)? {
            if bytes.len() + chunk.len() > max {
                return Err(Status::PAYLOAD_TOO_LARGE);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| Status::REQUEST_TIMEOUT)??;
    serde_json::from_slice(&data).map_err(|_| Status::BAD_REQUEST)
}

/// Adds window.imp and the theme for /imp.css. The page's own <html> tag, if any, adds its attributes to this one.
fn with_helper(bytes: Vec<u8>, version: i32, light: bool) -> Vec<u8> {
    let theme = if light { r#"<html data-imp-theme="light">"# } else { "" };
    let script = format!(r#"{theme}<script src="/imp.js" data-version="{version}"></script>"#);
    let mut out = Vec::with_capacity(bytes.len() + script.len());
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let start = bytes.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(0);
    let after_doctype = bytes
        .get(start..start + 9)
        .filter(|head| head.eq_ignore_ascii_case(b"<!doctype"))
        .and_then(|_| bytes.iter().position(|b| *b == b'>'))
        .map_or(0, |end| end + 1);
    out.extend_from_slice(&bytes[..after_doctype]);
    if after_doctype == 0 {
        out.extend_from_slice(b"<!doctype html>");
    }
    out.extend_from_slice(script.as_bytes());
    out.extend_from_slice(&bytes[after_doctype..]);
    out
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("svg") => "image/svg+xml",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_static_paths_are_distinct() {
        assert_eq!(route("/toy"), Some(Route::Redirect));
        assert_eq!(route("/toy/v/2"), Some(Route::Redirect));
        assert_eq!(route("/toy/v/2/main.mjs"), Some(Route::File { slug: "toy", version: Some(2), file: "main.mjs" }));
        assert_eq!(route("/toy/_imp/state"), Some(Route::State { slug: "toy" }));
        for path in ["/toy/v/../../x", "/toy/../x", "/toy/%2e/x", "/toy/v/0/", "//toy", "/toy/_imp/state/"] {
            assert_eq!(route(path), None, "{path}");
        }
        assert!(matches!(host("a.imp.house"), Some(Host::Server("a"))));
        assert!(host("a.b.imp.house").is_none());
        assert!(host("a.imp.house.attacker.test").is_none());
    }

    #[test]
    fn a_page_gets_the_helper_and_its_theme_after_the_doctype() {
        let page = |html: &str, light| String::from_utf8(with_helper(html.into(), 2, light)).unwrap();
        assert_eq!(page("<p>hi", false), r#"<!doctype html><script src="/imp.js" data-version="2"></script><p>hi"#);
        assert_eq!(
            page("<!DOCTYPE html>\n<html lang=en>", true),
            "<!DOCTYPE html><html data-imp-theme=\"light\"><script src=\"/imp.js\" data-version=\"2\"></script>\n<html lang=en>"
        );
    }
}
