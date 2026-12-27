//! How imp hangs out: where ambient is on, it joins a conversation now and then without being
//! asked, stays a few minutes and leaves. Free rules spot people really talking and check every
//! limit (ambient.rs), a cheap model says once per conversation whether joining is worth it
//! (noticer.rs), and then the real imp takes a turn: it reads the chat, looks at the pictures, can
//! search the web, and says one line or stays quiet. While it stays it can answer without an @.

use std::{sync::Arc, time::Duration};

use serde_json::json;

use crate::{
    agent::{Agents, now},
    ambient::{self, Initiative, Kind, Mode, Skip},
    app::App,
    attention::Reaction,
    config::Model,
    db::{Message, PendingTurn},
    discord::Id,
    llm::{Ask, ask_on},
    memory::{self, Boundary},
    noticer, text,
};

/// How long after a message imp waits before it looks, so a thought sent in pieces is read whole.
const SETTLE: Duration = Duration::from_secs(4);
/// A channel still busy after this long lost its turn.
const BUSY_MS: i64 = 10 * 60_000;
/// Messages read to find where a conversation began, and the most the cheap model sees.
const RECENT: usize = 100;
const SHOWN: usize = 40;
/// Checks in a row that found nobody talking to imp before it leaves early.
const UNHEARD: usize = 5;
/// People's messages that make a line too late to post.
const LATE: usize = 10;
/// Room for the cheap model's answer.
const MAX_TOKENS: u32 = 1_000;

/// What imp is doing in a channel on its own.
#[derive(Default)]
pub struct Place {
    /// When it began to look or think; zero when it isn't.
    busy_since: i64,
    /// Someone wrote meanwhile.
    missed: bool,
    /// Why it last stayed out, so a long conversation logs each reason once.
    skip: Option<Skip>,
    stay: Option<Stay>,
}

/// A conversation imp joined.
#[derive(Clone, Debug)]
struct Stay {
    /// The reply chain its turns run in, so it remembers what it said.
    thread: String,
    until: i64,
    /// The newest message it considered.
    seen: Id,
    /// Its messages here.
    lines: Vec<String>,
    answered: bool,
    unheard: usize,
}

fn at_place<T>(app: &App, channel: Id, act: impl FnOnce(&mut Place) -> T) -> T {
    act(app.hangouts.lock().expect("hangouts lock").entry(channel).or_default())
}

/// The id of a message, which grows with time.
fn order(message: &Message) -> Id {
    message.id.parse().unwrap_or_default()
}

/// A person's message: one for imp answers it if it's staying, any other may be worth a look.
pub async fn on_message(agents: &Arc<Agents>, message: &Message, addressed: bool) {
    let app = agents.app();
    let Ok(channel) = message.channel_id.parse::<Id>() else { return };
    if message.bot {
        return;
    }
    if addressed {
        let at = now();
        let to_line = |stay: &Stay| at < stay.until || message.reply_to.as_ref().is_some_and(|line| stay.lines.contains(line));
        return answered(app, message.guild_id.as_deref().unwrap_or_default(), channel, &message.author_id, to_line).await;
    }
    if app.ambient_mode(channel) != Mode::Off && app.config.noticer_model.is_some() {
        wake(agents, channel);
    }
}

/// A person's reaction on something imp said while staying counts as an answer.
pub async fn on_reaction(app: &App, reaction: &Reaction, guild: &str) {
    let Ok(channel) = reaction.channel_id.parse::<Id>() else { return };
    let mine = app.cache().me.is_some_and(|me| me.to_string() == reaction.user_id);
    if !mine && !noticer::tired_reaction(&reaction.emoji) {
        answered(app, guild, channel, &reaction.user_id, |stay| stay.lines.contains(&reaction.message_id)).await;
    }
}

/// Keeps, once a stay, that people answered imp: the next one then comes sooner.
async fn answered(app: &App, guild: &str, channel: Id, user: &str, counts: impl FnOnce(&Stay) -> bool) {
    let first = at_place(app, channel, |place| match &mut place.stay {
        Some(stay) if !stay.answered && counts(stay) => {
            stay.answered = true;
            true
        }
        _ => false,
    });
    if first {
        let act = Initiative { channel: channel.to_string(), kind: Kind::Answered, user: user.to_owned(), emoji: String::new(), at: now() };
        if let Err(error) = app.db().save_chime(guild, &act, 0.0).await {
            crate::log(json!({ "event": "hangout.failed", "channel": channel, "error": error }));
        }
    }
}

