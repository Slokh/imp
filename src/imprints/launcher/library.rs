//! The server library, in a browser or in a live Activity. It is private even when individual Imprints are public.

use nanocode_executor::timeout;
use nanocode_http::{
    StatusCode as Status,
    server::{Incoming, Reply},
};
use nanocode_sync::future::join;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{TIMEOUT, failure, imprint_id, json_reply, missing, read_json, session, share};
use crate::{
    agent::now,
    app::App,
    discord::Id,
    imprints::{GRANT_SECONDS, Imprints, label, metadata, origin},
};

const CONTEXT: &str = "imp activity library";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    pub server: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    token: String,
    instance: String,
    imprint: Option<String>,
}

pub(super) async fn member(app: &App, guild: Id, user: Id) -> Option<Vec<Id>> {
    let member = timeout(TIMEOUT, app.rest.member(guild, user)).await.ok()?.ok()?;
    roles(&member)
}

fn roles(member: &serde_json::Value) -> Option<Vec<Id>> {
    if member["pending"].as_bool() == Some(true) {
        return None;
    }
    member["roles"].as_array()?.iter().map(|role| role.as_str()?.parse().ok()).collect()
}

pub(super) async fn lookup(app: &App, server: &str) -> Result<Option<Id>, String> {
    if !label(server) {
        return Ok(None);
    }
    Ok(app.db().imprint_server(server).await?.and_then(|(guild, _)| guild.parse().ok()))
}

pub(super) async fn list(app: &App, server: &str, user: Id) -> Result<Reply, String> {
    let Some(guild) = lookup(app, server).await? else { return Ok(missing()) };
    let Some(roles) = member(app, guild, user).await else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can see its Imprints."));
    };
    let Some(entries) = visible(app, guild, user, &roles).await? else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting. Try again shortly."));
    };
    let listings: Vec<_> = entries.iter().map(|entry| metadata::listing(entry, false)).collect();
    Ok(json_reply(&json!({ "url": format!("{}/", origin(server)), "server": identity(app, guild), "imprints": listings })))
}

/// The server's name and icon.
pub(super) fn identity(app: &App, guild: Id) -> Value {
    let cache = app.cache();
    let server = cache.guild(guild);
    let icon = server.and_then(|server| server.icon.as_deref()).map(|hash| format!("https://cdn.discordapp.com/icons/{guild}/{hash}.png?size=128"));
    json!({ "name": server.map(|server| &server.name), "icon": icon })
}

async fn visible(app: &App, guild: Id, user: Id, roles: &[Id]) -> Result<Option<Vec<crate::imprints::db::LibraryEntry>>, String> {
    let entries = app.db().imprint_library(&guild.to_string()).await?;
    let cache = app.cache();
    let (Some(server), Some(bot)) = (cache.guild(guild), cache.me) else { return Ok(None) };
    Ok(Some(
        entries
            .into_iter()
            .filter(|row| {
                [&row.origin, &row.latest].into_iter().all(|channel| {
                    channel.parse().ok().is_some_and(|id| cache.can_discover(server, id, user, Some(roles)) && cache.can_discover(server, id, bot, None))
                })
            })
            .collect(),
    ))
}

// The library token keeps Discord OAuth credentials out of subsequent API requests. It lasts as long as an
// Imprint's grant, so there is a home to return to; every use rechecks that the live Activity is in the token's server,
// and the member's channels.
pub(super) fn token(imprints: &Imprints, user: Id, guild: Id, instance: &str, now: i64) -> String {
    imprints.sign(CONTEXT, &format!("{user}.{guild}.{instance}"), now + GRANT_SECONDS)
}

/// The user and server of a token, when it is for this instance.
fn verify(imprints: &Imprints, token: &str, instance: &str, now: i64) -> Option<(Id, Id)> {
    let (user, rest) = imprints.verify(CONTEXT, token, now)?.split_once('.')?;
    let (guild, bound) = rest.split_once('.')?;
    (bound == instance).then_some((user.parse().ok()?, guild.parse().ok()?))
}

pub(super) async fn request(app: &App, imprints: &Imprints, application: Id, body: Incoming) -> Result<Reply, String> {
    let Ok(input) = read_json::<Input>(body).await else {
        return Ok(failure(Status::BAD_REQUEST, "Invalid library request."));
    };
    if !share::valid_instance(&input.instance) || input.imprint.as_deref().is_some_and(|id| !imprint_id(id)) {
        return Ok(failure(Status::BAD_REQUEST, "Invalid library request."));
    }
    let Some((user, guild)) = verify(imprints, &input.token, &input.instance, now() / 1000) else {
        return Ok(failure(Status::UNAUTHORIZED, "Reopen the library in Discord."));
    };
    if !app.active(guild) {
        return Ok(missing());
    }
    let (instance, member) = timeout(TIMEOUT, join(app.rest.activity_instance(application, &input.instance), app.rest.member(guild, user)))
        .await
        .map_err(|_| "Discord is taking too long. Try again.")?;
    let Ok(instance) = instance else {
        return Ok(failure(Status::FORBIDDEN, "Discord couldn't verify this Activity. Try again."));
    };
    if share::destination(&instance, application, guild, user, &input.instance).is_none() {
        return Ok(failure(Status::FORBIDDEN, "Open the library inside its Discord server."));
    }
    let Ok(member) = member else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can open the library."));
    };
    let Some(roles) = roles(&member) else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can open the library."));
    };
    let Some(entries) = visible(app, guild, user, &roles).await? else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting. Try again shortly."));
    };
    if let Some(id) = input.imprint.as_deref() {
        if !entries.iter().any(|entry| entry.imprint.activity && entry.imprint.id == id) {
            return Ok(missing());
        }
        let mut session = session(app, imprints, id, user, None, &member).await?;
        session["shareToken"] = json!(share::token(imprints, id, user, &input.instance, now() / 1000));
        return Ok(json_reply(&session));
    }
    let listings: Vec<_> = entries.iter().map(|entry| metadata::listing(entry, true)).collect();
    Ok(json_reply(&json!({ "server": identity(app, guild), "imprints": listings })))
}
