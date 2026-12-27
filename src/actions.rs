//! What people do without typing to imp: Ask imp and Remind me in a message's Apps menu, the forms those open, and
//! the buttons under a reminder, a new event or schedule, and a poll's result.

use std::sync::Arc;

use serde_json::{Value, json};
use twilight_model::{
    application::interaction::{
        Interaction, InteractionData,
        application_command::{CommandData, CommandOptionValue},
        modal::ModalInteractionData,
    },
    guild::Permissions,
};

use crate::{
    agent::{Agents, Answer, Filled, now},
    app::App,
    discord::{Id, components},
    menu::{self, Form},
};

/// EPHEMERAL: only the person who acted sees the answer.
pub const PRIVATE: u64 = 1 << 6;
const ASK: &str = "Ask imp";
const REMIND: &str = "Remind me";
const NAME_IT: &str = "Use the Imprint's name from its link, like `pocket-putt`.";
const HOUR: i64 = 3_600_000;
/// When a reminder can come back, as a form's choices.
const WHEN: [(&str, &str); 5] =
    [("hour", "In an hour"), ("hours", "In 3 hours"), ("morning", "Tomorrow at 9 AM"), ("days", "In 3 days"), ("week", "In a week")];

/// What imp adds to every message's Apps menu, and `/imp` for a server's admins.
pub fn commands(sites: bool) -> Value {
    let on_message = |name: &str| json!({ "name": name, "type": 3, "contexts": [0] });
    let mut commands = vec![on_message(ASK), on_message(REMIND)];
    if sites {
        let word = |name: &str, description: &str, required: bool| {
            json!({
                "name": name, "description": description, "type": 3, "required": required, "min_length": 1, "max_length": 40
            })
        };
        let imprint = || word("imprint", "Its name in the link, like pocket-putt", true);
        commands.push(json!({ "name": "imp", "type": 1, "contexts": [0], "description": "Manage this server's Imprints", "options": [
            { "name": "address", "type": 1, "description": "Pick this server's web address", "options": [word("name", "The first part of name.imp.house", true)] },
            { "name": "delete", "type": 1, "description": "Delete an Imprint and everything saved in it",
                "options": [imprint(), word("server", "Another server's address (imp's maintainer only)", false)] },
            { "name": "redirect", "type": 1, "description": "Make an Imprint's link open the server library instead", "options": [imprint()] },
            { "name": "undo-redirect", "type": 1, "description": "Make a redirected Imprint open normally again", "options": [imprint()] }
        ] }));
    }
    json!(commands)
}

/// Something imp just made that its asker may want to change or call off.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub made: Made,
    pub id: String,
    pub asker: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Made {
    Event,
    Schedule,
}

/// What a turn's reply offers to change: the one event it made, else its one schedule. Several would need a button each, so none.
pub fn offer(made: &[Offer]) -> Option<Offer> {
    let one = |kind: Made| {
        let mut found = made.iter().filter(move |offer| offer.made == kind);
        (found.next(), found.next().is_some())
    };
    match (one(Made::Event), one(Made::Schedule)) {
        ((Some(event), false), _) => Some(event.clone()),
        ((None, _), (Some(schedule), false)) => Some(schedule.clone()),
        _ => None,
    }
}

fn button(style: u8, label: &str, custom_id: String) -> Value {
    json!({ "type": 2, "style": style, "label": label, "custom_id": custom_id })
}

pub fn open_site_row(site: &crate::sites::db::Site, activity_available: bool) -> Value {
    let activity = site.activity && activity_available;
    let link = json!({ "type": 2, "style": 5, "label": if activity { "Browser" } else { "Open" }, "url": crate::sites::url(site) });
    if activity { row(&[button(1, "Play", format!("arcade:{}", site.id)), link]) } else { row(&[link]) }
}

pub fn game_hub_row() -> Value {
    row(&[button(1, "Games", "arcade:hub".into())])
}

fn row(buttons: &[Value]) -> Value {
    json!({ "type": 1, "components": buttons })
}

pub fn offer_row(offer: &Offer) -> Value {
    let (letter, cancel) = match offer.made {
        Made::Event => ('e', "Cancel event"),
        Made::Schedule => ('s', "Cancel it"),
    };
    let about = format!("{letter}{}:{}", offer.id, offer.asker);
    row(&[button(2, "Change", format!("change:{about}")), button(2, cancel, format!("cancel:{about}"))])
}

