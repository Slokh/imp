//! Polls and server events.

use serde_json::{Value, json};

use super::{messages::locate, on_behalf, schedules::YEAR_MS, server, string, target, time};

use crate::{
    actions::Made,
    app::{App, Turn},
    discord::Id,
    text,
};

pub(super) async fn poll(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    if string(input, "action") == Some("results") {
        return poll_results(app, turn, input).await;
    }
    let channel = target(app, turn, input).await?;
    let question = string(input, "question").ok_or("question is required")?;
    let answers: Vec<Value> = input["answers"]
        .as_array()
        .ok_or("answers is required")?
        .iter()
        .map(|answer| json!({ "poll_media": { "text": answer.as_str().unwrap_or_default() } }))
        .collect();
    let payload = json!({
        "poll": {
            "allow_multiselect": input["multiselect"].as_bool().unwrap_or(false),
            "answers": answers,
            "duration": input["hours"].as_u64().unwrap_or(24),
            "question": { "text": question },
        },
        // The same poll from the same turn (a turn replayed after a restart) posts once.
        "enforce_nonce": true,
        "nonce": format!("p{:x}{:08x}", turn.request, crate::agent::fingerprint(question)),
    });
    let sent = app.rest.send(channel, &payload, &[]).await.map_err(|error| error.to_string())?;
    let plan = input["plan"].as_bool().unwrap_or(false);
    await_it(app, turn, true, &sent["id"], channel, &sent["poll"]["expiry"], plan).await;
    Ok(json!({ "message_id": sent["id"], "channel_id": channel.to_string(), "ends": sent["poll"]["expiry"] }))
}

/// Keeps a poll or event to come back to when it closes or starts (awaited.rs).
async fn await_it(app: &App, turn: &Turn, poll: bool, id: &Value, channel: Id, at: &Value, plan: bool) {
    let (Some(id), Some(due_at), Some(guild)) = (id.as_str(), at.as_str().and_then(text::parse_time), app.cache().guild_of(channel).map(|guild| guild.id))
    else {
        return;
    };
    let author_id = on_behalf(app, turn).await.unwrap_or_default();
    let awaited = crate::db::Awaited { id: id.to_owned(), poll, guild_id: guild.to_string(), channel_id: channel.to_string(), author_id, due_at, plan };
    if let Err(error) = app.db().save_awaited(&awaited).await {
        crate::log(json!({ "event": "awaited.unsaved", "id": id, "error": error }));
    }
}

/// One of the people Discord lists on a poll or event.
fn listed(user: &Value) -> Value {
    json!({ "user_id": user["id"], "name": user["global_name"].as_str().or(user["username"].as_str()) })
}

async fn poll_results(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let id = string(input, "message_id").ok_or("message_id is required for results")?;
    let (channel, message) = locate(app, turn, id).await?;
    let fresh = app.rest.message_json(channel, message).await.map_err(|error| error.to_string())?;
    let poll = fresh.get("poll").filter(|poll| !poll.is_null()).ok_or("That message has no poll")?;
    let mut answers = Vec::new();
    for answer in poll["answers"].as_array().into_iter().flatten() {
        let Some(answer_id) = answer["answer_id"].as_u64() else { continue };
        let votes = crate::awaited::votes(poll, answer_id);
        let voters: Vec<Value> = match votes {
            0 => Vec::new(),
            _ => app.rest.poll_voters(channel, message, answer_id).await.map_err(|error| error.to_string())?.iter().map(listed).collect(),
        };
        answers.push(json!({ "answer": answer["poll_media"]["text"], "votes": votes, "voters": voters }));
    }
    Ok(json!({
        "message_id": message.to_string(),
        "channel_id": channel.to_string(),
        "question": poll["question"]["text"],
        "ends": poll["expiry"],
        "finalized": poll["results"]["is_finalized"].as_bool().unwrap_or(false),
        "answers": answers,
    }))
}

const EVENT_HOURS: i64 = 3;

