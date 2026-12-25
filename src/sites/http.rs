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

use super::{BASE64, DOMAIN, arcade, label, path_part, thumbnail};
use crate::{agent::now, app::App};

const LANDING: &str = include_str!("../../apps/home/public/index.html");
const SCRIPT: &str = include_str!("imp.js");
const UI_CSS: &str = include_str!("../../packages/ui/imp.css");
const UI_TOKENS: &str = include_str!("../../packages/ui/tokens.json");
const BODY_MAX: usize = 16 * 1024;

pub async fn listen(app: Arc<App>, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| format!("Site listener: {e}"))?;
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
        // No cookies/storage, even for two sites that share a server subdomain.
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
    Index,
    Script,
    Robots,
    Site { slug: &'a str, version: Option<i32>, file: &'a str },
    Redirect,
    Cover { slug: &'a str, version: i32 },
    State { slug: &'a str },
    Error { slug: &'a str, version: i32 },
}

fn route(path: &str) -> Option<Route<'_>> {
    match path {
        "/" => return Some(Route::Index),
        "/imp.js" => return Some(Route::Script),
        "/robots.txt" => return Some(Route::Robots),
        _ => {}
    }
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
    if let Some(version) = version.filter(|_| file == thumbnail::FILE) {
        return Some(Route::Cover { slug, version });
    }
    let file = if file.is_empty() { "index.html" } else { file };
    (file.len() < 1024 && file.split('/').all(path_part) && file.split('/').next() != Some("_imp")).then_some(Route::Site { slug, version, file })
}

fn version_number(s: &str) -> Option<i32> {
    let version = s.parse::<i32>().ok()?;
    (version > 0 && s == version.to_string()).then_some(version)
}

async fn handle(app: Arc<App>, request: Request) -> Reply {
    match serve(&app, request).await {
        Ok(reply) => reply,
        Err(_) => failure(Status::SERVICE_UNAVAILABLE, "Sites are temporarily unavailable"),
    }
}

async fn serve(app: &App, request: Request) -> Result<Reply, String> {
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
            if matches!(path.as_str(), "/design" | "/hex") {
                let mut response = failure(Status::PERMANENT_REDIRECT, "Continue to the design system");
                response.headers.insert("location", HeaderValue::from_static(if path == "/hex" { "/hex/" } else { "/design/" }));
                return Ok(response);
            }
            if let Some(asset) = home_asset(&path).or_else(|| design_asset(&path)) {
                return Ok(asset);
            }
        }
    }
    if arcade::enabled(app)
        && let Some(origin) = arcade::web_origin(&name)
    {
        return arcade::serve(app, request, origin).await;
    }
    if read && path == "/robots.txt" {
        // Allow crawlers to fetch the noindex header, rather than making them index URL-only entries.
        return Ok(typed(Status::OK, "text/plain", "User-agent: *\nDisallow:\n"));
    }
    let Host::Server(subdomain) = host else {
        return Ok(if read && path == "/" { typed(Status::OK, "text/html; charset=utf-8", LANDING) } else { missing() });
    };
    if read && path == "/" && arcade::enabled(app) {
        let Some((_, hostname)) = app.db().site_host(subdomain).await? else { return Ok(missing()) };
        if hostname != subdomain {
            return Ok(server_redirect(&request, &path, subdomain, &hostname, false, false));
        }
        return Ok(arcade::web::catalog_shell(&hostname));
    }
    let (relative, legacy) = match path.strip_prefix("/i").filter(|rest| rest.starts_with('/') && *rest != "/") {
        Some(relative) => (relative, false),
        None => (path.as_str(), true),
    };
    let Some(route) = route(relative) else { return Ok(missing()) };
    let source = Source::Server { subdomain, legacy };
    if read && legacy && matches!(route, Route::Redirect | Route::Site { .. }) {
        let slug = path[1..].split('/').next().expect("route has a validated slug");
        let Some(site) = app.db().site_route(subdomain, slug).await? else { return Ok(missing()) };
        if site.hub_redirect {
            return Ok(arcade::web::hub_redirect(&site.subdomain));
        }
        return Ok(server_redirect(&request, &path, subdomain, &site.subdomain, true, route == Route::Redirect));
    }
    serve_site(app, request, &path, route, source).await
}

