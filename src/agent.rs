mod failures;
mod prompt;
mod reply;
mod runtime;
mod schedules;

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use nanocode::{Agent, AgentEvents, Nanocode, PromptRequest, TurnControl, durability::SessionStore};
use nanocode_sync::{FutureExt, StreamExt, unbounded};
use serde_json::{Value, json};
use twilight_model::{
    channel::{
        Message as DiscordMessage,
        message::{MessageReference, MessageReferenceType, MessageType},
    },
    user::User,
    util::Timestamp,
};

use crate::{
    actions,
    app::App,
    db::{PendingTurn, TurnStatus},
    discord::{Id, rest::File},
    llm::Usage,
    menu,
    spend::{Call, Cost, DAY, Kind, OPENROUTER, Spend},
    web,
};

use failures::{REFUSAL, failed_reply, refused, transient};
use prompt::input;
use reply::Buttons;
use runtime::session_id;
use schedules::schedule_of;

pub use failures::retry_after;
pub use prompt::thread_root;
pub use reply::fix_links;
pub use runtime::{backup, fallback, runtime};

/// How many recent asks `Agents::asked` remembers.
const ASKED_KEPT: usize = 500;
const TYPING: Duration = Duration::from_secs(8);
/// Starts the error of a saved session that no longer opens.
const UNRESUMABLE: &str = "session would not resume: ";
/// nanocode's refusal to start a turn while an earlier one in the session is unfinished.
const BLOCKED: &str = "is blocked by unfinished operation";

/// Why a turn moves to a fresh session (see Agents::fresh).
enum Fresh {
    Refused,
    Unresumable,
    Overloaded,
}
/// Added to a turn retried in a fresh session, whose earlier context is gone.
const FRESH: &str = "(This conversation moved to a fresh session, so earlier turns aren't shown. Read the chain with discord_read if you need them.)";
/// Answers someone in a server that spent its limit for today (UTC), without the model.
fn spent_reply(now: i64) -> String {
    format!("I've reached my spending limit for today. I'll be back <t:{}:R>.", (now - now % DAY + DAY) / 1000)
}

/// How long a turn runs before its message gets 👀.
const EYES: Duration = Duration::from_secs(20);

pub struct Agents {
    app: Arc<App>,
    runtime: Nanocode,
    /// Where a refused turn is retried, with its model id (see fallback).
    fallback: Option<(Nanocode, String)>,
    /// The same model through OpenRouter, where a turn goes when its provider stays overloaded (see backup).
    backup: Option<(Nanocode, String)>,
    store: SessionStore,
    sessions: Mutex<HashMap<String, Handle>>,
    intakes: Mutex<HashMap<Id, unbounded::Sender<(DiscordMessage, Working)>>>,
    /// Recent messages addressed to imp. Each gets its own turn, so a later turn's catch-up
    /// on the channel leaves them out rather than answering them a second time.
    asked: Mutex<VecDeque<String>>,
    /// The forms whose answers are still to come, by request id.
    answers: Mutex<HashMap<String, Arc<Answer>>>,
    working: Working,
}

/// Held by whatever imp should finish before it stops: a message being read, a turn waiting or running, a due schedule.
type Working = Arc<()>;

/// What a turn came to.
#[derive(Default)]
struct Done {
    text: String,
    files: Vec<File>,
    offer: Option<actions::Offer>,
    library: bool,
    confirm: Option<Value>,
}

/// How a form that asked something is answered: as Discord's reply to it, for the 15 minutes its token lasts.
pub struct Answer {
    pub application: Id,
    pub token: String,
    /// Only the asker sees it.
    pub private: bool,
    /// The question, shown above the answer since it was never a message.
    pub lead: String,
}

/// What someone wrote in a form about a message.
pub struct Filled<'a> {
    pub guild: Id,
    pub channel: Id,
    pub about: Id,
    pub user: &'a User,
    pub interaction: Id,
    pub text: &'a str,
    /// What the prompt says about how they asked.
    pub note: &'a str,
    pub request_id: String,
    /// The thread the turn runs in; that of the message's reply chain when None.
    pub thread: Option<String>,
    pub answer: Option<Answer>,
}

