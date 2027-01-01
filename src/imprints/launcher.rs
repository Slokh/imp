//! The trusted launcher for Discord Activities and the web. Published pages still run under their separate sandbox policy.

mod card;
mod console;
mod library;
mod share;
pub(super) mod web;

use std::{sync::Arc, time::Duration};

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

use super::{
    db::Imprint,
    http::{failure, json_reply, missing, read_json, read_json_within, typed},
};
use crate::{agent::now, app::App, db::Db, discord::Id, text};

pub const WEB: &str = "https://open.imp.house";
const TIMEOUT: Duration = Duration::from_secs(5);

pub fn enabled(app: &App) -> bool {
    app.imprints.get().is_some() && app.config.discord_client_secret.is_some()
}

pub fn imprint_id(id: &str) -> bool {
    id.len() == 22 && opaque(id)
}

pub(super) fn player_id(player: &str) -> bool {
    player.len() == 43 && opaque(player)
}

/// An Imprint published as an Activity, and its server.
async fn playable(app: &App, id: &str) -> Result<Option<(Id, Imprint)>, String> {
    Ok(app.db().imprint_open(id).await?.filter(|(_, imprint)| imprint.activity))
}

fn first_party(mut reply: Reply, ancestors: &str) -> Reply {
    reply.headers.remove("access-control-allow-origin");
    reply.headers.insert(
        "content-security-policy",
        HeaderValue::from_str(&format!(
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; frame-src 'self'; img-src 'self' https://*.imp.house https://cdn.discordapp.com/icons/ https://cdn.discordapp.com/avatars/; base-uri 'none'; form-action 'none'; frame-ancestors {ancestors}",
        )).expect("validated frame origins"),
    );
    reply
}

pub(super) async fn serve(app: &Arc<App>, request: Request) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if path.starts_with("/_imprint/") {
        return super::http::mounted(app, request).await;
    }
    // Discord frames the root, and an Imprint or library page frames its own view. Nothing frames the rest.
    let ancestors = match path {
        "/" => "https://discord.com https://*.discord.com https://*.discordsays.com".to_owned(),
        "/embed" => {
            let Some(id) = web::query(&request.target, "imprint").filter(|id| imprint_id(id)) else { return Ok(missing()) };
            let Some((_, imprint)) = playable(app, id).await? else { return Ok(missing()) };
            crate::imprints::origin(&imprint.subdomain)
        }
        "/library" => {
            let Some(server) = web::query(&request.target, "server") else { return Ok(missing()) };
            if library::lookup(app, server).await?.is_none() {
                return Ok(missing());
            }
            crate::imprints::origin(server)
        }
        _ => "'none'".into(),
    };
    serve_inner(app, request).await.map(|reply| first_party(reply, &ancestors))
}

