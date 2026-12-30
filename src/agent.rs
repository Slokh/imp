use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use nanocode::{
    Agent, AgentEvents, Claude, ClaudeHarness, Nanocode, PromptRequest, Tools, TurnControl,
    agent::input::{Prompt, UserInput},
    claude::RefusalFallbackScope,
    durability::SessionStore,
    tool_contract::ToolsBuildError,
    tools::code_mode::CellGuard,
};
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
    config::Model,
    db::{PendingTurn, TurnStatus},
    discord::{Id, components, rest::File},
    llm::Usage,
    menu,
    spend::{Call, Cost, DAY, Kind, OPENROUTER, Spend},
    text, tools, web,
};

const INSTRUCTIONS: &str = include_str!("instructions.md");
/// The instructions with what this deployment runs on, set once when the runtime starts.
static FULL_INSTRUCTIONS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn instructions() -> &'static str {
    FULL_INSTRUCTIONS.get().map_or(INSTRUCTIONS, String::as_str)
}

/// What you run on, so questions about your models and costs get real answers.
pub fn about(config: &crate::config::Config, image_model: Option<&str>) -> String {
    let images = match image_model {
        Some(model) => format!("`generate_image` uses `{model}`, and its result gives what the image cost when that is known"),
        None => "image generation is off".to_owned(),
    };
    format!(
        "# What you run on\n\nYour replies come from `{}`, and so do `web_search`, `read_page` and `discord_ask` (each with your provider's own search and page fetch); {images}. \
         When someone asks which models you use or what you cost, say these names; for prices, look up each model's current price with `web_search` rather than recalling it.",
        config.model.id(),
    )
}
const IMAGE_BYTES: u64 = 5 << 20;
/// Images shown to the model with one message, its own first.
const SHOWN_IMAGES: usize = 8;
/// How many recent asks `Agents::asked` remembers.
const ASKED_KEPT: usize = 500;
const ATTACHMENT_BYTES: u64 = 25 << 20;
const TYPING: Duration = Duration::from_secs(8);
const EMOJIS: usize = 60;
/// How long a server's roster is reused before it is built again, and how far back its activity counts.
const ROSTER_MS: i64 = 10 * 60_000;
const ROSTER_ACTIVE_MS: i64 = 30 * 24 * 3_600_000;
/// How often due schedules are looked for.
const TICK: Duration = Duration::from_secs(30);
const FAILED: &str = "Something went wrong on my side, so I could not finish that. Try again in a moment.";
const NO_CREDITS: &str = "I'm out of model credits, so I can't answer until they're topped up. Try again after that.";
const REFUSED: &str = "The model I run on refused that one, so I couldn't answer it. Rewording sometimes gets past it.";
const REFUSAL: &str = "the model refused";
/// Starts the error of a saved session that no longer opens.
const UNRESUMABLE: &str = "session would not resume: ";
/// nanocode's refusal to start a turn while an earlier one in the session is unfinished.
const BLOCKED: &str = "is blocked by unfinished operation";

/// nanocode's Claude backend for a model it doesn't name yet, by its Anthropic id.
struct ClaudeById;

impl nanocode::BackendKind for ClaudeById {
    type Model = &'static str;

    fn backend_id() -> nanocode::BackendId {
        <Claude as nanocode::BackendKind>::backend_id()
    }

    fn model_id(model: &Self::Model) -> &str {
        model
    }
}

const CLAUDE_ID_MAX_TOKENS: u32 = 64_000;

/// Why a turn moves to a fresh session (see Agents::fresh).
enum Fresh {
    Refused,
    Unresumable,
    Overloaded,
}
/// Added to a turn retried in a fresh session, whose earlier context is gone.
const FRESH: &str = "(This conversation moved to a fresh session, so earlier turns aren't shown. Read the chain with discord_read if you need them.)";
const RETRY_AFTER: Duration = Duration::from_secs(20);
const BUSY: &str = "Too many requests are going through me at once right now. Try again in a couple of minutes.";

/// How long to wait before retrying a transient failure: the provider's Retry-After when it
/// gives one (OpenRouter's in-flight limit asks for minutes), within reason, else RETRY_AFTER.
pub fn retry_after(error: &str) -> Duration {
    // The header comes last; "Retry-After" also appears earlier in OpenRouter's hint text.
    let seconds = error.rsplit("Retry-After").next().filter(|_| error.contains("Retry-After")).and_then(|rest| {
        let digits: String = rest.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
        digits.parse::<u64>().ok()
    });
    seconds.map_or(RETRY_AFTER, |seconds| Duration::from_secs(seconds.clamp(5, 180)))
}
/// Answers someone in a server that spent its limit for today (UTC), without the model.
fn spent_reply(now: i64) -> String {
    format!("I've reached my spending limit for today. I'll be back <t:{}:R>.", (now - now % DAY + DAY) / 1000)
}

/// How long a turn runs before its message gets 👀.
const EYES: Duration = Duration::from_secs(20);
/// Failures in a row that end a schedule.
const SCHEDULE_FAILURES: i64 = 3;

/// The schedule a scheduled turn's request id (s<schedule>.<due>.<people>) belongs to.
fn schedule_of(request: &str) -> Option<&str> {
    request.strip_prefix('s')?.split('.').next().filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

/// How soon a message trigger may fire again when it sets no every_minutes.
const TRIGGER_COOLDOWN: i64 = 60 * 60_000;

/// A failure that clears up on its own: credits held by requests still in flight, rate limits, overload.
fn transient(error: &str) -> bool {
    [
        "in-flight requests",
        "HTTP 429",
        "HTTP 500",
        "HTTP 502",
        "HTTP 503",
        "HTTP 504",
        "HTTP 529",
        "overloaded",
        "returned 429",
        "returned 500",
        "returned 503",
        "high demand",
    ]
    .iter()
    .any(|sign| error.contains(sign))
}

/// The model declined the request (Claude's stop_reason=refusal), which a retry in the same session won't change.
fn refused(error: &str) -> bool {
    error.contains("refusal") || error.contains(REFUSAL)
}

/// What people see when a turn fails: out of credits is said plainly, since retrying won't help.
fn failed_reply(error: &str) -> &'static str {
    if refused(error) {
        REFUSED
    } else if error.contains("in-flight requests") {
        BUSY
    } else if error.contains("HTTP 402") || error.contains("billing_error") {
        NO_CREDITS
    } else {
        FAILED
    }
}