impl Filled<'_> {
    /// What they wrote, as the reply it would have been.
    fn message(&self, about: DiscordMessage) -> Result<DiscordMessage, String> {
        let mut message = about.clone();
        message.id = twilight_model::id::Id::new_checked(self.interaction).ok_or("bad interaction id")?;
        message.guild_id = twilight_model::id::Id::new_checked(self.guild);
        message.author = self.user.clone();
        message.content = self.text.to_owned();
        message.kind = MessageType::Reply;
        message.timestamp = Timestamp::from_secs(now() / 1000).map_err(|error| error.to_string())?;
        (message.edited_timestamp, message.member, message.poll, message.webhook_id) = (None, None, None, None);
        (message.attachments, message.embeds, message.components) = (Vec::new(), Vec::new(), Vec::new());
        (message.mentions, message.reactions, message.sticker_items, message.message_snapshots) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        message.reference = Some(MessageReference {
            channel_id: Some(about.channel_id),
            fail_if_not_exists: None,
            guild_id: message.guild_id,
            kind: MessageReferenceType::Default,
            message_id: Some(about.id),
        });
        message.referenced_message = Some(Box::new(about));
        Ok(message)
    }
}

#[derive(Clone)]
struct Handle {
    jobs: unbounded::Sender<(PendingTurn, Working)>,
    running: Arc<Mutex<Running>>,
}

/// The turn running in a channel, and the follow-ups steered into it. A follow-up
/// the turn ends without reading is answered as a turn of its own.
#[derive(Default)]
struct Running {
    control: Option<TurnControl>,
    /// Who the turn answers: only their messages steer it, and anyone else's gets a reply of its own.
    author: Option<String>,
    steers: Vec<PendingTurn>,
    /// A fresh-session retry still owes the same Discord reply.
    web_budget: Arc<web::Budget>,
}

struct Live {
    agent: Agent,
    events: AgentEvents,
}