async fn serve_inner(app: &Arc<App>, request: Request) -> Result<Reply, String> {
    let path = request.target.split('?').next().unwrap_or_default();
    if matches!(request.method, Method::GET | Method::HEAD) {
        let asset = match path {
            "/" | "/embed" | "/library" | "/login" | "/oauth/callback" => Some(("text/html; charset=utf-8", include_str!("launcher-ui/index.html"))),
            "/launcher.css" => Some(("text/css; charset=utf-8", include_str!("launcher-ui/launcher.css"))),
            "/launcher.mjs" => Some(("text/javascript; charset=utf-8", include_str!("launcher-ui/launcher.mjs"))),
            "/poster.mjs" => Some(("text/javascript; charset=utf-8", include_str!("launcher-ui/poster.mjs"))),
            "/discord-sdk.mjs" => Some(("text/javascript; charset=utf-8", include_str!("launcher-ui/discord-sdk.mjs"))),
            "/robots.txt" => Some(("text/plain", "User-agent: *\nDisallow:\n")),
            _ => None,
        };
        if let Some((mime, body)) = asset {
            let mut response = typed(Status::OK, mime, body);
            if path == "/discord-sdk.mjs" {
                response.headers.insert("cache-control", HeaderValue::from_static("public, max-age=86400"));
            }
            if path == "/" {
                response.headers.insert("link", HeaderValue::from_static("</discord-sdk.mjs>; rel=modulepreload"));
            }
            return Ok(response);
        }
    }
    let (Some(secret), Some(imprints)) = (&app.config.discord_client_secret, app.imprints.get()) else {
        return Ok(missing());
    };
    let Some(application) = app.cache().application else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting"));
    };
    if console::owns(path) {
        return console::serve(app, imprints, request).await;
    }
    let origin = request.headers.get("origin").and_then(|h| h.to_str().ok());
    let web = origin == Some(WEB);
    let activity = origin == Some(format!("https://{application}.discordsays.com").as_str());
    Ok(match (request.method, path) {
        (Method::GET, "/api/config") => json_reply(&json!({ "application": application.to_string(), "redirect": format!("{WEB}/oauth/callback") })),
        (Method::POST, "/api/library") if web => {
            let Some(user) = web::player(request.headers.get("cookie").and_then(|h| h.to_str().ok()), imprints, now() / 1000) else {
                return Ok(failure(Status::UNAUTHORIZED, "Sign in with Discord to see this server's Imprints."));
            };
            let input: library::Page = match read_json(request.body).await {
                Ok(input) => input,
                Err(status) => return Ok(failure(status, "Invalid Imprint library.")),
            };
            library::list(app, &input.server, user).await?
        }
        (Method::POST, "/api/resume") if web => {
            let Some(user) = web::player(request.headers.get("cookie").and_then(|header| header.to_str().ok()), imprints, now() / 1000) else {
                return Ok(failure(Status::UNAUTHORIZED, "Sign in with Discord to open this Imprint."));
            };
            let input: web::Resume = match read_json::<web::Resume>(request.body).await {
                Ok(input) if imprint_id(&input.imprint) => input,
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Imprint.")),
            };
            let Some((guild, _)) = playable(app, &input.imprint).await? else { return Ok(missing()) };
            let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, user)).await else {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            };
            json_reply(&session(app, imprints, &input.imprint, user, None, &member).await?)
        }
        (Method::POST, "/api/session") if web || activity => {
            let entry: Entry = match read_json(request.body).await {
                Ok(entry) => entry,
                Err(status) => return Ok(failure(status, "Invalid Discord sign-in")),
            };
            let entry = match entry {
                Entry::Library { code, verifier, server } if web => {
                    if !valid_web_code(&code, &verifier) {
                        return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in"));
                    }
                    let Some(guild) = library::lookup(app, &server).await? else { return Ok(missing()) };
                    let Ok(identity) = exchange(app, application, secret, &code, Some(&verifier)).await else {
                        return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
                    };
                    if library::member(app, guild, identity.user).await.is_none() {
                        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can see its Imprints."));
                    }
                    let mut reply = json_reply(&json!({ "canonical": format!("{}/", crate::imprints::origin(&server)) }));
                    web::remember(&mut reply, imprints, identity.user, now() / 1000);
                    return Ok(reply);
                }
                Entry::Browser { code, verifier } if web => {
                    if !valid_web_code(&code, &verifier) {
                        return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in"));
                    }
                    let Ok(identity) = exchange(app, application, secret, &code, Some(&verifier)).await else {
                        return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
                    };
                    let home = if identity.user == app.config.maintainer { format!("{WEB}/console") } else { "https://imp.house/".to_owned() };
                    let mut reply = json_reply(&json!({ "canonical": home }));
                    web::remember(&mut reply, imprints, identity.user, now() / 1000);
                    return Ok(reply);
                }
                entry => entry,
            };
            let (code, verifier, requested, place) = match entry {
                Entry::Web { code, verifier, imprint } if web && valid_web_code(&code, &verifier) && imprint_id(&imprint) => {
                    (code, Some(verifier), Some(imprint), None)
                }
                Entry::Activity { code, imprint, instance, server }
                    if activity && imprint.as_deref().is_none_or(imprint_id) && share::valid_instance(&instance) =>
                {
                    let Some(server) = server.and_then(|server| server.parse::<Id>().ok()) else {
                        return Ok(failure(Status::FORBIDDEN, "Open this inside a Discord server."));
                    };
                    (code, None, imprint, Some((instance, server)))
                }
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in")),
            };
            if code.is_empty() || code.len() > 512 || !opaque(&code) {
                return Ok(failure(Status::BAD_REQUEST, "Invalid Discord code"));
            }
            let Ok(identity) = exchange(app, application, secret, &code, verifier.as_deref()).await else {
                return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
            };
            // The player's Discord client says which server the Activity is in, so it decides only which Imprints fit
            // there. Who may open one is checked against the Imprint's own server.
            let selection = requested.or_else(|| place.as_ref().and_then(|(_, server)| app.launched(*server, identity.user)));
            let Some(id) = selection.as_deref() else {
                let Some((instance, server)) = place else { return Ok(missing()) };
                // Discord verifies the roster alongside the member check after SDK authentication.
                let ticket = library::token(imprints, identity.user, server, &instance, now() / 1000);
                return Ok(json_reply(&json!({ "library": true, "accessToken": identity.token, "libraryToken": ticket })));
            };
            let fits = |owner: Id| place.as_ref().is_none_or(|(_, server)| *server == owner);
            let Some((guild, imprint)) = playable(app, id).await?.filter(|(owner, _)| fits(*owner)) else { return Ok(missing()) };
            let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, identity.user)).await else {
                return Ok(failure(Status::FORBIDDEN, "Only members of the Discord server can play together."));
            };
            let mut session = session(app, imprints, id, identity.user, Some(identity.profile), &member).await?;
            if let Some((instance, _)) = place {
                // Only the trusted launcher receives this; it passes it to Discord's SDK in memory.
                session["accessToken"] = json!(identity.token);
                session["shareToken"] = json!(share::token(imprints, id, identity.user, &instance, now() / 1000));
                return Ok(json_reply(&session));
            }
            session["canonical"] = json!(crate::imprints::url(&imprint));
            let mut reply = json_reply(&session);
            web::remember(&mut reply, imprints, identity.user, now() / 1000);
            reply
        }
        (Method::POST, "/api/activity-library") if activity => library::request(app, imprints, application, request.body).await?,
        (Method::POST, "/api/share") if activity => share::request(app, imprints, application, request.body).await?,
        _ => missing(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "entry", rename_all = "lowercase", deny_unknown_fields)]