pub struct Agents {
    app: Arc<App>,
    runtime: Nanocode,
    /// Where a refused turn is retried, with its model id (see fallback).
    fallback: Option<(Nanocode, String)>,
    /// The same model through OpenRouter, where a turn goes when its provider stays overloaded (see backup).
    backup: Option<(Nanocode, String)>,
    store: SessionStore,
    sessions: Mutex<HashMap<String, Handle>>,
    intakes: Mutex<HashMap<Id, unbounded::Sender<DiscordMessage>>>,
    /// Recent messages addressed to imp. Each gets its own turn, so a later turn's catch-up
    /// on the channel leaves them out rather than answering them a second time.
    asked: Mutex<VecDeque<String>>,
    /// The forms whose answers are still to come, by request id.
    answers: Mutex<HashMap<String, Arc<Answer>>>,
}

/// SUPPRESS_EMBEDS, as rest.rs sets on what it posts.
const NO_EMBEDS: u64 = 1 << 2;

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
    jobs: unbounded::Sender<PendingTurn>,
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

const IN_FLIGHT: usize = 128;
/// How long a cell runs before it yields. A web search takes up to a minute, so a
/// shorter yield makes the model spend whole calls on `wait` with nothing to read.
const CELL_YIELD: Duration = Duration::from_secs(90);
const CELL_GUARD: CellGuard = CellGuard { calls_per_tool: 2_000, refused_before_stop: 50, failing_streak: 10, failing_stall: Duration::from_secs(600) };
pub async fn runtime(app: &Arc<App>) -> Result<(Nanocode, SessionStore), String> {
    let store = crate::postgres::sessions(&app.config.database_url).await?;
    let runtime = build(app, &store, &app.config.model).await?;
    Ok((runtime, store))
}

/// The main model through OpenRouter, for a turn whose own provider stays overloaded after a
/// retry (Google's 503 "high demand"): OpenRouter reaches the model on other capacity. None when
/// the main model already runs there, there's no OpenRouter key, or OpenRouter doesn't list it.
pub async fn backup(app: &Arc<App>, store: &SessionStore) -> Result<Option<(Nanocode, String)>, String> {
    if app.config.openrouter_key.is_none() {
        return Ok(None);
    }
    let id = match &app.config.model {
        Model::Claude(model) => format!("anthropic/{}", crate::llm::dotted(model.as_str())),
        Model::ClaudeId(model) => format!("anthropic/{}", crate::llm::dotted(model)),
        Model::Gemini(model) => format!("google/{model}"),
        Model::OpenAi(model) => format!("openai/{model}"),
        Model::OpenRouter(_) => return Ok(None),
    };
    let model = Model::OpenRouter(id.clone());
    if !crate::llm::openrouter_models().await.is_ok_and(|listed| crate::llm::unusable(&model, &listed).is_none()) {
        crate::log(json!({ "event": "backup.unlisted", "model": id }));
        return Ok(None);
    }
    let runtime = build(app, store, &model).await?;
    Ok(Some((runtime, id)))
}

/// The runtime a turn moves to when the main model refuses it: another model family, so the
/// same request isn't refused again for the same reason. None when IMP_FALLBACK_MODEL is unset.
pub async fn fallback(app: &Arc<App>, store: &SessionStore) -> Result<Option<(Nanocode, String)>, String> {
    let Some(model) = app.config.fallback_model.clone() else { return Ok(None) };
    let runtime = build(app, store, &model).await?;
    Ok(Some((runtime, model.id().to_owned())))
}

async fn build(app: &Arc<App>, store: &SessionStore, model: &Model) -> Result<Nanocode, String> {
    let factory_app = Arc::clone(app);
    let mut builder = Nanocode::builder()
        .workspace(std::env::temp_dir())
        .without_cua()
        .without_runners()
        .durability(store.clone())
        .instructions({
            let image_model = app.images.as_ref().map(|images| images.model().to_owned());
            let full = format!("{}\n{}\n", INSTRUCTIONS, about(&app.config, image_model.as_deref()));
            FULL_INSTRUCTIONS.get_or_init(|| full).as_str()
        })
        .tools_factory(move |handle| session_tools(&factory_app, handle.session_id()));
    if let Some(key) = &app.config.anthropic_key {
        let client = nanocode::ClaudeClient::with_api_key(app.config.endpoint.clone(), key.clone());
        // A Claude model passed by id gets an explicit output budget, as nanocode has no default for it.
        let max_tokens = matches!(model, Model::ClaudeId(_)).then_some(CLAUDE_ID_MAX_TOKENS);
        builder = builder.claude(ClaudeHarness::new(client).configure_for(move |_, builder| {
            let builder = builder.cache_five_minutes().refusal_fallback_scope(RefusalFallbackScope::Off).steer_preempts_model(true);
            Ok(match max_tokens {
                Some(max_tokens) => builder.max_tokens(max_tokens),
                None => builder,
            })
        }));
    }
    let thinking = app.config.thinking;
    match model {
        Model::Claude(model) => builder.for_backend::<Claude>().model(*model).thinking(thinking).build_async().await,
        // Built once per runtime at start, so leaking the id for nanocode's 'static model type is bounded.
        Model::ClaudeId(model) => builder.for_backend::<ClaudeById>().model(&*Box::leak(model.clone().into_boxed_str())).thinking(thinking).build_async().await,
        Model::Gemini(model) => {
            use nanocode::antigravity::{AntigravityHarness, Auth, Endpoint, GoogleBuilder, Route};
            let key = app.config.gemini_key.clone().ok_or("GEMINI_API_KEY is required for a Gemini model")?;
            let harness = AntigravityHarness::new()
                .endpoint(Endpoint {
                    base_url: "https://generativelanguage.googleapis.com".to_owned(),
                    auth: Auth::ApiKey(key),
                    user_agent: "imp".to_owned(),
                    route: Route::GeminiApi,
                    notice: None,
                })
                .sender(Arc::new(GeminiSender(nanocode_http::Client::builder().build().map_err(|error| error.to_string())?)));
            builder.google(harness).harness_model(AntigravityHarness::selection(model.clone())).thinking(thinking).build_async().await
        }
        Model::OpenAi(model) => {
            let key = app.config.openai_key.clone().ok_or("OPENAI_API_KEY is required for a GPT model")?;
            let model = nanocode::Model::Custom(nanocode::CustomModel::new(model));
            let client = nanocode::OpenAi::builder(nanocode::oai::OpenAiAuth::api_key(key)).model(model).build().map_err(|error| error.to_string())?;
            builder.openai(nanocode::CodexHarness::new(client)).for_backend::<nanocode::Codex>().model(model).thinking(thinking).build_async().await
        }
        Model::OpenRouter(model) => {
            let key = app.config.openrouter_key.clone().ok_or("OPENROUTER_API_KEY is required for an OpenRouter model")?;
            let model = nanocode::Model::Custom(nanocode::CustomModel::new(model));
            let client = nanocode::OpenAi::builder(nanocode::oai::OpenAiAuth::api_key(key))
                .chat_gateway(nanocode::oai::transport::ChatGateway::openrouter())
                .model(model)
                .build()
                .map_err(|error| error.to_string())?;
            builder.openai(nanocode::CodexHarness::new(client)).for_backend::<nanocode::Codex>().model(model).thinking(thinking).build_async().await
        }
    }
    .map_err(|error| error.to_string())
}