pub fn fingerprint(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

impl Agents {
    pub fn new(
        app: Arc<App>,
        (runtime, store): (Nanocode, SessionStore),
        fallback: Option<(Nanocode, String)>,
        backup: Option<(Nanocode, String)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            app,
            runtime,
            fallback,
            backup,
            sessions: Mutex::new(HashMap::new()),
            intakes: Mutex::new(HashMap::new()),
            asked: Mutex::default(),
            answers: Mutex::default(),
            working: Working::default(),
            store,
        })
    }

    pub fn app(&self) -> &Arc<App> {
        &self.app
    }

    /// The session a reply chain's turns run in now.
    fn session_of(&self, channel: Id, thread: &str) -> String {
        session_id(channel, thread, self.app.config.model.id(), self.app.generation(channel, thread))
    }

    /// Takes a message addressed to imp. Each channel handles its messages one at a
    /// time in the order they arrived, so prompts are built in order and each chat
    /// message appears in exactly one of them.
    pub fn enqueue(self: &Arc<Self>, message: DiscordMessage) {
        let channel = message.channel_id.get();
        let mut intakes = self.intakes.lock().expect("intakes lock");
        let intake = intakes.entry(channel).or_insert_with(|| {
            let (intake, mut inbox) = unbounded::channel::<(DiscordMessage, Working)>();
            let agents = Arc::clone(self);
            nanocode_executor::spawn(async move {
                while let Some((message, _working)) = inbox.next().await {
                    agents.handle(message).await;
                }
            });
            intake
        });
        let _ = intake.send((message, Arc::clone(&self.working)));
    }

    async fn handle(self: &Arc<Self>, message: DiscordMessage) {
        let channel = message.channel_id.get();
        let request = message.id.get();
        let stored = self.app.cache().convert(&message);
        // First, so the answer knows what its message set off.
        let fired = self.on_message(&stored).await;
        // An answer would reach nobody, so it isn't paid for.
        if self.app.cache().muted(channel) {
            crate::log(json!({ "event": "message.muted", "channel": channel, "message": request }));
            let _ = self.app.rest.react(channel, request, "🔇").await;
            return;
        }
        {
            let mut asked = self.asked.lock().expect("asked lock");
            asked.push_back(stored.id.clone());
            if asked.len() > ASKED_KEPT {
                asked.pop_front();
            }
        }
        let (session, mut turn) = self.turn_for(&message, &stored, None).await;
        turn.prompt.push_str(&self.votes(&stored).await);
        turn.prompt.push_str(&fired);
        let handle = self.session(&session, channel);
        let control = {
            let mut running = handle.running.lock().expect("running lock");
            let control = running.control.clone().filter(|_| running.author.as_ref() == Some(&stored.author_id));
            if control.is_some() {
                running.steers.push(turn.clone());
            }
            control
        };
        // Past the day's limit a follow-up gets its own turn, which says so, rather than keeping this one going.
        if let Some(control) = control
            && !self.app.spent(&stored.guild_id).await
        {
            if control.steer_with_id(turn.request_id.clone(), input(&turn.prompt, &turn.images)).await.is_ok() {
                let _ = self.app.rest.react(channel, request, "👀").await;
                return;
            }
            handle.running.lock().expect("running lock").steers.retain(|steer| steer.request_id != turn.request_id);
        }

        self.keep_turn(&turn, now()).await;
        self.submit(channel, turn);
    }

    /// The turn that answers a message, and the session of the reply chain (or the thread given) it runs in.
    async fn turn_for(&self, message: &DiscordMessage, stored: &crate::db::Message, thread: Option<String>) -> (String, PendingTurn) {
        let channel = message.channel_id.get();
        let ancestors = match stored.reply_to.as_deref() {
            Some(parent) => self.app.db().ancestors(&stored.guild_id, parent).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let thread = thread.unwrap_or_else(|| thread_root(&stored.id, stored.reply_to.as_deref(), &ancestors));
        let session = self.session_of(channel, &thread);
        self.app.place(&session, channel, &thread);
        let (prompt, images) = self.prompt(message, stored, &session, &ancestors).await;
        (
            session,
            PendingTurn {
                channel_id: channel.to_string(),
                guild_id: stored.guild_id.clone(),
                images,
                prompt,
                request_id: stored.id.clone(),
                thread_id: thread,
            },
        )
    }

    /// Answers a message again, for someone who pressed Try again (menu.rs).
    pub async fn again(self: &Arc<Self>, guild: Id, channel: Id, message: Id, request_id: &str) -> Result<(), String> {
        let mut message = self.app.rest.message(channel, message).await.map_err(|error| error.to_string())?;
        // Discord leaves the server out of a message it is asked for.
        message.guild_id = twilight_model::id::Id::new_checked(guild);
        let stored = self.app.cache().convert(&message);
        let (_, turn) = self.turn_for(&message, &stored, None).await;
        let turn = PendingTurn { prompt: format!("{}{}\n{}", turn.prompt, self.votes(&stored).await, menu::AGAIN), request_id: request_id.to_owned(), ..turn };
        // Two quick clicks can both get this far; only the first starts it.
        if self.app.db().start_turn(&turn, now()).await? {
            self.submit(channel, turn);
        }
        Ok(())
    }

    /// Starts a turn from what someone wrote in a form (actions.rs), as if they had replied to the message it's about.
    pub async fn filled(self: &Arc<Self>, filled: Filled<'_>) -> Result<(), String> {
        let about = self.app.rest.message(filled.channel, filled.about).await.map_err(|error| error.to_string())?;
        let message = filled.message(about)?;
        let stored = self.app.cache().convert(&message);
        let (_, turn) = self.turn_for(&message, &stored, filled.thread).await;
        let turn = PendingTurn { prompt: format!("{}\n{}", turn.prompt, filled.note), request_id: filled.request_id, ..turn };
        if let Some(answer) = filled.answer {
            self.answers.lock().expect("answers lock").insert(turn.request_id.clone(), Arc::new(answer));
        }
        if self.app.db().start_turn(&turn, now()).await? {
            self.submit(filled.channel, turn);
        }
        Ok(())
    }

    fn answer(&self, request_id: &str) -> Option<Arc<Answer>> {
        self.answers.lock().expect("answers lock").get(request_id).cloned()
    }

    /// Returns once nothing is in progress.
    pub async fn finished(&self) {
        while Arc::strong_count(&self.working) > 1 {
            nanocode_executor::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Picks up a server's turns a restart cut short.
    pub async fn resume(self: &Arc<Self>, guild: &str) {
        let pending = match self.app.db().pending_turns(guild).await {
            Ok(pending) => pending,
            Err(error) => return crate::log(json!({ "event": "resume.failed", "error": error })),
        };
        for turn in pending {
            let Ok(channel) = turn.channel_id.parse::<Id>() else { continue };
            // What an answer to a form is posted with is gone.
            if menu::asked_in_form(&turn.request_id) {
                let _ = self.app.db().undelivered_turn(&turn, "cut short by a restart", now()).await;
                continue;
            }
            crate::log(json!({ "event": "turn.resumed", "request": turn.request_id }));
            self.submit(channel, turn);
        }
    }

    /// Keeps a turn as pending. One that can't be kept still runs, but a restart would lose it.
    async fn keep_turn(&self, turn: &PendingTurn, now: i64) {
        if let Err(error) = self.app.db().start_turn(turn, now).await {
            crate::log(json!({ "event": "turn.unsaved", "request": turn.request_id, "error": error }));
        }
    }

    fn submit(self: &Arc<Self>, channel: Id, turn: PendingTurn) {
        let session = self.session_of(channel, &turn.thread_id);
        self.app.place(&session, channel, &turn.thread_id);
        let mut sessions = self.sessions.lock().expect("sessions lock");
        let handle = sessions.entry(session.clone()).or_insert_with(|| self.start(&session, channel)).clone();
        if handle.jobs.send((turn, Arc::clone(&self.working))).is_err() {
            sessions.remove(&session);
        }
    }

    fn session(self: &Arc<Self>, session: &str, channel: Id) -> Handle {
        self.sessions.lock().expect("sessions lock").entry(session.to_owned()).or_insert_with(|| self.start(session, channel)).clone()
    }

    fn start(self: &Arc<Self>, session: &str, channel: Id) -> Handle {
        let (jobs, inbox) = unbounded::channel();
        let handle = Handle { jobs, running: Arc::new(Mutex::new(Running::default())) };
        let agents = Arc::clone(self);
        let running = Arc::clone(&handle.running);
        let session = session.to_owned();
        nanocode_executor::spawn(async move { agents.own(session, channel, inbox, running).await });
        handle
    }

    async fn own(self: Arc<Self>, session: String, channel: Id, mut inbox: unbounded::Receiver<(PendingTurn, Working)>, running: Arc<Mutex<Running>>) {
        let mut live: Option<Live> = None;

        loop {
            let next = nanocode_sync::select! {
                turn = inbox.next() => turn,
                () = nanocode_executor::sleep(self.app.config.idle) => None,
            };
            let (turn, _working) = match next {
                Some(turn) => turn,
                None => {
                    let mut sessions = self.sessions.lock().expect("sessions lock");
                    match inbox.next().now_or_never().flatten() {
                        Some(turn) => turn,
                        None => {
                            sessions.remove(&session);
                            break;
                        }
                    }
                }
            };

            if matches!(self.app.db().turn_status(&turn.guild_id, &turn.request_id).await, Ok(Some(TurnStatus::Delivered | TurnStatus::Undelivered))) {
                continue;
            }

            // A schedule's turn was checked when it came due (tick), and there is nobody to tell.
            let spent = schedule_of(&turn.request_id).is_none() && self.app.spent(&turn.guild_id).await;
            running.lock().expect("running lock").web_budget = Arc::default();
            // Discord itself shows that an answer to a form is on its way.
            let typing = (!menu::asked_in_form(&turn.request_id)).then(|| self.typing(channel));
            let (eyes, eyed) = self.eyes(channel, &turn.request_id);
            let model = &self.app.config.model;
            let main = (&self.runtime, self.app.config.provider(model), model.id());
            let mut outcome = if spent {
                crate::log(json!({ "event": "turn.spent", "request": turn.request_id }));
                let _ = self.app.db().unsee(&turn.guild_id, &session).await;
                Ok(Done { text: spent_reply(now()), ..Done::default() })
            } else {
                self.run(main, &session, &turn.request_id, &turn, &mut live, &running).await
            };
            // A failed turn leaves its durable operation unfinished, and nanocode then refuses every
            // later operation in that session, a retry of the same turn included. So a turn that
            // can't finish where it is reruns once in a fresh session: on the fallback model when
            // refused, on the same model through OpenRouter (or, without one, again on the main
            // model after the provider's wait) when the provider is overloaded.
            let why = match &outcome {
                Err(error) if refused(error) => Some(Fresh::Refused),
                Err(error) if error.starts_with(UNRESUMABLE) || error.contains(BLOCKED) => Some(Fresh::Unresumable),
                Err(error) if transient(error) => Some(Fresh::Overloaded),
                _ => None,
            };
            if let (Some(why), Err(error)) = (why, &outcome) {
                if let Some(open) = live.take() {
                    let _ = open.agent.shutdown().await;
                }
                if matches!(why, Fresh::Overloaded) {
                    crate::log(
                        json!({ "event": "turn.retry", "request": turn.request_id, "error": error, "backup": self.backup.as_ref().map(|(_, model)| model) }),
                    );
                    if self.backup.is_none() {
                        nanocode_executor::sleep(retry_after(error)).await;
                    }
                }
                outcome = self.fresh(channel, &turn, &running, why).await.map_err(|again| format!("{error}; then {again}"));
            }
            if let Some(typing) = typing {
                typing.abort();
            }
            eyes.abort();
            if eyed.load(std::sync::atomic::Ordering::SeqCst)
                && let Some(request) = menu::answers(&turn.request_id)
            {
                let _ = self.app.rest.unreact(channel, request, "👀").await;
            }
            let failed = outcome.as_ref().err().cloned();
            let Done { text, files, offer, library, confirm } = match outcome {
                Ok(done) => done,
                Err(error) => {
                    crate::log(json!({ "event": "turn.failed", "session": session, "channel": channel, "request": turn.request_id, "error": error }));
                    let _ = self.app.db().fail_turn(&turn.guild_id, &turn.request_id, &error).await;
                    if let Some(open) = live.take() {
                        let _ = open.agent.shutdown().await;
                    }
                    Done { text: failed_reply(&error).to_owned(), ..Done::default() }
                }
            };
            let guild = self.app.cache().guild_of(channel).map(|guild| guild.id);
            let imprint = if self.app.imprints.get().is_some()
                && menu::form(&turn.request_id).is_none()
                && let Some(request) = menu::answers(&turn.request_id)
                && let Some(guild) = guild
            {
                self.app.db().published_in(&request.to_string(), &guild.to_string()).await.ok().flatten()
            } else {
                None
            };
            let buttons = match (&failed, &offer, imprint) {
                _ if confirm.is_some() => Buttons::Row(actions::row(confirm.as_slice())),
                (_, _, Some(imprint)) => Buttons::Row(actions::open_row(&imprint, crate::imprints::launcher::enabled(&self.app))),
                (Some(_), _, None) => Buttons::Failed,
                (None, Some(offer), None) => Buttons::Row(actions::offer_row(offer)),
                (None, None, None) if library => Buttons::Library,
                (None, None, None) => Buttons::None,
            };
            let text = if matches!(&buttons, Buttons::Row(_)) && text.trim().is_empty() && files.is_empty() { "Done.".to_owned() } else { text };
            let posted = self.deliver(channel, &turn, &text, files, buttons).await;
            if failed.is_none() && !spent && posted.as_ref().is_ok_and(|posted| !posted.is_empty()) {
                menu::remove(&self.app, channel, menu::replaces(&turn.request_id)).await;
            }
            let refused = posted.err();
            if let Some(schedule) = schedule_of(&turn.request_id) {
                self.schedule_outcome(channel, &turn.guild_id, schedule, failed.or(refused).as_deref()).await;
            }
            self.restart_if_due(&turn).await;
        }

        if let Some(open) = live {
            let _ = open.agent.shutdown().await;
        }
        self.app.forget_workspace(&session);
    }

    /// Once the turn that switched the model has replied, Kubernetes starts imp again on the new one.
    /// The rest of what its message asked is left as a turn to resume there, in a session of the new model's.
    async fn restart_if_due(&self, turn: &PendingTurn) {
        let switched = self.app.restart.get().copied();
        if switched.is_none() || switched != menu::answers(&turn.request_id) {
            return;
        }
        if let Some(request_id) = menu::after_switch(&turn.request_id) {
            let next = PendingTurn { prompt: format!("{}\n{FRESH}\n{}", turn.prompt, menu::SWITCHED), request_id, ..turn.clone() };
            self.keep_turn(&next, now()).await;
        }
        nanocode_executor::sleep(Duration::from_secs(2)).await;
        std::process::exit(0);
    }

    /// Adds 👀 to the message a turn answers once it has run for EYES, so a long answer
    /// (a recap, a deep search) shows it's being worked on; the reaction comes off when it's done.
    fn eyes(&self, channel: Id, request: &str) -> (nanocode_executor::AbortHandle, Arc<std::sync::atomic::AtomicBool>) {
        let eyed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let app = Arc::clone(&self.app);
        let flag = Arc::clone(&eyed);
        let request = menu::answers(request).filter(|_| !menu::asked_in_form(request));
        let handle = nanocode_executor::spawn(async move {
            let Some(request) = request else { return };
            nanocode_executor::sleep(EYES).await;
            if app.rest.react(channel, request, "👀").await.is_ok() {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        (handle.abort_handle(), eyed)
    }

    /// Answers a turn in a fresh session after its own can't go on: the chain moves to a new
    /// generation, so later turns start fresh too. A refused turn runs on the fallback model when
    /// one is set, an overloaded one on the same model through OpenRouter, and a session that won't
    /// resume runs again on the main one.
    async fn fresh(self: &Arc<Self>, channel: Id, turn: &PendingTurn, running: &Mutex<Running>, why: Fresh) -> Result<Done, String> {
        let generation = self.app.next_generation(&turn.guild_id, channel, &turn.thread_id).await;
        let config = &self.app.config;
        let (runtime, provider, model) = match (&why, &self.fallback, &self.backup) {
            (Fresh::Refused, Some((runtime, model)), _) => {
                (runtime, config.fallback_model.as_ref().map_or(OPENROUTER, |model| config.provider(model)), model.as_str())
            }
            (Fresh::Refused, None, _) => return Err(format!("{REFUSAL} and no fallback model is set")),
            (Fresh::Overloaded, _, Some((runtime, model))) => (runtime, OPENROUTER, model.as_str()),
            _ => (&self.runtime, config.provider(&config.model), config.model.id()),
        };
        let refusal = matches!(why, Fresh::Refused);
        let session = session_id(channel, &turn.thread_id, model, generation);
        crate::log(json!({ "event": "turn.fresh", "request": turn.request_id, "session": session, "refusal": refusal, "model": model }));
        self.app.place(&session, channel, &turn.thread_id);
        let retry = PendingTurn { prompt: format!("{}\n{FRESH}", turn.prompt), ..turn.clone() };
        let mut live = None;
        let outcome = self.run((runtime, provider, model), &session, &format!("{}.g{generation}", turn.request_id), &retry, &mut live, running).await;
        if let Some(open) = live {
            let _ = open.agent.shutdown().await;
        }
        self.app.forget_workspace(&session);
        outcome
    }

    /// Runs one attempt at a turn, on a runtime with its provider and model. `key` is the attempt's
    /// durable request id: nanocode keys a request by it across the store, so a retry or a fresh
    /// session needs its own.
    async fn run(
        self: &Arc<Self>,
        (runtime, provider, model): (&Nanocode, &'static str, &str),
        session: &str,
        key: &str,
        turn: &PendingTurn,
        live: &mut Option<Live>,
        running: &Mutex<Running>,
    ) -> Result<Done, String> {
        self.app.db().save_session(session, turn).await?;
        let form = menu::form(&turn.request_id);
        let request: Id = menu::answers(&turn.request_id).unwrap_or_default();
        let channel: Id = turn.channel_id.parse().unwrap_or_default();
        let guild: Id = turn.guild_id.parse().unwrap_or_default();
        if live.is_none() {
            *live = Some(self.open(runtime, session).await?);
        }
        let Live { agent, events } = live.as_mut().expect("opened");
        while events.try_recv().is_some() {}

        let web_budget = Arc::clone(&running.lock().expect("running lock").web_budget);
        let spend = Spend::new(self.app.db(), turn);
        let state =
            self.app.begin(session, (guild, channel), request, form.map(|(_, asker)| asker), web_budget, spend.clone()).map_err(|error| error.to_string())?;
        let mut seen = Seen { spend: &spend, key, provider, model, compacting: None, cost: None, steered: Vec::new(), tools: Vec::new() };
        let author = match form {
            Some((_, asker)) => Some(asker.to_string()),
            None => self.app.db().author(&turn.guild_id, &request.to_string()).await.ok().flatten().map(|author| author.author_id),
        };
        let outcome = async {
            let prompt = input(&turn.prompt, &turn.images);
            let started = agent.prompt(PromptRequest::new(prompt).request_id(key)).await.map_err(|error| error.to_string())?;
            {
                let mut running = running.lock().expect("running lock");
                running.author = author;
                running.control = Some(started.control());
            }

            let mut result = std::pin::pin!(started.result());
            let result = loop {
                nanocode_sync::select! {
                    Some(event) = events.recv() => seen.observe(&event).await,
                    result = &mut result => break result,
                }
            };
            while let Some(event) = events.try_recv() {
                seen.observe(&event).await;
            }
            let result = result.map_err(|error| error.to_string())?;
            crate::log(
                json!({ "event": "turn.completed", "session": session, "channel": channel, "request": request, "cost": seen.cost, "tools": seen.tools }),
            );
            Ok::<_, String>(result.final_message().to_owned())
        }
        .await;
        if !seen.tools.is_empty()
            && let Err(error) = self.app.db().note_tools(&turn.guild_id, &turn.request_id, &seen.tools.join(",")).await
        {
            crate::log(json!({ "event": "turn.tools_unsaved", "request": turn.request_id, "error": error }));
        }

        let steers = {
            let mut running = running.lock().expect("running lock");
            running.control = None;
            std::mem::take(&mut running.steers)
        };
        for steer in steers {
            if seen.steered.contains(&steer.request_id) {
                let _ = self.app.db().finish_turn(&steer, TurnStatus::Steered, now()).await;
            } else {
                crate::log(json!({ "event": "steer.unread", "request": steer.request_id }));
                let _ = self.app.db().start_turn(&steer, now()).await;
                self.submit(channel, steer);
            }
        }
        self.app.end(session);
        // Nobody else could see what a private answer's buttons did, and a schedule's own turn has nobody asking.
        let offered = request != 0 && !matches!(form, Some((menu::Form::AskPrivately, _)));
        let offer = if offered { actions::offer(&state.made.lock().expect("made lock")) } else { None };
        let library = offered && *state.library.lock().expect("library lock");
        let confirm = state.confirm.lock().expect("confirm lock").take();
        Ok(Done { text: outcome?, files: state.take_files(), offer, library, confirm })
    }

    async fn open(&self, runtime: &Nanocode, session: &str) -> Result<Live, String> {
        let saved = self.store.record(session).await.map_err(|error| error.to_string())?;
        let (agent, events) = match saved {
            Some(_) => runtime.open_session(session).await.map_err(|error| format!("{UNRESUMABLE}{error}"))?,
            None => runtime.spawn().session_id(session).build().await.map_err(|error| error.to_string())?,
        };
        agent.set_auto_compact_token_limit(Some(self.app.config.compact_at)).await.map_err(|error| error.to_string())?;
        Ok(Live { agent, events })
    }

    fn typing(&self, channel: Id) -> nanocode_executor::AbortHandle {
        let app = Arc::clone(&self.app);
        nanocode_executor::spawn(async move {
            loop {
                let _ = app.rest.typing(channel).await;
                nanocode_executor::sleep(TYPING).await;
            }
        })
        .abort_handle()
    }
}

/// Follows an attempt's events: records each model call as it is paid for, and notes the steers and tools.
struct Seen<'a> {
    spend: &'a Spend,
    /// The attempt's durable request id.
    key: &'a str,
    provider: &'static str,
    model: &'a str,
    /// Set while the session is being summed up: whether a model call was reported for it.
    compacting: Option<bool>,
    cost: Option<f64>,
    steered: Vec<String>,
    tools: Vec<String>,
}

impl Seen<'_> {
    async fn observe(&mut self, event: &nanocode::agent::events::AgentEvent) {
        use nanocode::agent::events::AgentEventKind as Event;
        let payload = || serde_json::from_str::<Value>(event.payload.get()).unwrap_or_default();
        match event.kind {
            Event::RunSteered => self.steered.extend(payload()["message_id"].as_str().map(str::to_owned)),
            Event::ToolCall => self.tools.extend(payload()["tool"].as_str().map(str::to_owned)),
            Event::ModelCallCompleted => {
                let call = payload();
                let kind = match &mut self.compacting {
                    Some(called) => {
                        *called = true;
                        Kind::Compaction
                    }
                    None => Kind::Reply,
                };
                self.record(kind, &format!("{}/{}", call["call_index"], call["attempt"]), &call).await;
            }
            Event::ModelCompactionStarted => self.compacting = Some(false),
            Event::ModelCompactionFailed => self.compacting = None,
            // Most backends don't report the summing up as a model call, and Anthropic's not even its tokens.
            Event::ModelCompactionCompleted => {
                if self.compacting.take() != Some(true) {
                    let done = payload();
                    self.record(Kind::Compaction, &format!("compact{}", done["after_model_call_index"]), &done).await;
                }
            }
            Event::RunCompleted | Event::RunFailed => {
                let run = payload();
                self.cost = run["cost_usd"].as_f64();
                if let Some(total) = self.cost.filter(|_| run["cost_status"] == "reported_by_provider") {
                    self.spend.settle(self.key, (self.provider, self.model), total).await;
                }
            }
            _ => {}
        }
    }

    /// A resumed session can report a call again, so its tokens are part of its name: the same answer
    /// is recorded once, and one that was asked for and paid for again counts again.
    async fn record(&self, kind: Kind, name: &str, call: &Value) {
        let usage = Usage::event(&call["usage"]);
        let id = format!("{}/{name}/{}-{}", self.key, usage.input, usage.output);
        let model = call["model"].as_str().unwrap_or(self.model);
        let cost = Cost::of(crate::llm::charged(call), model, usage);
        self.spend.record(Call { id: Some(&id), kind, provider: self.provider, model, usage, cost }).await;
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}
