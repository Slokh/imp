//! A first-party Activity pilot. Published pages still run under their separate sandbox policy.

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
use crate::{agent::now, app::App, discord::Id};

pub const HOST: &str = "arcade.imp.house";
pub const WEB: &str = "https://arcade.imp.house";
pub const PROFILE_NOTICE: &str = "Playing shares your Discord display name, username, and avatar with this game.";
const TIMEOUT: Duration = Duration::from_secs(5);

pub fn enabled(app: &App) -> bool {
    app.sites.get().is_some() && app.config.arcade_guild.is_some() && app.config.discord_client_secret.is_some() && !app.config.dry
}

pub fn site_id(site: &str) -> bool {
    site.len() == 22 && opaque(site)
}

pub fn available(app: &App, guild: Id) -> bool {
    enabled(app) && app.config.arcade_guild == Some(guild)
}

fn first_party(mut reply: Reply) -> Reply {
    reply.headers.remove("access-control-allow-origin");
    reply.headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; frame-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors https://discord.com https://*.discord.com https://*.discordsays.com",
        ),
    );
    reply
}

pub(super) async fn serve(app: &App, request: Request) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if path.starts_with("/_game/") || path == "/imp.js" {
        let Some(guild) = app.config.arcade_guild else { return Ok(missing()) };
        return super::http::arcade_game(app, request, guild).await;
    }
    serve_inner(app, request).await.map(first_party)
}

async fn serve_inner(app: &App, request: Request) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if matches!(request.method, Method::GET | Method::HEAD) {
        let asset = match path {
            "/" | "/oauth/callback" => Some(("text/html; charset=utf-8", include_str!("arcade-ui/index.html"))),
            "/arcade.css" => Some(("text/css; charset=utf-8", include_str!("arcade-ui/arcade.css"))),
            "/arcade.mjs" => Some(("text/javascript; charset=utf-8", include_str!("arcade-ui/arcade.mjs"))),
            "/discord-sdk.mjs" => Some(("text/javascript; charset=utf-8", include_str!("arcade-ui/discord-sdk.mjs"))),
            "/robots.txt" => Some(("text/plain", "User-agent: *\nDisallow:\n")),
            _ => None,
        };
        if let Some((mime, body)) = asset {
            return Ok(typed(Status::OK, mime, body));
        }
    }
    let (Some(guild), Some(secret), Some(sites)) = (app.config.arcade_guild, &app.config.discord_client_secret, app.sites.get()) else {
        return Ok(missing());
    };
    let Some(application) = app.cache().application else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting"));
    };
    let origin = request.headers.get("origin").and_then(|h| h.to_str().ok());
    let web = origin == Some(WEB);
    let activity = origin == Some(format!("https://{application}.discordsays.com").as_str());
    Ok(match (request.method, path) {
        (Method::GET, "/api/config") => json_reply(&json!({ "application": application.to_string(), "redirect": format!("{WEB}/oauth/callback") })),
        (Method::POST, "/api/session") if web || activity => {
            let entry: Entry = match read_json(request.body).await {
                Ok(entry) => entry,
                Err(status) => return Ok(failure(status, "Invalid Discord sign-in")),
            };
            let (code, verifier, requested) = match entry {
                Entry::Web { code, verifier, site } if web && verifier.len() == 43 && opaque(&verifier) && site_id(&site) => (code, Some(verifier), Some(site)),
                Entry::Activity { code } if activity => (code, None, None),
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in")),
            };
            if code.is_empty() || code.len() > 512 || !opaque(&code) {
                return Ok(failure(Status::BAD_REQUEST, "Invalid Discord code"));
            }
            let Ok(identity) = exchange(app, application, secret, &code, verifier.as_deref()).await else {
                return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
            };
            let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, identity.user)).await else {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            };
            let Some((game, disclosed)) = requested.map(|site| (site, true)).or_else(|| app.arcade_game(identity.user)) else {
                return Ok(failure(Status::NOT_FOUND, "Use Play in Discord on a game published by imp."));
            };
            if app.db().site_open(&guild.to_string(), &game).await?.is_none() {
                return Ok(failure(Status::NOT_FOUND, "That game isn't available."));
            }
            let (_, grant) = sites.grant(&game, identity.user, now() / 1000);
            let profile = player_profile(&identity, &member).await;
            let mut session = json!({ "site": game, "grant": grant, "profile": profile });
            if activity {
                // Only the trusted launcher receives this; it passes it to Discord's SDK in memory.
                session["accessToken"] = json!(identity.token);
                session["disclosed"] = json!(disclosed);
            }
            json_reply(&session)
        }
        _ => missing(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "entry", rename_all = "lowercase", deny_unknown_fields)]
enum Entry {
    Web { code: String, verifier: String, site: String },
    Activity { code: String },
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

async fn exchange(app: &App, application: Id, secret: &str, code: &str, verifier: Option<&str>) -> Result<Identity, ()> {
    let api = &app.config.discord_api;
    let mut form = format!("grant_type=authorization_code&client_id={application}&client_secret={}&code={}", encode(secret), encode(code));
    if let Some(verifier) = verifier {
        form.push_str(&format!("&redirect_uri={}&code_verifier={verifier}", encode(&format!("{WEB}/oauth/callback"))));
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
    let user = timeout(TIMEOUT, async {
        client
            .get(format!("{api}/users/@me"))
            .header("authorization", format!("Bearer {}", token.access_token))
            .send()
            .await?
            .error_for_status()?
            .json::<User>()
            .await
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let id = user.id.parse().ok().filter(|id| *id > 0).ok_or(())?;
    Ok(Identity { user: id, token: token.access_token, profile: user })
}

async fn player_profile(identity: &Identity, member: &Value) -> Option<Value> {
    let user = &identity.profile;
    let username = user.username.as_deref().filter(|name| !name.is_empty())?;
    let display = member
        .get("nick")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| user.global_name.as_deref().filter(|name| !name.is_empty()))
        .unwrap_or(username);
    let avatar =
        if let Some(hash) = user.avatar.as_deref() { timeout(Duration::from_secs(1), player_avatar(identity.user, hash)).await.ok().flatten() } else { None };
    Some(json!({ "displayName": display, "username": username, "avatarUrl": avatar }))
}

async fn player_avatar(user: Id, hash: &str) -> Option<String> {
    const MAX_BYTES: usize = 8 * 1024;
    let digest = hash.strip_prefix("a_").unwrap_or(hash);
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Discord's normal avatar URLs include the account ID. Send only the image.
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
    bytes.starts_with(b"\x89PNG\r\n\x1a\n").then(|| format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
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