/// Looks at the channel in a moment, or once what imp is doing there is done.
fn wake(agents: &Arc<Agents>, channel: Id) {
    let at = now();
    let free = at_place(agents.app(), channel, |place| {
        place.missed = at - place.busy_since < BUSY_MS;
        if !place.missed {
            place.busy_since = at;
        }
        !place.missed
    });
    if !free {
        return;
    }
    let agents = Arc::clone(agents);
    nanocode_executor::spawn(async move {
        nanocode_executor::sleep(SETTLE).await;
        match consider(&agents, channel).await {
            // The turn it started frees the channel when it ends.
            Ok(true) => {}
            Ok(false) => free_up(&agents, channel),
            Err(error) => {
                crate::log(json!({ "event": "hangout.failed", "channel": channel, "error": error }));
                free_up(&agents, channel);
            }
        }
    });
}

fn free_up(agents: &Arc<Agents>, channel: Id) {
    let missed = at_place(agents.app(), channel, |place| {
        place.busy_since = 0;
        std::mem::take(&mut place.missed)
    });
    if missed {
        wake(agents, channel);
    }
}

/// One moment in a channel.
struct Scene<'a> {
    agents: &'a Arc<Agents>,
    channel: Id,
    guild: String,
    at: i64,
    mode: Mode,
    model: Model,
    /// Its latest messages, oldest first.
    recent: Vec<Message>,
    boundaries: Vec<Boundary>,
}

/// Considers a channel: listens when imp is staying there, else looks at a conversation. True when
/// a turn of imp's started.
async fn consider(agents: &Arc<Agents>, channel: Id) -> Result<bool, String> {
    let app = agents.app();
    let at = now();
    let mode = app.ambient_mode(channel);
    let away = mode == Mode::Off || app.ambient_paused(channel, at);
    let stay = at_place(app, channel, |place| match &place.stay {
        Some(stay) if at < stay.until && away => {
            leave(channel, place, at);
            None
        }
        Some(stay) => Some(stay.clone()).filter(|stay| at < stay.until),
        None => None,
    });
    let Some(model) = app.config.noticer_model.clone().filter(|_| !away) else { return Ok(false) };
    let recent = app.db().recent(&channel.to_string(), None, None, RECENT).await?;
    let Some(guild) = recent.last().and_then(|message| message.guild_id.clone()) else { return Ok(false) };
    let boundaries = app.db().boundaries(&guild, &[], at).await?;
    let scene = Scene { agents, channel, guild, at, mode, model, recent, boundaries };
    match stay {
        Some(stay) => scene.listen(&stay).await,
        None => scene.look().await,
    }
}

/// Ends a stay early.
fn leave(channel: Id, place: &mut Place, at: i64) {
    if let Some(stay) = &mut place.stay {
        stay.until = at;
        crate::log(json!({ "event": "hangout.left", "channel": channel, "lines": stay.lines.len(), "answered": stay.answered }));
    }
}

