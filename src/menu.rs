//! Try again and Delete, the buttons under a notice that a turn failed, and the ids of turns started without a message.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::{actions::Used, agent::Agents, app::App, discord::Id};

/// Discord's limit on a custom_id.
const CUSTOM_ID: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Again,
    Delete,
}

/// A second try is <message it answers>~a<reply it replaces>[_<earlier part of it>...], so a restart still
/// knows which reply that is. A form's turn is <message>~<letter><interaction>_<who filled it in>, and the turn after a
/// model switch is <message>~m<message>.
fn request_id(request: Id, reply: Id, earlier: &[Id]) -> String {
    let earlier: String = earlier.iter().map(|id| format!("_{id}")).collect();
    format!("{request}~a{reply}{earlier}")
}

/// What a form starts: an answer everyone sees, one only the asker sees, or a change to something imp made.
#[derive(Clone, Copy, PartialEq)]
pub enum Form {
    Ask,
    AskPrivately,
    Change,
}

const FORMS: [(Form, char); 3] = [(Form::Ask, 'q'), (Form::AskPrivately, 'p'), (Form::Change, 'c')];

pub fn form_id(form: Form, message: Id, interaction: Id, user: Id) -> String {
    let letter = FORMS.iter().find(|(known, _)| *known == form).map_or('q', |(_, letter)| *letter);
    format!("{message}~{letter}{interaction}_{user}")
}

/// The form that started a turn, and who filled it in.
pub fn form(request_id: &str) -> Option<(Form, Id)> {
    let how = request_id.split_once('~')?.1;
    let (form, _) = FORMS.iter().find(|(_, letter)| how.starts_with(*letter))?;
    Some((*form, how.split_once('_')?.1.parse().ok()?))
}

/// Whether a turn's reply is Discord's answer to a form, rather than a message in the channel.
pub fn asked_in_form(request_id: &str) -> bool {
    matches!(form(request_id), Some((Form::Ask | Form::AskPrivately, _)))
}

/// The message a turn answers; None for a scheduled turn.
pub fn answers(request_id: &str) -> Option<Id> {
    request_id.split('~').next()?.parse().ok().filter(|id| *id != 0)
}

/// The messages of the reply that a turn's own reply replaces.
pub fn replaces(request_id: &str) -> Vec<Id> {
    let replaced = request_id.split_once("~a").map(|(_, reply)| reply.split('_').filter_map(|id| id.parse().ok()).collect());
    replaced.unwrap_or_default()
}

/// What marks a turn's messages for Discord's nonce, at most 20 characters; None for a scheduled turn.
pub fn mark(request_id: &str) -> Option<String> {
    let request = answers(request_id)?;
    Some(match request_id.split_once('~') {
        Some((_, reply)) => reply.split('_').next().unwrap_or_default().to_owned(),
        None => format!("r{request}"),
    })
}

/// The turn that finishes what a message asked once imp runs on the model it switched to; None for a form, whose
/// answer Discord no longer takes after a restart, and for a turn that is one itself, so a message gets only one.
pub fn after_switch(request_id: &str) -> Option<String> {
    let request = answers(request_id)?;
    let next = format!("{request}~m{request}");
    (form(request_id).is_none() && request_id != next).then_some(next)
}

/// The line that ends that turn's prompt.
pub const SWITCHED: &str = "(You switched models for this message and restarted, so you now run on the new one. Do the rest of what the message asks. \
                            If the switch was all it asked, just say you're on the new model. What you already made or posted for it still stands: don't make it twice.)";

/// The line that ends the prompt of a second try.
pub const AGAIN: &str = "(They pressed \"Try again\" on your reply to this message, so your new reply replaces that one. Answer the message afresh, fixing what was weak. \
                         Polls, events, schedules and messages you already made for it still stand: don't make them twice.)";

/// The buttons under a failure notice, given the ids of its earlier messages; None when no message asked for the turn.
pub fn row(request_id: &str, earlier: &[Id]) -> Option<Value> {
    let request = answers(request_id)?;
    if form(request_id).is_some() {
        return None;
    }
    // The reply this try was meant to replace still stands, so the next one takes it over.
    let replaced: Vec<Id> = earlier.iter().copied().chain(replaces(request_id)).collect();
    Some(json!({ "type": 1, "components": [
        { "type": 2, "style": 2, "label": "Try again", "custom_id": custom_id("again", request, &replaced) },
        { "type": 2, "style": 2, "label": "Delete", "custom_id": custom_id("delete", request, earlier) },
    ] }))
}

fn custom_id(name: &str, request: Id, earlier: &[Id]) -> String {
    let mut id = format!("{name}:{request}");
    for part in earlier {
        let part = format!(":{part}");
        if id.len() + part.len() <= CUSTOM_ID {
            id.push_str(&part);
        }
    }
    id
}