fn redirect(request: &Request, location: &str) -> Reply {
    let target = match request.target.split_once('?') {
        Some((_, query)) => format!("{location}?{query}"),
        None => location.to_owned(),
    };
    let Ok(location) = HeaderValue::from_str(&target) else { return failure(Status::BAD_REQUEST, "Invalid address") };
    let mut reply = failure(Status::PERMANENT_REDIRECT, "Continue to the Imprint");
    reply.headers.insert("location", location);
    reply
}

fn server_redirect(request: &Request, path: &str, subdomain: &str, canonical: &str, add_prefix: bool, add_slash: bool) -> Reply {
    let host = if subdomain == canonical { String::new() } else { format!("https://{canonical}.{DOMAIN}") };
    let prefix = if add_prefix { "/i" } else { "" };
    let slash = if add_slash { "/" } else { "" };
    redirect(request, &format!("{host}{prefix}{path}{slash}"))
}

enum Source<'a> {
    Server { subdomain: &'a str, legacy: bool },
    Game(&'a super::db::Site),
}

impl Source<'_> {
    async fn resolve(&self, app: &App, slug: &str) -> Result<Option<super::db::Site>, String> {
        match self {
            Self::Server { subdomain, .. } => app.db().site_route(subdomain, slug).await,
            Self::Game(site) => Ok(Some((*site).clone())),
        }
    }
}