impl Scene<'_> {
    fn app(&self) -> &App {
        self.agents.app()
    }

    /// Whether imp may answer or react to this person unprompted.
    fn open_to_it(&self, message: &Message) -> bool {
        !message.bot && !memory::blocked(&self.boundaries, &message.author_id, memory::Kind::NoUnprompted, self.at)
    }

    async fn save(&self, kind: Kind, user: &str, emoji: &str, cost: f64) -> Result<(), String> {
        let act = Initiative { channel: self.channel.to_string(), kind, user: user.to_owned(), emoji: emoji.to_owned(), at: self.at };
        self.app().db().save_chime(&self.guild, &act, cost).await
    }

    /// Asks the cheap model, and keeps what it cost; a failed call is kept too, so it isn't tried over and over.
    async fn ask(&self, system: &str, chat: &str) -> Result<(String, f64), String> {
        let user = noticer::user(self.at, chat);
        let reply = ask_on(&self.app().config, &self.model, Ask { system, user, max_tokens: MAX_TOKENS, web: None }).await;
        self.save(Kind::Check, "", "", reply.as_ref().map_or(0.0, |reply| reply.cost)).await?;
        reply.map(|reply| (reply.text, reply.cost))
    }

    async fn affordable(&self) -> Result<Result<(), Skip>, String> {
        Ok(ambient::affordable(self.app().db().ambient_spent(&self.guild, self.at - ambient::DAY_MS).await?))
    }

    /// Everything that keeps imp out of a conversation, checked before anything is paid for.
    async fn vet(&self, talk: &[Message], acts: &[Initiative]) -> Result<Result<(), Skip>, String> {
        let me = self.app().cache().me.map(|id| id.to_string()).unwrap_or_default();
        let in_it = |message: &Message| message.author_id == me || self.agents.was_asked(&message.id);
        if talk.iter().any(|message| self.at - message.created_at < ambient::TALK_MS && in_it(message)) {
            return Ok(Err(Skip::Engaged));
        }
        if !talk.iter().any(|message| self.open_to_it(message)) {
            return Ok(Err(Skip::Boundary));
        }
        let channel = self.channel.to_string();
        let manners =
            if self.mode.permits(Kind::Line) { ambient::may_join(&channel, self.at, acts) } else { ambient::may_react(&channel, "", "", self.at, acts) };
        match manners {
            Ok(()) => self.affordable().await,
            Err(skip) => Ok(Err(skip)),
        }
    }

    fn skipped(&self, skip: Skip) {
        if at_place(self.app(), self.channel, |place| place.skip.replace(skip)) != Some(skip) {
            crate::log(json!({ "event": "hangout.skipped", "channel": self.channel, "skip": skip.as_str() }));
        }
    }

    /// Looks once at a conversation people are having, and joins or reacts when it's worth it.
    async fn look(&self) -> Result<bool, String> {
        let talk = ambient::conversation(&self.recent);
        if !ambient::talking(talk, self.at) {
            return Ok(false);
        }
        let channel = self.channel.to_string();
        let acts = self.app().db().chimes_since(&self.guild, self.at - 2 * ambient::DAY_MS).await?;
        if ambient::looked_at(&channel, talk[0].created_at, &acts) {
            return Ok(false);
        }
        if let Err(skip) = self.vet(talk, &acts).await? {
            self.skipped(skip);
            return Ok(false);
        }
        at_place(self.app(), self.channel, |place| place.skip = None);
        let shown = &talk[talk.len().saturating_sub(SHOWN)..];
        let targets: Vec<String> = shown.iter().filter(|message| self.open_to_it(message)).map(|message| message.id.clone()).collect();
        let name = self.app().cache().my_name.clone();
        let system = noticer::look_system(&name, &self.agents.emojis(self.channel).await);
        let chat = shown.iter().map(|message| text::render(message, "chat")).collect::<Vec<_>>().join("\n");
        let (answer, cost) = self.ask(&system, &chat).await?;
        let found = noticer::look(&answer, &targets);
        crate::log(json!({
            "event": "hangout.looked",
            "channel": self.channel,
            "bad_time": found.bad_time,
            "join": found.join,
            "why": found.why,
            "react": found.react.as_ref().map(|(_, emoji)| emoji),
            "cost": cost,
        }));
        let message = |id: &str| shown.iter().find(|message| message.id == id);
        if let Some(target) = found.join.as_deref().filter(|_| self.mode.permits(Kind::Line)).and_then(message) {
            let note = format!("<joining message_id=\"{}\" why=\"{}\"/>", target.id, text::escape(&found.why));
            return self.agents.join(self.channel, target, &target.id, &[], &note).await;
        }
        if let Some((id, emoji)) = &found.react
            && let Some(target) = message(id)
        {
            self.react(target, emoji, &acts).await?;
        }
        Ok(false)
    }

    async fn react(&self, target: &Message, emoji: &str, acts: &[Initiative]) -> Result<(), String> {
        let blocked = memory::blocked(&self.boundaries, &target.author_id, memory::Kind::NoReact, self.at);
        let manners = if blocked { Err(Skip::Boundary) } else { ambient::may_react(&self.channel.to_string(), &target.author_id, emoji, self.at, acts) };
        if let Err(skip) = manners {
            self.skipped(skip);
            return Ok(());
        }
        if self.app().ambient_paused(self.channel, now()) {
            return Ok(());
        }
        self.app().rest.react(self.channel, order(target), emoji).await.map_err(|error| error.to_string())?;
        crate::log(json!({ "event": "hangout.reacted", "channel": self.channel, "message": target.id }));
        self.save(Kind::React, &target.author_id, emoji, 0.0).await
    }

    /// Listens for someone talking to imp while it stays, and answers.
    async fn listen(&self, stay: &Stay) -> Result<bool, String> {
        let new = unheard(&self.recent, stay, |message| self.open_to_it(message) && !self.agents.was_asked(&message.id));
        let newest = self.recent.iter().map(order).fold(stay.seen, Id::max);
        at_place(self.app(), self.channel, |place| {
            if let Some(stay) = &mut place.stay {
                stay.seen = stay.seen.max(newest);
            }
        });
        if new.is_empty() || stay.lines.len() >= ambient::STAY_LINES {
            return Ok(false);
        }
        if let Err(skip) = self.affordable().await? {
            self.skipped(skip);
            return Ok(false);
        }
        let shown = &self.recent[self.recent.len().saturating_sub(SHOWN)..];
        let tag = |message: &Message| if new.contains(&message.id) { "new" } else { "chat" };
        let chat = shown.iter().map(|message| text::render(message, tag(message))).collect::<Vec<_>>().join("\n");
        let name = self.app().cache().my_name.clone();
        let (answer, cost) = self.ask(&noticer::heard_system(&name), &chat).await?;
        let heard = noticer::heard(&answer, &new);
        let tired = shown.iter().any(|message| new.contains(&message.id) && noticer::tired(&message.content));
        crate::log(json!({ "event": "hangout.heard", "channel": self.channel, "to_imp": heard.to_imp, "reply": heard.reply, "cost": cost }));
        // Told to drop it: imp goes, and that doesn't count as an answer.
        let told_off = heard.to_imp && heard.reply.is_none() && tired;
        at_place(self.app(), self.channel, |place| {
            let unheard = match &mut place.stay {
                Some(stay) => {
                    stay.unheard = if heard.to_imp { 0 } else { stay.unheard + 1 };
                    stay.unheard
                }
                None => 0,
            };
            if told_off || unheard >= UNHEARD {
                leave(self.channel, place, self.at);
            }
        });
        let Some(target) = heard.reply.as_deref().and_then(|id| shown.iter().find(|message| message.id == id)) else {
            if heard.to_imp && !told_off {
                let from = shown.iter().rfind(|message| new.contains(&message.id)).map_or("", |message| message.author_id.as_str());
                answered(self.app(), &self.guild, self.channel, from, |_| true).await;
            }
            return Ok(false);
        };
        answered(self.app(), &self.guild, self.channel, &target.author_id, |_| true).await;
        let note = format!("<joining message_id=\"{}\" here=\"true\"/>", target.id);
        self.agents.join(self.channel, target, &stay.thread, &stay.lines, &note).await
    }
}

