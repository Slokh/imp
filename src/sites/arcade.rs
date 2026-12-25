//! A first-party Activity pilot. Published pages still run under their separate sandbox policy.

mod card;
mod catalog;
mod hub;
mod share;
pub(super) mod web;

use std::time::Duration;

use base64::Engine as _;
use nanocode_executor::timeout;
use nanocode_http::{
    Client, Method, StatusCode as Status,
    redirect::Policy,
    server::{Reply, Request},
    types::HeaderValue,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::http::{failure, json_reply, missing, read_json, typed};
use crate::{agent::now, app::App, db::Db, discord::Id};

pub const WEB: &str = "https://open.imp.house";
const LEGACY_WEB: &str = "https://arcade.imp.house";

pub fn web_origin(host: &str) -> Option<&'static str> {
    match host {
        "open.imp.house" => Some(WEB),
        "arcade.imp.house" => Some(LEGACY_WEB),
        _ => None,
    }
}
const TIMEOUT: Duration = Duration::from_secs(5);

pub fn enabled(app: &App) -> bool {
    app.sites.get().is_some() && app.config.arcade_guild.is_some() && app.config.discord_client_secret.is_some() && !app.config.dry
}

pub fn site_id(site: &str) -> bool {
    site.len() == 22 && opaque(site)
}

pub(super) fn player_id(player: &str) -> bool {
    player.len() == 43 && opaque(player)
}

pub fn available(app: &App, guild: Id) -> bool {
    enabled(app) && app.config.arcade_guild == Some(guild)
}

fn first_party(mut reply: Reply, ancestors: &str) -> Reply {
    reply.headers.remove("access-control-allow-origin");
    reply.headers.insert(
        "content-security-policy",
        HeaderValue::from_str(&format!(
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; frame-src 'self'; img-src 'self' https://*.imp.house; base-uri 'none'; form-action 'none'; frame-ancestors {ancestors}",
        )).expect("validated frame origins"),
    );
    reply
}

pub(super) async fn serve(app: &App, request: Request, web_origin: &'static str) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if path.starts_with("/_game/") || path == "/imp.js" {
        let Some(guild) = app.config.arcade_guild else { return Ok(missing()) };
        return super::http::arcade_game(app, request, guild).await;
    }
    let mut ancestors =
        if web_origin == LEGACY_WEB { "https://discord.com https://*.discord.com https://*.discordsays.com".to_owned() } else { "'none'".into() };
    if matches!(request.method, Method::GET | Method::HEAD)
        && matches!(path, "/" | "/embed")
        && let Some(id) = web::query(&request.target, "site").filter(|s| site_id(s))
    {
        let Some(guild) = app.config.arcade_guild else { return Ok(missing()) };
        let Some(site) = app.db().site_open(&guild.to_string(), id).await?.filter(|s| s.activity || s.hub_redirect) else { return Ok(missing()) };
        if site.hub_redirect {
            return Ok(web::hub_redirect(&site.subdomain));
        }
        if path == "/" {
            return Ok(web::redirect(&site, web::version(&request.target)));
        }
        if web_origin != WEB {
            return Ok(missing());
        }
        ancestors = web::frame_origin(&site);
    }
    if matches!(request.method, Method::GET | Method::HEAD) && path == "/catalog" {
        let Some(server) = web::query(&request.target, "server") else { return Ok(missing()) };
        let Some((_, hostname)) = catalog::lookup(app, server).await? else { return Ok(missing()) };
        if web_origin != WEB || server != hostname {
            return Ok(missing());
        }
        ancestors = crate::sites::server_url(&hostname).trim_end_matches('/').to_owned();
    }
    serve_inner(app, request, web_origin).await.map(|r| first_party(r, &ancestors))
}

