//! Only the trusted launcher gets a chat share token. The Imprint itself can only ask to show a preview.

use std::time::Duration;

use nanocode_executor::timeout;
use nanocode_http::{
    StatusCode as Status,
    server::{Incoming, Reply},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    TIMEOUT,
    card::{Card, Fields},
    failure, imprint_id, json_reply, opaque, playable, read_json_within,
};
use crate::{
    agent::now,
    app::App,
    discord::{Id, rest::File},
    imprints::{GRANT_SECONDS, Imprints, metadata},
};

/// Room for a poster in base64 beside the words, and time to send it from a phone.
const BODY_MAX: usize = 1100 * 1024;
const BODY_TIME: Duration = Duration::from_secs(10);

const CONTEXT: &str = "imp activity share v1";

pub(super) fn valid_instance(id: &str) -> bool {
    (1..=160).contains(&id.len()) && opaque(id)
}

pub(super) fn token(imprints: &Imprints, imprint: &str, user: Id, instance: &str, now: i64) -> String {
    imprints.sign(CONTEXT, &format!("{imprint}.{user}.{instance}"), now + GRANT_SECONDS)
}

fn verify<'a>(imprints: &Imprints, value: &'a str, now: i64) -> Option<(&'a str, Id, &'a str)> {
    let (imprint, rest) = imprints.verify(CONTEXT, value, now)?.split_once('.')?;
    let (user, instance) = rest.split_once('.')?;
    let user = user.parse().ok()?;
    (imprint_id(imprint) && valid_instance(instance)).then_some((imprint, user, instance))
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Share {
    Preview { token: String, message: Fields },
    Post { token: String, channel: String, message: Fields, nonce: String, poster: String },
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

pub(super) async fn request(app: &App, imprints: &Imprints, application: Id, body: Incoming) -> Result<Reply, String> {
    let share: Share = match read_json_within(body, BODY_MAX, BODY_TIME).await {
        Ok(share) => share,
        Err(status) => return Ok(failure(status, "Invalid share request.")),
    };
    let token = match &share {
        Share::Preview { token, .. } | Share::Post { token, .. } => token,
    };
    let at = now();
    let Some((id, user, instance)) = verify(imprints, token, at / 1000) else {
        return Ok(failure(Status::UNAUTHORIZED, "Reopen the Activity in Discord to share."));
    };
    let Some((guild, imprint)) = playable(app, id).await? else {
        return Ok(failure(Status::NOT_FOUND, "That Imprint isn't available."));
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
    let (confirmed, nonce, message, poster) = match share {
        Share::Preview { message, .. } => {
            let card = match Card::read(app.db(), &imprint, message).await {
                Ok(card) => card,
                Err(status) => return Ok(failure(status, "Use a short headline, detail, and an optional published image.")),
            };
            let mut preview = serde_json::to_value(card).map_err(|e| e.to_string())?;
            preview["channel"] = json!(channel.to_string());
            preview["channelName"] = json!(channel_name);
            return Ok(json_reply(&preview));
        }
        Share::Post { channel, nonce, message, poster, .. } => (channel, nonce, message, poster),
    };
    if confirmed.parse::<Id>().ok() != Some(channel) {
        return Ok(failure(Status::FORBIDDEN, "The Activity channel changed. Preview the share again."));
    }
    if nonce.len() != 22 || !opaque(&nonce) {
        return Ok(failure(Status::BAD_REQUEST, "Preview the share again."));
    }
    let card = match Card::read(app.db(), &imprint, message).await {
        Ok(card) => card,
        Err(status) => return Ok(failure(status, "Use a short headline, detail, and an optional published image.")),
    };
    let Some(bytes) = metadata::poster(&poster) else {
        return Ok(failure(Status::BAD_REQUEST, "Couldn't read the card's picture."));
    };
    let Ok(Ok(member)) = timeout(TIMEOUT, app.rest.member(guild, user)).await else {
        return Ok(failure(Status::FORBIDDEN, "Can't post for this player."));
    };
    if member["pending"] == true || member["communication_disabled_until"].as_str().and_then(crate::text::parse_time).is_some_and(|until| until > at) {
        return Ok(failure(Status::FORBIDDEN, "You can't post in this channel right now."));
    }
    if !app.allow_share(guild, user, at) {
        return Ok(failure(Status::TOO_MANY_REQUESTS, "Wait a moment before sharing again."));
    }
    let poster = File { bytes, name: "card.jpg".into(), spoiler: false };
    let payload = card.discord(&imprint, user, &nonce, &poster);
    if !matches!(timeout(TIMEOUT, app.rest.send(channel, &payload, &[poster])).await, Ok(Ok(_))) {
        return Ok(failure(Status::BAD_GATEWAY, "Couldn't confirm that Discord posted the card. Check the channel before trying again."));
    }
    Ok(json_reply(&json!({ "shared": true })))
}