/// The messages since imp last listened that could be for it: not replies to someone else.
fn unheard(recent: &[Message], stay: &Stay, may: impl Fn(&Message) -> bool) -> Vec<String> {
    let to_other = |message: &Message| message.reply_to.as_ref().is_some_and(|to| !stay.lines.contains(to));
    recent.iter().filter(|message| order(message) > stay.seen && !to_other(message) && may(message)).map(|message| message.id.clone()).collect()
}

/// Whether imp chose to say nothing: `pass`, with or without a reason under it. An empty reply
/// would do too, but nanocode asks the model again for one it can show.
pub fn passed(reply: &str) -> bool {
    let first = reply.trim().lines().next().unwrap_or_default();
    first.is_empty() || first.trim_matches(|c: char| !c.is_alphanumeric()).eq_ignore_ascii_case("pass")
}

/// Checks a line imp is about to post against what changed while it was thinking.
pub async fn still_welcome(agents: &Agents, channel: Id, since: i64, line: &str) -> Result<(), Skip> {
    let app = agents.app();
    let at = now();
    if !app.ambient_mode(channel).permits(Kind::Line) {
        return Err(Skip::Mode);
    }
    if app.ambient_paused(channel, at) {
        return Err(Skip::Paused);
    }
    // When these can't be read, imp says nothing.
    let newer = app.db().recent(&channel.to_string(), Some(since), None, RECENT).await.map_err(|_| Skip::Late)?;
    if newer.iter().any(|message| agents.was_asked(&message.id)) {
        return Err(Skip::Engaged);
    }
    if newer.iter().filter(|message| !message.bot).count() > LATE {
        return Err(Skip::Late);
    }
    let guild = app.cache().guild_of(channel).map(|guild| guild.id.to_string()).unwrap_or_default();
    let boundaries = app.db().boundaries(&guild, &[], at).await.map_err(|_| Skip::Boundary)?;
    let cache = app.cache();
    let protected: Vec<(String, String)> = boundaries
        .iter()
        .filter(|boundary| boundary.kind == memory::Kind::NoUnprompted)
        .map(|boundary| {
            let name = boundary.user_id.parse().ok().and_then(|id| cache.guild_of(channel).and_then(|guild| guild.member_name(id)));
            (boundary.user_id.clone(), name.unwrap_or_default().to_owned())
        })
        .collect();
    if ambient::addresses(line, &protected) { Err(Skip::Boundary) } else { Ok(()) }
}