async fn serve_inner(app: &App, request: Request, web_origin: &'static str) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if matches!(request.method, Method::GET | Method::HEAD) {
        let asset = match path {
            "/" | "/embed" | "/catalog" | "/login" | "/oauth/callback" => Some(("text/html; charset=utf-8", include_str!("arcade-ui/index.html"))),
            "/arcade.css" => Some(("text/css; charset=utf-8", include_str!("arcade-ui/arcade.css"))),
            "/imprint-mark.svg" => Some(("image/svg+xml", include_str!("../../apps/stylebook/public/imp-mark.svg"))),
            "/arcade.mjs" => Some(("text/javascript; charset=utf-8", include_str!("arcade-ui/arcade.mjs"))),
            "/discord-sdk.mjs" => Some(("text/javascript; charset=utf-8", include_str!("arcade-ui/discord-sdk.mjs"))),
            "/robots.txt" => Some(("text/plain", "User-agent: *\nDisallow:\n")),
            _ => None,
        };
        if let Some((mime, body)) = asset {
            let mut response = typed(Status::OK, mime, body);
            if matches!(path, "/discord-sdk.mjs" | "/imprint-mark.svg") {
                response.headers.insert("cache-control", HeaderValue::from_static("public, max-age=86400"));
            }
            if path == "/" && web_origin == LEGACY_WEB {
                response.headers.insert("link", HeaderValue::from_static("</discord-sdk.mjs>; rel=modulepreload"));
            }
            return Ok(response);
        }
    }
    let (Some(guild), Some(secret), Some(sites)) = (app.config.arcade_guild, &app.config.discord_client_secret, app.sites.get()) else {
        return Ok(missing());
    };
    let Some(application) = app.cache().application else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting"));
    };
    let origin = request.headers.get("origin").and_then(|h| h.to_str().ok());
    let web = origin == Some(web_origin);
    let activity = origin == Some(format!("https://{application}.discordsays.com").as_str());
    Ok(match (request.method, path) {
        (Method::GET, "/api/config") => json_reply(&json!({ "application": application.to_string(), "redirect": format!("{web_origin}/oauth/callback") })),
        (Method::POST, "/api/catalog") if web && web_origin == WEB => {
            let Some(user) = web::player(request.headers.get("cookie").and_then(|h| h.to_str().ok()), sites, now() / 1000) else {
                return Ok(failure(Status::UNAUTHORIZED, "Sign in with Discord to see this server's Imprints."));
            };
            let input: catalog::Input = match read_json(request.body).await {
                Ok(input) => input,
                Err(status) => return Ok(failure(status, "Invalid Imprint catalog.")),
            };
            catalog::list(app, &input.server, user).await?
        }
        (Method::POST, "/api/resume") if web && web_origin == WEB => {
            let Some(user) = web::player(request.headers.get("cookie").and_then(|header| header.to_str().ok()), sites, now() / 1000) else {
                return Ok(failure(Status::UNAUTHORIZED, "Sign in with Discord to open this Imprint."));
            };
            let input: web::Resume = match read_json::<web::Resume>(request.body).await {
                Ok(input) if site_id(&input.site) => input,
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Imprint.")),
            };
            if !app.db().site_open(&guild.to_string(), &input.site).await?.is_some_and(|site| site.activity && !site.hub_redirect) {
                return Ok(missing());
            }
            let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, user)).await else {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            };
            let (player, grant) = sites.grant(&input.site, user, now() / 1000);
            let profile = match member.get("user").cloned().and_then(|user| serde_json::from_value::<User>(user).ok()) {
                Some(identity) => player_profile(app.db(), &input.site, &player, user, &identity, &member).await,
                None => None,
            };
            json_reply(&json!({ "site": input.site, "grant": grant, "profile": profile }))
        }
        (Method::POST, "/api/session") if web || activity => {
            let entry: Entry = match read_json(request.body).await {
                Ok(entry) => entry,
                Err(status) => return Ok(failure(status, "Invalid Discord sign-in")),
            };
            let entry = match entry {
                Entry::Catalog { code, verifier, server } if web && web_origin == WEB => {
                    if !valid_web_code(&code, &verifier) {
                        return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in"));
                    }
                    let Some((guild, hostname)) = catalog::lookup(app, &server).await? else { return Ok(missing()) };
                    let Ok(identity) = exchange(app, application, secret, &code, Some(&verifier), WEB).await else {
                        return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
                    };
                    if catalog::member(app, guild, identity.user).await.is_none() {
                        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can see its Imprints."));
                    }
                    let mut reply = json_reply(&json!({ "canonical": crate::sites::server_url(&hostname) }));
                    web::remember(&mut reply, sites, identity.user, now() / 1000);
                    return Ok(reply);
                }
                entry => entry,
            };
            let (code, verifier, requested, instance) = match entry {
                Entry::Web { code, verifier, site } if web && valid_web_code(&code, &verifier) && site_id(&site) => (code, Some(verifier), Some(site), None),
                Entry::Activity { code, site, instance } if activity && site.as_deref().is_none_or(site_id) => (code, None, site, instance),
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in")),
            };
            if code.is_empty() || code.len() > 512 || !opaque(&code) {
                return Ok(failure(Status::BAD_REQUEST, "Invalid Discord code"));
            }
            let Ok(identity) = exchange(app, application, secret, &code, verifier.as_deref(), web_origin).await else {
                return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
            };
            let selection = requested.or_else(|| activity.then(|| app.arcade_game(identity.user)).flatten());
            let selected = match selection.as_deref().filter(|id| site_id(id)) {
                Some(id) => {
                    let Some(site) = app.db().site_open(&guild.to_string(), id).await?.filter(|site| site.activity || site.hub_redirect) else {
                        return Ok(missing());
                    };
                    Some(site)
                }
                None => None,
            };
            if activity
                && selected.as_ref().is_none_or(|site| site.hub_redirect)
                && let Some(instance) = instance.as_deref().filter(|id| share::valid_instance(id))
            {
                // Discord verifies the roster alongside the member check after SDK authentication.
                let ticket = hub::token(sites, identity.user, instance, now() / 1000);
                return Ok(json_reply(&json!({ "hub": true, "accessToken": identity.token, "hubToken": ticket })));
            }
            let Some(site) = selected else { return Ok(failure(Status::NOT_FOUND, "Use Play in Discord to open an app.")) };
            if site.hub_redirect {
                return Ok(if activity { failure(Status::BAD_REQUEST, "Reopen the library from Discord.") } else { web::hub_redirect(&site.subdomain) });
            }
            let game = site.id.as_str();
            let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, identity.user)).await else {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            };
            let mut session = game_session(app, sites, game, identity.user, &identity.profile, &member).await;
            if activity {
                // Only the trusted launcher receives this; it passes it to Discord's SDK in memory.
                session["accessToken"] = json!(identity.token);
                if let Some(instance) = instance.as_deref().filter(|id| share::valid_instance(id)) {
                    session["shareToken"] = json!(share::token(sites, game, identity.user, instance, now() / 1000));
                }
            }
            let remember = web && web_origin == WEB;
            if remember {
                session["canonical"] = json!(crate::sites::url(&site));
            }
            let mut reply = json_reply(&session);
            if remember {
                web::remember(&mut reply, sites, identity.user, now() / 1000);
            }
            reply
        }
        (Method::POST, "/api/activity-hub") if activity => hub::request(app, sites, application, guild, request.body).await?,
        (Method::POST, "/api/discord-share") if activity => share::request(app, sites, application, guild, request.body).await?,
        _ => missing(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "entry", rename_all = "lowercase", deny_unknown_fields)]
