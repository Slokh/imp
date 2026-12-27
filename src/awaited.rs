//! What imp comes back to on its own: a poll of its own that closes, and an event of its own that starts.
//! Both have a due time, so the tick that runs schedules looks after them and a restart loses none.

use serde_json::{Value, json};

use crate::{actions, app::App, db::Awaited, discord::Id, text};

/// How long after its time something is still worth saying.
const LATE: i64 = 60 * 60_000;
/// How long Discord gets to finish counting a closed poll.
const COUNTING: i64 = 10 * 60_000;
/// How many people one message pings: Discord takes 100, and 2000 characters.
const PINGED: usize = 80;

pub async fn tick(app: &App, now: i64) {
    let guilds = app.cache().guild_ids();
    let due = match app.db().due_awaited(&guilds, now).await {
        Ok(due) => due,
        Err(error) => return crate::log(json!({ "event": "awaited.unread", "error": error })),
    };
    for awaited in due {
        let (Ok(channel), Ok(id)) = (awaited.channel_id.parse::<Id>(), awaited.id.parse::<Id>()) else { continue };
        // A channel imp can't see yet (still connecting) waits for a later tick.
        if app.cache().guild_of(channel).is_none() && now - awaited.due_at < LATE {
            continue;
        }
        let outcome = if awaited.poll { poll_closed(app, &awaited, channel, id, now).await } else { event_starts(app, &awaited, channel, id, now).await };
        if let Err(error) = outcome {
            crate::log(json!({ "event": "awaited.failed", "id": awaited.id, "poll": awaited.poll, "error": error }));
            // What is gone, or still failing once it's late, is let go.
            if error.contains("returned 404") || now - awaited.due_at > LATE {
                let _ = app.db().claim_awaited(&awaited.guild_id, &awaited.id).await;
            }
        }
    }
}

async fn poll_closed(app: &App, awaited: &Awaited, channel: Id, message: Id, now: i64) -> Result<(), String> {
    let found = app.rest.message_json(channel, message).await.map_err(|error| error.to_string())?;
    if !found["poll"]["results"]["is_finalized"].as_bool().unwrap_or(false) && now - awaited.due_at < COUNTING {
        return Ok(());
    }
    if !app.db().claim_awaited(&awaited.guild_id, &awaited.id).await? || now - awaited.due_at > LATE {
        return Ok(());
    }
    let Some((result, settled)) = result(&found["poll"]) else { return Ok(()) };
    let asker = Some(&awaited.author_id).filter(|asker| !asker.is_empty());
    let mut payload = json!({
        "allowed_mentions": { "parse": [], "users": asker.into_iter().collect::<Vec<_>>() },
        "content": format!("{}{result}", asker.map(|asker| format!("<@{asker}> ")).unwrap_or_default()),
        "enforce_nonce": true,
        "message_reference": { "fail_if_not_exists": false, "message_id": awaited.id },
        "nonce": format!("w{}", awaited.id),
    });
    if awaited.plan && settled {
        payload["components"] = json!([actions::plan_row()]);
    }
    app.rest.send(channel, &payload, &[]).await.map_err(|error| error.to_string())?;
    crate::log(json!({ "event": "poll.announced", "message": message, "plan": awaited.plan }));
    Ok(())
}

/// How many votes an answer of a poll has.
pub fn votes(poll: &Value, answer: u64) -> u64 {
    let counts = poll["results"]["answer_counts"].as_array().into_iter().flatten();
    counts.into_iter().find(|count| count["id"].as_u64() == Some(answer)).and_then(|count| count["count"].as_u64()).unwrap_or(0)
}

