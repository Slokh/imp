//! A first-party Activity pilot. Published pages still run under their separate sandbox policy.

use std::time::Duration;

use nanocode_executor::timeout;
use nanocode_http::{
    Client, Method, StatusCode as Status,
    server::{Reply, Request},
    types::HeaderValue,
};
use serde::Deserialize;
use serde_json::json;

use super::http::{failure, json_reply, missing, read_json, typed};
use crate::{agent::now, app::App, discord::Id};

pub const HOST: &str = "arcade.imp.house";
pub const WEB: &str = "https://arcade.imp.house";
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
            if !matches!(timeout(TIMEOUT, app.rest.member(guild, identity.user)).await, Ok(Ok(_))) {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            }
            let Some(game) = requested.or_else(|| app.arcade_game(identity.user)) else {
                return Ok(failure(Status::NOT_FOUND, "Use Play in Discord on a game published by imp."));
            };
            if app.db().site_open(&guild.to_string(), &game).await?.is_none() {
                return Ok(failure(Status::NOT_FOUND, "That game isn't available."));
            }
            let (_, grant) = sites.grant(&game, identity.user, now() / 1000);
            if activity {
                // Only the trusted launcher receives this; it passes it to Discord's SDK in memory.
                json_reply(&json!({ "site": game, "grant": grant, "accessToken": identity.token }))
            } else {
                json_reply(&json!({ "site": game, "grant": grant }))
            }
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
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
struct User {
    id: String,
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
    let user = user.id.parse().ok().filter(|id| *id > 0).ok_or(())?;
    Ok(Identity { user, token: token.access_token })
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