fn read(custom_id: &str) -> Option<(Pick, Id, Vec<Id>)> {
    let mut parts = custom_id.split(':');
    let pick = match parts.next()? {
        "again" => Pick::Again,
        "delete" => Pick::Delete,
        _ => return None,
    };
    let request = parts.next()?.parse().ok()?;
    Some((pick, request, parts.filter_map(|id| id.parse().ok()).collect()))
}

/// Someone pressed a button under a reply.
pub async fn on_pick(agents: &Arc<Agents>, used: &Used<'_>, reply: Id, custom_id: &str) {
    let app = used.app;
    let Some((pick, request, earlier)) = read(custom_id) else {
        return used.say("I don't have that one anymore. Reply to me with what you'd like instead.").await;
    };
    let guild = &used.guild.to_string();
    let asker = app.db().author(guild, &request.to_string()).await.ok().flatten().and_then(|author| author.author_id.parse::<Id>().ok());
    match pick {
        Pick::Delete => {
            if asker != Some(used.user) && !used.moderates().await {
                return used.say("Only whoever asked, or a moderator, can delete this reply.").await;
            }
            used.accept().await;
            remove(app, used.channel, earlier.into_iter().chain([reply])).await;
        }
        Pick::Again => {
            // The turn acts with the asker's permissions, so only they can start it.
            if asker != Some(used.user) {
                return used.say("Only whoever asked can pick that. Reply to me with what you'd like instead.").await;
            }
            let turn = request_id(request, reply, &earlier);
            if !matches!(app.db().turn_status(guild, &turn).await, Ok(None)) {
                return used.say("I'm already on that one.").await;
            }
            used.accept().await;
            if let Err(error) = agents.again(used.guild, used.channel, request, &turn).await {
                crate::log(json!({ "event": "menu.failed", "request": turn, "error": error }));
            }
        }
    }
}

pub async fn remove(app: &App, channel: Id, messages: impl IntoIterator<Item = Id>) {
    for message in messages {
        if let Err(error) = app.rest.delete(channel, message).await {
            crate::log(json!({ "event": "menu.undeleted", "message": message, "error": error.to_string() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Id = 123456789012345678;

    #[test]
    fn a_second_try_keeps_what_it_answers_and_replaces() {
        let again = request_id(ID, 7, &[5, 6]);
        assert_eq!((again.as_str(), answers(&again), replaces(&again)), ("123456789012345678~a7_5_6", Some(ID), vec![7, 5, 6]));
        assert_eq!((mark(&again).as_deref(), form(&again).is_none()), (Some("a7"), true));
        let plain = ID.to_string();
        assert_eq!((answers(&plain), replaces(&plain), mark(&plain).as_deref()), (Some(ID), Vec::new(), Some("r123456789012345678")));
        assert_eq!((answers("s4.100.7_8"), mark("s4.100.7_8"), answers("0")), (None, None, None));
    }

    #[test]
    fn a_forms_turn_names_who_filled_it_in() {
        let ask = form_id(Form::AskPrivately, 5, ID, 7);
        assert_eq!(ask, "5~p123456789012345678_7");
        assert!(form(&ask) == Some((Form::AskPrivately, 7)) && asked_in_form(&ask) && replaces(&ask).is_empty());
        assert_eq!((answers(&ask), mark(&ask).unwrap().len()), (Some(5), 19));
        let change = form_id(Form::Change, 5, 6, 7);
        assert!(form(&change) == Some((Form::Change, 7)) && !asked_in_form(&change));
        assert!(form("5").is_none() && form("s4.100.7_8").is_none() && row(&ask, &[]).is_none());
    }

    #[test]
    fn a_model_switch_is_followed_by_one_more_turn() {
        let next = after_switch(&ID.to_string()).unwrap();
        assert_eq!((next.as_str(), answers(&next), mark(&next).unwrap().len()), ("123456789012345678~m123456789012345678", Some(ID), 19));
        assert!(form(&next).is_none() && replaces(&next).is_empty());
        assert_eq!(after_switch("5~a7_6").as_deref(), Some("5~m5"));
        assert_eq!((after_switch(&next), after_switch(&form_id(Form::Change, 5, 6, 7)), after_switch("s4.100.7_8")), (None, None, None));
    }

    #[test]
    fn a_failure_offers_another_try_and_its_removal() {
        let ids = |row: Value| [0, 1].map(|index| row["components"][index]["custom_id"].as_str().unwrap().to_owned());
        let [_, delete] = ids(row(&ID.to_string(), &[ID; 9]).unwrap());
        assert!(delete.len() <= CUSTOM_ID);
        assert_eq!(read(&delete), Some((Pick::Delete, ID, vec![ID; 3])));
        // A failed second try still replaces the first reply when tried again, but deleting it doesn't take that reply.
        assert_eq!(ids(row("1~a7_5", &[]).unwrap()), ["again:1:7:5", "delete:1"]);
        assert_eq!((row("s4.100.7", &[]), read("more:1"), read("again")), (None, None, None));
    }
}
