//! Looking back at a turn, and reporting a problem with imp.

use serde_json::{Value, json};

use super::{messages::read, requester, string};

use crate::app::{App, Turn};

pub(super) async fn debug(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let reference = string(input, "message").ok_or("message is required")?;
    let id = reference.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{reference} is not a message_id or message link"));
    }
    let message = app.db().message_in(&turn.searchable(app), id).await?.ok_or(format!("No message {id} in a channel readable from here"))?;
    // Your reply belongs to the turn of the message it answered.
    let request = match &message.reply_to {
        Some(answered) if message.bot => answered.clone(),
        _ => message.id.clone(),
    };
    if input["cost"].as_bool() == Some(true) {
        let cost = app.db().turn_cost(&turn.guild.to_string(), &message.channel_id, &request).await?;
        return Ok(json!({ "request": request, "cost": cost }));
    }
    trace(app, turn, &message.channel_id, &request).await
}

/// What imp did for one request in this server.
async fn trace(app: &App, turn: &Turn, channel: &str, request: &str) -> Result<Value, String> {
    let guild = turn.guild.to_string();
    let thread = app.db().turn_thread(&guild, request).await?.unwrap_or_default();
    let mut trace = app.db().trace(&guild, channel, &thread, request).await?;
    trace["request"] = json!(request);
    Ok(trace)
}

/// What a report is judged by: the conversation it came from, the server's other reports, and what imp did for the
/// request that filed it and for the reply it answered, which is often the one that went wrong. All of it is this
/// server's, and what matters most comes first, since the end is cut when it is too long.
async fn evidence(app: &App, turn: &Turn, report: &str) -> Vec<(&'static str, Value)> {
    let (channel, request) = (turn.channel.to_string(), turn.request.to_string());
    let mut requests = vec![request.clone()];
    if let Ok(Some(asked)) = app.db().message_in(&turn.searchable(app), &request).await
        && let Some(replied) = asked.reply_to
        && let Ok(Some(reply)) = app.db().message_in(&turn.searchable(app), &replied).await
    {
        requests.push(reply.reply_to.filter(|_| reply.bot).unwrap_or(replied));
    }
    let shown = |found: Result<Value, String>| found.unwrap_or_else(|error| json!({ "error": error }));
    let mut found = Vec::new();
    for request in &requests {
        let around = json!({ "around": request, "limit": 40 });
        found.push(("The conversation around a request", shown(read(app, turn, &around).await)));
    }
    found.push(("Other reports from this server, newest first", shown(app.db().other_feedback(&turn.guild.to_string(), report).await)));
    for request in &requests {
        found.push(("What imp did for a request", shown(trace(app, turn, &channel, request).await)));
    }
    found
}

/// How long after a report is closed imp still counts its problem as known.
const KNOWN_REPORT_MS: i64 = 30 * 24 * 3_600_000;

pub(super) async fn report_issue(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let report = string(input, "text").ok_or("text is required")?;
    let existing = input
        .get("id")
        .map(|id| id.as_str().and_then(|id| id.parse::<i64>().ok()).filter(|id| *id > 0).ok_or("id must be a positive report number as a string"))
        .transpose()?;
    let author = requester(app, turn).await.map(|message| message.author_id).unwrap_or_default();
    let (guild, channel) = (turn.guild.to_string(), turn.channel.to_string());
    let now = crate::agent::now();
    if input["resolve"].as_bool() == Some(true) {
        if author != app.config.maintainer.to_string() {
            return Err("Only the maintainer can resolve feedback".into());
        }
        let id = existing.ok_or("id is required to resolve feedback")?;
        if !app.db().resolve_feedback(&guild, id, &channel, report, now).await? {
            return Err("No open report with that number in this channel".into());
        }
        crate::log(json!({ "event": "feedback.resolved", "id": id, "request": turn.request }));
        return Ok(json!({ "id": id.to_string(), "resolved": true }));
    }
    // Each report starts work for the maintainer, so imp files on its own only what isn't known yet.
    if input["unasked"].as_bool() == Some(true) {
        if existing.is_some() {
            return Err("That is already reported; leave it at that".into());
        }
        if input["new"].as_bool() != Some(true) {
            let known = app.db().known_feedback(&turn.searchable(app), now - KNOWN_REPORT_MS).await?;
            if !known.is_empty() {
                let known: Vec<Value> = known.into_iter().map(|(id, text, closed)| json!({ "id": id, "text": text, "closed": closed })).collect();
                return Ok(json!({ "filed": false, "known": known }));
            }
        }
    }
    let request = &turn.spend.request;
    let (id, follow_up) = if let Some(id) = existing {
        app.db().follow_up_feedback((&guild, &channel), id, &author, request, report, now).await?.ok_or("No report with that number in this channel")?
    } else {
        (app.db().save_feedback(&guild, &channel, &author, request, report, now).await?, false)
    };
    let related_to = existing.filter(|_| !follow_up).map(|id| id.to_string());
    crate::log(json!({ "event": "feedback.saved", "id": id, "request": turn.request, "follow_up": follow_up, "related_to": related_to }));
    if app.config.reports_hook.is_some() {
        crate::reports::announce(app, &id, follow_up, report, &evidence(app, turn, &id).await).await;
    }
    let mut result = json!({ "id": id, "follow_up": follow_up });
    if let Some(related) = related_to {
        result["related_to"] = json!(related);
    }
    Ok(result)
}
