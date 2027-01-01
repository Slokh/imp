//! Memories, boundaries, time zones and the server store.

use serde_json::{Value, json};

use super::{by_admin, member, on_behalf, person, requester, server, string, strings};

use crate::{
    app::{App, Turn},
    text,
};

pub(super) async fn zone(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let person = person(app, turn, string(input, "person")).await?;
    let (db, guild) = (app.db(), turn.guild.to_string());
    let now = crate::agent::now();
    match string(input, "action") {
        Some("set") => {
            let zone = string(input, "zone").ok_or("zone is required to set")?;
            db.set_zone(&guild, &person, zone, "set", now).await?;
            crate::log(json!({ "event": "zone.set", "user": person, "zone": zone, "request": turn.request }));
        }
        Some("clear") => db.clear_zone(&guild, &person).await?,
        Some("get") => {}
        _ => return Err("action must be get, set or clear".into()),
    }
    let (zone, from) = db.zone(&guild, &person).await?.unwrap_or_else(|| (app.config.time_zone.clone(), "default".to_owned()));
    let local = db.local(now, &zone).await?;
    Ok(json!({ "user_id": person, "zone": zone, "from": from, "local": local }))
}

pub(super) async fn memory(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    use crate::memory::Kind;
    let guild = server(app, turn)?;
    let server = guild.to_string();
    let channels = turn.searchable(app);
    let asker = requester(app, turn).await.map(|message| message.author_id);
    let db = app.db();
    let now = crate::agent::now();
    match string(input, "action") {
        Some("remember") => {
            let gist = string(input, "text").map(str::trim).filter(|gist| !gist.is_empty()).ok_or("text is required to remember")?;
            let aliases = crate::memory::check_aliases(&strings(input, "aliases"))?;
            let mut about = Vec::new();
            for reference in strings(input, "about") {
                about.push(member(app, turn, &reference)?);
            }
            let by = asker.or_else(|| app.scheduled(&turn.session).map(|scheduled| scheduled.author_id)).unwrap_or_default();
            let sensitive = input["sensitive"].as_bool().unwrap_or(false);
            if sensitive && about.is_empty() && !by.is_empty() {
                about.push(by.clone());
            }
            let new = crate::db::NewMemory {
                text: gist,
                aliases: &aliases,
                about: &about,
                join_only: input["join_only"].as_bool().unwrap_or(false),
                sensitive,
                created_by: &by,
            };
            let id = db.remember(&server, &turn.channel.to_string(), &new, now).await?;
            crate::log(json!({ "event": "memory.kept", "id": id, "aliases": aliases.len(), "request": turn.request }));
            Ok(json!({ "id": id, "remembered": true }))
        }
        Some("list") => {
            let who = asker.unwrap_or_default();
            let admin = by_admin(app, turn).await;
            let memories = db.memories(&channels).await?;
            let words = input["text"].as_str().unwrap_or_default().to_lowercase();
            let found: Vec<_> = memories
                .iter()
                .rev()
                .filter(|memory| !memory.sensitive || memory.about.contains(&who))
                .filter(|memory| memory.text.to_lowercase().contains(&words) || memory.aliases.iter().any(|alias| alias.to_lowercase().contains(&words)))
                .collect();
            let listed: Vec<Value> = found
                .iter()
                .take(MEMORIES_LISTED)
                .map(|memory| {
                    json!({
                        "id": memory.id,
                        "text": memory.text,
                        "aliases": memory.aliases,
                        "about": memory.about,
                        "join_only": memory.join_only,
                        "sensitive": memory.sensitive,
                        "made": text::timestamp(memory.created_at),
                        "by": memory.created_by,
                    })
                })
                .collect();
            // Someone sees their own boundaries; an admin sees everyone's.
            let boundaries = match (admin, who.is_empty()) {
                (true, _) => db.boundaries(&server, &[], now).await?,
                (false, false) => db.boundaries(&server, std::slice::from_ref(&who), now).await?,
                (false, true) => Vec::new(),
            };
            let boundaries: Vec<Value> = boundaries
                .iter()
                .map(|boundary| json!({ "user_id": boundary.user_id, "kind": boundary.kind.as_str(), "until": boundary.until.map(text::timestamp) }))
                .collect();
            Ok(json!({ "memories": listed, "found": found.len(), "boundaries": boundaries }))
        }
        Some("forget") => {
            let id = string(input, "id").ok_or("id is required to forget")?.trim_matches(['[', ']']);
            let who = asker.unwrap_or_default();
            let missing = || format!("No memory {id} is kept here");
            let found = db.memories(&channels).await?.into_iter().find(|memory| memory.id == id).ok_or_else(missing)?;
            if found.sensitive && !found.about.contains(&who) && found.created_by != who && !by_admin(app, turn).await {
                return Err(missing());
            }
            if !db.forget(id, &channels).await? {
                return Err(missing());
            }
            crate::log(json!({ "event": "memory.forgotten", "id": id, "request": turn.request }));
            Ok(json!({ "id": id, "forgot": true }))
        }
        Some("nickname") => {
            let who = asker.ok_or("Only someone asking for themselves can set their nicknames")?;
            if let Some(reference) = string(input, "person")
                && member(app, turn, reference)? != who
            {
                return Err("People set only their own nicknames; they can ask you themselves".into());
            }
            let nicknames = crate::memory::check_nicknames(&strings(input, "nicknames"))?;
            db.set_nicknames(&server, &who, &nicknames, now).await?;
            app.rosters.lock().expect("rosters lock").remove(&guild);
            crate::log(json!({ "event": "nicknames.set", "count": nicknames.len(), "request": turn.request }));
            Ok(json!({ "user_id": who, "nicknames": nicknames }))
        }
        Some(action @ ("boundary" | "lift")) => {
            let kind = string(input, "kind").and_then(Kind::parse).ok_or("kind must be no_react or protect_art")?;
            let who = asker.ok_or("Only the person it's about can set or lift a boundary, so they have to ask")?;
            let subject = match string(input, "person") {
                Some(reference) => member(app, turn, reference)?,
                None => who.clone(),
            };
            if !crate::memory::may_change(&who, &subject, by_admin(app, turn).await) {
                return Err("Only the person it's about, or a server admin, can set or lift that".into());
            }
            if action == "lift" {
                let lifted = db.lift_boundary(&server, &subject, kind).await?;
                crate::log(json!({ "event": "boundary.lifted", "kind": kind.as_str(), "lifted": lifted, "request": turn.request }));
                return Ok(json!({ "user_id": subject, "kind": kind.as_str(), "lifted": lifted }));
            }
            let until = crate::memory::hold_until(input["hours"].as_f64(), now)?;
            let boundary = crate::memory::Boundary { user_id: subject.clone(), kind, until, created_by: who, created_at: now };
            let until = db.set_boundary(&server, &boundary).await?;
            crate::log(json!({ "event": "boundary.set", "kind": kind.as_str(), "hold": until.is_some(), "request": turn.request }));
            Ok(json!({ "user_id": subject, "kind": kind.as_str(), "set": true, "until": until.map(text::timestamp) }))
        }
        _ => Err("action must be remember, list, forget, nickname, boundary or lift".into()),
    }
}