/// The buttons under a reminder, when it is for exactly one person.
pub fn reminder_row(text: &str) -> Option<Value> {
    let mut named = text.split("<@").skip(1).filter_map(|rest| rest.split_once('>')?.0.parse::<Id>().ok());
    let person = named.next()?;
    if named.any(|other| other != person) {
        return None;
    }
    Some(row(&[
        button(2, "Snooze 1 hour", format!("snooze:hour:{person}")),
        button(2, "Tomorrow", format!("snooze:morning:{person}")),
        button(2, "Done", format!("done:{person}")),
    ]))
}

/// The button under the result of a poll that settled a plan.
pub fn plan_row() -> Value {
    row(&[button(1, "Make it an event", "plan".to_owned())])
}

/// Someone's command, form or press, and where they made it.
pub struct Used<'a> {
    pub app: &'a App,
    id: Id,
    token: &'a str,
    pub guild: Id,
    pub channel: Id,
    pub user: Id,
}

impl Used<'_> {
    /// Answers Discord, which waits 3 seconds; gives the message the answer made. None when Discord didn't take it.
    async fn respond(&self, answer: &Value) -> Option<Id> {
        match self.app.rest.answer_interaction(self.id, self.token, answer).await {
            Ok(made) => Some(made.unwrap_or(self.id)),
            Err(error) => {
                crate::log(json!({ "event": "action.unanswered", "channel": self.channel, "error": error.to_string() }));
                None
            }
        }
    }

    /// Answers so only they see it.
    pub async fn say(&self, text: &str) {
        self.respond(&json!({ "type": 4, "data": { "allowed_mentions": { "parse": [] }, "content": text, "flags": PRIVATE } })).await;
    }

    /// Takes a press without showing anything.
    pub async fn accept(&self) -> bool {
        self.respond(&json!({ "type": 6 })).await.is_some()
    }

    /// Says something only they see, after accept.
    async fn tell(&self, text: &str) {
        let Some(application) = self.app.cache().application else { return };
        let payload = json!({ "allowed_mentions": { "parse": [] }, "content": text, "flags": PRIVATE });
        if let Err(error) = self.app.rest.answer_deferred(application, self.token, false, &payload, &[]).await {
            crate::log(json!({ "event": "action.untold", "channel": self.channel, "error": error.to_string() }));
        }
    }

    async fn form(&self, custom_id: &str, title: &str, fields: &[Value]) {
        self.respond(&json!({ "type": 9, "data": { "custom_id": custom_id, "title": title, "components": fields } })).await;
    }

    pub fn moderates(&self) -> bool {
        let cache = self.app.cache();
        cache.guild(self.guild).is_some_and(|guild| self.app.maintainer_of(guild) == self.user || cache.can_moderate(guild, self.channel, self.user))
    }

    /// Whether imp can read this channel: its commands also show where it can't.
    fn readable(&self) -> bool {
        let cache = self.app.cache();
        cache.guild(self.guild).zip(cache.me).is_some_and(|(guild, me)| cache.can_read(guild, self.channel, me))
    }

    fn may_post(&self, user: Id) -> bool {
        let cache = self.app.cache();
        cache.guild(self.guild).is_some_and(|guild| cache.can_post(guild, self.channel, user))
    }
}

fn field(label: &str, component: Value) -> Value {
    json!({ "type": 18, "label": label, "component": component })
}

fn words(custom_id: &str, placeholder: &str, required: bool) -> Value {
    json!({ "type": 4, "custom_id": custom_id, "style": 2, "max_length": 500, "required": required, "placeholder": placeholder })
}

