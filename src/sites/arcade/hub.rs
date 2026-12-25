//! Browsing the hub is only possible in a live Activity in the pilot server.

use nanocode_executor::timeout;
use nanocode_http::{
    StatusCode as Status,
    server::{Incoming, Reply},
};
use serde::Deserialize;
use serde_json::json;

use super::{TIMEOUT, catalog, discord_user, failure, game_session, json_reply, missing, read_json, share, site_id};
use crate::{agent::now, app::App, discord::Id, sites::Sites};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    token: String,
    instance: String,
    site: Option<String>,
}

pub(super) async fn request(app: &App, sites: &Sites, application: Id, guild: Id, body: Incoming) -> Result<Reply, String> {
    let Ok(input) = read_json::<Input>(body).await else {
        return Ok(failure(Status::BAD_REQUEST, "Invalid Activity hub request."));
    };
    if !(1..=512).contains(&input.token.len())
        || !input.token.bytes().all(|b| b.is_ascii_graphic())
        || !share::valid_instance(&input.instance)
        || input.site.as_deref().is_some_and(|id| !site_id(id))
    {
        return Ok(failure(Status::BAD_REQUEST, "Invalid Activity hub request."));
    }
    let Some((profile, user)) =
        discord_user(app, &input.token).await.ok().and_then(|profile| Some((profile.id.parse::<Id>().ok()?, profile))).map(|(id, profile)| (profile, id))
    else {
        return Ok(failure(Status::UNAUTHORIZED, "Reopen the hub in Discord."));
    };
    let Ok(Ok(instance)) = timeout(TIMEOUT, app.rest.activity_instance(application, &input.instance)).await else {
        return Ok(failure(Status::FORBIDDEN, "Discord couldn't verify this Activity. Try again."));
    };
    if share::destination(&instance, application, guild, user, &input.instance).is_none() {
        return Ok(failure(Status::FORBIDDEN, "Open the hub inside its Discord server."));
    }
    let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, user)).await else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can open the hub."));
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
        let mut session = game_session(app, sites, id, user, &profile, &member).await;
        session["shareToken"] = json!(share::token(sites, id, user, &input.instance, now() / 1000));
        return Ok(json_reply(&session));
    }
    let games: Vec<_> = games.map(|entry| json!({ "id": entry.site.id, "name": entry.site.slug })).collect();
    Ok(json_reply(&json!({ "imprints": games })))
}
