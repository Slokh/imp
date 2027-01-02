//! Reading the archive, and acting on one message.

use serde_json::{Value, json};

use super::{channel, channel_name, held, limit, members, string, time, view};

use crate::{
    app::{App, Turn},
    db::{Message, SearchFilter},
    discord::{Id, cache::Readable},
    text,
};

/// The channels a search covers: the one named in channel, or all this one can read.
fn searched(app: &App, turn: &Turn, input: &Value) -> Result<Readable, String> {
    let allowed = turn.searchable(app);
    match string(input, "channel") {
        Some(reference) => {
            let id = channel(app, turn, &allowed, reference)?;
            Ok(allowed.narrow(id))
        }
        None => Ok(allowed),
    }
}

/// The members a search's author may mean; None when it names none.
fn authors(app: &App, turn: &Turn, input: &Value) -> Result<Option<Vec<String>>, String> {
    let Some(reference) = string(input, "author") else { return Ok(None) };
    let found = members(app, turn, reference);
    if found.is_empty() { Err(format!("No member matches {reference}")) } else { Ok(Some(found)) }
}

pub(super) async fn search(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let channels = searched(app, turn, input)?;
    let authors = match authors(app, turn, input) {
        Ok(authors) => authors,
        Err(error) => return Ok(json!({ "error": error })),
    };

    let results = app
        .db()
        .search(
            &channels,
            &SearchFilter {
                after: time(input, "after")?,
                author_ids: authors.as_deref(),
                before: time(input, "before")?,
                limit: limit(input, 20),
                query: string(input, "query"),
            },
        )
        .await?;

    Ok(json!({ "results": results.iter().map(|(message, snippet)| view(app, message, snippet)).collect::<Vec<_>>() }))
}

pub(super) async fn ask(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let question = string(input, "question").ok_or("question is required")?;
    let channels = searched(app, turn, input)?;
    let authors = authors(app, turn, input)?;
    let filter = SearchFilter {
        after: time(input, "after")?,
        author_ids: authors.as_deref(),
        before: time(input, "before")?,
        limit: crate::reader::MAX_MESSAGES,
        query: None,
    };
    let mut messages: Vec<Message> = app.db().search(&channels, &filter).await?.into_iter().map(|(message, _)| message).collect();
    messages.reverse();
    let names: Vec<(String, String)> = {
        let cache = app.cache();
        let guild = cache.guild_of(turn.channel);
        channels
            .ids()
            .iter()
            .map(|id| (id.clone(), id.parse().ok().and_then(|id| guild.and_then(|guild| guild.channel_name(id))).unwrap_or(id).to_owned()))
            .collect()
    };
    let (findings, older) = app.web.reader.read(question, &names, &messages, &turn.spend).await;
    crate::log(json!({ "event": "ask.read", "request": turn.request, "messages": messages.len(), "findings": findings.len(), "older": older }));
    let by_id: std::collections::HashMap<&str, &Message> = messages.iter().map(|message| (message.id.as_str(), message)).collect();
    let mut errors = Vec::new();
    let mut found = Vec::new();
    for finding in findings {
        match finding.notes {
            Ok(notes) => {
                let mut cited: Vec<String> = Vec::new();
                for id in notes.split(|c: char| !c.is_ascii_digit()).filter(|id| id.len() >= 17) {
                    if let Some(message) = by_id.get(id) {
                        let link = format!("{}/{id}", message.channel_id);
                        if !cited.contains(&link) {
                            cited.push(link);
                        }
                    }
                }
                found.push(json!({ "from": text::timestamp(finding.from), "to": text::timestamp(finding.to), "notes": notes, "cited": cited }));
            }
            Err(error) => errors.push(format!("{} to {}: {error}", text::timestamp(finding.from), text::timestamp(finding.to))),
        }
    }
    let read = messages.len();
    Ok(json!({
        "messages_read": read,
        "from": messages.first().map(|message| text::timestamp(message.created_at)),
        "to": messages.last().map(|message| text::timestamp(message.created_at)),
        "older_not_read": older,
        "links": format!("https://discord.com/channels/{}/", turn.guild),
        "findings": found,
        "errors": errors,
    }))
}