/// Ends a turn nobody asked for: a line it posted starts or continues a stay.
pub async fn finished(agents: &Arc<Agents>, channel: Id, target: Id, turn: &PendingTurn, posted: &[Id]) {
    let app = agents.app();
    let at = now();
    let kind = at_place(app, channel, |place| {
        let lines = posted.iter().map(Id::to_string);
        match &mut place.stay {
            Some(stay) if stay.thread == turn.thread_id => {
                stay.lines.extend(lines);
                Kind::Follow
            }
            _ => {
                if let Some(last) = posted.last() {
                    let stay =
                        Stay { thread: turn.thread_id.clone(), until: at + ambient::STAY_MS, seen: *last, lines: lines.collect(), answered: false, unheard: 0 };
                    place.stay = Some(stay);
                }
                Kind::Line
            }
        }
    });
    if posted.is_empty() {
        crate::log(json!({ "event": "hangout.silent", "channel": channel, "message": target }));
    } else {
        crate::log(json!({ "event": "hangout.spoke", "channel": channel, "message": target, "kind": kind.as_str() }));
        let saved = match app.db().message(&target.to_string()).await {
            Ok(message) => {
                let (user, guild) = message.map(|message| (message.author_id, message.guild_id.unwrap_or_default())).unwrap_or_default();
                app.db().save_chime(&guild, &Initiative { channel: channel.to_string(), kind, user, emoji: String::new(), at }, 0.0).await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = saved {
            crate::log(json!({ "event": "hangout.failed", "channel": channel, "error": error }));
        }
    }
    free_up(agents, channel);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stay_hears_only_new_messages_that_could_be_for_imp() {
        let message = |id: u64, reply_to: Option<&str>| Message {
            attachments: Vec::new(),
            author_id: "u".into(),
            author_name: "u".into(),
            bot: false,
            channel_id: "c".into(),
            content: String::new(),
            created_at: 0,
            guild_id: None,
            id: id.to_string(),
            reply_to: reply_to.map(str::to_owned),
        };
        let stay = Stay { thread: "1".into(), until: 0, seen: 10, lines: vec!["10".into()], answered: false, unheard: 0 };
        let recent = [message(9, None), message(11, None), message(12, Some("9")), message(13, Some("10")), message(14, None)];
        assert_eq!(unheard(&recent, &stay, |message| message.id != "14"), ["11", "13"]);
    }

    #[test]
    fn pass_or_nothing_is_silence() {
        for silent in ["", "  \n", "pass", "Pass.", "`pass`", "pass\n\nThey're planning a trip."] {
            assert!(passed(silent), "{silent}");
        }
        assert!(!passed("I'd pass on that couch") && !passed("👀"));
    }
}
