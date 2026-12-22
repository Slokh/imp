//! The ⋯ menu under imp's replies: Try again, Go into more detail, Remind me tomorrow and Delete reply.

use std::sync::Arc;

use serde_json::{Value, json};
use twilight_model::application::interaction::{Interaction, InteractionData};

use crate::{
    agent::{Agents, now},
    app::App,
    discord::Id,
};

/// Discord's limit on a custom_id.
const CUSTOM_ID: usize = 100;
/// EPHEMERAL: only the person who picked sees the answer.
const PRIVATE: u64 = 1 << 6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick {
    Again,
    More,
    /// Try again, on a reply that More made.
    MoreAgain,
    Remind,
    Delete,
}

const PICKS: [(Pick, &str); 5] =
    [(Pick::Again, "again"), (Pick::More, "more"), (Pick::MoreAgain, "more-again"), (Pick::Remind, "remind"), (Pick::Delete, "delete")];

/// A turn started from the menu is <message it answers>~<letter><reply picked on>[_<earlier part of it>...],
/// so a reply's pick runs once, and a restart still knows which reply it replaces.
const LETTERS: [(Pick, char); 3] = [(Pick::Again, 'a'), (Pick::More, 'm'), (Pick::MoreAgain, 'b')];

fn request_id(pick: Pick, request: Id, reply: Id, earlier: &[Id]) -> Option<String> {
    let (_, letter) = LETTERS.iter().find(|(known, _)| *known == pick)?;
    let earlier: String = earlier.iter().map(|id| format!("_{id}")).collect();
    Some(format!("{request}~{letter}{reply}{earlier}"))
}

/// The message a turn answers; None for a scheduled turn.
pub fn answers(request_id: &str) -> Option<Id> {
    request_id.split('~').next()?.parse().ok().filter(|id| *id != 0)
}

/// What was picked to start a turn, when it came from the menu.
pub fn picked(request_id: &str) -> Option<Pick> {
    let letter = request_id.split_once('~')?.1.chars().next()?;
    LETTERS.iter().find(|(_, known)| *known == letter).map(|(pick, _)| *pick)
}