pub async fn on_interaction(agents: Arc<Agents>, interaction: Interaction) {
    let app = agents.app();
    let (Some(user), Some(guild), Some(channel)) = (interaction.author(), interaction.guild_id, &interaction.channel) else { return };
    let used = Used { app, id: interaction.id.get(), token: &interaction.token, guild: guild.get(), channel: channel.id.get(), user: user.id.get() };
    match &interaction.data {
        Some(InteractionData::ApplicationCommand(command)) if command.name == "imp" => {
            let admin = interaction.member.as_ref().and_then(|member| member.permissions).is_some_and(|p| p.contains(Permissions::ADMINISTRATOR))
                || app.cache().guild(used.guild).is_some_and(|guild| guild.owner() == used.user);
            manage_sites(&used, admin, command).await;
        }
        Some(InteractionData::ApplicationCommand(command)) => {
            let Some(target) = command.target_id else { return };
            crate::log(json!({ "event": "action.used", "command": command.name, "message": target.get(), "user": used.user }));
            if !used.readable() {
                return used.say("I can't read this channel.").await;
            }
            match command.name.as_str() {
                ASK => {
                    let question = field("Your question", words("question", "What does this mean? Is it true?", true));
                    let private = field("Just show me", json!({ "type": 23, "custom_id": "private" }));
                    used.form(&format!("ask:{target}"), "Ask about this message", &[question, private]).await;
                }
                REMIND => {
                    let choices: Vec<Value> = WHEN.iter().map(|(value, label)| json!({ "label": label, "value": value })).collect();
                    let when = field("When", json!({ "type": 3, "custom_id": "when", "options": choices }));
                    let note = field("Note", words("note", "What to remind you of, if the message doesn't say it", false));
                    used.form(&format!("remind:{target}"), "Remind me about this message", &[when, note]).await;
                }
                _ => {}
            }
        }
        Some(InteractionData::ModalSubmit(form)) => {
            crate::log(json!({ "event": "action.filled", "form": form.custom_id, "user": used.user }));
            let mut parts = form.custom_id.split(':');
            let (name, about) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
            match (name, about.parse::<Id>()) {
                ("ask", Ok(target)) => ask(&agents, &used, user, target, form).await,
                ("remind", Ok(target)) => {
                    let link = format!("https://discord.com/channels/{}/{}/{target}", used.guild, used.channel);
                    let text = match filled(form, "note") {
                        "" => format!("<@{}> You asked me to bring this back up: {link}", used.user),
                        note => format!("<@{}> {note}\n{link}", used.user),
                    };
                    let said = match remind(&used, &text, filled(form, "when")).await {
                        Ok(due) => format!("I'll bring this up here <t:{}:F>.", due / 1000),
                        Err(why) => why,
                    };
                    used.say(&said).await;
                }
                _ => {
                    let Some(message) = &interaction.message else { return };
                    change(&agents, &used, user, message.id.get(), form).await;
                }
            }
        }
        Some(InteractionData::MessageComponent(press)) => {
            let Some(message) = &interaction.message else { return };
            crate::log(json!({ "event": "action.pressed", "button": press.custom_id, "message": message.id.get(), "user": used.user }));
            pressed(&agents, &used, message.id.get(), &message.content, &press.custom_id).await;
        }
        _ => {}
    }
}

fn filled<'a>(form: &'a ModalInteractionData, name: &str) -> &'a str {
    let mut fields = form.components.iter().flat_map(|row| &row.components);
    fields.find(|field| field.custom_id == name).and_then(|field| field.value.as_deref()).unwrap_or_default().trim()
}

/// Answers a question about a message, as Discord's own reply to the form.
async fn ask(agents: &Arc<Agents>, used: &Used<'_>, user: &twilight_model::user::User, target: Id, form: &ModalInteractionData) {
    // Someone who can't post here can't have imp post here for them.
    let private = filled(form, "private") == "true" || !used.may_post(used.user);
    let Some(application) = used.app.cache().application else { return };
    let Some(reply) = used.respond(&json!({ "type": 5, "data": { "flags": if private { PRIVATE } else { 0 } } })).await else { return };
    let question = filled(form, "question");
    let link = format!("https://discord.com/channels/{}/{}/{target}", used.guild, used.channel);
    let how = if private { Form::AskPrivately } else { Form::Ask };
    let note = match private {
        true => {
            "(They asked this from the Apps menu of the message it replies to. Only they see it and your reply, so post nothing else in the channel unless they ask for that.)"
        }
        false => {
            "(They asked this from the Apps menu of the message it replies to. It isn't in the channel, so you can't react to it; your reply shows it above your words.)"
        }
    };
    let asked = Filled {
        guild: used.guild,
        channel: used.channel,
        about: target,
        user,
        interaction: used.id,
        text: question,
        note,
        request_id: menu::form_id(how, reply, used.id, used.user),
        thread: Some(reply.to_string()),
        answer: Some(Answer {
            application,
            token: used.token.to_owned(),
            private,
            lead: format!("-# [About this message]({link}): {}", question.replace('\n', " ")),
        }),
    };
    if let Err(error) = agents.filled(asked).await {
        crate::log(json!({ "event": "action.failed", "form": form.custom_id, "error": error }));
        let sorry = json!({ "allowed_mentions": { "parse": [] }, "content": "I couldn't read that message, so I can't answer." });
        let _ = used.app.rest.answer_deferred(application, used.token, true, &sorry, &[]).await;
    }
}

