//! The server catalog is private even when individual published links are public.

use nanocode_executor::timeout;
use nanocode_http::{StatusCode as Status, server::Reply};
use serde::Deserialize;
use serde_json::json;

use super::{TIMEOUT, failure, json_reply, missing};
use crate::{
    app::App,
    discord::Id,
    sites::{label, metadata, server_url},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    pub server: String,
}

pub(super) async fn member(app: &App, guild: Id, user: Id) -> Option<Vec<Id>> {
    let member = timeout(TIMEOUT, app.rest.member(guild, user)).await.ok()?.ok()?;
    roles(&member)
}

pub(super) fn roles(member: &serde_json::Value) -> Option<Vec<Id>> {
    if member["pending"].as_bool() == Some(true) {
        return None;
    }
    member["roles"].as_array()?.iter().map(|role| role.as_str()?.parse().ok()).collect()
}

pub(super) async fn lookup(app: &App, server: &str) -> Result<Option<(Id, String)>, String> {
    if !label(server) {
        return Ok(None);
    }
    Ok(app.db().site_host(server).await?.and_then(|(guild, current)| Some((guild.parse().ok()?, current))))
}

pub(super) async fn list(app: &App, server: &str, user: Id) -> Result<Reply, String> {
    let Some((guild, hostname)) = lookup(app, server).await? else { return Ok(missing()) };
    let Some(roles) = member(app, guild, user).await else {
        return Ok(failure(Status::FORBIDDEN, "Only members of this Discord server can see its Imprints."));
    };
    let Some(entries) = visible(app, guild, user, &roles).await? else {
        return Ok(failure(Status::SERVICE_UNAVAILABLE, "Discord is still connecting. Try again shortly."));
    };
    let listings: Vec<_> = entries.iter().map(|entry| metadata::listing(entry, false)).collect();
    Ok(json_reply(&json!({ "url": server_url(&hostname), "imprints": listings })))
}

pub(super) async fn visible(app: &App, guild: Id, user: Id, roles: &[Id]) -> Result<Option<Vec<crate::sites::db::CatalogEntry>>, String> {
    let entries = app.db().site_catalog(&guild.to_string()).await?;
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