async fn serve_site(app: &App, request: Request, path: &str, route: Route<'_>, source: Source<'_>) -> Result<Reply, String> {
    let db = app.db();
    let read = request.method == Method::GET || request.method == Method::HEAD;
    Ok(match route {
        Route::Script if read => typed(Status::OK, "text/javascript; charset=utf-8", SCRIPT),
        Route::Redirect if read => redirect(&request, &format!("{path}/")),
        Route::Cover { slug, version } if read => {
            let Some(site) = source.resolve(app, slug).await?.filter(|site| !site.hub_redirect) else { return Ok(missing()) };
            let Some(card) = db.site_card(&site.id, Some(version)).await? else { return Ok(missing()) };
            let mut response = typed(Status::OK, "image/svg+xml", thumbnail::render(&site.slug, card.as_ref()));
            response.headers.insert("cache-control", HeaderValue::from_static("public, max-age=86400"));
            response
        }
        Route::Site { slug, version, file } if read => {
            let Some(site) = source.resolve(app, slug).await? else { return Ok(missing()) };
            if site.hub_redirect {
                return Ok(arcade::web::hub_redirect(&site.subdomain));
            }
            let canonical = &site.subdomain;
            let id = &site.id;
            if let Source::Server { subdomain, legacy: false } = source
                && canonical != subdomain
            {
                return Ok(server_redirect(&request, path, subdomain, canonical, false, false));
            }
            if matches!(source, Source::Server { .. }) && site.activity && file == "index.html" {
                if !arcade::enabled(app) || !arcade::site_id(id) {
                    return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord sign-in is unavailable right now"));
                }
                return Ok(arcade::web::shell(id, version));
            }
            let Some((version, encoded)) = db.site_file(id, version, file).await? else { return Ok(missing()) };
            let bytes = BASE64.decode(encoded).map_err(|e| e.to_string())?;
            let mime = content_type(file);
            if mime.starts_with("text/html") { typed(Status::OK, mime, with_helper(bytes, version)) } else { reply(Status::OK, mime, bytes) }
        }
        Route::State { slug } if request.method == Method::OPTIONS => {
            if source.resolve(app, slug).await?.is_none_or(|site| site.hub_redirect) {
                return Ok(missing());
            }
            let mut response = reply(Status::NO_CONTENT, "text/plain", Vec::new());
            response.headers.insert("access-control-allow-methods", HeaderValue::from_static("POST"));
            response.headers.insert("access-control-allow-headers", HeaderValue::from_static("authorization, content-type"));
            response.headers.insert("access-control-max-age", HeaderValue::from_static("600"));
            response
        }
        Route::State { slug } if request.method == Method::POST => {
            let Some(site) = source.resolve(app, slug).await?.filter(|site| !site.hub_redirect) else { return Ok(missing()) };
            let id = &site.id;
            let player = request
                .headers
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.strip_prefix("Bearer "))
                .and_then(|token| app.sites.get()?.authorized_player(token, id, now() / 1000));
            let Some(player) = player else {
                return Ok(failure(Status::UNAUTHORIZED, "Open from Discord to use site state"));
            };
            let op: State = match read_json(request.body).await {
                Ok(op) => op,
                Err(status) => return Ok(failure(status, "Invalid state operation")),
            };
            match op {
                State::Get { key } if state_key(&key) => json_reply(&db.site_state(id, Some(&key)).await?),
                State::List => json_reply(&db.site_state(id, None).await?),
                State::Set { key, value } if state_key(&key) && value.to_string().len() <= 4096 => {
                    if !db.set_site_state(id, &key, &value.to_string()).await? {
                        return Ok(failure(Status::CONFLICT, "This site has reached its 64-key state limit"));
                    }
                    json_reply(&json!(true))
                }
                State::LoadProgress => json_reply(&db.site_progress(id, player).await?),
                State::SaveProgress { value } if value.to_string().len() <= 4096 => {
                    if !db.set_site_progress(id, player, &value).await? {
                        return Ok(failure(Status::CONFLICT, "This site has reached its 64-player save limit"));
                    }
                    json_reply(&json!(true))
                }
                State::Tile { value } => {
                    let text = value.as_deref().unwrap_or_default().trim();
                    if text.chars().count() > 48 || text.chars().any(char::is_control) {
                        return Ok(failure(Status::BAD_REQUEST, "Use one line of up to 48 characters for the tile"));
                    }
                    db.set_site_tile(id, player, text, now()).await?;
                    json_reply(&json!(true))
                }
                _ => failure(Status::BAD_REQUEST, "Use a short key and up to 4096 bytes of JSON"),
            }
        }
        Route::Error { slug, version } if request.method == Method::POST => {
            let Some(site) = source.resolve(app, slug).await?.filter(|site| !site.hub_redirect) else { return Ok(missing()) };
            let id = &site.id;
            let report: BrowserError = match read_json(request.body).await {
                Ok(report) => report,
                Err(status) => return Ok(failure(status, "Invalid error report")),
            };
            let message: String = report.message.chars().filter(|c| !c.is_control()).take(240).collect();
            if !message.is_empty() {
                db.report_site_error(id, version, &message).await?;
            }
            reply(Status::NO_CONTENT, "text/plain", Vec::new())
        }
        _ => missing(),
    })
}