/// The most memories a list shows.
const MEMORIES_LISTED: usize = 300;

/// The values a store list shows in full; longer ones need a get.
const STORE_SHOWN_BYTES: usize = 300;

pub(super) async fn store(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = server(app, turn)?.to_string();
    let channels = turn.searchable(app);
    let db = app.db();
    let key = || input["key"].as_str().map(str::trim).filter(|key| !key.is_empty()).ok_or_else(|| "key is required".to_owned());
    let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_owned()));
    match string(input, "action") {
        Some("get") => {
            let key = key()?;
            Ok(match db.store_get(&guild, key, &channels).await? {
                Some(kept) => json!({ "key": key, "value": parse(&kept.value), "updated": text::timestamp(kept.updated_at), "by": kept.updated_by }),
                None => json!({ "key": key, "value": null }),
            })
        }
        Some("set") => {
            let key = key()?;
            let value = input.get("value").ok_or("value is required to set")?;
            let value = crate::db::store_entry(key, value)?;
            let by = on_behalf(app, turn).await.unwrap_or_default();
            let entry = crate::db::Stored { key: key.to_owned(), value, updated_at: crate::agent::now(), updated_by: by };
            if !db.store_set(&guild, &turn.channel.to_string(), &entry, &channels).await? {
                return Err(format!("{key} belongs to a channel not readable from here; pick another key"));
            }
            crate::log(json!({ "event": "store.set", "key": key, "bytes": entry.value.len(), "request": turn.request }));
            Ok(json!({ "key": key, "saved": true }))
        }
        Some("delete") => {
            let key = key()?;
            if !db.store_delete(&guild, key, &channels).await? {
                return Err(format!("No key {key} is kept here"));
            }
            crate::log(json!({ "event": "store.deleted", "key": key, "request": turn.request }));
            Ok(json!({ "key": key, "deleted": true }))
        }
        Some("list") => {
            let prefix = input["prefix"].as_str().unwrap_or_default();
            let listed: Vec<Value> = db
                .store_list(&guild, prefix, &channels)
                .await?
                .iter()
                .map(|kept| {
                    let mut entry = json!({ "key": kept.key, "bytes": kept.value.len(), "updated": text::timestamp(kept.updated_at), "by": kept.updated_by });
                    if kept.value.len() <= STORE_SHOWN_BYTES {
                        entry["value"] = parse(&kept.value);
                    }
                    entry
                })
                .collect();
            Ok(json!({ "keys": listed }))
        }
        _ => Err("action must be get, set, delete or list".into()),
    }
}