/// The messages of the reply that a turn's own reply replaces.
pub fn replaces(request_id: &str) -> Vec<Id> {
    match picked(request_id) {
        Some(Pick::Again | Pick::MoreAgain) => {
            request_id.split_once('~').map(|(_, reply)| reply[1..].split('_').filter_map(|id| id.parse().ok()).collect()).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// What marks a turn's messages for Discord's nonce, at most 20 characters; None for a scheduled turn.
pub fn mark(request_id: &str) -> Option<String> {
    let request = answers(request_id)?;
    Some(match request_id.split_once('~') {
        Some((_, reply)) => reply.split('_').next().unwrap_or_default().to_owned(),
        None => format!("r{request}"),
    })
}

/// The line that ends the prompt of a turn started from the menu.
pub fn note(pick: Pick) -> &'static str {
    match pick {
        Pick::More => "(They picked \"Go into more detail\" on your reply to this message. Give the fuller answer, without repeating what you already said.)",
        _ => {
            "(They picked \"Try again\" on your reply to this message, so your new reply replaces that one. Answer the message afresh, fixing what was weak. \
              Polls, events, schedules and messages you already made for it still stand: don't make them twice.)"
        }
    }
}

/// The menu for a turn's reply, given the ids of its earlier messages; None for a scheduled turn.
/// A failure notice offers only another try and its removal.
pub fn row(request_id: &str, earlier: &[Id], failed: bool) -> Option<Value> {
    let request = answers(request_id)?;
    let again = if matches!(picked(request_id), Some(Pick::More | Pick::MoreAgain)) { Pick::MoreAgain } else { Pick::Again };
    let item = |pick: Pick, label: &str| json!({ "type": 26, "custom_id": custom_id(pick, request, earlier), "label": label });
    let mut items = vec![item(again, "Try again")];
    if failed {
        // The reply this try was meant to replace still stands, so the next one takes it over.
        let replaced: Vec<Id> = earlier.iter().copied().chain(replaces(request_id)).collect();
        items[0]["custom_id"] = custom_id(again, request, &replaced).into();
    }
    if !failed {
        items.push(item(Pick::More, "Go into more detail"));
        let mut remind = item(Pick::Remind, "Remind me tomorrow");
        remind["description"] = "Here, at 9:00 AM".into();
        items.push(remind);
    }
    let mut delete = item(Pick::Delete, "Delete reply");
    delete["style"] = 2.into();
    Some(json!({ "type": 1, "components": [{ "type": 25, "groups": [{ "label": "This reply", "components": items }, { "components": [delete] }] }] }))
}

fn custom_id(pick: Pick, request: Id, earlier: &[Id]) -> String {
    let name = PICKS.iter().find(|(known, _)| *known == pick).map_or("", |(_, name)| name);
    let mut id = format!("{name}:{request}");
    if matches!(pick, Pick::Again | Pick::MoreAgain | Pick::Delete) {
        for part in earlier {
            let part = format!(":{part}");
            if id.len() + part.len() <= CUSTOM_ID {
                id.push_str(&part);
            }
        }
    }
    id
}

fn read(custom_id: &str) -> Option<(Pick, Id, Vec<Id>)> {
    let mut parts = custom_id.split(':');
    let name = parts.next()?;
    let (pick, _) = PICKS.iter().find(|(_, known)| *known == name)?;
    let request = parts.next()?.parse().ok()?;
    Some((*pick, request, parts.filter_map(|id| id.parse().ok()).collect()))
}

/// Someone picked from a reply's menu.
pub async fn on_pick(agents: Arc<Agents>, pick: Interaction) {
    let app = agents.app();
    let Some(InteractionData::MessageComponent(data)) = &pick.data else { return };
    let (Some(user), Some(guild), Some(reply)) = (pick.author_id(), pick.guild_id, &pick.message) else { return };
    let Some((what, request, earlier)) = read(&data.custom_id) else { return };
    let (user, guild, channel, reply) = (user.get(), guild.get(), reply.channel_id.get(), reply.id.get());
    crate::log(json!({ "event": "menu.picked", "pick": data.custom_id, "reply": reply, "user": user }));

    let answer = |say: Option<String>| {
        let answer = match say {
            Some(say) => json!({ "type": 4, "data": { "allowed_mentions": { "parse": [] }, "content": say, "flags": PRIVATE } }),
            None => json!({ "type": 6 }),
        };
        async move {
            if let Err(error) = app.rest.answer_interaction(pick.id.get(), &pick.token, &answer).await {
                crate::log(json!({ "event": "menu.unanswered", "reply": reply, "error": error.to_string() }));
            }
        }
    };
    let asker = app.db().author(&request.to_string()).await.ok().flatten().and_then(|author| author.author_id.parse::<Id>().ok());
    match what {
        Pick::Remind => answer(Some(remind(app, guild, channel, reply, user).await)).await,
        Pick::Delete => {
            let moderates = {
                let cache = app.cache();
                cache.guild(guild).is_some_and(|guild| app.maintainer_of(guild) == user || cache.can_moderate(guild, channel, user))
            };
            if asker != Some(user) && !moderates {
                return answer(Some("Only whoever asked, or a moderator, can delete this reply.".to_owned())).await;
            }
            answer(None).await;
            remove(app, channel, earlier.into_iter().chain([reply])).await;
        }
        Pick::Again | Pick::More | Pick::MoreAgain => {
            // The turn acts with the asker's permissions, so only they can start it.
            if asker != Some(user) {
                return answer(Some("Only whoever asked can pick that. Reply to me with what you'd like instead.".to_owned())).await;
            }
            let Some(turn) = request_id(what, request, reply, &earlier) else { return };
            if !matches!(app.db().turn_status(&turn).await, Ok(None)) {
                return answer(Some("I'm already on that one.".to_owned())).await;
            }
            answer(None).await;
            if let Err(error) = agents.pick(guild, channel, request, &turn, what).await {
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

/// Sets a reminder about a reply for 9:00 AM tomorrow where the person is, and says so.
async fn remind(app: &App, guild: Id, channel: Id, reply: Id, user: Id) -> String {
    let (posts, name) = {
        let cache = app.cache();
        let found = cache.guild(guild);
        (found.is_some_and(|guild| cache.can_post(guild, channel, user)), found.and_then(|guild| guild.member_name(user)).unwrap_or_default().to_owned())
    };
    if !posts {
        return "You can't post in this channel, so I can't remind you here.".to_owned();
    }
    let (guild, channel_id, user) = (guild.to_string(), channel.to_string(), user.to_string());
    let prompt = format!("<@{user}> You asked me to bring this back up: https://discord.com/channels/{guild}/{channel_id}/{reply}");
    let db = app.db();
    let set = async {
        let here = app.cache().readable(channel).narrow(channel);
        if let Some(already) = db.schedules(&here).await?.into_iter().find(|schedule| schedule.prompt == prompt) {
            return Ok(Some(already.due_at));
        }
        let zone = db.zone(&user).await?.map_or_else(|| app.config.time_zone.clone(), |(zone, _)| zone);
        let now = now();
        let due_at = db.tomorrow_at_nine(now, &zone).await?;
        let new = crate::db::NewSchedule {
            guild: &guild,
            channel: &channel_id,
            author_id: &user,
            author_name: &name,
            due_at,
            every_ms: None,
            prompt: &prompt,
            watch: None,
            expires_at: None,
            pings: "",
            follow_up: false,
            post: true,
            on_message: None,
        };
        Ok::<_, String>(db.add_schedule(&new, now).await?.map(|_| due_at))
    };
    match set.await {
        // Discord shows the time in the reader's own zone.
        Ok(Some(due)) => format!("I'll bring this up here <t:{}:F>.", due / 1000),
        Ok(None) => "This server has as many reminders as I can keep. Ask me to cancel some first.".to_owned(),
        Err(error) => {
            crate::log(json!({ "event": "menu.unset", "reply": reply, "error": error }));
            "I couldn't set that reminder. Try again in a minute.".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Id = 123456789012345678;

    #[test]
    fn a_turn_from_the_menu_keeps_what_it_answers_and_replaces() {
        let again = request_id(Pick::Again, ID, 7, &[5, 6]).unwrap();
        assert_eq!((again.as_str(), answers(&again), replaces(&again)), ("123456789012345678~a7_5_6", Some(ID), vec![7, 5, 6]));
        assert_eq!((picked(&again), mark(&again).as_deref()), (Some(Pick::Again), Some("a7")));
        let more = request_id(Pick::More, ID, 7, &[]).unwrap();
        assert_eq!((answers(&more), replaces(&more), picked(&more)), (Some(ID), Vec::new(), Some(Pick::More)));
        let plain = ID.to_string();
        assert_eq!((answers(&plain), replaces(&plain), picked(&plain)), (Some(ID), Vec::new(), None));
        assert_eq!(mark(&plain).as_deref(), Some("r123456789012345678"));
        assert_eq!((answers("s4.100.7_8"), mark("s4.100.7_8"), answers("0")), (None, None, None));
    }

    #[test]
    fn the_menu_names_the_whole_reply_and_fits() {
        let menu = row(&ID.to_string(), &[ID; 9], false).unwrap();
        let groups = &menu["components"][0]["groups"];
        assert_eq!(groups[0]["components"].as_array().unwrap().len(), 3);
        let delete = groups[1]["components"][0]["custom_id"].as_str().unwrap();
        assert!(delete.len() <= CUSTOM_ID);
        assert_eq!(read(delete), Some((Pick::Delete, ID, vec![ID; 3])));
        assert_eq!(read(groups[0]["components"][2]["custom_id"].as_str().unwrap()), Some((Pick::Remind, ID, Vec::new())));
        assert_eq!(row(&ID.to_string(), &[], true).unwrap()["components"][0]["groups"][0]["components"].as_array().unwrap().len(), 1);
        assert_eq!(row("s4.100.7", &[], false), None);
        // A failed second try still replaces the first reply when tried again, but deleting it doesn't take that reply.
        let failed = row("1~a7_5", &[], true).unwrap();
        let id = |group: usize| failed["components"][0]["groups"][group]["components"][0]["custom_id"].as_str().unwrap().to_owned();
        assert_eq!((id(0).as_str(), id(1).as_str()), ("again:1:7:5", "delete:1"));
        // Trying a fuller answer again asks for a fuller answer.
        let more = row("1~m2", &[], false).unwrap();
        assert_eq!(read(more["components"][0]["groups"][0]["components"][0]["custom_id"].as_str().unwrap()).unwrap().0, Pick::MoreAgain);
        assert_eq!((read("other:1"), read("again")), (None, None));
    }
}