pub(super) async fn read(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let allowed = turn.searchable(app);
    let target = match string(input, "channel") {
        Some(reference) => channel(app, turn, &allowed, reference)?,
        None => turn.channel,
    };
    let target_text = target.to_string();
    let count = limit(input, 30);
    let db = app.db();

    let messages = if let Some(around) = string(input, "around") {
        let center = db.message_in(&allowed, around).await?;
        let Some(center) = center.filter(|message| message.channel_id == target_text) else {
            return Ok(json!({ "error": format!("No message {around} in that channel") }));
        };
        let half = count.div_ceil(2);
        let mut messages = db.recent_in(&allowed, &target_text, None, Some(center.created_at + 1), half).await?;
        messages.extend(db.recent_in(&allowed, &target_text, Some(center.created_at), None, count - half).await?);
        messages
    } else {
        let after = point(db, &allowed, input, "after").await?;
        let before = point(db, &allowed, input, "before").await?;
        db.recent_in(&allowed, &target_text, after, before, count).await?
    };

    let name = channel_name(app, target);
    let mut shown: Vec<Value> = messages.iter().map(|message| view(app, message, &message.content)).collect();
    // Reactions aren't archived: Discord counts them, for up to 100 messages at once.
    if input["reactions"].as_bool() == Some(true)
        && let Some(newest) = messages.iter().filter_map(|message| message.id.parse::<Id>().ok()).max()
    {
        let found = app.rest.messages(target, Some(newest + 1)).await.map_err(|error| error.to_string())?;
        for one in &mut shown {
            if let Some(live) = found.iter().find(|live| one["message_id"].as_str() == Some(live.id.to_string().as_str())) {
                one["reactions"] = votes(&live.reactions);
            }
        }
    }
    Ok(json!({ "channel": name, "messages": shown }))
}

/// How many people used each emoji, leaving out imp's own.
fn votes(reactions: &[twilight_model::channel::message::Reaction]) -> Value {
    use twilight_model::channel::message::EmojiReactionType;
    let counted = reactions.iter().map(|reaction| {
        let emoji = match &reaction.emoji {
            EmojiReactionType::Custom { name, id, .. } => name.clone().unwrap_or_else(|| id.to_string()),
            EmojiReactionType::Unicode { name } => name.clone(),
        };
        (emoji, json!(reaction.count.saturating_sub(u64::from(reaction.me))))
    });
    Value::Object(counted.collect())
}

pub(super) async fn react(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let emoji = string(input, "emoji").ok_or("emoji is required")?;
    let (channel, message) = match string(input, "message_id") {
        Some(reference) => here_or_linked(app, turn, reference)?,
        None if turn.request == 0 => return Err("This turn answers no message; give a message_id".into()),
        None => (turn.channel, turn.request),
    };
    let author = author_of(app, turn.guild, channel, message).await;
    if let Some(refusal) = held(app, turn, author.as_deref(), crate::memory::Kind::NoReact).await {
        return Err(refusal.into());
    }
    app.rest.react(channel, message, emoji).await.map_err(|error| error.to_string())?;
    Ok(json!({ "reacted": true }))
}

pub(super) fn link(reference: &str) -> Option<(Id, Id)> {
    let path = reference.trim().split("/channels/").nth(1)?;
    let mut parts = path.split('/');
    let (_, channel, message) = (parts.next()?, parts.next()?, parts.next()?);
    Some((channel.parse().ok()?, message.trim_end_matches(['?', '#']).parse().ok()?))
}

pub(super) async fn sql(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let query = string(input, "query").ok_or("query is required")?;
    let read = app.db().read_only(&turn.searchable(app), query).await?;
    Ok(json!({ "rows": read.rows, "truncated": read.truncated }))
}