/// Sends Gemini's requests, logging any that fail with the endpoint and Google's answer, so an
/// error such as a 403 says which call it was.
struct GeminiSender(nanocode_http::Client);

impl nanocode_http::layer::Sender for GeminiSender {
    fn send(
        &self,
        request: nanocode_http::layer::Request,
    ) -> nanocode_http::layer::BoxFuture<'_, Result<nanocode_http::layer::Response, nanocode_http::layer::Error>> {
        Box::pin(async move {
            let url = request.url.split('?').next().unwrap_or_default().to_owned();
            let mut response = nanocode_http::ClientSender::new(&self.0).send(request).await?;
            if response.status.is_success() {
                return Ok(response);
            }
            // Read Google's answer for the log, then hand nanocode the same bytes.
            let mut answer = Vec::new();
            while let Some(chunk) = nanocode_sync::StreamExt::next(&mut response.body).await {
                answer.extend(chunk?);
            }
            crate::log(json!({
                "event": "gemini.http_failed",
                "url": url,
                "status": response.status.as_u16(),
                "answer": String::from_utf8_lossy(&answer).chars().take(2000).collect::<String>(),
            }));
            let body: nanocode_http::layer::Body = Box::pin(nanocode_sync::stream::iter(vec![Ok(answer)]));
            Ok(nanocode_http::layer::Response::new(response.status, response.headers, body))
        })
    }
}

fn session_tools(app: &Arc<App>, session: &str) -> Result<Tools, ToolsBuildError> {
    let (root, workspace) = app.workspace(session).map_err(|error| ToolsBuildError::HostInitialization(error.to_string()))?;
    let mut builder = nanocode::claude::host_tools(root, Arc::new(workspace.clone()), Arc::new(workspace))?
        .into_builder()
        .nested_call_limit(IN_FLIGHT)
        .cell_yield(CELL_YIELD)
        .cell_guard(CELL_GUARD);
    for tool in web::Web::tools(app) {
        builder = builder.tool(tool);
    }
    for tool in tools::all(app) {
        builder = builder.tool(tool);
    }
    builder.build()
}

