//! Running schedules, watches and message triggers when they come due.

use std::{sync::Arc, time::Duration};

use serde_json::json;

use super::{Agents, failures::refused, now};

use crate::{actions, db::PendingTurn, discord::Id, text};

/// How often due schedules are looked for.
const TICK: Duration = Duration::from_secs(30);
/// Failures in a row that end a schedule.
const SCHEDULE_FAILURES: i64 = 3;

/// The schedule a scheduled turn's request id (s<schedule>.<due>.<people>) belongs to.
pub(super) fn schedule_of(request: &str) -> Option<&str> {
    request.strip_prefix('s')?.split('.').next().filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

/// How soon a message trigger may fire again when it sets no every_minutes, unless it runs a turn for files or links.
const TRIGGER_COOLDOWN: i64 = 60 * 60_000;

/// A live watch's message and the text it shows now, kept as the watch's last value.
#[derive(serde::Deserialize, serde::Serialize)]
struct LivePost {
    message: String,
    text: String,
}

/// A recurring schedule's next run after now, skipping runs missed while imp was down.
fn next_run(due: i64, every: i64, now: i64) -> i64 {
    let every = every.max(1);
    let next = due + every;
    if next > now { next } else { next + every * ((now - next) / every + 1) }
}

impl Agents {
    /// Counts a schedule's run, which also fails when Discord refuses its post: a success clears its
    /// failures; the third failure in a row ends it and tells whoever set it, so a broken schedule
    /// doesn't fail quietly forever.
    pub(super) async fn schedule_outcome(&self, channel: Id, guild: &str, schedule: &str, error: Option<&str>) {
        let db = self.app.db();
        let Some(error) = error else {
            let _ = db.schedule_ok(guild, schedule).await;
            return;
        };
        let Ok(Some((failures, author, prompt))) = db.schedule_failed(guild, schedule).await else { return };
        if failures < SCHEDULE_FAILURES || !matches!(db.end_schedule(guild, schedule).await, Ok(true)) {
            return;
        }
        let why = if refused(error) { "the model refused it".to_owned() } else { error.chars().take(160).collect::<String>() };
        let content = format!(
            "<@{author}> I stopped your schedule \"{}\" after {failures} failures in a row (last: {why}). Ask me to set it up again if you still want it.",
            prompt.replace('\n', " ")
        );
        let payload = json!({ "allowed_mentions": { "parse": [], "users": [author] }, "content": content });
        // A channel that refuses the schedule's posts refuses this too, so the log keeps whether anyone was told.
        let told = self.app.rest.send(channel, &payload, &[]).await.is_ok();
        crate::log(json!({ "event": "schedule.stopped", "schedule": schedule, "failures": failures, "told": told }));
    }

    /// Runs due schedules every TICK for as long as imp runs.
    pub fn run_schedules(self: &Arc<Self>) {
        let agents = Arc::clone(self);
        nanocode_executor::spawn(async move {
            loop {
                nanocode_executor::sleep(TICK).await;
                let _working = Arc::clone(&agents.working);
                agents.tick().await;
            }
        });
    }

    async fn tick(self: &Arc<Self>) {
        let now = now();
        crate::awaited::tick(&self.app, now).await;
        crate::servers::tick(&self.app, now).await;
        let guilds = self.app.active_ids();
        let spent = match self.app.db().left_today(now).await {
            Ok(left) => left.into_iter().filter(|(_, left)| *left <= 0.0).map(|(guild, _)| guild).collect(),
            Err(error) => {
                crate::log(json!({ "event": "limit.unread", "error": error }));
                Vec::new()
            }
        };
        let due = match self.app.db().due_schedules(&guilds, &spent, now).await {
            Ok(due) => due,
            Err(error) => return crate::log(json!({ "event": "schedule.unread", "error": error })),
        };
        for schedule in due {
            let Ok(channel) = schedule.channel_id.parse::<Id>() else { continue };
            // A message trigger's due time is when it expires: it ends quietly.
            if schedule.on_message.is_some() {
                if let Ok(true) = self.app.db().end_schedule(&schedule.guild_id, &schedule.id).await {
                    crate::log(json!({ "event": "trigger.expired", "schedule": schedule.id }));
                }
                continue;
            }
            // A channel imp can't see yet (still connecting) waits for a later tick.
            if self.app.cache().guild_of(channel).is_none() {
                continue;
            }
            let next = schedule.every_ms.map(|every| next_run(schedule.due_at, every, now));
            match self.app.db().claim_schedule(&schedule, next).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    crate::log(json!({ "event": "schedule.unclaimed", "schedule": schedule.id, "error": error }));
                    continue;
                }
            }
            match schedule.watch.clone() {
                // A watch's check fetches a URL, so it runs beside the tick rather than holding it up.
                Some(watch) => {
                    let agents = Arc::clone(self);
                    nanocode_executor::spawn(async move { agents.check_watch(channel, schedule, &watch, now).await });
                }
                None if schedule.post => self.post_schedule(channel, &schedule, &schedule.due_at.to_string()).await,
                None => self.run_schedule(channel, &schedule, next, None, now).await,
            }
        }
    }

    /// Fires the message triggers a new message matches: each at most once per cooldown,
    /// posting as written or running a turn that sees the message. One that only reacts does so every time,
    /// and so does one that runs a turn for files or links, unless it sets a cooldown.
    /// imp's own messages only get reactions: votes on what it found or made.
    pub async fn on_message(self: &Arc<Self>, message: &crate::db::Message) {
        let mine = self.app.cache().me.is_some_and(|me| me.to_string() == message.author_id);
        if message.bot && !mine {
            return;
        }
        let triggers = match self.app.db().message_triggers(&message.guild_id, &message.channel_id).await {
            Ok(triggers) => triggers,
            Err(error) => return crate::log(json!({ "event": "trigger.unread", "error": error })),
        };
        let now = now();
        for schedule in triggers {
            let Some(on) = &schedule.on_message else { continue };
            let Ok(channel) = schedule.channel_id.parse::<Id>() else { continue };
            if !on.react.is_empty() {
                if schedule.due_at > now && on.matches(message) && !(mine && self.answers_entry(on, message).await) {
                    self.react_to(channel, &schedule, message, &on.react, now).await;
                }
                continue;
            }
            if mine || !on.matches(message) || schedule.due_at <= now || (!schedule.post && self.app.spent(&message.guild_id).await) {
                continue;
            }
            let cooldown = schedule.every_ms.unwrap_or(if on.shares() && !schedule.post { 0 } else { TRIGGER_COOLDOWN });
            let fired = match self.app.db().fire_trigger(&schedule.guild_id, &schedule.id, cooldown, now).await {
                Ok(Some(fired)) => fired,
                Ok(None) => continue,
                Err(error) => {
                    crate::log(json!({ "event": "trigger.unclaimed", "schedule": schedule.id, "error": error }));
                    continue;
                }
            };
            crate::log(json!({ "event": "trigger.fired", "schedule": schedule.id, "message": message.id }));
            if schedule.post {
                self.post_schedule(channel, &schedule, &message.id).await;
            } else {
                let seen = format!(
                    "trigger=\"message\" message_id=\"{}\" from=\"{}\" from_id=\"{}\" text=\"{}\"",
                    message.id,
                    text::escape(&message.author_name),
                    message.author_id,
                    text::escape(&message.content.chars().take(500).collect::<String>()),
                );
                let schedule = crate::db::Schedule { due_at: fired, ..schedule.clone() };
                self.run_schedule(channel, &schedule, None, Some(seen), now).await;
            }
        }
    }

    /// Whether a reply of imp's is about something already up for votes, so talking about it doesn't put it up twice.
    async fn answers_entry(&self, on: &crate::db::OnMessage, reply: &crate::db::Message) -> bool {
        let Some(answered) = &reply.reply_to else { return false };
        self.app.db().message(&reply.guild_id, answered).await.ok().flatten().is_some_and(|answered| on.matches(&answered))
    }

    /// What a turn is told when its channel collects votes and the message has no file or link to match:
    /// asking imp for an entry in words puts it up too, and only the model can tell that from chat.
    pub(super) async fn votes(&self, message: &crate::db::Message) -> String {
        let triggers = self.app.db().message_triggers(&message.guild_id, &message.channel_id).await.unwrap_or_default();
        let now = now();
        let open = triggers.iter().filter(|schedule| schedule.due_at > now).filter_map(|schedule| schedule.on_message.as_ref());
        open.filter(|on| !on.react.is_empty() && on.in_words(message))
            .map(|on| {
                format!(
                    "\n<votes emojis=\"{}\" on=\"{}\">People vote here on posts with these files or links. If this message asks for a new entry in words, put it up too: add these to it with discord_react, in order. Not for chat, questions or follow-ups.</votes>",
                    text::escape(&on.react.join(" ")),
                    text::escape(&[on.files.as_slice(), on.links.as_slice()].concat().join(" ")),
                )
            })
            .collect()
    }

    /// What a turn is told when its message's file or link also sets off turns of their own that post here,
    /// so the same thing isn't posted twice. One with a cooldown may not fire, so it isn't counted on.
    pub(super) async fn handled(&self, message: &crate::db::Message) -> String {
        let triggers = self.app.db().message_triggers(&message.guild_id, &message.channel_id).await.unwrap_or_default();
        let now = now();
        triggers
            .iter()
            .filter(|schedule| schedule.due_at > now && !schedule.post && schedule.every_ms.is_none() && schedule.channel_id == message.channel_id)
            .filter(|schedule| schedule.on_message.as_ref().is_some_and(|on| on.react.is_empty() && on.shares() && on.matches(message)))
            .map(|schedule| {
                format!(
                    "\n<handled>A schedule here is already doing this for the message's file or link, in a post of its own: \"{}\". Don't do or post that again, even if asked to. Answer whatever else the message asks; if nothing is left, reply with nothing at all.</handled>",
                    text::escape(&schedule.prompt),
                )
            })
            .collect()
    }

    /// Adds a trigger's reactions to a message, unless whoever wrote it asked imp not to.
    async fn react_to(&self, channel: Id, schedule: &crate::db::Schedule, message: &crate::db::Message, emojis: &[String], now: i64) {
        let Ok(id) = message.id.parse::<Id>() else { return };
        let kind = crate::memory::Kind::NoReact;
        match self.app.db().boundaries(&message.guild_id, std::slice::from_ref(&message.author_id), now).await {
            Ok(found) if crate::memory::refusal(&found, Some(&message.author_id), kind, now).is_none() => {}
            _ => return,
        }
        let mut failed = None;
        // In order, so every message shows them the same way round.
        for emoji in emojis {
            if let Err(error) = self.app.rest.react(channel, id, emoji).await {
                failed = Some(error.to_string());
                break;
            }
        }
        // One deleted meanwhile isn't a failure.
        if failed.as_ref().is_some_and(|error| error.contains("returned 404")) {
            return;
        }
        crate::log(json!({ "event": "trigger.reacted", "schedule": schedule.id, "message": message.id, "error": failed }));
        self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, failed.as_deref()).await;
    }

    /// Sends a post schedule's text as written, with no model turn. It may ping whoever
    /// scheduled it and the people it names, like a scheduled turn's reply.
    async fn post_schedule(&self, channel: Id, schedule: &crate::db::Schedule, occasion: &str) {
        let mut users: Vec<&str> = vec![schedule.author_id.as_str()];
        for ping in &schedule.pings {
            if !users.contains(&ping.as_str()) {
                users.push(ping);
            }
        }
        // Discord takes a nonce of at most 25 characters: keep the end, where the occasion makes it unique.
        let nonce = format!("t{}x{occasion}", schedule.id);
        let nonce = &nonce[nonce.len().saturating_sub(25)..];
        let mut payload = json!({
            "allowed_mentions": { "parse": [], "users": users },
            "content": schedule.prompt,
            "enforce_nonce": true,
            "nonce": nonce,
        });
        if schedule.every_ms.is_none()
            && schedule.on_message.is_none()
            && let Some(row) = actions::reminder_row(&schedule.prompt)
        {
            payload["components"] = json!([row]);
        }
        match self.app.rest.send(channel, &payload, &[]).await {
            Ok(_) => {
                crate::log(json!({ "event": "schedule.posted", "schedule": schedule.id }));
                self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, None).await;
            }
            Err(error) => {
                let error = error.to_string();
                crate::log(json!({ "event": "schedule.post_failed", "schedule": schedule.id, "error": error }));
                self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, Some(&error)).await;
            }
        }
    }

    /// Checks a watch without the model: runs a turn and drops the watch when its condition holds
    /// or it expired, and otherwise keeps what it saw for the next check.
    async fn check_watch(self: &Arc<Self>, channel: Id, schedule: crate::db::Schedule, watch: &crate::watch::Watch, now: i64) {
        if watch.op == crate::watch::Op::Live {
            return self.check_live(channel, &schedule, watch, now).await;
        }
        let result = if schedule.expires_at.is_some_and(|at| at <= now) {
            Some("watch=\"expired\"".to_owned())
        } else {
            match watch.check(schedule.last_value.as_deref()).await {
                Ok(checked) if checked.fired => Some(format!("watch=\"met\" seen=\"{}\"", text::escape(&checked.seen))),
                Ok(checked) => {
                    crate::log(json!({ "event": "watch.quiet", "schedule": schedule.id, "seen": checked.seen }));
                    self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, None).await;
                    self.keep_watched(&schedule, &checked.keep).await;
                    None
                }
                Err(error) => {
                    crate::log(json!({ "event": "watch.failed", "schedule": schedule.id, "error": error }));
                    self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, Some(&error)).await;
                    None
                }
            }
        };
        let Some(result) = result else { return };
        match self.app.db().end_schedule(&schedule.guild_id, &schedule.id).await {
            Ok(true) => self.run_schedule(channel, &schedule, None, Some(result), now).await,
            Ok(false) => {}
            Err(error) => crate::log(json!({ "event": "watch.unended", "schedule": schedule.id, "error": error })),
        }
    }

    async fn keep_watched(&self, schedule: &crate::db::Schedule, value: &str) {
        if let Err(error) = self.app.db().watched(&schedule.guild_id, &schedule.id, value).await {
            crate::log(json!({ "event": "watch.unsaved", "schedule": schedule.id, "error": error }));
        }
    }

    /// Keeps a live watch's message up to date without the model: posts it on the first check,
    /// then edits it when the filled-in template changed, and marks it stopped when the watch expires.
    async fn check_live(&self, channel: Id, schedule: &crate::db::Schedule, watch: &crate::watch::Watch, now: i64) {
        let posted: Option<LivePost> = schedule.last_value.as_deref().and_then(|kept| serde_json::from_str(kept).ok());
        if schedule.expires_at.is_some_and(|at| at <= now) {
            if let Ok(true) = self.app.db().end_schedule(&schedule.guild_id, &schedule.id).await
                && let Some(posted) = posted
                && let Ok(message) = posted.message.parse::<Id>()
            {
                let ended = format!("{}\n-# Stopped updating.", posted.text);
                let _ = self.app.rest.edit(channel, message, &ended.chars().take(2_000).collect::<String>()).await;
            }
            return crate::log(json!({ "event": "live.ended", "schedule": schedule.id }));
        }
        let outcome = match watch.live().await {
            Ok(rendered) => match &posted {
                Some(posted) if posted.text == rendered.text => Ok(None),
                Some(posted) => {
                    let message = posted.message.parse::<Id>().map_err(|_| "the live message id is unreadable".to_owned());
                    match message {
                        Ok(message) => self
                            .app
                            .rest
                            .edit(channel, message, &rendered.text)
                            .await
                            .map(|()| Some((posted.message.clone(), rendered.text)))
                            .map_err(|error| error.to_string()),
                        Err(error) => Err(error),
                    }
                }
                None => {
                    let payload =
                        json!({ "allowed_mentions": { "parse": [] }, "content": rendered.text, "enforce_nonce": true, "nonce": format!("l{}", schedule.id) });
                    match self.app.rest.send(channel, &payload, &[]).await {
                        Ok(sent) => Ok(Some((sent["id"].as_str().unwrap_or_default().to_owned(), rendered.text))),
                        Err(error) => Err(error.to_string()),
                    }
                }
            },
            Err(error) => Err(error),
        };
        match outcome {
            Ok(changed) => {
                if let Some((message, text)) = changed {
                    crate::log(json!({ "event": "live.updated", "schedule": schedule.id, "message": message }));
                    let kept = serde_json::to_string(&LivePost { message, text }).unwrap_or_default();
                    self.keep_watched(schedule, &kept).await;
                }
                self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, None).await;
            }
            Err(error) => {
                crate::log(json!({ "event": "live.failed", "schedule": schedule.id, "error": error }));
                self.schedule_outcome(channel, &schedule.guild_id, &schedule.id, Some(&error)).await;
            }
        }
    }

    async fn run_schedule(self: &Arc<Self>, channel: Id, schedule: &crate::db::Schedule, next: Option<i64>, watched: Option<String>, now: i64) {
        let thread = format!("s{}t{}", schedule.id, schedule.due_at);
        let session = self.session_of(channel, &thread);
        self.app.set_scheduled(
            &session,
            crate::app::Scheduled {
                author_id: schedule.author_id.clone(),
                author_name: schedule.author_name.clone(),
                pings: schedule.pings.clone(),
                follow_up: schedule.follow_up,
            },
        );
        let prompt = self.scheduled_prompt(channel, &session, schedule, next, watched.as_deref()).await;
        let turn = PendingTurn {
            channel_id: schedule.channel_id.clone(),
            guild_id: schedule.guild_id.clone(),
            images: Vec::new(),
            prompt,
            request_id: format!(
                "s{}.{}.{}{}",
                schedule.id,
                schedule.due_at,
                schedule.author_id,
                schedule.pings.iter().map(|ping| format!("_{ping}")).collect::<String>()
            ),
            thread_id: thread,
        };
        crate::log(json!({ "event": "schedule.run", "schedule": schedule.id, "request": turn.request_id, "late_ms": now - schedule.due_at }));
        self.keep_turn(&turn, now).await;
        self.submit(channel, turn);
    }

    async fn scheduled_prompt(&self, channel: Id, session: &str, schedule: &crate::db::Schedule, next: Option<i64>, watched: Option<&str>) -> String {
        let (mut lines, _) = self.header(&schedule.guild_id, channel, session, &schedule.author_id).await;
        let repeats = match (schedule.every_ms, next) {
            (Some(every), Some(next)) => format!(" every_minutes=\"{}\" next=\"{}\"", every / 60_000, text::timestamp(next)),
            _ => String::new(),
        };
        let watched = watched.map(|watched| format!(" {watched}")).unwrap_or_default();
        let pings = match schedule.pings.is_empty() {
            true => String::new(),
            false => format!(" may_ping=\"{}\"", schedule.pings.iter().map(|ping| format!("<@{ping}>")).collect::<Vec<_>>().join(" ")),
        };
        lines.push(format!(
            "<scheduled id=\"{}\" by=\"{}\" user_id=\"{}\" due=\"{}\"{repeats}{watched}{pings}>{}</scheduled>",
            schedule.id,
            text::escape(&schedule.author_name),
            schedule.author_id,
            text::timestamp(schedule.due_at),
            text::escape(&schedule.prompt),
        ));
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_requests_name_their_schedule() {
        assert_eq!(schedule_of("s12.1796939271026.7_8"), Some("12"));
        assert_eq!(schedule_of("123456789012345678"), None);
        assert_eq!(schedule_of("s.1.2"), None);
    }

    #[test]
    fn schedules_run_on_their_interval_and_skip_missed_runs() {
        assert_eq!(next_run(100, 50, 120), 150);
        assert_eq!(next_run(100, 50, 150), 200);
        assert_eq!(next_run(100, 50, 1_000), 1_050);
    }
}