/// What a closed poll came to, and whether one answer won; None when nobody voted.
fn result(poll: &Value) -> Option<(String, bool)> {
    let answers =
        poll["answers"].as_array()?.iter().filter_map(|answer| Some((answer["poll_media"]["text"].as_str()?, votes(poll, answer["answer_id"].as_u64()?))));
    let answers: Vec<(&str, u64)> = answers.collect();
    let most = answers.iter().map(|(_, votes)| *votes).max().filter(|most| *most > 0)?;
    let count = |votes: u64| if votes == 1 { "1 vote".to_owned() } else { format!("{votes} votes") };
    let won: Vec<String> = answers.iter().filter(|(_, votes)| *votes == most).map(|(answer, _)| format!("**{answer}**")).collect();
    match won.as_slice() {
        [winner] => Some((format!("{winner} won the poll, with {most} of {}.", count(answers.iter().map(|(_, votes)| votes).sum())), true)),
        [tied @ .., last] => Some((format!("The poll is a tie between {} and {last}, with {} each.", tied.join(", "), count(most)), false)),
        [] => None,
    }
}

async fn event_starts(app: &App, awaited: &Awaited, channel: Id, id: Id, now: i64) -> Result<(), String> {
    let guild: Id = awaited.guild_id.parse().map_err(|_| "bad server id")?;
    let event = app.rest.event(guild, id).await.map_err(|error| error.to_string())?;
    // Someone may have moved it in Discord.
    if let Some(start) = event["scheduled_start_time"].as_str().and_then(text::parse_time).filter(|start| *start > now) {
        return app.db().save_awaited(&Awaited { due_at: start, ..awaited.clone() }).await;
    }
    // 1 is scheduled and 2 is on; it was called off or is over otherwise.
    let status = event["status"].as_u64();
    if !app.db().claim_awaited(&awaited.guild_id, &awaited.id).await? || !matches!(status, Some(1 | 2)) || now - awaited.due_at > LATE {
        return Ok(());
    }
    // Discord starts an event held elsewhere by itself, but waits for someone to start one in a voice channel.
    let voice = event["channel_id"].as_str();
    if status == Some(1)
        && voice.is_some()
        && let Err(error) = app.rest.edit_event(guild, id, &json!({ "status": 2 })).await
    {
        crate::log(json!({ "event": "event.unstarted", "id": id, "error": error.to_string() }));
    }
    let users = app.rest.event_users(guild, id).await.map_err(|error| error.to_string())?;
    let interested: Vec<&str> = users.iter().filter_map(|entry| entry["user"]["id"].as_str()).take(PINGED).collect();
    if interested.is_empty() {
        return Ok(());
    }
    let place = voice.map(|voice| format!(" in <#{voice}>")).unwrap_or_default();
    let pings: Vec<String> = interested.iter().map(|person| format!("<@{person}>")).collect();
    let payload = json!({
        "allowed_mentions": { "parse": [], "users": interested },
        "content": format!("**{}** is starting{place}: https://discord.com/events/{guild}/{id}\n{}", event["name"].as_str().unwrap_or("The event"), pings.join(" ")),
        "enforce_nonce": true,
        "nonce": format!("w{id}"),
    });
    app.rest.send(channel, &payload, &[]).await.map_err(|error| error.to_string())?;
    crate::log(json!({ "event": "event.announced", "id": id, "pinged": interested.len() }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_poll_says_who_won_or_tied() {
        let poll = |counts: [u64; 3]| {
            let answer = |id: usize, text: &str| json!({ "answer_id": id, "poll_media": { "text": text } });
            let counts: Vec<Value> = counts.iter().enumerate().map(|(index, count)| json!({ "id": index + 1, "count": count })).collect();
            json!({ "answers": [answer(1, "Tacos"), answer(2, "Pizza"), answer(3, "Sushi")], "results": { "answer_counts": counts } })
        };
        assert_eq!(result(&poll([1, 4, 2])), Some(("**Pizza** won the poll, with 4 of 7 votes.".to_owned(), true)));
        assert_eq!(result(&poll([1, 0, 0])), Some(("**Tacos** won the poll, with 1 of 1 vote.".to_owned(), true)));
        assert_eq!(result(&poll([2, 2, 2])), Some(("The poll is a tie between **Tacos**, **Pizza** and **Sushi**, with 2 votes each.".to_owned(), false)));
        assert_eq!((result(&poll([0, 0, 0])), result(&Value::Null)), (None, None));
    }
}