/// A message by id or link, in a channel this one can read.
pub(super) async fn locate(app: &App, turn: &Turn, id: &str) -> Result<(Id, Id), String> {
    let (channel, message) = match link(id) {
        Some(found) => found,
        None => {
            let stored = app.db().message_in(&turn.searchable(app), id).await?.ok_or(format!("No archived message {id} in a channel readable from here"))?;
            (stored.channel_id.parse().map_err(|_| "bad channel id")?, id.parse().map_err(|_| "bad message id")?)
        }
    };
    readable(app, turn, channel)?;
    Ok((channel, message))
}

/// A message by its id in this channel, or by a link to one this channel can read.
fn here_or_linked(app: &App, turn: &Turn, reference: &str) -> Result<(Id, Id), String> {
    let (channel, message) = match link(reference) {
        Some(found) => found,
        None => (turn.channel, reference.parse().map_err(|_| format!("Not a message id or link: {reference}"))?),
    };
    readable(app, turn, channel)?;
    Ok((channel, message))
}

fn readable(app: &App, turn: &Turn, channel: Id) -> Result<(), String> {
    if channel != turn.channel && !turn.searchable(app).contains(&channel.to_string()) {
        return Err("That message is in a channel this channel can't read".into());
    }
    Ok(())
}

pub(super) async fn own_message(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let reference = string(input, "message_id").ok_or("message_id is required")?;
    if string(input, "action") == Some("forward") {
        let (channel, message) = locate(app, turn, reference).await?;
        let payload = json!({
            "allowed_mentions": { "parse": [] },
            "enforce_nonce": true,
            "message_reference": { "type": 1, "channel_id": channel.to_string(), "message_id": message.to_string() },
            // The same forward from the same turn (replayed after a restart) posts once.
            "nonce": format!("f{:x}{:08x}", turn.request, crate::agent::fingerprint(&message.to_string())),
        });
        let sent = app.rest.send(turn.channel, &payload, &[]).await.map_err(|error| error.to_string())?;
        crate::log(json!({ "event": "message.forwarded", "message": message, "request": turn.request }));
        return Ok(json!({ "done": true, "message_id": sent["id"] }));
    }
    let (channel, message) = here_or_linked(app, turn, reference)?;
    let found = app.rest.message(channel, message).await.map_err(|error| error.to_string())?;
    if Some(found.author.id.get()) != app.cache().me {
        return Err("That message isn't yours; you can only change your own messages".into());
    }
    match string(input, "action") {
        Some("delete") => app.rest.delete(channel, message).await.map_err(|error| error.to_string())?,
        Some("edit") => {
            let content = string(input, "text").ok_or("text is required to edit")?;
            let content = crate::agent::fix_links(app, &turn.guild.to_string(), &crate::math::plain(&text::strip_prompt_tags(content))).await;
            app.rest.rewrite(channel, message, &content).await.map_err(|error| error.to_string())?;
        }
        _ => return Err("action must be edit, delete or forward".into()),
    }
    crate::log(json!({ "event": "message.changed", "action": input["action"], "message": message, "request": turn.request }));
    Ok(json!({ "done": true }))
}

/// Who wrote a message: from the archive, else from Discord.
async fn author_of(app: &App, guild: Id, channel: Id, message: Id) -> Option<String> {
    if let Ok(Some(found)) = app.db().author(&guild.to_string(), &message.to_string()).await {
        return Some(found.author_id);
    }
    app.rest.message(channel, message).await.ok().map(|found| found.author.id.to_string())
}

async fn point(db: &crate::db::Db, allowed: &Readable, input: &Value, key: &str) -> Result<Option<i64>, String> {
    if let Some(value) = string(input, key)
        && let Some(message) = db.message_in(allowed, value).await?
    {
        return Ok(Some(message.created_at));
    }
    time(input, key)
}