enum Entry {
    Web {
        code: String,
        verifier: String,
        imprint: String,
    },
    Activity {
        code: String,
        imprint: Option<String>,
        instance: String,
        server: Option<String>,
    },
    Library {
        code: String,
        verifier: String,
        server: String,
    },
    /// Signs a browser in without opening anything.
    Browser {
        code: String,
        verifier: String,
    },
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
    let mut form = format!("grant_type=authorization_code&client_id={application}&client_secret={}&code={}", text::encode(secret), text::encode(code));
    if let Some(verifier) = verifier {
        form.push_str(&format!("&redirect_uri={}&code_verifier={verifier}", text::encode(&format!("{WEB}/oauth/callback"))));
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

async fn session(app: &App, imprints: &super::Imprints, id: &str, user: Id, profile: Option<User>, member: &Value) -> Result<Value, String> {
    let (player, grant) = imprints.grant(id, user, now() / 1000);
    if let Err(error) = app.db().imprint_opened(id, &player).await {
        crate::log(json!({ "event": "imprint.open_uncounted", "imprint": id, "error": error }));
    }
    let profile = match profile.or_else(|| serde_json::from_value(member["user"].clone()).ok()) {
        Some(profile) => player_profile(app.db(), id, &player, user, &profile, member).await,
        None => None,
    };
    let card = app.db().imprint_card(id, None).await?.flatten();
    let (title, look) = card.map(|card| (card.title, card.look)).unzip();
    Ok(json!({ "imprint": id, "grant": grant, "profile": profile, "title": title, "look": look.flatten() }))
}

async fn player_profile(db: &Db, id: &str, player: &str, user_id: Id, user: &User, member: &Value) -> Option<Value> {
    let username = user.username.as_deref().filter(|name| !name.is_empty())?;
    let display = member
        .get("nick")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| user.global_name.as_deref().filter(|name| !name.is_empty()))
        .unwrap_or(username);
    let avatar = if let Some(hash) = user.avatar.as_deref() {
        timeout(Duration::from_secs(1), avatar_url(db, id, player, user_id, hash)).await.ok().flatten()
    } else {
        None
    };
    Some(json!({ "displayName": display, "username": username, "avatarUrl": avatar }))
}

async fn avatar_url(db: &Db, id: &str, player: &str, user: Id, hash: &str) -> Option<String> {
    let cached = db.imprint_avatar(id, player).await.ok().flatten();
    let url = format!("/_imprint/{id}/_imp/avatar/{player}");
    if cached.as_ref().is_some_and(|(stored, _)| stored == hash) {
        return Some(url);
    }
    if let Some(image) = player_avatar(user, hash).await
        && db.set_imprint_avatar(id, player, hash, &image).await.unwrap_or(false)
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
    // Discord's avatar URLs include the account ID. Cache the image behind an Imprint-local URL.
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