pub(super) async fn arcade_game(app: &App, request: Request, guild: crate::discord::Id) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default().to_owned();
    if path == "/imp.js" && matches!(request.method, Method::GET | Method::HEAD) {
        return Ok(typed(Status::OK, "text/javascript; charset=utf-8", SCRIPT));
    }
    let Some((site, rest)) = path.strip_prefix("/_game/").and_then(|path| path.split_once('/')) else { return Ok(missing()) };
    if !arcade::site_id(site) {
        return Ok(missing());
    }
    let Some(imprint) = app.db().site_open(&guild.to_string(), site).await? else { return Ok(missing()) };
    if imprint.hub_redirect {
        return Ok(if matches!(request.method, Method::GET | Method::HEAD) { arcade::web::hub_redirect(&imprint.subdomain) } else { missing() });
    }
    if let Some(player) = rest.strip_prefix("_imp/avatar/") {
        if !matches!(request.method, Method::GET | Method::HEAD) || !arcade::player_id(player) {
            return Ok(missing());
        }
        let Some((_, image)) = app.db().site_avatar(site, player).await? else { return Ok(missing()) };
        let bytes = BASE64.decode(image).map_err(|error| error.to_string())?;
        let mut response = reply(Status::OK, "image/png", bytes);
        response.headers.insert("cache-control", HeaderValue::from_static("private, max-age=300"));
        return Ok(response);
    }
    let relative = format!("/game/{rest}");
    let Some(route) = route(&relative) else { return Ok(missing()) };
    let mut response = serve_site(app, request, &path, route, Source::Game(&imprint)).await?;
    // Only this mount supports framing. Generated code remains opaque and cannot access the launcher.
    let web_ancestor = arcade::web::frame_origin(&imprint);
    response.headers.insert("content-security-policy", HeaderValue::from_str(&format!(
        "sandbox allow-scripts allow-pointer-lock; frame-ancestors https://open.imp.house https://arcade.imp.house https://discord.com https://*.discord.com https://*.discordsays.com {web_ancestor}; object-src 'none'; base-uri 'none'"
    )).expect("validated Imprint origin"));
    Ok(response)
}

fn ui_asset(path: &str) -> Option<Reply> {
    Some(match path {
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
    let font = match path {
        "/design/barlow-condensed-latin-700.woff2" => Some(include_bytes!("../../apps/stylebook/public/barlow-condensed-latin-700.woff2").as_slice()),
        "/design/space-grotesk-latin.woff2" => Some(include_bytes!("../../apps/stylebook/public/space-grotesk-latin.woff2").as_slice()),
        _ => None,
    };
    if let Some(font) = font {
        return Some(typed(Status::OK, "font/woff2", font));
    }
    let (mime, body) = match path {
        "/hex/" | "/design/" => ("text/html; charset=utf-8", include_str!("../../apps/stylebook/public/index.html")),
        "/design/viewer.css" => ("text/css; charset=utf-8", include_str!("../../apps/stylebook/public/viewer.css")),
        "/design/concepts.mjs" => ("text/javascript; charset=utf-8", include_str!("../../apps/stylebook/public/concepts.mjs")),
        "/design/chart.mjs" => ("text/javascript; charset=utf-8", include_str!("../../apps/stylebook/public/chart.mjs")),
        "/design/viewer.mjs" => ("text/javascript; charset=utf-8", include_str!("../../apps/stylebook/public/viewer.mjs")),
        "/design/imp-mark.svg" => ("image/svg+xml", include_str!("../../apps/stylebook/public/imp-mark.svg")),
        "/design/chart-dark.svg" => ("image/svg+xml", include_str!("../../apps/stylebook/public/chart-dark.svg")),
        "/design/chart-light.svg" => ("image/svg+xml", include_str!("../../apps/stylebook/public/chart-light.svg")),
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

pub(super) async fn read_json<T: DeserializeOwned>(mut body: Incoming) -> Result<T, Status> {
    let data = timeout(Duration::from_secs(3), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.chunk().await.map_err(|_| Status::BAD_REQUEST)? {
            if bytes.len() + chunk.len() > BODY_MAX {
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

fn with_helper(bytes: Vec<u8>, version: i32) -> Vec<u8> {
    let script = format!(r#"<script src="/imp.js" data-version="{version}"></script>"#);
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
        assert_eq!(route("/toy/v/2/main.mjs"), Some(Route::Site { slug: "toy", version: Some(2), file: "main.mjs" }));
        assert_eq!(route("/toy/_imp/state"), Some(Route::State { slug: "toy" }));
        for path in ["/toy/v/../../x", "/toy/../x", "/toy/%2e/x", "/toy/v/0/", "//toy", "/toy/_imp/state/"] {
            assert_eq!(route(path), None, "{path}");
        }
        assert!(matches!(host("a.imp.house"), Some(Host::Server("a"))));
        assert!(host("a.b.imp.house").is_none());
        assert!(host("a.imp.house.attacker.test").is_none());
    }
}
