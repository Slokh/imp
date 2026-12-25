//! Only the trusted launcher gets a chat share token. The game itself can only ask to show a preview.

use base64::Engine as _;
use nanocode_executor::timeout;
use nanocode_http::{
    StatusCode as Status,
    server::{Incoming, Reply},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    TIMEOUT,
    card::{Card, Input},
    failure, json_reply, opaque, read_json, site_id,
};
use crate::{
    agent::now,
    app::App,
    discord::Id,
    sites::{BASE64, GRANT_LIFETIME, Sites},
};

const CONTEXT: &str = "imp activity share v1";

pub(super) fn valid_instance(id: &str) -> bool {
    (1..=160).contains(&id.len()) && opaque(id)
}

pub(super) fn token(sites: &Sites, site: &str, user: Id, instance: &str, now: i64) -> String {
    let claims = format!("{site}.{user}.{instance}.{}", now + GRANT_LIFETIME.as_secs() as i64);
    format!("{claims}.{}", BASE64.encode(sites.mac(CONTEXT, &claims).finish().as_ref()))
}

fn verify<'a>(sites: &Sites, value: &'a str, now: i64) -> Option<(&'a str, Id, &'a str)> {
    if value.len() > 270 {
        return None;
    }
    let (claims, signature) = value.rsplit_once('.')?;
    let (site, rest) = claims.split_once('.')?;
    let (user, rest) = rest.split_once('.')?;
    let (instance, until) = rest.split_once('.')?;
    let user = user.parse().ok()?;
    (site_id(site)
        && valid_instance(instance)
        && until.parse::<i64>().is_ok_and(|until| until > now)
        && BASE64.decode(signature).is_ok_and(|tag| sites.mac(CONTEXT, claims).verify(&tag).is_ok()))
    .then_some((site, user, instance))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Share {
    Preview { token: String, message: Option<Input> },
    Post { token: String, channel: String, message: Input, nonce: String },
}

/// Resolve the destination from Discord, never from a channel selected by a published page.
pub(super) fn destination(activity: &Value, application: Id, guild: Id, user: Id, instance: &str) -> Option<Id> {
    let location = &activity["location"];
    if activity["application_id"].as_str()?.parse::<Id>().ok()? != application
        || activity["instance_id"].as_str()? != instance
        || location["kind"] != "gc"
        || location["guild_id"].as_str()?.parse::<Id>().ok()? != guild
        || !activity["users"].as_array()?.iter().any(|id| id.as_str().and_then(|id| id.parse().ok()) == Some(user))
    {
        return None;
    }
    location["channel_id"].as_str()?.parse().ok()
}

pub(super) async fn request(app: &App, sites: &Sites, application: Id, guild: Id, body: Incoming) -> Result<Reply, String> {
    let share: Share = match read_json(body).await {
        Ok(share) => share,
        Err(status) => return Ok(failure(status, "Invalid share request.")),
    };
    let token = match &share {
        Share::Preview { token, .. } | Share::Post { token, .. } => token,
    };
    let at = now();
    let Some((game, user, instance)) = verify(sites, token, at / 1000) else {
        return Ok(failure(Status::UNAUTHORIZED, "Reopen the Activity in Discord to share."));
    };
    let Ok(Ok(activity)) = timeout(TIMEOUT, app.rest.activity_instance(application, instance)).await else {
        return Ok(failure(Status::FORBIDDEN, "Discord couldn't verify this Activity session."));
    };
    let Some(channel) = destination(&activity, application, guild, user, instance) else {
        return Ok(failure(Status::FORBIDDEN, "You can only share to the channel where you're playing."));
    };
    let Some(channel_name) = ({
        let cache = app.cache();
        cache
            .guild(guild)
            .filter(|guild| cache.can_post(guild, channel, user) && cache.me.is_some_and(|me| cache.can_post(guild, channel, me)))
            .and_then(|guild| guild.channel_name(channel))
            .map(str::to_owned)
    }) else {
        return Ok(failure(Status::FORBIDDEN, "Can't post in this channel."));
    };
    let Some(site) = app.db().site_open(&guild.to_string(), game).await?.filter(|site| site.activity && !site.hub_redirect) else {
        return Ok(failure(Status::NOT_FOUND, "That Imprint isn't available."));
    };
    let (confirmed, nonce, message) = match share {
        Share::Preview { message, .. } => {
            let card = match Card::read(app.db(), &site, message).await {
                Ok(card) => card,
                Err(status) => return Ok(failure(status, "Use a short headline, detail, and an optional published image.")),
            };
            let mut preview = serde_json::to_value(card).map_err(|e| e.to_string())?;
            preview["channel"] = json!(channel.to_string());
            preview["channelName"] = json!(channel_name);
            return Ok(json_reply(&preview));
        }
        Share::Post { channel, nonce, message, .. } => (channel, nonce, message),
    };
    if confirmed.parse::<Id>().ok() != Some(channel) {
        return Ok(failure(Status::FORBIDDEN, "The Activity channel changed. Preview the share again."));
    }
    if nonce.len() != 22 || !opaque(&nonce) {
        return Ok(failure(Status::BAD_REQUEST, "Preview the share again."));
    }
    let card = match Card::read(app.db(), &site, Some(message)).await {
        Ok(card) => card,
        Err(status) => return Ok(failure(status, "Use a short headline, detail, and an optional published image.")),
    };
    let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, user)).await else {
        return Ok(failure(Status::FORBIDDEN, "Can't post for this player."));
    };
    if member["pending"] == true || member["communication_disabled_until"].as_str().and_then(crate::text::parse_time).is_some_and(|until| until > at) {
        return Ok(failure(Status::FORBIDDEN, "You can't post in this channel right now."));
    }
    if !app.allow_arcade_share(user, at) {
        return Ok(failure(Status::TOO_MANY_REQUESTS, "Wait a moment before sharing again."));
    }
    let payload = card.discord(&site, Some(user), &nonce);
    if !matches!(timeout(TIMEOUT, app.rest.send(channel, &payload, &[])).await, Ok(Ok(_))) {
        return Ok(failure(Status::BAD_GATEWAY, "Couldn't confirm that Discord posted the card. Check the channel before trying again."));
    }
    Ok(json_reply(&json!({ "shared": true })))
}
