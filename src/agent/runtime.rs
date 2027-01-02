//! The model's runtime: its instructions, providers, tools and session names.

use std::{sync::Arc, time::Duration};

use nanocode::{
    Claude, ClaudeHarness, Nanocode, Tools, claude::RefusalFallbackScope, durability::SessionStore, tool_contract::ToolsBuildError, tools::code_mode::CellGuard,
};
use serde_json::json;

use super::fingerprint;

use crate::{app::App, config::Model, discord::Id, tools, web};

const INSTRUCTIONS: &str = include_str!("../instructions.md");
/// The instructions with what this deployment runs on, set once when the runtime starts.
static FULL_INSTRUCTIONS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn instructions() -> &'static str {
    FULL_INSTRUCTIONS.get().map_or(INSTRUCTIONS, String::as_str)
}

/// What you run on, so questions about your models and costs get real answers.
fn about(config: &crate::config::Config, image_model: Option<&str>) -> String {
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

const IN_FLIGHT: usize = 128;
/// How much of a tool's output a model on the Codex backend is shown, at nanocode's 4 bytes a token: the 30,000 bytes
/// every model gets. For an id it doesn't know, nanocode would cut that to 12,000.
const TOOL_OUTPUT_TOKENS: usize = 7_500;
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
            builder.openai(codex(client)).for_backend::<nanocode::Codex>().model(model).thinking(thinking).build_async().await
        }
        Model::OpenRouter(model) => {
            let key = app.config.openrouter_key.clone().ok_or("OPENROUTER_API_KEY is required for an OpenRouter model")?;
            let model = nanocode::Model::Custom(nanocode::CustomModel::new(model));
            let client = nanocode::OpenAi::builder(nanocode::oai::OpenAiAuth::api_key(key))
                .chat_gateway(nanocode::oai::transport::ChatGateway::openrouter())
                .model(model)
                .build()
                .map_err(|error| error.to_string())?;
            builder.openai(codex(client)).for_backend::<nanocode::Codex>().model(model).thinking(thinking).build_async().await
        }
    }
    .map_err(|error| error.to_string())
}

fn codex(client: nanocode::OpenAi) -> nanocode::CodexHarness {
    nanocode::CodexHarness::new(client).configure(|builder| Ok(builder.custom_tool_output_tokens(TOOL_OUTPUT_TOKENS)))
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
    // Each of these says its arguments in its description, so its schema isn't sent with every call.
    let described: std::collections::HashMap<String, String> = tools::WORKSPACE.iter().map(|(name, text)| ((*name).to_owned(), (*text).to_owned())).collect();
    let undeclared: Vec<String> = described.keys().cloned().chain(tools::BRIEF.iter().map(|name| (*name).to_owned())).collect();
    builder.with_descriptions(&described).undeclared_code_tools(undeclared).build()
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