/// A reply chain's session id: a top-level message starts a session, and every reply under it,
/// however deep, continues it. The instructions are part of the id, and so is an OpenAI or
/// OpenRouter model, because a saved session only resumes on the backend that wrote it. The Codex
/// backend that runs those models only takes UUIDv7 ids, so there the same name is hashed into one.
/// A new generation (after a refusal or a session that won't resume) starts a fresh session.
pub fn session_id(channel: Id, thread: &str, model: &str, generation: u32) -> String {
    let base = match generation {
        0 => instructions().to_owned(),
        generation => format!("{}\n#{generation}", instructions()),
    };
    if !matches!(Model::parse(model), Ok(Model::OpenAi(_) | Model::OpenRouter(_))) {
        return format!("imp-{channel}-{thread}-{:08x}", fingerprint(&base));
    }
    let name = format!("imp-{channel}-{thread}-{:08x}", fingerprint(&format!("{base}\n{model}")));
    let hash = name
        .bytes()
        .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128, |hash, byte| (hash ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b));
    let bits = (hash & !(0xf_u128 << 76) & !(0x3_u128 << 62)) | (0x7_u128 << 76) | (0x2_u128 << 62);
    let hex = format!("{bits:032x}");
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The message a reply chain starts from: the oldest archived ancestor, or the
/// message it replies to when that one isn't archived.
pub fn thread_root(message: &str, reply_to: Option<&str>, ancestors: &[crate::db::Message]) -> String {
    match (reply_to, ancestors.last()) {
        (None, _) => message.to_owned(),
        (Some(parent), None) => parent.to_owned(),
        (Some(_), Some(oldest)) => oldest.reply_to.clone().unwrap_or_else(|| oldest.id.clone()),
    }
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
            let (intake, mut inbox) = unbounded::channel::<DiscordMessage>();
            let agents = Arc::clone(self);
            nanocode_executor::spawn(async move {
                while let Some(message) = inbox.next().await {
                    agents.handle(message).await;
                }
            });
            intake
        });
        let _ = intake.send(message);
    }

    async fn handle(self: &Arc<Self>, message: DiscordMessage) {
        let channel = message.channel_id.get();
        let request = message.id.get();
        let stored = self.app.cache().convert(&message);
        {
            let mut asked = self.asked.lock().expect("asked lock");
            asked.push_back(stored.id.clone());
            if asked.len() > ASKED_KEPT {
                asked.pop_front();
            }
        }
        let (session, mut turn) = self.turn_for(&message, &stored, None).await;
        turn.prompt.push_str(&self.votes(&stored).await);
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

        if let Err(error) = self.app.db().start_turn(&turn, now()).await {
            crate::log(json!({ "event": "turn.unsaved", "request": turn.request_id, "error": error }));
        }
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

    fn submit(self: &Arc<Self>, channel: Id, turn: PendingTurn) {
        let session = self.session_of(channel, &turn.thread_id);
        self.app.place(&session, channel, &turn.thread_id);
        let mut sessions = self.sessions.lock().expect("sessions lock");
        let handle = sessions.entry(session.clone()).or_insert_with(|| self.start(&session, channel)).clone();
        if handle.jobs.send(turn).is_err() {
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

    async fn own(self: Arc<Self>, session: String, channel: Id, mut inbox: unbounded::Receiver<PendingTurn>, running: Arc<Mutex<Running>>) {
        let mut live: Option<Live> = None;

        loop {
            let next = nanocode_sync::select! {
                turn = inbox.next() => turn,
                () = nanocode_executor::sleep(self.app.config.idle) => None,
            };
            let turn = match next {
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
            if let Err(error) = self.app.db().start_turn(&next, now()).await {
                crate::log(json!({ "event": "turn.unsaved", "request": next.request_id, "error": error }));
            }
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

    /// Counts a schedule's run, which also fails when Discord refuses its post: a success clears its
    /// failures; the third failure in a row ends it and tells whoever set it, so a broken schedule
    /// doesn't fail quietly forever.
    async fn schedule_outcome(&self, channel: Id, guild: &str, schedule: &str, error: Option<&str>) {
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

    /// Posts one message of a turn's reply: body is its content, or its components. The first is a
    /// reply to the message it answers, or for a scheduled turn a new message that may ping only the
    /// person who scheduled it and the people it names.
    async fn post(&self, channel: Id, request_id: &str, body: Value, post: &Post<'_>, files: &[File], nonce: &str) -> Result<Option<Id>, String> {
        if let Some(answer) = self.answer(request_id) {
            let mut payload = json!({ "allowed_mentions": { "parse": [] } });
            for (field, value) in body.as_object().into_iter().flatten() {
                payload[field] = value.clone();
            }
            // Only the first answers the form itself, which already says who sees it.
            let private = if answer.private && !post.first { actions::PRIVATE } else { 0 };
            payload["flags"] = (payload["flags"].as_u64().unwrap_or(0) | NO_EMBEDS | private).into();
            let sent =
                self.app.rest.answer_deferred(answer.application, &answer.token, post.first, &payload, files).await.map_err(|error| error.to_string())?;
            return Ok(sent["id"].as_str().and_then(|id| id.parse().ok()));
        }
        let answers = menu::answers(request_id).filter(|_| post.first);
        let users = if post.first { scheduled_mentions(request_id) } else { Vec::new() };
        // Discord posts one message per nonce for a few minutes, so a reply sent again after a restart doesn't appear twice.
        let mut payload = json!({
            "allowed_mentions": { "parse": [], "replied_user": answers.is_some(), "users": users },
            "enforce_nonce": true,
            "nonce": nonce,
        });
        if let Some(message) = answers {
            payload["message_reference"] = json!({ "fail_if_not_exists": false, "message_id": message.to_string() });
        }
        for (field, value) in body.as_object().into_iter().flatten() {
            payload[field] = value.clone();
        }
        let sent = self.app.rest.send(channel, &payload, files).await.map_err(|error| error.to_string())?;
        Ok(sent["id"].as_str().and_then(|id| id.parse().ok()))
    }

    /// Archives each later message of a reply as a reply to the one before it. Discord shows only the first as a
    /// reply, so without this, answering a later one would start a conversation that knows nothing of this one.
    async fn link_parts(&self, channel: Id, posted: &[Id]) {
        for pair in posted.windows(2) {
            let Ok(message) = self.app.rest.message(channel, pair[1]).await else { continue };
            let mut stored = self.app.cache().convert(&message);
            stored.reply_to = Some(pair[0].to_string());
            let _ = self.app.db().save_message(&stored).await;
        }
    }

    /// Posts a turn's reply and keeps whether all of it reached Discord; the error is Discord's refusal.
    async fn deliver(&self, channel: Id, turn: &PendingTurn, text: &str, mut files: Vec<File>, buttons: Buttons) -> Result<Vec<Id>, String> {
        let request = turn.request_id.as_str();
        let form = self.answer(request).is_some();
        let mut text = if matches!(buttons, Buttons::Library) {
            files.clear();
            String::new()
        } else {
            fix_links(&self.app, &turn.guild_id, &crate::math::plain(&text::strip_prompt_tags(text))).await
        };
        if let Some(answer) = self.answer(request) {
            // The form waits for something, even when there is nothing to add.
            let said = if text.trim().is_empty() && files.is_empty() { "Done." } else { text.trim() };
            text = format!("{}\n{said}", answer.lead);
        }
        components::name_images(&mut files);
        let parts = if matches!(buttons, Buttons::Library) { vec![String::new()] } else { components::parts(&text) };
        let posted = post_parts(&parts, &files, &nonce(request), &Reply { agents: self, channel, request, buttons }).await;
        self.answers.lock().expect("answers lock").remove(request);
        // A form's answer may be private, so it stays out of the archive.
        if let (Ok(posted), false) = (&posted, form) {
            self.link_parts(channel, posted).await;
        }
        let db = self.app.db();
        let saved = match &posted {
            Ok(_) => db.finish_turn(turn, TurnStatus::Delivered, now()).await,
            Err(error) => db.undelivered_turn(turn, error, now()).await,
        };
        if let Err(error) = saved {
            crate::log(json!({ "event": "turn.unsaved", "request": request, "error": error }));
        }
        posted
    }

    /// Runs due schedules every TICK for as long as imp runs.
    pub fn run_schedules(self: &Arc<Self>) {
        let agents = Arc::clone(self);
        nanocode_executor::spawn(async move {
            loop {
                nanocode_executor::sleep(TICK).await;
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
    /// posting as written or running a turn that sees the message. One that only reacts does so every time.
    pub async fn on_message(self: &Arc<Self>, message: &crate::db::Message) {
        if message.bot {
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
                if schedule.due_at > now && on.matches(message) {
                    self.react_to(channel, &schedule, message, &on.react, now).await;
                }
                continue;
            }
            if !on.matches(message) || schedule.due_at <= now || (!schedule.post && self.app.spent(&message.guild_id).await) {
                continue;
            }
            let cooldown = schedule.every_ms.unwrap_or(TRIGGER_COOLDOWN);
            match self.app.db().fire_trigger(&schedule.guild_id, &schedule.id, cooldown, now).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    crate::log(json!({ "event": "trigger.unclaimed", "schedule": schedule.id, "error": error }));
                    continue;
                }
            }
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
                let schedule = crate::db::Schedule { due_at: now, ..schedule.clone() };
                self.run_schedule(channel, &schedule, None, Some(seen), now).await;
            }
        }
    }

    /// What a turn is told when its channel collects votes and the message has no file or link to match:
    /// asking imp for an entry in words puts it up too, and only the model can tell that from chat.
    async fn votes(&self, message: &crate::db::Message) -> String {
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
                    if let Err(error) = self.app.db().watched(&schedule.guild_id, &schedule.id, &checked.keep).await {
                        crate::log(json!({ "event": "watch.unsaved", "schedule": schedule.id, "error": error }));
                    }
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
                    if let Err(error) = self.app.db().watched(&schedule.guild_id, &schedule.id, &kept).await {
                        crate::log(json!({ "event": "watch.unsaved", "schedule": schedule.id, "error": error }));
                    }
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
        if let Err(error) = self.app.db().start_turn(&turn, now).await {
            crate::log(json!({ "event": "turn.unsaved", "request": turn.request_id, "error": error }));
        }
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

    /// A session's first prompt carries the channel's recent messages (yours from other
    /// conversations included) and the reply chain above the message. Later prompts
    /// carry the chain messages the session has not seen and others' channel messages since.
    /// The custom emojis imp can use: its own, then the server's, most used in the
    /// last 90 days first, so the ones the server actually uses come first.
    pub async fn emojis(&self, channel: u64) -> String {
        let found = self.app.cache().guild_of(channel).map(|guild| (guild.id.to_string(), guild.emojis.clone()));
        let (guild, mut server) = found.unwrap_or_default();
        if let Ok(counts) = self.app.db().emoji_counts(&guild, now() - 90 * 24 * 3_600_000).await {
            let used = |emoji: &String| emoji.trim_end_matches('>').rsplit(':').next().and_then(|id| counts.get(id)).copied().unwrap_or(0);
            server.sort_by_key(|emoji| std::cmp::Reverse(used(emoji)));
        }
        let mut all = self.app.bot_emojis.lock().expect("bot emojis lock").clone();
        all.extend(server);
        all.truncate(EMOJIS);
        all.join(" ")
    }

    /// The asker's zone and where it came from: set by them, guessed from when they post, or the server default.
    async fn zone(&self, guild: &str, user: &str) -> (String, String) {
        match self.app.db().zone(guild, user).await {
            Ok(Some(found)) => found,
            _ => (self.app.config.time_zone.clone(), "default".to_owned()),
        }
    }

    /// What every prompt starts with: the time in the asker's zone, the place, and the emojis and
    /// roster when they changed since the session last saw them. Also gives the asker's zone.
    async fn header(&self, guild: &str, channel: Id, session: &str, asker: &str) -> (Vec<String>, String) {
        let place = {
            let cache = self.app.cache();
            let guild = cache.guild_of(channel);
            let maintainer = self.app.config.maintainer;
            let maintainer_name = guild.and_then(|guild| guild.member_name(maintainer)).unwrap_or_default();
            format!(
                "<place server=\"{}\" server_id=\"{}\" channel=\"#{}\" channel_id=\"{channel}\" you=\"{}\" maintainer=\"{}\" maintainer_id=\"{maintainer}\"/>",
                text::escape(guild.map_or("", |guild| guild.name.as_str())),
                guild.map_or(0, |guild| guild.id),
                text::escape(guild.and_then(|guild| guild.channel_name(channel)).unwrap_or_default()),
                text::escape(&cache.my_name),
                text::escape(maintainer_name),
            )
        };
        let at = now();
        let (zone, from) = self.zone(guild, asker).await;
        let now_line = match self.app.db().local(at, &zone).await {
            Ok(local) => format!("<now utc=\"{}\" zone=\"{}\" zone_from=\"{from}\">{local}</now>", text::timestamp(at), text::escape(&zone)),
            Err(_) => format!("<now>{}</now>", text::timestamp(at)),
        };
        let mut lines = vec![now_line, place];
        let db = self.app.db();
        let emojis = self.emojis(channel).await;
        if !emojis.is_empty() && db.emojis_seen(guild, session).await.ok().as_deref() != Some(emojis.as_str()) {
            lines.push(format!("<server_emojis>Custom emojis you can use, yours first, then the server's most used first. Write one as shown in a reply, or give it to discord_react: {emojis}</server_emojis>"));
            let _ = db.save_emojis_seen(guild, session, &emojis).await;
        }
        if let Some(roster) = self.roster(channel).await
            && db.roster_seen(guild, session).await.ok().as_deref() != Some(roster.as_str())
        {
            lines.push(roster.clone());
            let _ = db.save_roster_seen(guild, session, &roster).await;
        }
        (lines, zone)
    }

    /// The server's roster (memory.rs), rebuilt at most every ROSTER_MS or when someone changes
    /// their nicknames.
    async fn roster(&self, channel: Id) -> Option<String> {
        let guild = self.app.cache().guild_of(channel).map(|guild| guild.id)?;
        let at = now();
        if let Some((made, roster)) = self.app.rosters.lock().expect("rosters lock").get(&guild)
            && at - made < ROSTER_MS
        {
            return Some(roster.clone());
        }
        let found = self.app.db().roster(&guild.to_string(), at - ROSTER_ACTIVE_MS, crate::memory::ROSTER * 2).await.ok()?;
        let members: Vec<crate::memory::Member> = {
            let cache = self.app.cache();
            let guild = cache.guild(guild)?;
            found
                .into_iter()
                .filter_map(|member| {
                    let name = guild.member_name(member.user_id.parse().ok()?)?.to_owned();
                    Some(crate::memory::Member { name, ..member })
                })
                .take(crate::memory::ROSTER)
                .collect()
        };
        if members.is_empty() {
            return None;
        }
        let roster = crate::memory::roster(&members);
        self.app.rosters.lock().expect("rosters lock").insert(guild, (at, roster.clone()));
        Some(roster)
    }

    async fn prompt(&self, message: &DiscordMessage, stored: &crate::db::Message, session: &str, ancestors: &[crate::db::Message]) -> (String, Vec<String>) {
        let channel = message.channel_id.get();
        let me = self.app.cache().me.map(|id| id.to_string()).unwrap_or_default();
        let created = stored.created_at;

        let (db, guild) = (self.app.db(), stored.guild_id.as_str());
        let key = session;
        let seen = db.seen_at(guild, key).await.ok().flatten();
        let limit = self.app.config.context_messages;
        // A later turn also catches up on what others posted in the channel since the last one
        // (not only replies in the chain), so a reply that leans on a plain message isn't misread.
        let recent = match seen {
            None => db.recent(guild, &channel.to_string(), None, Some(created), limit).await.unwrap_or_default(),
            Some(seen) => db
                .recent(guild, &channel.to_string(), Some(seen), Some(created), limit)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry.author_id != me && !self.asked.lock().expect("asked lock").contains(&entry.id))
                .collect(),
        };
        // A message answered again is older than what the session has seen since.
        let _ = db.save_seen_at(guild, key, seen.map_or(created, |seen| seen.max(created))).await;
        let chat = context(recent, ancestors, seen, &me, limit);

        let (saved, mut images) = self.save_files(message, session).await;
        let (above, above_images) = match message.referenced_message.as_deref() {
            Some(parent) => self.save_files(parent, session).await,
            None => (Vec::new(), Vec::new()),
        };
        images.extend(above_images);
        images.truncate(SHOWN_IMAGES);
        let (mut lines, zone) = self.header(guild, channel, key, &stored.author_id).await;
        lines.extend(chat.iter().map(|entry| text::render(entry, "chat")));
        lines.push(text::render_in(stored, "message", Some(&zone)));
        if !saved.is_empty() {
            lines.push(format!("Its files, custom emojis and stickers, saved in the workspace: {}", saved.join(", ")));
        }
        if !above.is_empty() {
            lines.push(format!("Files, custom emojis and stickers of the message it replies to, saved in the workspace: {}", above.join(", ")));
        }
        let stickers = |message: &DiscordMessage| message.sticker_items.iter().map(|sticker| sticker.id.to_string()).collect::<Vec<_>>();
        let mut said = vec![crate::memory::Said::new(&stored.content, &stickers(message))];
        said.extend(message.referenced_message.as_deref().map(|parent| crate::memory::Said::new(&parent.content, &stickers(parent))));
        lines.extend(crate::memory::recall(&self.app, channel, &stored.author_id, &said).await);
        (lines.join("\n"), images)
    }

    /// Saves what a message carries (attachments, custom emojis, stickers) under
    /// attachments/<message_id>/, returning the paths and the images to show the model.
    async fn save_files(&self, message: &DiscordMessage, session: &str) -> (Vec<String>, Vec<String>) {
        let Ok((root, workspace)) = self.app.workspace(session) else { return (Vec::new(), Vec::new()) };
        let (mut saved, mut images) = (Vec::new(), Vec::new());
        for file in crate::discord::cache::carried(message) {
            let Ok(bytes) = self.app.rest.download(&file.url, ATTACHMENT_BYTES).await else { continue };
            let path = format!("{}/attachments/{}/{}", root.display(), message.id, file.name.replace('/', "_"));
            self.app.note_posted(&bytes, &message.author.id.to_string());
            if workspace.write(path.as_bytes(), &bytes).await.is_ok() {
                saved.push(path);
            }
            if let Some(kind) = crate::image::image_type(&bytes)
                && bytes.len() as u64 <= IMAGE_BYTES
            {
                images.push(format!("data:{kind};base64,{}", text::base64(&bytes)));
            }
        }
        (saved, images)
    }
}

/// A live watch's message and the text it shows now, kept as the watch's last value.
#[derive(serde::Deserialize, serde::Serialize)]
struct LivePost {
    message: String,
    text: String,
}

/// The messages shown before the one being answered, oldest first: the channel's
/// recent messages for a new session, then the reply chain above the message,
/// skipping what the session has already seen and its own replies.
fn context(recent: Vec<crate::db::Message>, ancestors: &[crate::db::Message], seen: Option<i64>, me: &str, limit: usize) -> Vec<crate::db::Message> {
    let mut chat = recent;
    let unseen = ancestors.iter().filter(|entry| seen.is_none_or(|seen| entry.created_at > seen && entry.author_id != me)).take(limit);
    for entry in unseen {
        if !chat.iter().any(|known| known.id == entry.id) {
            chat.push(entry.clone());
        }
    }
    chat.sort_by_key(|entry| entry.created_at);
    chat
}

fn input(prompt: &str, images: &[String]) -> Prompt {
    if images.is_empty() {
        return Prompt::new(prompt.to_owned());
    }
    let mut content = vec![UserInput::Text { text: prompt.to_owned() }];
    content.extend(images.iter().map(|image_url| UserInput::Image { image_url: image_url.clone(), detail: None }));
    Prompt::content(content)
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

/// A recurring schedule's next run after now, skipping runs missed while imp was down.
fn next_run(due: i64, every: i64, now: i64) -> i64 {
    let every = every.max(1);
    let next = due + every;
    if next > now { next } else { next + every * ((now - next) / every + 1) }
}

/// One part of a reply. The first answers the request; the rest follow it, and the last carries any buttons.
struct Post<'a> {
    content: &'a str,
    files: &'a [File],
    first: bool,
    last: bool,
    /// The reply's messages already posted.
    earlier: &'a [Id],
    nonce: String,
}

/// Where a reply's parts go: Discord, or a test's stand-in. Gives the messages a part became.
trait Poster {
    fn send(&self, post: Post<'_>) -> impl Future<Output = Result<Vec<Id>, String>> + Send;
}

/// Posts to Discord, logging what it refuses.
struct Reply<'a> {
    agents: &'a Agents,
    channel: Id,
    request: &'a str,
    buttons: Buttons,
}

/// What goes under a reply. Most have nothing to press.
enum Buttons {
    None,
    /// The reply only says the turn failed: Try again and Delete, which name its messages.
    Failed,
    Row(Value),
    Library,
}

impl Poster for Reply<'_> {
    async fn send(&self, post: Post<'_>) -> Result<Vec<Id>, String> {
        if matches!(self.buttons, Buttons::Library) {
            return self
                .agents
                .post(self.channel, self.request, json!({"components":[actions::library_row()]}), &post, &[], &post.nonce)
                .await
                .map(|sent| sent.into_iter().collect());
        }
        let buttons = match &self.buttons {
            Buttons::Failed if post.last => menu::row(self.request, post.earlier),
            Buttons::Row(row) if post.last => Some(row.clone()),
            _ => None,
        };
        if let Some(components) = components::rich(post.content, post.files, buttons.as_ref()) {
            let body = json!({ "components": components, "flags": components::FLAG });
            match self.agents.post(self.channel, self.request, body, &post, post.files, &post.nonce).await {
                Ok(posted) => return Ok(posted.into_iter().collect()),
                // The words matter more than how they look, so they go out plain.
                Err(error) => crate::log(json!({ "event": "components.refused", "request": self.request, "files": post.files.len(), "error": error })),
            }
        }
        let mut pieces = text::split(&components::flat(post.content), text::REPLY_LIMIT);
        if pieces.is_empty() {
            pieces.push(String::new());
        }
        let mut posted = Vec::new();
        for (index, piece) in pieces.iter().enumerate() {
            let mut body = json!({ "content": piece });
            if let Some(row) = buttons.as_ref().filter(|_| index + 1 == pieces.len()) {
                body["components"] = json!([row]);
            }
            let (part, files, nonce) = match index {
                0 => (&post, post.files, post.nonce.clone()),
                _ => (
                    &Post { content: piece, files: &[], first: false, last: false, earlier: &[], nonce: String::new() },
                    &[][..],
                    format!("{}.{index}", post.nonce),
                ),
            };
            let sent = self.agents.post(self.channel, self.request, body, part, files, &nonce).await;
            posted.extend(sent.inspect_err(|error| {
                crate::log(json!({ "event": "deliver.failed", "request": self.request, "files": files.len(), "error": error }));
            })?);
        }
        Ok(posted)
    }
}

/// Posts a reply's parts in order, stopping at the first one Discord won't take. Gives the messages posted.
async fn post_parts(parts: &[String], files: &[File], nonce: &str, to: &impl Poster) -> Result<Vec<Id>, String> {
    if parts.is_empty() && files.is_empty() {
        return Ok(Vec::new());
    }
    let first = parts.first().map_or("", String::as_str);
    let post = |content, files, last| Post { content, files, first: true, last, earlier: &[], nonce: nonce.to_owned() };
    let only = parts.len() < 2;
    let mut posted = match to.send(post(first, files, only)).await {
        Ok(posted) => posted,
        Err(error) if files.is_empty() => return Err(error),
        // Discord refuses an upload that is too large; the words still go out.
        Err(_) => {
            let names = files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>().join(", ");
            let note = format!("(Discord would not take {names}, most likely because it is too large to upload.)");
            if first.is_empty() {
                to.send(post(&note, &[], only)).await?
            } else {
                let mut posted = to.send(post(first, &[], false)).await?;
                let note = Post { content: &note, files: &[], first: false, last: only, earlier: &posted, nonce: format!("{nonce}-f") };
                let noted = to.send(note).await?;
                posted.extend(noted);
                posted
            }
        }
    };
    for (index, part) in parts.iter().enumerate().skip(1) {
        let post = Post { content: part, files: &[], first: false, last: index + 1 == parts.len(), earlier: &posted, nonce: format!("{nonce}-{index}") };
        let sent = to.send(post).await.map_err(|error| format!("part {} of {}: {error}", index + 1, parts.len()))?;
        posted.extend(sent);
    }
    Ok(posted)
}

/// The Discord nonce for a turn's messages (at most 25 characters).
fn nonce(request: &str) -> String {
    menu::mark(request).unwrap_or_else(|| format!("s{:08x}", fingerprint(request)))
}

/// Who a scheduled turn (request id s<schedule>.<due>.<author>[_<ping>...]) may ping.
fn scheduled_mentions(request: &str) -> Vec<&str> {
    let Some(rest) = request.strip_prefix('s') else { return Vec::new() };
    let people = rest.rsplit('.').next().unwrap_or_default();
    let mut found: Vec<&str> = Vec::new();
    for id in people.split('_').filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())) {
        // Discord refuses allowed_mentions that name a user twice, as when the scheduler also pings themself.
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

/// Rewrites every Discord link in a reply to one of the server's messages (or channels) from the
/// archive, so one the model wrote with @me, a missing channel or the wrong server still opens it.
pub async fn fix_links(app: &App, guild: &str, text: &str) -> String {
    let links = text::discord_links(text);
    if links.is_empty() {
        return text.to_owned();
    }
    let db = app.db();
    let mut fixed = String::with_capacity(text.len());
    let mut last = 0;
    for (span, id) in links {
        let canonical = match db.message(guild, &id).await.ok().flatten() {
            Some(message) => Some(format!("https://discord.com/channels/{guild}/{}/{id}", message.channel_id)),
            None => id
                .parse::<Id>()
                .ok()
                .filter(|channel| app.cache().guild_of(*channel).is_some_and(|found| found.id.to_string() == guild))
                .map(|channel| format!("https://discord.com/channels/{guild}/{channel}")),
        };
        fixed.push_str(&text[last..span.start]);
        match canonical {
            Some(canonical) => {
                if canonical != text[span.clone()] {
                    crate::log(json!({ "event": "link.fixed", "from": &text[span.clone()], "to": canonical }));
                }
                fixed.push_str(&canonical);
            }
            None => fixed.push_str(&text[span.clone()]),
        }
        last = span.end;
    }
    fixed.push_str(&text[last..]);
    fixed
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_mentions_are_unique() {
        assert_eq!(scheduled_mentions("s4.100.7_7_8_9_8"), ["7", "8", "9"]);
        assert!(scheduled_mentions("123").is_empty());
    }

    #[test]
    fn scheduled_requests_name_their_schedule() {
        assert_eq!(schedule_of("s12.1796939271026.7_8"), Some("12"));
        assert_eq!(schedule_of("123456789012345678"), None);
        assert_eq!(schedule_of("s.1.2"), None);
    }

    /// Discord, refusing the posts "refuse" picks and keeping what was tried.
    struct Fake<F> {
        refuse: F,
        tried: Mutex<Vec<String>>,
    }

    impl<F: Fn(&Post<'_>) -> bool + Sync> Poster for Fake<F> {
        async fn send(&self, post: Post<'_>) -> Result<Vec<Id>, String> {
            let mut tried = self.tried.lock().unwrap();
            let last = if post.last { format!(" last after {:?}", post.earlier) } else { String::new() };
            tried.push(format!("{} {} {}{last}", post.nonce, post.files.len(), post.content));
            if (self.refuse)(&post) { Err("403".to_owned()) } else { Ok(vec![tried.len() as Id]) }
        }
    }

    async fn posting(parts: &[&str], files: &[&str], refuse: impl Fn(&Post<'_>) -> bool + Sync) -> (Vec<String>, Result<Vec<Id>, String>) {
        let parts: Vec<String> = parts.iter().map(|&part| part.to_owned()).collect();
        let files: Vec<File> = files.iter().map(|&name| File { bytes: Vec::new(), name: name.to_owned(), spoiler: false }).collect();
        let discord = Fake { refuse, tried: Mutex::default() };
        let ended = post_parts(&parts, &files, "n", &discord).await;
        (discord.tried.into_inner().unwrap(), ended)
    }

    #[test]
    fn a_reply_discord_refuses_is_not_delivered() {
        nanocode_executor::Runtime::new().unwrap().block_on(async {
            let (tried, ended) = posting(&["one", "two"], &[], |_| false).await;
            assert_eq!((tried, ended), (vec!["n 0 one".into(), "n-1 0 two last after [1]".into()], Ok(vec![1, 2])));
            // Nothing after a refused part goes out on its own.
            let (tried, ended) = posting(&["one", "two"], &[], |post| post.first).await;
            assert_eq!((tried, ended), (vec!["n 0 one".into()], Err("403".into())));
            let (tried, ended) = posting(&["one", "two", "three"], &[], |post| post.content == "two").await;
            assert_eq!((tried.len(), ended), (2, Err("part 2 of 3: 403".into())));
            assert_eq!(posting(&[], &[], |_| true).await, (Vec::new(), Ok(Vec::new())));
        });
    }

    #[test]
    fn words_still_go_out_without_a_refused_file() {
        nanocode_executor::Runtime::new().unwrap().block_on(async {
            let (tried, ended) = posting(&["one"], &["big.png"], |post| !post.files.is_empty()).await;
            assert_eq!((tried.len(), tried[1].as_str(), ended), (3, "n 0 one", Ok(vec![2, 3])));
            assert!(tried[2].starts_with("n-f 0 (Discord would not take big.png") && tried[2].ends_with("last after [2]"));
            let (tried, ended) = posting(&[], &["big.png"], |post| !post.files.is_empty()).await;
            assert_eq!((tried.len(), ended), (2, Ok(vec![2])));
            let (tried, ended) = posting(&["one"], &["big.png"], |_| true).await;
            assert_eq!((tried.len(), ended), (2, Err("403".into())));
        });
    }

    #[test]
    fn failures_are_told_apart() {
        let refusal = "invalid task request: Claude Messages: provider refused the request (stop_reason=refusal); turn stopped";
        assert!(refused(refusal) && !transient(refusal));
        assert_eq!(failed_reply(refusal), REFUSED);
        let busy = "Messages HTTP 402: {\"message\":\"This request would exceed your available credits given your current in-flight requests.\"}";
        assert!(transient(busy));
        assert_eq!(failed_reply(busy), BUSY);
        assert_eq!(retry_after(r#"HTTP 402: {"headers":{"Retry-After":"120"}}"#), Duration::from_secs(120));
        assert_eq!(retry_after("HTTP 529: overloaded"), RETRY_AFTER);
        let openrouter = r#"Messages HTTP 402: {"metadata":{"remedy_hint":"Retry after your in-flight requests settle (see the Retry-After header). Adding credits at https://openrouter.ai/settings/credits raises your in-flight budget.","headers":{"Retry-After":"120"}}}"#;
        assert_eq!(retry_after(openrouter), Duration::from_secs(120));
        let broke = "Messages HTTP 402: {\"message\":\"This request's maximum cost exceeds your available credits.\"}";
        assert!(!transient(broke));
        assert_eq!(failed_reply(broke), NO_CREDITS);
        assert!(transient("Messages HTTP 529: overloaded"));
    }

    #[test]
    fn out_of_credits_is_said_plainly() {
        assert_eq!(failed_reply(r#"Messages HTTP 402: {"type":"error","error":{"type":"billing_error"}}"#), NO_CREDITS);
        assert_eq!(failed_reply("Messages HTTP 500: overloaded"), FAILED);
    }

    fn message(id: &str, author: &str, reply_to: Option<&str>, at: i64) -> crate::db::Message {
        crate::db::Message {
            attachments: Vec::new(),
            author_id: author.into(),
            author_name: author.into(),
            bot: false,
            channel_id: "c".into(),
            content: String::new(),
            created_at: at,
            guild_id: "g1".into(),
            id: id.into(),
            reply_to: reply_to.map(str::to_owned),
        }
    }

    #[test]
    fn schedules_run_on_their_interval_and_skip_missed_runs() {
        assert_eq!(next_run(100, 50, 120), 150);
        assert_eq!(next_run(100, 50, 150), 200);
        assert_eq!(next_run(100, 50, 1_000), 1_050);
        assert_eq!(scheduled_mentions("s7.100.4242"), ["4242"]);
        assert_eq!(scheduled_mentions("s7.100.4242_55_66"), ["4242", "55", "66"]);
        assert!(scheduled_mentions("1234").is_empty());
        assert!(nonce("s7.1765000000000.123456789012345678_223456789012345678_323456789012345678").len() <= 25);
        assert_eq!(nonce("1234"), "r1234");
        assert!(nonce("s7.1765000000000.123456789012345678").len() <= 25);
    }

    #[test]
    fn session_ids_differ_by_thread_model_and_generation() {
        let session = session_id(1234, "99", "claude-opus-5-5", 0);
        assert_ne!(session, session_id(1234, "100", "claude-opus-5-5", 0));
        assert_ne!(session, session_id(1234, "99", "google/gemini-4-neon", 0));
        assert_ne!(session, session_id(1234, "99", "claude-opus-5-5", 1));
    }

    #[test]
    fn codex_session_ids_are_stable_uuidv7s() {
        // OpenRouter and OpenAI models both run on the Codex backend, which only takes UUIDv7 ids.
        for model in ["google/gemini-4-neon", "gpt-6.3-astra"] {
            let session = session_id(1234, "99", model, 3);
            let parts: Vec<&str> = session.split('-').collect();
            assert_eq!(parts.iter().map(|part| part.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12], "{model}");
            assert!(session.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
            assert!(parts[2].starts_with('7'));
            assert!(matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b')));
        }
        let session = session_id(1234, "99", "google/gemini-4-neon", 0);
        assert_eq!(session, session_id(1234, "99", "google/gemini-4-neon", 0));
        assert_ne!(session, session_id(1234, "100", "google/gemini-4-neon", 0));
        assert_ne!(session, session_id(1234, "99", "openai/gpt-6", 0));
    }

    #[test]
    fn a_reply_chain_is_one_thread_and_a_top_level_message_starts_its_own() {
        // 1 <- 2 (imp) <- 3: replying anywhere in the chain lands on 1.
        let ancestors = [message("2", "imp", Some("1"), 2), message("1", "sam", None, 1)];
        assert_eq!(thread_root("3", Some("2"), &ancestors), "1");
        assert_eq!(thread_root("1", None, &[]), "1");
        assert_eq!(thread_root("4", None, &[]), "4");
        // A parent outside the archive starts the chain itself.
        assert_eq!(thread_root("5", Some("0"), &[]), "0");
        let cut = [message("2", "imp", Some("1"), 2)];
        assert_eq!(thread_root("3", Some("2"), &cut), "1");
    }

    #[test]
    fn a_new_session_sees_the_channel_and_a_continuing_one_only_unseen_chain_messages() {
        let recent = vec![message("10", "ann", None, 10), message("11", "imp", Some("9"), 11)];
        let ancestors = [message("12", "bob", Some("1"), 12), message("1", "sam", None, 1)];
        let ids = |chat: Vec<crate::db::Message>| chat.into_iter().map(|entry| entry.id).collect::<Vec<_>>();
        assert_eq!(ids(context(recent, &ancestors, None, "imp", 40)), ["1", "10", "11", "12"]);

        let ancestors = [message("13", "imp", Some("12"), 13), message("12", "bob", Some("1"), 12), message("1", "sam", None, 1)];
        assert_eq!(ids(context(Vec::new(), &ancestors, Some(5), "imp", 40)), ["12"]);
    }
}