/// Whether everyone who sees this channel can see an event: Discord hides one in a voice channel from whoever can't see that.
fn event_shows(cache: &crate::discord::cache::Cache, turn: &Turn, event: &Value) -> bool {
    event["channel_id"].as_str().is_none_or(|channel| channel.parse().is_ok_and(|channel| cache.shows(turn.channel, channel)))
}

pub(super) async fn shown_event(app: &App, turn: &Turn, guild: Id, id: Id) -> Result<Value, String> {
    let found = app.rest.event(guild, id).await.map_err(|error| error.to_string())?;
    match event_shows(&app.cache(), turn, &found) {
        true => Ok(found),
        false => Err("That event is in a channel not everyone here can see".into()),
    }
}

pub(super) async fn event(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = server(app, turn)?;
    let event_id = || -> Result<Id, String> {
        let reference = string(input, "event_id").ok_or("event_id is required")?;
        let id = reference.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        id.parse::<Id>().map_err(|_| format!("Not an event id or link: {reference}"))
    };
    let link = |id: &Value| format!("https://discord.com/events/{guild}/{}", id.as_str().unwrap_or_default());
    let me = app.cache().me.map(|me| me.to_string()).unwrap_or_default();
    let mine = |found: &Value| -> Result<(), String> {
        match found["creator_id"].as_str() == Some(me.as_str()) {
            true => Ok(()),
            false => Err("That event isn't yours; you can only change events you made".into()),
        }
    };
    match string(input, "action") {
        Some("list") => {
            let events = app.rest.events(guild).await.map_err(|error| error.to_string())?;
            let cache = app.cache();
            let events: Vec<Value> = events
                .iter()
                .filter(|found| event_shows(&cache, turn, found))
                .map(|found| {
                    json!({
                        "id": found["id"], "name": found["name"], "description": found["description"],
                        "start": found["scheduled_start_time"], "end": found["scheduled_end_time"],
                        "location": found["entity_metadata"]["location"], "voice_channel_id": found["channel_id"],
                        "interested": found["user_count"], "yours": found["creator_id"].as_str() == Some(me.as_str()),
                        "link": link(&found["id"]),
                    })
                })
                .collect();
            Ok(json!({ "events": events }))
        }
        Some("interested") => {
            let id = event_id()?;
            shown_event(app, turn, guild, id).await?;
            let users = app.rest.event_users(guild, id).await.map_err(|error| error.to_string())?;
            let interested: Vec<Value> = users.iter().map(|entry| listed(&entry["user"])).collect();
            Ok(json!({ "id": id.to_string(), "interested": interested }))
        }
        Some("cancel") => {
            let id = event_id()?;
            mine(&app.rest.event(guild, id).await.map_err(|error| error.to_string())?)?;
            app.rest.edit_event(guild, id, &json!({ "status": 4 })).await.map_err(|error| error.to_string())?;
            turn.unmade(Made::Event, &id.to_string());
            crate::log(json!({ "event": "event.cancelled", "id": id, "request": turn.request }));
            Ok(json!({ "id": id.to_string(), "cancelled": true }))
        }
        Some(action @ ("create" | "edit")) => {
            let found = match action {
                "edit" => Some(app.rest.event(guild, event_id()?).await.map_err(|error| error.to_string())?),
                _ => None,
            };
            if let Some(found) = &found {
                mine(found)?;
            }
            // Someone has to ask for it: the person messaging, or for a scheduled turn the schedule's author.
            let asker = on_behalf(app, turn).await.ok_or("Only a message from someone can make an event")?;
            let asker: Id = asker.parse().map_err(|_| "bad author id")?;
            {
                let cache = app.cache();
                let server = cache.guild_of(turn.channel).ok_or("This channel is in no server")?;
                if !cache.can_make_events(server, turn.channel, asker) {
                    return Err("The person asking can't create events in this server".into());
                }
            }
            let now = crate::agent::now();
            let mut fields = json!({});
            if let Some(name) = string(input, "name") {
                fields["name"] = name.chars().take(100).collect::<String>().into();
            }
            if let Some(description) = string(input, "description") {
                fields["description"] = description.chars().take(1000).collect::<String>().into();
            }
            let start = match time(input, "start")? {
                Some(start) if start <= now || start > now + YEAR_MS => {
                    return Err(format!("start must be after now ({}) and within a year", text::timestamp(now)));
                }
                Some(start) => Some(start),
                None if found.is_none() => return Err("start is required to create".into()),
                None => None,
            };
            if let Some(start) = start {
                fields["scheduled_start_time"] = text::timestamp(start).into();
            }
            let place = string(input, "voice_channel");
            let voice = match place {
                Some(reference) => {
                    let cache = app.cache();
                    let server = cache.guild_of(turn.channel).ok_or("This channel is in no server")?;
                    let id = server.find_channel(reference).ok_or(format!("No channel {reference} here"))?;
                    match server.channel_info(id) {
                        Some((twilight_model::channel::ChannelType::GuildVoice, _)) => Some((id, 2)),
                        Some((twilight_model::channel::ChannelType::GuildStageVoice, _)) => Some((id, 1)),
                        _ => return Err(format!("{reference} isn't a voice or stage channel")),
                    }
                }
                None => None,
            };
            match voice {
                Some((id, kind)) => {
                    fields["entity_type"] = kind.into();
                    fields["channel_id"] = id.to_string().into();
                    fields["entity_metadata"] = Value::Null;
                }
                // An event outside a voice channel needs a location and an end, so set both whenever
                // one is made, moved out of voice, or retimed.
                None if found.is_none()
                    || string(input, "location").is_some()
                    || (found.as_ref().is_some_and(|found| found["entity_type"].as_u64() == Some(3)) && (start.is_some() || time(input, "end")?.is_some())) =>
                {
                    let location = match string(input, "location") {
                        Some(location) => location.chars().take(100).collect::<String>(),
                        None => found.as_ref().and_then(|found| found["entity_metadata"]["location"].as_str().map(str::to_owned)).unwrap_or_else(|| {
                            let name = app.cache().guild_of(turn.channel).and_then(|server| server.channel_info(turn.channel)).map(|(_, name)| name);
                            format!("#{}", name.unwrap_or_default())
                        }),
                    };
                    let begins =
                        start.or_else(|| found.as_ref().and_then(|found| found["scheduled_start_time"].as_str().and_then(text::parse_time))).unwrap_or(now);
                    let ends = time(input, "end")?.unwrap_or(begins + EVENT_HOURS * 3_600_000);
                    if ends <= begins {
                        return Err("end must be after start".into());
                    }
                    fields["entity_type"] = 3.into();
                    fields["channel_id"] = Value::Null;
                    fields["entity_metadata"] = json!({ "location": location });
                    fields["scheduled_end_time"] = text::timestamp(ends).into();
                }
                None => {}
            }
            if let (Some(end), Some(_)) = (time(input, "end")?, voice) {
                fields["scheduled_end_time"] = text::timestamp(end).into();
            }
            let saved = match found {
                Some(found) => app.rest.edit_event(guild, found["id"].as_str().unwrap_or_default().parse().map_err(|_| "bad event id")?, &fields).await,
                None => {
                    fields["name"] = fields.get("name").cloned().filter(|name| !name.is_null()).ok_or("name is required to create")?;
                    fields["privacy_level"] = 2.into();
                    app.rest.create_event(guild, &fields).await
                }
            }
            .map_err(|error| error.to_string())?;
            crate::log(json!({ "event": if action == "create" { "event.created" } else { "event.edited" }, "id": saved["id"], "request": turn.request }));
            turn.note_made(Made::Event, saved["id"].as_str().unwrap_or_default(), &asker.to_string());
            if start.is_some() {
                await_it(app, turn, false, &saved["id"], turn.channel, &saved["scheduled_start_time"], false).await;
            }
            Ok(
                json!({ "id": saved["id"], "link": link(&saved["id"]), "name": saved["name"], "start": saved["scheduled_start_time"], "end": saved["scheduled_end_time"] }),
            )
        }
        _ => Err("action must be create, edit, cancel, list or interested".into()),
    }
}