enum Entry {
    Web { code: String, verifier: String, site: String },
    Activity { code: String, site: Option<String>, instance: Option<String> },
    Catalog { code: String, verifier: String, server: String },
}

struct Identity {
    user: Id,
    token: String,
    profile: User,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
struct User {
    id: String,
    username: Option<String>,
    global_name: Option<String>,
    avatar: Option<String>,
}

async fn exchange(app: &App, application: Id, secret: &str, code: &str, verifier: Option<&str>, web_origin: &str) -> Result<Identity, ()> {
    let api = &app.config.discord_api;
    let mut form = format!("grant_type=authorization_code&client_id={application}&client_secret={}&code={}", encode(secret), encode(code));
    if let Some(verifier) = verifier {
        form.push_str(&format!("&redirect_uri={}&code_verifier={verifier}", encode(&format!("{web_origin}/oauth/callback"))));
    }
    let client = Client::builder().build().map_err(|_| ())?;
    let token = timeout(TIMEOUT, async {
        client
            .post(format!("{api}/oauth2/token"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await?
            .error_for_status()?
            .json::<Token>()
            .await
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let user = discord_user(app, &token.access_token).await?;
    let id = user.id.parse().ok().filter(|id| *id > 0).ok_or(())?;
    Ok(Identity { user: id, token: token.access_token, profile: user })
}

async fn discord_user(app: &App, token: &str) -> Result<User, ()> {
    let api = &app.config.discord_api;
    let client = Client::builder().build().map_err(|_| ())?;
    timeout(TIMEOUT, async {
        client.get(format!("{api}/users/@me")).header("authorization", format!("Bearer {token}")).send().await?.error_for_status()?.json::<User>().await
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

async fn game_session(app: &App, sites: &super::Sites, game: &str, user: Id, profile: &User, member: &Value) -> Value {
    let (player, grant) = sites.grant(game, user, now() / 1000);
    let profile = player_profile(app.db(), game, &player, user, profile, member).await;
    json!({ "site": game, "grant": grant, "profile": profile })
}

async fn player_profile(db: &Db, site: &str, player: &str, user_id: Id, user: &User, member: &Value) -> Option<Value> {
    let username = user.username.as_deref().filter(|name| !name.is_empty())?;
    let display = member
        .get("nick")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| user.global_name.as_deref().filter(|name| !name.is_empty()))
        .unwrap_or(username);
    let avatar = if let Some(hash) = user.avatar.as_deref() {
        timeout(Duration::from_secs(1), avatar_url(db, site, player, user_id, hash)).await.ok().flatten()
    } else {
        None
    };
    Some(json!({ "displayName": display, "username": username, "avatarUrl": avatar }))
}

async fn avatar_url(db: &Db, site: &str, player: &str, user: Id, hash: &str) -> Option<String> {
    let cached = db.site_avatar(site, player).await.ok().flatten();
    let url = format!("/_game/{site}/_imp/avatar/{player}");
    if cached.as_ref().is_some_and(|(stored, _)| stored == hash) {
        return Some(url);
    }
    if let Some(image) = player_avatar(user, hash).await
        && db.set_site_avatar(site, player, hash, &image).await.unwrap_or(false)
    {
        return Some(url);
    }
    cached.map(|_| url)
}

async fn player_avatar(user: Id, hash: &str) -> Option<String> {
    const MAX_BYTES: usize = 8 * 1024;
    let digest = hash.strip_prefix("a_").unwrap_or(hash);
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Discord's avatar URLs include the account ID. Cache the image behind a site-local URL.
    let client = Client::builder().redirect(Policy::none()).build().ok()?;
    let mut reply = client.get(format!("https://cdn.discordapp.com/avatars/{user}/{hash}.png?size=32")).send().await.ok()?;
    if !reply.status().is_success()
        || reply.headers().get("content-type")?.to_str().ok()? != "image/png"
        || reply.content_length().is_some_and(|len| len > MAX_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.ok()? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then(|| super::BASE64.encode(bytes))
}

fn valid_web_code(code: &str, verifier: &str) -> bool {
    !code.is_empty() && code.len() <= 512 && opaque(code) && verifier.len() == 43 && opaque(verifier)
}

fn opaque(value: &str) -> bool {
    value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { char::from(b).to_string() } else { format!("%{b:02X}") })
        .collect()
}
