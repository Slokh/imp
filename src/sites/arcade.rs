//! A first-party Activity pilot. Published pages still run under their separate sandbox policy.

use std::time::Duration;

use nanocode::durability::SqlAccess;
use nanocode_executor::timeout;
use nanocode_http::{
    Client, Method, StatusCode as Status,
    server::{Reply, Request},
    types::HeaderValue,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::http::{failure, json_reply, missing, read_json, typed};
use crate::{agent::now, app::App, discord::Id};

pub const HOST: &str = "arcade.imp.house";
pub const WEB: &str = "https://arcade.imp.house";
const TIMEOUT: Duration = Duration::from_secs(5);

pub fn enabled(app: &App) -> bool {
    app.sites.get().is_some() && app.config.arcade_guild.is_some() && app.config.discord_client_secret.is_some() && !app.config.dry
}

pub fn available(app: &App, guild: Id) -> bool {
    enabled(app) && app.config.arcade_guild == Some(guild)
}

fn first_party(mut reply: Reply) -> Reply {
    reply.headers.remove("access-control-allow-origin");
    reply.headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors https://discord.com https://*.discord.com https://*.discordsays.com",
        ),
    );
    reply
}

pub(super) async fn serve(app: &App, request: Request) -> Result<Reply, String> {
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
    let game = format!("arcade-salmon-{guild}");
    let time = now() / 1000;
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
            let (code, verifier) = match entry {
                Entry::Web { code, verifier } if web && verifier.len() == 43 && opaque(&verifier) => (code, Some(verifier)),
                Entry::Activity { code } if activity => (code, None),
                _ => return Ok(failure(Status::BAD_REQUEST, "Invalid Discord sign-in")),
            };
            if code.is_empty() || code.len() > 512 || !opaque(&code) {
                return Ok(failure(Status::BAD_REQUEST, "Invalid Discord code"));
            }
            let Ok(identity) = exchange(app, application, secret, &code, verifier.as_deref()).await else {
                return Ok(failure(Status::UNAUTHORIZED, "Discord sign-in didn't go through. Try again."));
            };
            if !matches!(timeout(TIMEOUT, app.rest.member(guild, identity.user)).await, Ok(Ok(_))) {
                return Ok(failure(Status::FORBIDDEN, "Only members of the pilot server can vote."));
            }
            let (_, grant) = sites.grant(&game, identity.user, now() / 1000);
            if activity {
                // Only the trusted Activity launcher receives this; it passes it to Discord's SDK in memory.
                json_reply(&json!({ "grant": grant, "accessToken": identity.token }))
            } else {
                json_reply(&json!({ "grant": grant }))
            }
        }
        (method @ (Method::GET | Method::POST), "/api/vote") => {
            if method == Method::POST && !web && !activity {
                return Ok(failure(Status::FORBIDDEN, "Vote from the Arcade"));
            }
            let Some(player) = request
                .headers
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.strip_prefix("Bearer "))
                .and_then(|token| sites.player(token, &game, time))
            else {
                return Ok(failure(Status::UNAUTHORIZED, "Sign in with Discord to vote."));
            };
            if method == Method::POST {
                let vote: Vote = match read_json(request.body).await {
                    Ok(vote) if valid_vote(&vote) => vote,
                    Ok(_) => return Ok(failure(Status::BAD_REQUEST, "Pick a shade between 0 and 100")),
                    Err(status) => return Ok(failure(status, "Invalid vote")),
                };
                app.db()
                    .query(
                        SqlAccess::Write,
                        "arcade.salmon.vote",
                        "INSERT INTO arcade_salmon_votes(guild, player, shade) VALUES ($1, $2, $3::int)
                         ON CONFLICT (guild, player) DO NOTHING",
                        &[&guild.to_string(), player, &vote.shade.to_string()],
                    )
                    .await?;
            }
            json_reply(&status(app, guild, player).await?)
        }
        _ => missing(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "entry", rename_all = "lowercase", deny_unknown_fields)]
enum Entry {
    Web { code: String, verifier: String },
    Activity { code: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vote {
    shade: u8,
}

fn valid_vote(vote: &Vote) -> bool {
    vote.shade <= 100
}

async fn status(app: &App, guild: Id, player: &str) -> Result<Value, String> {
    let guild = guild.to_string();
    let mine = app
        .db()
        .query(SqlAccess::Read, "arcade.salmon.mine", "SELECT shade::text FROM arcade_salmon_votes WHERE guild=$1 AND player=$2", &[&guild, player])
        .await?;
    let Some(mine) = mine.first().and_then(|row| row.first()).and_then(Option::as_deref).and_then(|shade| shade.parse::<u8>().ok()) else {
        return Ok(json!({ "mine": null }));
    };
    let rows = app
        .db()
        .query(
            SqlAccess::Read,
            "arcade.salmon.results",
            "SELECT shade::text, count(*)::text FROM arcade_salmon_votes votes WHERE guild=$1 GROUP BY votes.shade ORDER BY votes.shade",
            &[&guild],
        )
        .await?;
    let counts: Vec<_> =
        rows.into_iter().filter_map(|row| Some((row.first()?.as_ref()?.parse::<u8>().ok()?, row.get(1)?.as_ref()?.parse::<u32>().ok()?))).collect();
    Ok(json!({ "mine": mine, "counts": counts }))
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
