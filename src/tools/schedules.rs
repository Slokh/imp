//! Scheduling a turn, a post, a watch or a message trigger.

use serde_json::{Value, json};

use super::{channel, channel_name, events::shown_event, member, messages::locate, requester, server, string, target, time};

use crate::{
    actions::Made,
    app::{App, Turn},
    discord::Id,
    text,
};

/// The people a schedule may ping, from names, @mentions or user ids.
fn pings(app: &App, turn: &Turn, input: &Value) -> Result<Vec<String>, String> {
    let wanted: Vec<&str> = input["ping"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if wanted.len() > PINGS {
        return Err(format!("ping takes at most {PINGS} people"));
    }
    let cache = app.cache();
    let Some(guild) = cache.guild_of(turn.channel) else { return Ok(Vec::new()) };
    let mut found: Vec<String> = Vec::new();
    for reference in wanted {
        match guild.find_members(reference).as_slice() {
            [one] if found.contains(one) => {}
            [one] => found.push(one.clone()),
            [] => return Err(format!("No member matches {reference}")),
            _ => return Err(format!("More than one member matches {reference}; give their user_id")),
        }
    }
    Ok(found)
}

const PINGS: usize = 25;

const MIN_EVERY_MINUTES: i64 = 60;
/// The shortest cooldown a message trigger may have.
const TRIGGER_MIN_MINUTES: i64 = 10;

/// A message trigger from the tool's on_message: the channel must be one everyone here can read,
/// so what it passes on is safe to post here.
fn message_trigger(app: &App, turn: &Turn, input: &Value) -> Result<crate::db::OnMessage, String> {
    let on = &input["on_message"];
    let readable = turn.searchable(app);
    let channel_id = match on["channel"].as_str() {
        Some(reference) => channel(app, turn, &readable, reference)?.to_string(),
        None => turn.channel.to_string(),
    };
    // Reactions go on the messages it watches, so for those either channel means the one to watch.
    let channel_id = match input["channel"].as_str().filter(|_| on["react"].as_array().is_some_and(|react| !react.is_empty())) {
        Some(reference) => {
            let other = channel(app, turn, &readable, reference)?.to_string();
            if on["channel"].is_string() && other != channel_id {
                return Err("channel and on_message.channel differ; reactions go where the messages are, so give one".into());
            }
            other
        }
        None => channel_id,
    };
    let from = match on["from"].as_str() {
        Some(reference) => Some(member(app, turn, reference)?),
        None => None,
    };
    let list = |key: &str, most: usize| -> Vec<String> {
        let given = on[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim).filter(|item| !item.is_empty());
        given.take(most).map(str::to_owned).collect()
    };
    let files = list("files", 20).iter().map(|ending| ending.trim_start_matches(['*', '.']).to_lowercase()).filter(|ending| !ending.is_empty()).collect();
    let mut links = Vec::new();
    for site in list("links", 20) {
        let host = crate::web::domain(&site).ok_or_else(|| format!("{site} is not a site, such as printables.com"))?;
        links.push(host.strip_prefix("www.").unwrap_or(&host).to_owned());
    }
    let contains = on["contains"].as_str().map(str::trim).filter(|text| !text.is_empty()).map(|text| text.chars().take(100).collect());
    let on = crate::db::OnMessage { channel_id, from, contains, files, links, react: list("react", 5) };
    if !on.narrow() {
        return Err("on_message needs from, contains, files or links, or it would fire on every message".into());
    }
    Ok(on)
}

/// The time a schedule anchored to a poll's end or an event's start runs, less before_minutes.
async fn anchor(app: &App, turn: &Turn, input: &Value) -> Result<Option<i64>, String> {
    let before = input["before_minutes"].as_i64().unwrap_or(0) * 60_000;
    if let Some(poll) = string(input, "before_poll_ends") {
        let (channel, message) = locate(app, turn, poll).await?;
        let fresh = app.rest.message_json(channel, message).await.map_err(|error| error.to_string())?;
        let ends = fresh["poll"]["expiry"].as_str().and_then(text::parse_time).ok_or("That message has no open poll")?;
        return Ok(Some(ends - before));
    }
    if let Some(event) = string(input, "before_event") {
        let id = event.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let id: Id = id.parse().map_err(|_| format!("Not an event id or link: {event}"))?;
        let guild = server(app, turn)?;
        let found = shown_event(app, turn, guild, id).await?;
        let starts = found["scheduled_start_time"].as_str().and_then(text::parse_time).ok_or("That event has no start time")?;
        return Ok(Some(starts - before));
    }
    Ok(None)
}
/// When a message trigger that goes on until cancelled is due.
const ENDLESS: i64 = i64::MAX;
pub(super) const YEAR_MS: i64 = 366 * 24 * 3_600_000;

pub(super) async fn schedule(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let channels = turn.searchable(app);
    match string(input, "action") {
        Some("create") => {
            // A scheduled turn may set one one-off follow-up for its author, pinging only people it
            // could ping itself; a follow-up can't set another, so schedules can't multiply.
            let asker = requester(app, turn).await;
            let parent = match asker {
                Some(_) => None,
                None => Some(app.scheduled(&turn.session).ok_or("Only a message from someone can create a schedule")?),
            };
            if let Some(parent) = &parent {
                if parent.follow_up {
                    return Err("A follow-up can't set another schedule".into());
                }
                if input.get("watch").is_some_and(|watch| !watch.is_null())
                    || input["every_minutes"].is_i64()
                    || input.get("on_message").is_some_and(|on| !on.is_null())
                {
                    return Err("A scheduled turn can only set a one-off follow-up, without every_minutes, watch or on_message".into());
                }
            }
            let (author_id, author_name) = match (asker, &parent) {
                (Some(asker), _) => (asker.author_id, asker.author_name),
                (None, Some(parent)) => (parent.author_id.clone(), parent.author_name.clone()),
                (None, None) => return Err("Only a message from someone can create a schedule".into()),
            };
            let now = crate::agent::now();
            let watch: Option<crate::watch::Watch> = match input.get("watch").filter(|watch| !watch.is_null()) {
                Some(watch) => Some(serde_json::from_value(watch.clone()).map_err(|error| format!("watch: {error}"))?),
                None => None,
            };
            if let Some(watch) = &watch {
                watch.validate()?;
            }
            let on_message = if input["on_message"].is_null() { None } else { Some(message_trigger(app, turn, input)?) };
            if on_message.is_some() && watch.is_some() {
                return Err("Use watch or on_message, not both".into());
            }
            let anchored = anchor(app, turn, input).await?;
            let due = match (anchored.or(time(input, "at")?), &watch, &on_message) {
                (_, _, Some(_)) => now,
                (Some(due), _, None) => due,
                (None, Some(_), None) => now,
                (None, None, None) => return Err("at (or before_poll_ends or before_event) is required to create".into()),
            };
            if due < now - 60_000 || due > now + YEAR_MS {
                return Err(format!("at must be between now ({}) and a year from now", text::timestamp(now)));
            }
            let post = input["post"].as_bool().unwrap_or(false);
            // Votes, and turns for files or links, go on until someone cancels them.
            let reacts = on_message.as_ref().filter(|on| !on.react.is_empty());
            let endless = on_message.as_ref().is_some_and(|on| reacts.is_some() || (on.shares() && !post)) && !input["expires_in_days"].is_i64();
            let live = watch.as_ref().is_some_and(|watch| watch.op == crate::watch::Op::Live);
            let (every, expires) = if live {
                let (every, lasts) = crate::watch::live_timing(input["every_minutes"].as_i64(), input["expires_in_hours"].as_i64())?;
                (Some(every), Some(due.max(now) + lasts))
            } else {
                let least = match (&watch, &on_message) {
                    (Some(_), _) => crate::watch::MIN_EVERY_MINUTES,
                    (None, Some(_)) => TRIGGER_MIN_MINUTES,
                    (None, None) => MIN_EVERY_MINUTES,
                };
                let every = match input["every_minutes"].as_i64() {
                    Some(minutes) if minutes < least => return Err(format!("every_minutes must be at least {least}")),
                    Some(minutes) => Some(minutes * 60_000),
                    None if watch.is_some() => return Err("every_minutes is required for a watch".into()),
                    None => None,
                };
                let days = input["expires_in_days"].as_i64().unwrap_or(crate::watch::DEFAULT_DAYS).clamp(1, crate::watch::MAX_DAYS);
                (every, (watch.is_some() || (on_message.is_some() && !endless)).then(|| due.max(now) + days * 24 * 3_600_000))
            };
            // A live watch is checked once now, so a wrong path shows up before anything is posted.
            let preview = match (&watch, live) {
                (Some(watch), true) => {
                    let rendered = watch.live().await?;
                    if !rendered.missing.is_empty() {
                        return Err(format!("nothing at {} in the reply; fix the template's paths", rendered.missing.join(", ")));
                    }
                    Some(rendered.text)
                }
                _ => None,
            };
            let prompt = match string(input, "prompt") {
                Some(prompt) => prompt,
                None if live => "live dashboard",
                None if reacts.is_some() => "add reactions",
                None => return Err("prompt is required to create".into()),
            };
            // Its reactions go where the messages are, so that is where the asker has to be able to post.
            let target = match reacts {
                Some(on) => target(app, turn, &json!({ "channel": on.channel_id })).await?,
                None => target(app, turn, input).await?,
            };
            let people = pings(app, turn, input)?;
            if let Some(parent) = &parent
                && let Some(other) = people.iter().find(|person| **person != parent.author_id && !parent.pings.contains(person))
            {
                return Err(format!("A follow-up can only ping people this schedule may ping, not {other}"));
            }
            let joined = people.join(" ");
            let guild = server(app, turn)?;
            let (guild, channel) = (guild.to_string(), target.to_string());
            let new = crate::db::NewSchedule {
                guild: &guild,
                channel: &channel,
                author_id: &author_id,
                author_name: &author_name,
                // A message trigger is due when it expires, so the tick can end it.
                due_at: if on_message.is_some() { expires.unwrap_or(ENDLESS) } else { due.max(now) },
                every_ms: every,
                prompt: &prompt.chars().take(1000).collect::<String>(),
                watch: watch.as_ref(),
                expires_at: expires,
                pings: &joined,
                follow_up: parent.is_some(),
                post,
                on_message: on_message.as_ref(),
            };
            let id = app.db().add_schedule(&new, now).await?;
            crate::log(
                json!({ "event": "schedule.created", "schedule": id, "every_ms": every, "watch": watch.is_some(), "on_message": on_message.is_some(), "post": new.post, "request": turn.request }),
            );
            turn.note_made(Made::Schedule, &id, &author_id);
            let name = channel_name(app, target);
            Ok(
                json!({ "id": id, "due": (new.due_at != ENDLESS).then(|| text::timestamp(new.due_at)), "expires": expires.map(text::timestamp), "channel": name, "ping": people, "preview": preview }),
            )
        }
        Some("list") => {
            let found = app.db().schedules(&channels).await?;
            let listed: Vec<Value> = found
                .iter()
                .map(|schedule| {
                    let id: Id = schedule.channel_id.parse().unwrap_or_default();
                    let name = channel_name(app, id);
                    json!({
                        "id": schedule.id,
                        "channel": name,
                        "by": schedule.author_name,
                        "due": (schedule.due_at != ENDLESS).then(|| text::timestamp(schedule.due_at)),
                        "every_minutes": schedule.every_ms.map(|every| every / 60_000),
                        "post": schedule.post,
                        "on_message": schedule.on_message,
                        "prompt": schedule.prompt,
                        "watch": schedule.watch,
                        "last_seen": schedule
                            .watch
                            .as_ref()
                            .filter(|watch| watch.op != crate::watch::Op::Live && (watch.path.is_some() || watch.op != crate::watch::Op::Changes))
                            .and(schedule.last_value.as_deref()),
                        "expires": schedule.expires_at.map(text::timestamp),
                        "ping": schedule.pings,
                    })
                })
                .collect();
            Ok(json!({ "schedules": listed }))
        }
        Some("cancel") => {
            let id = string(input, "id").ok_or("id is required to cancel")?;
            if !app.db().cancel_schedule(id, &channels).await? {
                return Err(format!("No schedule {id} here"));
            }
            turn.unmade(Made::Schedule, id);
            crate::log(json!({ "event": "schedule.cancelled", "schedule": id, "request": turn.request }));
            Ok(json!({ "id": id, "cancelled": true }))
        }
        _ => Err("action must be create, list or cancel".into()),
    }
}
