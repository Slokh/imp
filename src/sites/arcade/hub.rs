//! Browsing the hub is only possible in a live Activity in the pilot server.

use base64::Engine as _;
use nanocode_executor::timeout;
use nanocode_http::{
    StatusCode as Status,
    server::{Incoming, Reply},
};
use nanocode_sync::future::join;
use serde::Deserialize;
use serde_json::json;

use super::{TIMEOUT, User, catalog, failure, game_session, json_reply, missing, read_json, share, site_id};
use crate::{
    agent::now,
    app::App,
    discord::Id,
    sites::{BASE64, Sites, metadata},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    token: String,
    instance: String,
    site: Option<String>,
}

const CONTEXT: &str = "imp activity hub v1";
const LIFETIME: i64 = 15 * 60;

// The hub ticket keeps Discord OAuth credentials out of subsequent API requests.
pub(super) fn token(sites: &Sites, user: Id, instance: &str, now: i64) -> String {
    let claims = format!("{user}.{instance}.{}", now + LIFETIME);
    format!("{claims}.{}", BASE64.encode(sites.mac(CONTEXT, &claims).finish().as_ref()))
}

fn user(sites: &Sites, token: &str, instance: &str, now: i64) -> Option<Id> {
    if token.len() > 256 {
        return None;
    }
    let (claims, signature) = token.rsplit_once('.')?;
    let (id, rest) = claims.split_once('.')?;
    let (bound, until) = rest.split_once('.')?;
    if bound != instance || until.parse::<i64>().ok()? <= now {
        return None;
    }
    sites.mac(CONTEXT, claims).verify(&BASE64.decode(signature).ok()?).ok()?;
    id.parse().ok()
}

pub(super) async fn request(app: &App, sites: &Sites, application: Id, guild: Id, body: Incoming) -> Result<Reply, String> {
    let Ok(input) = read_json::<Input>(body).await else {
        return Ok(failure(Status::BAD_REQUEST, "Invalid Activity hub request."));
    };
    if !share::valid_instance(&input.instance) || input.site.as_deref().is_some_and(|id| !site_id(id)) {
        return Ok(failure(Status::BAD_REQUEST, "Invalid game library request."));
    }
    let Some(user) = user(sites, &input.token, &input.instance, now() / 1000) else {
        return Ok(failure(Status::UNAUTHORIZED, "Reopen the game library in Discord."));
    };
    let (instance, member) = timeout(TIMEOUT, join(app.rest.activity_instance(application, &input.instance), app.rest.member(guild, user)))
        .await
        .map_err(|_| "Discord is taking too long. Try again.")?;
    let Ok(instance) = instance else {
        return Ok(failure(Status::FORBIDDEN, "Discord couldn't verify this Activity. Try again."));
    };
    if share::destination(&instance, application, guild, user, &input.instance).is_none() {
        return Ok(failure(Status::FORBIDDEN, "Open the game library inside its Discord server."));
    }
    let Ok(member) = member else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can open the library."));
    };
    let Some(roles) = catalog::roles(&member) else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can open the hub."));
    };
    let Some(entries) = catalog::visible(app, guild, user, &roles).await? else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting. Try again shortly."));
    };
    let mut games = entries.into_iter().filter(|entry| entry.site.activity);
    if let Some(id) = input.site.as_deref() {
        if !games.any(|entry| entry.site.id == id) {
            return Ok(missing());
        }
        let mut session = if let Some(profile) = member.get("user").cloned().and_then(|value| serde_json::from_value::<User>(value).ok()) {
            game_session(app, sites, id, user, &profile, &member).await
        } else {
            let (_, grant) = sites.grant(id, user, now() / 1000);
            json!({"site": id, "grant": grant, "profile": null})
        };
        session["shareToken"] = json!(share::token(sites, id, user, &input.instance, now() / 1000));
        return Ok(json_reply(&session));
    }
    let games: Vec<_> = games.map(|entry| metadata::listing(&entry, true)).collect();
    Ok(json_reply(&json!({ "imprints": games })))
}