/// Sets a one-off reminder in this channel; gives when, or why not. The same reminder set twice stays one.
async fn remind(used: &Used<'_>, text: &str, when: &str) -> Result<i64, String> {
    let app = used.app;
    if !used.may_post(used.user) {
        return Err("You can't post in this channel, so I can't remind you here.".to_owned());
    }
    let me = app.cache().me;
    if !me.is_some_and(|me| used.may_post(me)) {
        return Err("I can't post in this channel, so I can't remind you here.".to_owned());
    }
    let name = app.cache().guild(used.guild).and_then(|guild| guild.member_name(used.user)).unwrap_or_default().to_owned();
    let (guild, channel, user) = (used.guild.to_string(), used.channel.to_string(), used.user.to_string());
    let db = app.db();
    let set = async {
        let here = app.cache().readable(used.channel).narrow(used.channel);
        if let Some(already) = db.schedules(&here).await?.into_iter().find(|schedule| schedule.prompt == text) {
            return Ok(Some(already.due_at));
        }
        let now = now();
        let due_at = match when {
            "hour" => now + HOUR,
            "hours" => now + 3 * HOUR,
            "days" => now + 3 * 24 * HOUR,
            "week" => now + 7 * 24 * HOUR,
            _ => {
                let zone = db.zone(&user).await?.map_or_else(|| app.config.time_zone.clone(), |(zone, _)| zone);
                db.tomorrow_at_nine(now, &zone).await?
            }
        };
        let new = crate::db::NewSchedule {
            guild: &guild,
            channel: &channel,
            author_id: &user,
            author_name: &name,
            due_at,
            every_ms: None,
            prompt: text,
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
        Ok(Some(due)) => Ok(due),
        Ok(None) => Err("This server has as many reminders as I can keep. Ask me to cancel some first.".to_owned()),
        Err(error) => {
            crate::log(json!({ "event": "action.unset", "channel": used.channel, "error": error }));
            Err("I couldn't set that reminder. Try again in a minute.".to_owned())
        }
    }
}

/// What a Change or Cancel button is about: the event or schedule, and who asked for it.
fn about(rest: &str) -> Option<(Made, Id, Id)> {
    let (what, asker) = rest.split_once(':')?;
    let made = if what.starts_with('e') { Made::Event } else { Made::Schedule };
    Some((made, what.get(1..)?.parse().ok()?, asker.parse().ok()?))
}

async fn manage_sites(used: &Used<'_>, admin: bool, command: &CommandData) {
    if used.app.sites.get().is_none() {
        return used.say("Imprints are off.").await;
    }
    let Some(action) = command.options.first() else { return };
    let CommandOptionValue::SubCommand(options) = &action.value else { return };
    // People may type a title, so "Pocket Putt" finds pocket-putt.
    let get = |name: &str| {
        options.iter().find(|option| option.name == name).and_then(|option| match &option.value {
            CommandOptionValue::String(s) => Some(s.trim().to_lowercase().replace(' ', "-")).filter(|s| crate::sites::label(s)),
            _ => None,
        })
    };
    let global = action.name == "delete" && options.iter().any(|option| option.name == "server");
    let maintainer = used.app.global_maintainer(used.user);
    if !(if global { maintainer } else { admin || maintainer }) {
        return used.say(if global { "Only imp's maintainer can do that." } else { "Only a server administrator can do that." }).await;
    }
    let guild = used.guild.to_string();
    let said = match action.name.as_str() {
        "address" => {
            let Some(name) = get("name").filter(|name| !matches!(name.as_str(), "www" | "admin" | "api" | "mail" | "status" | "arcade" | "open")) else {
                return used.say("Pick another name, using only letters, numbers and hyphens.").await;
            };
            match used.app.db().site_subdomain(&guild, &name).await {
                Ok(()) => format!("This server's Imprints are now at https://{name}.imp.house. Old links still work."),
                Err(_) => "I couldn't set that address. It may already be taken.".to_owned(),
            }
        }
        "redirect" | "undo-redirect" => {
            if !crate::sites::arcade::enabled(used.app) {
                return used.say("The server library isn't enabled.").await;
            }
            let Some(site) = get("imprint") else { return used.say(NAME_IT).await };
            let redirect = action.name == "redirect";
            match used.app.db().site_hub_redirect(&guild, &site, redirect).await {
                Ok(true) if redirect => format!("`{site}` now opens the server library. Its versions and saves are kept."),
                Ok(true) => format!("`{site}` opens normally again."),
                Ok(false) => "I couldn't find that Imprint.".to_owned(),
                Err(_) => "I couldn't change that Imprint. Try again in a minute.".to_owned(),
            }
        }
        "delete" => {
            let Some(site) = get("imprint") else { return used.say(NAME_IT).await };
            let server = get("server");
            if global && server.is_none() {
                return used.say("Give the server's address, like the name in name.imp.house.").await;
            }
            match used.app.db().site_delete(server.as_deref(), &guild, &site).await {
                Ok(true) => format!("Deleted `{site}` and everything saved in it."),
                Ok(false) => "I couldn't find that Imprint.".to_owned(),
                Err(_) => "I couldn't delete that Imprint. Try again in a minute.".to_owned(),
            }
        }
        _ => return,
    };
    used.say(&said).await;
}

async fn pressed(agents: &Arc<Agents>, used: &Used<'_>, message: Id, text: &str, custom_id: &str) {
    let (name, rest) = custom_id.split_once(':').unwrap_or((custom_id, ""));
    match name {
        "arcade" => {
            if !crate::sites::arcade::available(used.app, used.guild) {
                return used.say("The game library isn't available.").await;
            }
            let selected = if rest == "hub" {
                "hub"
            } else if crate::sites::arcade::site_id(rest)
                && let Ok(Some(site)) = used.app.db().site_open(&used.guild.to_string(), rest).await
                && (site.activity || site.hub_redirect)
            {
                if site.hub_redirect { "hub" } else { rest }
            } else {
                return used.say("That app isn't available.").await;
            };
            if !used.app.arcade_launch(used.user, selected) {
                return used.say("Try opening the Imprint again in a moment.").await;
            }
            used.respond(&json!({ "type": 12 })).await;
        }
        "site" => {
            let Some(sites) = used.app.sites.get() else { return used.say("Sites are off.").await };
            let Ok(Some(site)) = used.app.db().site_open(&used.guild.to_string(), rest).await else {
                return used.say("That site is no longer available.").await;
            };
            let open = row(&[json!({ "type": 2, "style": 5, "label": "Open", "url": sites.player_url(&site, used.user) })]);
            used.respond(&json!({ "type": 4, "data": { "flags": PRIVATE, "components": [open] } })).await;
        }
        "snooze" | "done" => {
            let (when, person) = rest.split_once(':').unwrap_or(("", rest));
            if person != used.user.to_string() {
                return used.say("That reminder isn't yours.").await;
            }
            let note = if name == "done" {
                "✅ Done".to_owned()
            } else {
                match remind(used, text, when).await {
                    Ok(due) => format!("Snoozed until <t:{}:f>", due / 1000),
                    Err(why) => return used.say(&why).await,
                }
            };
            let data = json!({ "allowed_mentions": { "parse": [] }, "components": [], "content": format!("{text}\n-# {note}") });
            used.respond(&json!({ "type": 7, "data": data })).await;
        }
        "change" | "cancel" => {
            let Some((made, id, asker)) = about(rest) else { return };
            if asker != used.user && !used.moderates() {
                return used.say("Only whoever asked for it, or a moderator, can do that.").await;
            }
            if name == "change" {
                let what = field("What should change?", words("change", "Make it 8:30 instead", true));
                return used.form(&format!("edit:{rest}"), "Change it", &[what]).await;
            }
            if !used.accept().await {
                return;
            }
            match cancel(used, made, id).await {
                Ok(()) => drop(settle(used.app, used.channel, message, Some("Cancelled")).await),
                Err(error) => {
                    crate::log(json!({ "event": "action.failed", "button": custom_id, "error": error }));
                    used.tell("I couldn't cancel that. It may be over already.").await;
                }
            }
        }
        "plan" => {
            let what = field("Anything to add?", words("change", "Friday at 8, in voice", false));
            used.form("plan", "Make it an event", &[what]).await;
        }
        _ => menu::on_pick(agents, used, message, custom_id).await,
    }
}

async fn cancel(used: &Used<'_>, made: Made, id: Id) -> Result<(), String> {
    match made {
        Made::Schedule => used.app.db().end_schedule(&id.to_string()).await.map(drop),
        Made::Event => {
            let rest = &used.app.rest;
            let found = rest.event(used.guild, id).await.map_err(|error| error.to_string())?;
            // Discord ends an event that has started and cancels one that hasn't.
            let status = if found["status"] == 2 { 3 } else { 4 };
            rest.edit_event(used.guild, id, &json!({ "status": status })).await.map(drop).map_err(|error| error.to_string())
        }
    }
}

/// Takes what someone wrote after pressing Change or Make it an event, and has imp do it.
async fn change(agents: &Arc<Agents>, used: &Used<'_>, user: &twilight_model::user::User, message: Id, form: &ModalInteractionData) {
    let wrote = filled(form, "change");
    let (text, note) = match form.custom_id.split_once(':').and_then(|(_, rest)| about(rest)) {
        Some((made, id, asker)) => {
            if asker != used.user && !used.moderates() {
                return used.say("Only whoever asked for it, or a moderator, can do that.").await;
            }
            let how = match made {
                Made::Event => format!("event {id}: edit it with discord_event"),
                Made::Schedule => format!("schedule {id}: create it again with the change, then cancel the old one"),
            };
            (wrote, format!("(They pressed Change under your message and wrote this, about {how}.)"))
        }
        None => {
            let text = if wrote.is_empty() { "Make it an event" } else { wrote };
            (text, "(They pressed \"Make it an event\" under your poll's result. Make one for the winning answer with discord_event; ask when it is if nothing says.)".to_owned())
        }
    };
    if !used.accept().await {
        return;
    }
    // Whoever finds the buttons already gone was second.
    if !settle(used.app, used.channel, message, None).await {
        return used.tell("Someone already did that.").await;
    }
    let filled = Filled {
        guild: used.guild,
        channel: used.channel,
        about: message,
        user,
        interaction: used.id,
        text,
        note: &note,
        request_id: menu::form_id(Form::Change, message, used.id, used.user),
        thread: None,
        answer: None,
    };
    if let Err(error) = agents.filled(filled).await {
        crate::log(json!({ "event": "action.failed", "form": form.custom_id, "error": error }));
        used.tell("Something went wrong on my side. Reply to me with the change instead.").await;
    }
}

/// Takes the buttons off one of imp's messages, adding what came of them. False when it had none.
async fn settle(app: &App, channel: Id, message: Id, note: Option<&str>) -> bool {
    let settled = async {
        let now = app.rest.message_json(channel, message).await?;
        if !now["components"].as_array().into_iter().flatten().any(|part| part["type"] == 1) {
            return Ok(false);
        }
        let note = note.map(|note| format!("-# {note}"));
        let mut payload = json!({ "allowed_mentions": { "parse": [] } });
        if now["flags"].as_u64().unwrap_or(0) & components::FLAG == 0 {
            payload["components"] = json!([]);
            if let Some(note) = note {
                payload["content"] = format!("{}\n{note}", now["content"].as_str().unwrap_or_default()).into();
            }
        } else {
            payload["components"] = components::settled(&now["components"], note.as_deref()).into();
        }
        app.rest.update(channel, message, &payload).await.map(|()| true)
    };
    settled.await.unwrap_or_else(|error: crate::discord::rest::Error| {
        crate::log(json!({ "event": "action.unsettled", "message": message, "error": error.to_string() }));
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(made: Made, id: &str) -> Offer {
        Offer { made, id: id.to_owned(), asker: "7".to_owned() }
    }

    #[test]
    fn a_reply_offers_to_change_only_the_one_thing_it_made() {
        let (event, schedule) = (made(Made::Event, "1"), made(Made::Schedule, "2"));
        assert_eq!(offer(&[]), None);
        assert_eq!(offer(&[schedule.clone(), event.clone()]), Some(event.clone()));
        assert_eq!(offer(std::slice::from_ref(&schedule)), Some(schedule.clone()));
        assert_eq!(offer(&[schedule.clone(), made(Made::Schedule, "3")]), None);
        assert_eq!(offer(&[event.clone(), made(Made::Event, "4"), schedule]), None);
        let id = offer_row(&event)["components"][1]["custom_id"].as_str().unwrap().to_owned();
        assert_eq!((id.as_str(), about(id.split_once(':').unwrap().1)), ("cancel:e1:7", Some((Made::Event, 1, 7))));
        assert_eq!((about(""), about("e:7"), about("e1")), (None, None, None));
    }

    #[test]
    fn a_reminder_has_buttons_only_when_it_is_for_one_person() {
        let id = |text: &str| reminder_row(text).map(|row| row["components"][0]["custom_id"].as_str().unwrap().to_owned());
        assert_eq!(id("<@7> call home, <@7>!").as_deref(), Some("snooze:hour:7"));
        assert_eq!((id("<@7> and <@8>"), id("Question of the day"), id("<@&7> raid"), id("<@7")), (None, None, None, None));
    }
}
