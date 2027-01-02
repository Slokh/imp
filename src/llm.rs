//! One-off calls to the model imp runs on, on that model's own provider: Anthropic's Messages
//! API for Claude, Gemini's API for Gemini, OpenAI's Responses API for GPT and OpenRouter's chat
//! API for any other model. Web
//! search, page reads and the archive readers all go through here, so a turn
//! needs no second provider and switching models switches them all. The exception is web calls on
//! OpenRouter, which a cheaper model answers (WEB_READER).

use std::{
    collections::{HashMap, HashSet},
    sync::OnceLock,
    time::Duration,
};

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::{
    config::{Config, Model},
    spend::{GOOGLE, Kind, OPENAI, OPENROUTER, Spend},
};

const TIMEOUT: Duration = Duration::from_secs(180);
const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const OPENAI_RESPONSES: &str = "https://api.openai.com/v1/responses";
const OPENROUTER_CHAT: &str = "https://openrouter.ai/api/v1/chat/completions";
const OPENROUTER_MODELS: &str = "https://openrouter.ai/api/v1/models";
const MAX_SEARCHES: u32 = 5;
const MAX_FETCHES: u32 = 2;
const MAX_SOURCES: usize = 10;
const THINKING_BUDGET: u32 = 1_024;
/// Answers web searches and page reads on OpenRouter, from the results its search puts in the prompt. On 24
/// made-up questions its answers held up against the main model's for about half the price.
const WEB_READER: &str = "anthropic/claude-haiku-5.5";
/// Without this it takes "fetch it" to mean a tool it doesn't have.
const WEB_RESULTS: &str = "You have no tools: the search has been run for you and its results are in this conversation, with the text of the pages. For a page you were asked to read, the result from the same address is the page, even if it's written a little differently (www, a trailing slash, index.html). If no result is that page, say only that it couldn't be read.";

/// The provider's own web tool a call may use.
pub enum Web<'a> {
    Search { domains: &'a [String] },
    Fetch { host: &'a str },
}

pub struct Ask<'a> {
    pub system: &'a str,
    pub user: String,
    pub max_tokens: u32,
    pub web: Option<Web<'a>>,
    /// Who the call is for and what it is.
    pub spend: &'a Spend,
    pub kind: Kind,
}

#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub sources: Vec<(String, String)>,
    /// Why the model stopped and the tokens it used (ended), to explain a blank reply.
    pub ended: Value,
}

impl Reply {
    /// Whether the model ran out of tokens before it was done.
    pub fn cut_off(&self) -> bool {
        ["length", "max_tokens", "MAX_TOKENS", "max_output_tokens"].iter().any(|limit| self.ended["reason"] == *limit || self.ended["detail"] == *limit)
    }

    fn source(&mut self, url: Option<&str>, title: Option<&str>) {
        let Some(url) = url.filter(|url| url.starts_with("https://") || url.starts_with("http://")) else { return };
        if self.sources.len() < MAX_SOURCES && !self.sources.iter().any(|(seen, _)| seen == url) {
            self.sources.push((url.to_owned(), title.unwrap_or_default().trim().to_owned()));
        }
    }
}

/// Asks the model and returns its text and the pages it rests on. A web search that comes back blank
/// is asked once more.
pub async fn ask(config: &Config, ask: Ask<'_>) -> Result<Reply, String> {
    let mut reply = ask_once(config, &ask).await?;
    if reply.text.trim().is_empty() && matches!(ask.web, Some(Web::Search { .. })) {
        crate::log(json!({ "event": "web_search.blank", "ended": reply.ended }));
        reply = ask_once(config, &ask).await?;
    }
    if reply.text.trim().is_empty() {
        crate::log(json!({ "event": "llm.blank", "ended": reply.ended }));
        return Err("the model returned no text".into());
    }
    Ok(reply)
}

/// Why a provider's reply ended, in whichever of the four APIs' fields say so, with its token counts.
/// It leaves out everything the model or the provider wrote.
fn ended(reply: &Value) -> Value {
    let choice = &reply["choices"][0];
    let fields = [
        ("reason", [&reply["stop_reason"], &reply["candidates"][0]["finishReason"], &reply["status"], &choice["finish_reason"]]),
        ("detail", [&reply["promptFeedback"]["blockReason"], &reply["incomplete_details"]["reason"], &choice["native_finish_reason"], &Value::Null]),
        ("error", [&reply["error"]["code"], &choice["error"]["code"], &Value::Null, &Value::Null]),
        ("usage", [&reply["usage"], &reply["usageMetadata"], &Value::Null, &Value::Null]),
    ];
    fields.into_iter().filter_map(|(name, places)| Some((name.to_owned(), places.into_iter().find(|value| !value.is_null())?.clone()))).collect()
}

async fn ask_once(config: &Config, ask: &Ask<'_>) -> Result<Reply, String> {
    let client = Client::builder().build().map_err(|error| error.to_string())?;
    match &config.model {
        Model::Claude(model) => claude(config, &client, model.as_str(), ask).await,
        Model::ClaudeId(model) => claude(config, &client, model, ask).await,
        Model::Gemini(model) => gemini(config, &client, model, ask).await,
        Model::OpenAi(model) => openai(config, &client, model, ask).await,
        Model::OpenRouter(model) => openrouter(config, &client, model, ask).await,
    }
}

impl Ask<'_> {
    async fn send(
        &self,
        by: (&'static str, &str),
        request: nanocode_http::RequestBuilder,
        read: impl Fn(&Value) -> (Option<f64>, Usage),
    ) -> Result<Value, String> {
        self.spend.ask(self.kind, by, TIMEOUT, request, read).await.map(|(reply, _)| reply)
    }
}

/// What the provider says a call cost: OpenRouter adds usage.cost to every API's reply.
pub fn charged(reply: &Value) -> Option<f64> {
    reply["usage"]["cost"].as_f64()
}

async fn claude(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.anthropic_key.as_deref().ok_or("ANTHROPIC_API_KEY is required for a Claude model")?;
    let mut body = json!({
        "max_tokens": ask.max_tokens + THINKING_BUDGET,
        "messages": [{ "content": ask.user, "role": "user" }],
        "model": model,
        "system": ask.system,
        // The least thinking the API allows, on top of max_tokens: some models (Sonnet 5.5 on
        // OpenRouter) refuse requests with thinking off, and more would eat the answer's budget.
        "thinking": { "type": "enabled", "budget_tokens": THINKING_BUDGET },
    });
    match &ask.web {
        Some(Web::Search { domains }) => {
            let mut tool = json!({ "max_uses": MAX_SEARCHES, "name": "web_search", "type": "web_search_20250305" });
            if !domains.is_empty() {
                tool["allowed_domains"] = json!(domains);
            }
            body["tools"] = json!([tool]);
        }
        Some(Web::Fetch { host }) => {
            body["tools"] = json!([{ "max_uses": MAX_FETCHES, "name": "web_fetch", "type": "web_fetch_20250910", "allowed_domains": [host] }]);
        }
        None => {}
    }
    let post = |body: &Value| {
        client
            .post(config.endpoint.as_str())
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "web-fetch-2025-09-10")
            .json(body)
    };
    let by = (config.provider(&config.model), model);
    let read = |reply: &Value| (charged(reply), Usage::anthropic(&reply["usage"]));
    let reply = match ask.send(by, post(&body), read).await {
        // Newer models (Opus 5.6) take only adaptive thinking with an effort level, not a budget.
        Err(error) if error.contains("thinking.type.adaptive") => {
            body["thinking"] = json!({ "type": "adaptive" });
            body["output_config"] = json!({ "effort": "low" });
            ask.send(by, post(&body), read).await?
        }
        other => other?,
    };
    let mut out = Reply { ended: ended(&reply), ..Reply::default() };
    let mut results = Vec::new();
    let mut error = None;
    for block in reply["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                out.text.push_str(block["text"].as_str().unwrap_or_default());
                for citation in block["citations"].as_array().into_iter().flatten() {
                    out.source(citation["url"].as_str(), citation["title"].as_str());
                }
            }
            Some("web_search_tool_result") => match block["content"].as_array() {
                Some(items) => results.extend(items.iter().cloned()),
                None => error = block["content"]["error_code"].as_str().map(str::to_owned),
            },
            Some("web_fetch_tool_result") => match block["content"]["url"].as_str() {
                Some(url) => results.push(json!({ "title": block["content"]["content"]["title"], "url": url })),
                None => error = block["content"]["error_code"].as_str().map(str::to_owned),
            },
            _ => {}
        }
    }
    for result in &results {
        out.source(result["url"].as_str(), result["title"].as_str());
    }
    if out.text.trim().is_empty()
        && let Some(code) = error
    {
        return Err(format!("the web tool failed ({code})"));
    }
    Ok(out)
}

/// Google's search takes its domain limit in the query.
fn google_sites(domains: &[String]) -> String {
    let sites: Vec<String> = domains.iter().map(|domain| format!("site:{domain}")).collect();
    sites.join(" OR ")
}

async fn gemini(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.gemini_key.as_deref().ok_or("GEMINI_API_KEY is required for a Gemini model")?;
    let mut user = ask.user.clone();
    let tools = match &ask.web {
        Some(Web::Search { domains }) => {
            if !domains.is_empty() {
                user = format!("{user}\n\nSearch only these sites: {}", google_sites(domains));
            }
            json!([{ "google_search": {} }])
        }
        Some(Web::Fetch { .. }) => json!([{ "url_context": {} }]),
        None => json!([]),
    };
    let body = json!({
        "systemInstruction": { "parts": [{ "text": ask.system }] },
        "contents": [{ "role": "user", "parts": [{ "text": user }] }],
        "tools": tools,
        "generationConfig": { "maxOutputTokens": ask.max_tokens },
    });
    let request = client.post(format!("{GEMINI}/{model}:generateContent")).header("x-goog-api-key", key).json(&body);
    let reply = ask.send((GOOGLE, model), request, |reply| (None, Usage::gemini(reply))).await?;
    let candidate = &reply["candidates"][0];
    let mut out = Reply { ended: ended(&reply), ..Reply::default() };
    for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
        if part["thought"].as_bool() != Some(true) {
            out.text.push_str(part["text"].as_str().unwrap_or_default());
        }
    }
    for chunk in candidate["groundingMetadata"]["groundingChunks"].as_array().into_iter().flatten() {
        out.source(chunk["web"]["uri"].as_str(), chunk["web"]["title"].as_str());
    }
    for page in candidate["urlContextMetadata"]["urlMetadata"].as_array().into_iter().flatten() {
        out.source(page["retrievedUrl"].as_str(), None);
    }
    Ok(out)
}

async fn openai(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.openai_key.as_deref().ok_or("OPENAI_API_KEY is required for a GPT model")?;
    let mut body = json!({
        "model": model,
        "instructions": ask.system,
        "input": ask.user,
        "max_output_tokens": ask.max_tokens,
    });
    match &ask.web {
        Some(Web::Search { domains }) if !domains.is_empty() => {
            body["tools"] = json!([{ "type": "web_search", "filters": { "allowed_domains": domains } }]);
        }
        Some(_) => body["tools"] = json!([{ "type": "web_search" }]),
        None => {}
    }
    let request = client.post(OPENAI_RESPONSES).header("authorization", format!("Bearer {key}")).json(&body);
    let reply = ask.send((OPENAI, model), request, |reply| (charged(reply), Usage::openai(reply))).await?;
    let mut out = Reply { ended: ended(&reply), ..Reply::default() };
    for item in reply["output"].as_array().into_iter().flatten().filter(|item| item["type"] == "message") {
        for content in item["content"].as_array().into_iter().flatten().filter(|content| content["type"] == "output_text") {
            out.text.push_str(content["text"].as_str().unwrap_or_default());
            for note in content["annotations"].as_array().into_iter().flatten() {
                out.source(note["url"].as_str(), note["title"].as_str());
            }
        }
    }
    Ok(out)
}

async fn openrouter(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.openrouter_key.as_deref().ok_or("OPENROUTER_API_KEY is required for an OpenRouter model")?;
    let mut user = ask.user.clone();
    let mut system = ask.system.to_owned();
    let mut body = json!({
        "max_tokens": ask.max_tokens,
        "usage": { "include": true },
        // Thinking counts toward max_tokens and is billed as output, and these calls only have to report what they read.
        "reasoning": { "effort": "low" },
    });
    let mut asked = model;
    if let Some(web) = &ask.web {
        let results = match web {
            Web::Search { domains } => {
                if !domains.is_empty() {
                    user = format!("{user}\n\nSearch only these sites: {}", domains.join(", "));
                }
                MAX_SEARCHES
            }
            Web::Fetch { .. } => MAX_FETCHES,
        };
        asked = WEB_READER;
        system = format!("{system} {WEB_RESULTS}");
        // The main model steps in when the reader is down. The engine is named because Claude's own search costs more.
        body["models"] = json!([WEB_READER, model]);
        body["plugins"] = json!([{ "id": "web", "engine": "exa", "max_results": results }]);
    }
    body["messages"] = json!([{ "role": "system", "content": system }, { "role": "user", "content": user }]);
    body["model"] = asked.into();
    let request = client.post(OPENROUTER_CHAT).header("authorization", format!("Bearer {key}")).json(&body);
    let reply = ask.send((OPENROUTER, asked), request, |reply| (charged(reply), Usage::chat(&reply["usage"]))).await?;
    let message = &reply["choices"][0]["message"];
    let mut out = Reply { text: message["content"].as_str().unwrap_or_default().to_owned(), ended: ended(&reply), ..Reply::default() };
    for note in message["annotations"].as_array().into_iter().flatten() {
        out.source(note["url_citation"]["url"].as_str(), note["url_citation"]["title"].as_str());
    }
    Ok(out)
}

/// What a model costs per token in USD, as OpenRouter lists it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    prompt: f64,
    completion: f64,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    /// Per token of a picture the model makes.
    image: Option<f64>,
    /// Per web search the provider runs for the call.
    search: Option<f64>,
}

/// Every model's list price by OpenRouter id, fetched once at startup.
static PRICES: OnceLock<HashMap<String, Price>> = OnceLock::new();

/// One call's tokens. `input` counts every input token, cached reads and cache writes included;
/// `output` counts reasoning too.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// The part of the output that is pictures.
    pub image: u64,
    /// Web searches the provider ran for the call, billed per search.
    pub searches: u64,
}

fn tokens(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

impl Usage {
    /// A nanocode ModelCallCompleted event's usage: its input_tokens already counts cached reads
    /// and cache writes, and its output_tokens already counts reasoning, on every backend.
    pub fn event(usage: &Value) -> Self {
        let details = &usage["input_tokens_details"];
        Self {
            input: tokens(&usage["input_tokens"]),
            cache_read: tokens(&details["cached_tokens"]),
            cache_write: tokens(&details["cache_write_tokens"]),
            output: tokens(&usage["output_tokens"]),
            image: 0,
            searches: 0,
        }
    }

    /// Anthropic's Messages usage: input_tokens is only the uncached part; output_tokens counts thinking.
    fn anthropic(usage: &Value) -> Self {
        let (cache_read, cache_write) = (tokens(&usage["cache_read_input_tokens"]), tokens(&usage["cache_creation_input_tokens"]));
        Self {
            input: tokens(&usage["input_tokens"]) + cache_read + cache_write,
            cache_read,
            cache_write,
            output: tokens(&usage["output_tokens"]),
            image: 0,
            searches: tokens(&usage["server_tool_use"]["web_search_requests"]),
        }
    }

    /// An OpenAI Responses reply's usage: input_tokens counts cached tokens and output_tokens
    /// counts reasoning; each web_search_call output item is one search.
    fn openai(reply: &Value) -> Self {
        let usage = &reply["usage"];
        Self {
            input: tokens(&usage["input_tokens"]),
            cache_read: tokens(&usage["input_tokens_details"]["cached_tokens"]),
            cache_write: 0,
            output: tokens(&usage["output_tokens"]),
            image: 0,
            searches: reply["output"].as_array().into_iter().flatten().filter(|item| item["type"] == "web_search_call").count() as u64,
        }
    }

    /// OpenRouter's chat usage: prompt_tokens counts cached tokens and completion_tokens reasoning.
    pub fn chat(usage: &Value) -> Self {
        let details = &usage["prompt_tokens_details"];
        Self {
            input: tokens(&usage["prompt_tokens"]),
            cache_read: tokens(&details["cached_tokens"]),
            cache_write: tokens(&details["cache_write_tokens"]),
            output: tokens(&usage["completion_tokens"]),
            image: tokens(&usage["completion_tokens_details"]["image_tokens"]),
            searches: 0,
        }
    }

    /// A Gemini reply's usageMetadata: promptTokenCount counts cached tokens, candidatesTokenCount
    /// leaves out thoughts, and pages it read count as input (what a search found doesn't). Each
    /// different grounding query is one search.
    pub fn gemini(reply: &Value) -> Self {
        let usage = &reply["usageMetadata"];
        let output = tokens(&usage["candidatesTokenCount"]) + tokens(&usage["thoughtsTokenCount"]);
        let candidate = &reply["candidates"][0];
        let queries = candidate["groundingMetadata"]["webSearchQueries"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let searches = queries.filter(|query| !query.is_empty()).collect::<HashSet<_>>().len() as u64;
        let pages = if candidate["urlContextMetadata"].is_object() { tokens(&usage["toolUsePromptTokenCount"]) } else { 0 };
        let details = usage["candidatesTokensDetails"].as_array().into_iter().flatten();
        let image = details.filter(|part| part["modality"] == "IMAGE").map(|part| tokens(&part["tokenCount"])).sum();
        Self {
            input: tokens(&usage["promptTokenCount"]) + pages,
            cache_read: tokens(&usage["cachedContentTokenCount"]),
            cache_write: 0,
            output,
            image,
            searches,
        }
    }
}

/// OpenRouter's public model list, never an empty one.
pub async fn openrouter_models() -> Result<Value, String> {
    let url = std::env::var("IMP_OPENROUTER_MODELS_URL").unwrap_or_else(|_| OPENROUTER_MODELS.to_owned());
    let client = Client::builder().build().map_err(|error| error.to_string())?;
    let (status, body) = nanocode_executor::timeout(Duration::from_secs(20), async {
        let response = client.get(&url).send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        Ok::<_, String>((status, response.text().await.map_err(|error| error.to_string())?))
    })
    .await
    .map_err(|_| "OpenRouter's model list timed out")??;
    let listed: Value = serde_json::from_str(&body).map_err(|error| error.to_string())?;
    match listed["data"].as_array() {
        Some(models) if status.is_success() && !models.is_empty() => Ok(listed),
        _ => Err(format!("OpenRouter's model list came back without models (HTTP {status})")),
    }
}

/// Why imp can't run on a model, going by OpenRouter's list: every turn needs tools, and switching
/// back is one. A model on its own provider's API may be missing from the list.
pub fn unusable(model: &Model, listed: &Value) -> Option<String> {
    let id = openrouter_id(model.id());
    match listed["data"].as_array().into_iter().flatten().find(|known| known["id"] == id.as_str()) {
        Some(known) => {
            let no_tools = known["supported_parameters"].as_array().is_some_and(|supported| !supported.iter().any(|name| name == "tools"));
            no_tools.then(|| format!("{id} doesn't support tools, which imp needs for every reply; pick a model that does"))
        }
        None => matches!(model, Model::OpenRouter(_)).then(|| format!("OpenRouter has no model {id}; look up its exact id")),
    }
}

/// Loads every model's list price from OpenRouter, once; false when it couldn't.
pub async fn load_prices_once(attempt: u32) -> bool {
    match openrouter_models().await.map(|listed| prices(&listed)) {
        Ok(prices) if !prices.is_empty() => {
            crate::log(json!({ "event": "prices.loaded", "models": prices.len() }));
            let _ = PRICES.set(prices);
            true
        }
        Ok(_) => {
            crate::log(json!({ "event": "prices.unloaded", "attempt": attempt, "error": "no prices listed" }));
            false
        }
        Err(error) => {
            crate::log(json!({ "event": "prices.unloaded", "attempt": attempt, "error": error }));
            false
        }
    }
}

/// Retries loading list prices twice more, 30s apart, after a failed first try at startup. Until
/// they land (or if they never do) calls whose provider reports no dollars go unpriced.
pub async fn retry_prices() {
    for attempt in 2..=3 {
        nanocode_executor::sleep(Duration::from_secs(30)).await;
        if load_prices_once(attempt).await {
            return;
        }
    }
}

/// Each listed model's per-token prices, by id. OpenRouter writes them as USD-per-token strings;
/// a model priced per request (a negative price) is left out.
fn prices(listed: &Value) -> HashMap<String, Price> {
    let rate = |pricing: &Value, key: &str| pricing[key].as_str().and_then(|price| price.parse::<f64>().ok()).filter(|price| *price >= 0.0);
    let mut found = HashMap::new();
    for model in listed["data"].as_array().into_iter().flatten() {
        let pricing = &model["pricing"];
        if let (Some(id), Some(prompt), Some(completion)) = (model["id"].as_str(), rate(pricing, "prompt"), rate(pricing, "completion")) {
            found.insert(
                id.to_owned(),
                Price {
                    prompt,
                    completion,
                    cache_read: rate(pricing, "input_cache_read"),
                    cache_write: rate(pricing, "input_cache_write"),
                    image: rate(pricing, "image_output"),
                    search: rate(pricing, "web_search"),
                },
            );
        }
    }
    found
}

/// What a call cost at list price in USD, for providers that report tokens but no dollars. None
/// until the prices load, for a model or a search OpenRouter doesn't list, or for a call that
/// reported no usage.
pub fn list_price(model: &str, usage: Usage) -> Option<f64> {
    price_in(PRICES.get()?, model, usage)
}

fn price_in(prices: &HashMap<String, Price>, model: &str, usage: Usage) -> Option<f64> {
    if usage == Usage::default() {
        return None;
    }
    let model = model.trim_start_matches("models/");
    // A dated snapshot id (claude-opus-5-6-20261201) is priced as its model.
    let undated = match model.rsplit_once('-') {
        Some((head, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => model,
    };
    let price = [model, undated].into_iter().find_map(|id| prices.get(id).or_else(|| prices.get(&openrouter_id(id))))?;
    let cache_read = usage.cache_read.min(usage.input);
    let cache_write = usage.cache_write.min(usage.input - cache_read);
    let uncached = usage.input - cache_read - cache_write;
    let image = usage.image.min(usage.output);
    let searches = if usage.searches == 0 { 0.0 } else { usage.searches as f64 * price.search? };
    Some(
        uncached as f64 * price.prompt
            + cache_read as f64 * price.cache_read.unwrap_or(price.prompt)
            + cache_write as f64 * price.cache_write.unwrap_or(price.prompt)
            + (usage.output - image) as f64 * price.completion
            + image as f64 * price.image.unwrap_or(price.completion)
            + searches,
    )
}

/// A provider's own model id as OpenRouter writes it (claude-opus-5-6 is anthropic/claude-opus-5.6).
pub fn openrouter_id(id: &str) -> String {
    if id.starts_with("claude-") {
        format!("anthropic/{}", dotted(id))
    } else if id.starts_with("gemini-") {
        format!("google/{id}")
    } else if id.starts_with("gpt-") {
        format!("openai/{id}")
    } else {
        id.to_owned()
    }
}

/// A Claude id as OpenRouter writes it: the version's last dash is a dot (claude-opus-5-5 is claude-opus-5.5).
pub fn dotted(id: &str) -> String {
    match id.rsplit_once('-') {
        Some((head, tail)) if tail.bytes().all(|b| b.is_ascii_digit()) && head.ends_with(|c: char| c.is_ascii_digit()) => format!("{head}.{tail}"),
        _ => id.to_owned(),
    }
}

/// Routes a model to where it runs: Claude on the Anthropic endpoint, Gemini on Google's API and
/// GPT on OpenAI's when there's a key for them, anything else on OpenRouter.
pub fn route(model: Model, claude_key: bool, gemini_key: bool, openai_key: bool) -> Model {
    match model {
        Model::OpenRouter(id) => {
            if let Some(name) = id.strip_prefix("google/").filter(|name| gemini_key && name.starts_with("gemini-")) {
                return Model::Gemini(name.to_owned());
            }
            if let Some(name) = id.strip_prefix("openai/").filter(|name| openai_key && name.starts_with("gpt-")) {
                return Model::OpenAi(name.to_owned());
            }
            if let Some(name) = id.strip_prefix("anthropic/").map(|name| name.replace('.', "-")).filter(|name| claude_key && name.starts_with("claude-")) {
                return match name.parse() {
                    Ok(claude) => Model::Claude(claude),
                    Err(_) => Model::ClaudeId(name),
                };
            }
            Model::OpenRouter(id)
        }
        Model::Claude(_) | Model::ClaudeId(_) if !claude_key => Model::OpenRouter(openrouter_id(model.id())),
        Model::Gemini(name) if !gemini_key => Model::OpenRouter(format!("google/{name}")),
        Model::OpenAi(name) if !openai_key => Model::OpenRouter(format!("openai/{name}")),
        model => model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_needs_tools_and_a_place_on_openrouters_list() {
        let listed = json!({ "data": [
            { "id": "vendor/tools", "supported_parameters": ["max_tokens", "tools"] },
            { "id": "vendor/plain", "supported_parameters": ["max_tokens"] },
            { "id": "vendor/unsaid" },
            { "id": "google/gemini-plain", "supported_parameters": [] },
        ] });
        let why = |model: Model| unusable(&model, &listed);
        assert_eq!(why(Model::OpenRouter("vendor/tools".into())), None);
        assert_eq!(why(Model::OpenRouter("vendor/unsaid".into())), None);
        assert!(why(Model::OpenRouter("vendor/plain".into())).unwrap().contains("doesn't support tools"));
        assert!(why(Model::OpenRouter("vendor/typo".into())).unwrap().contains("no model vendor/typo"));
        assert!(why(Model::Gemini("gemini-plain".into())).unwrap().contains("doesn't support tools"));
        assert_eq!(why(Model::Gemini("gemini-new".into())), None);
    }

    #[test]
    fn routes_each_model_to_its_own_provider() {
        let gemini = Model::OpenRouter("google/gemini-helium".into());
        assert_eq!(route(gemini.clone(), false, true, false), Model::Gemini("gemini-helium".into()));
        assert_eq!(route(gemini, false, false, false), Model::OpenRouter("google/gemini-helium".into()));
        assert_eq!(route(Model::Gemini("gemini-helium".into()), false, false, false), Model::OpenRouter("google/gemini-helium".into()));
        let gpt = Model::OpenRouter("openai/gpt-6.3-astra".into());
        assert_eq!(route(gpt.clone(), false, false, true), Model::OpenAi("gpt-6.3-astra".into()));
        assert_eq!(route(gpt, false, false, false), Model::OpenRouter("openai/gpt-6.3-astra".into()));
        assert!(matches!(route(Model::OpenRouter("anthropic/claude-opus-5.5".into()), true, false, false), Model::Claude(_)));
        assert_eq!(route(Model::OpenRouter("anthropic/claude-opus-5.6".into()), true, false, false), Model::ClaudeId("claude-opus-5-6".into()));
        assert_eq!(route(Model::OpenRouter("anthropic/claude-opus-5.6".into()), false, true, true), Model::OpenRouter("anthropic/claude-opus-5.6".into()));
        assert_eq!(route(Model::ClaudeId("claude-opus-5-6".into()), false, true, true), Model::OpenRouter("anthropic/claude-opus-5.6".into()));
        assert_eq!(Model::parse("claude-opus-5-6"), Ok(Model::ClaudeId("claude-opus-5-6".into())));
        assert!(Model::parse("gpt-x").is_ok() && Model::parse("nonsense").is_err());
        assert_eq!(route(Model::OpenRouter("x-ai/grok-4.7".into()), true, true, true), Model::OpenRouter("x-ai/grok-4.7".into()));
    }

    #[test]
    fn a_blank_reply_says_why_it_ended_and_nothing_it_said() {
        let usage = json!({ "completion_tokens": 4_096, "completion_tokens_details": { "reasoning_tokens": 4_096 } });
        let cut = json!({ "choices": [{ "finish_reason": "length", "native_finish_reason": "MAX_TOKENS", "message": { "content": "", "reasoning": "private" } }], "usage": usage });
        assert_eq!(ended(&cut), json!({ "reason": "length", "detail": "MAX_TOKENS", "usage": usage }));
        // OpenRouter answers 200 when the provider behind it fails.
        assert_eq!(ended(&json!({ "error": { "code": 502, "message": "private" } })), json!({ "error": 502 }));
        let failed = json!({ "choices": [{ "finish_reason": "error", "error": { "code": 429, "message": "private" } }] });
        assert_eq!(ended(&failed), json!({ "reason": "error", "error": 429 }));
        assert_eq!(ended(&json!({ "candidates": [{ "finishReason": "SAFETY" }] })), json!({ "reason": "SAFETY" }));
        assert_eq!(ended(&json!({ "promptFeedback": { "blockReason": "OTHER" } })), json!({ "detail": "OTHER" }));
        assert_eq!(ended(&json!({ "stop_reason": "end_turn", "content": [] })), json!({ "reason": "end_turn" }));
        let unfinished = json!({ "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "error": null });
        assert_eq!(ended(&unfinished), json!({ "reason": "incomplete", "detail": "max_output_tokens" }));
        let cut_off = |reply: &Value| Reply { ended: ended(reply), ..Reply::default() }.cut_off();
        assert!(cut_off(&cut) && cut_off(&unfinished) && cut_off(&json!({ "stop_reason": "max_tokens" })));
        assert!(!cut_off(&json!({ "stop_reason": "end_turn" })) && !cut_off(&json!({ "choices": [{ "finish_reason": "stop" }] })));
    }

    #[test]
    fn a_gemini_search_is_limited_with_googles_site_operator() {
        assert_eq!(google_sites(&["docs.rs".into(), "rust-lang.org".into()]), "site:docs.rs OR site:rust-lang.org");
    }

    fn listed() -> HashMap<String, Price> {
        prices(&json!({ "data": [
            { "id": "anthropic/claude-opus-5.6", "pricing": { "prompt": "0.000004", "completion": "0.00002", "input_cache_read": "0.0000002", "input_cache_write": "0.000005", "web_search": "0.01" } },
            { "id": "google/gemini-helium", "pricing": { "prompt": "0.0000015", "completion": "0.0000075", "input_cache_read": "0.00000015" } },
            { "id": "google/gemini-nano-banana-3", "pricing": { "prompt": "0.0000015", "completion": "0.0000075", "image_output": "0.00003" } },
            { "id": "openai/gpt-6.3-astra", "pricing": { "prompt": "0.000002", "completion": "0.000008" } },
            { "id": "openrouter/auto", "pricing": { "prompt": "-1", "completion": "-1" } },
            { "id": "x-ai/grok-4.7", "pricing": {} }
        ] }))
    }

    fn close(cost: Option<f64>, expected: f64) -> bool {
        cost.is_some_and(|cost| (cost - expected).abs() < 1e-9)
    }

    #[test]
    fn reads_openrouter_prices() {
        let prices = listed();
        assert_eq!(prices.len(), 4, "per-request and unpriced models are left out");
        assert_eq!(
            prices["anthropic/claude-opus-5.6"],
            Price { prompt: 0.000004, completion: 0.00002, cache_read: Some(0.0000002), cache_write: Some(0.000005), image: None, search: Some(0.01) }
        );
        assert_eq!(prices["openai/gpt-6.3-astra"].cache_read, None);
    }

    #[test]
    fn prices_a_model_by_its_own_id_or_openrouter_s() {
        let prices = listed();
        let usage = Usage { input: 1_000_000, cache_read: 0, cache_write: 0, output: 1_000_000, image: 0, searches: 0 };
        assert!(close(price_in(&prices, "claude-opus-5-6", usage), 24.0));
        assert!(close(price_in(&prices, "anthropic/claude-opus-5.6", usage), 24.0));
        assert!(close(price_in(&prices, "gemini-helium", usage), 9.0));
        assert!(close(price_in(&prices, "models/gemini-helium", usage), 9.0));
        assert!(close(price_in(&prices, "gpt-6.3-astra", usage), 10.0));
        assert!(close(price_in(&prices, "claude-opus-5-6-20261201", usage), 24.0), "a dated snapshot prices as its model");
        assert_eq!(price_in(&prices, "some-model", usage), None);
        assert_eq!(price_in(&prices, "openrouter/auto", usage), None);
    }

    #[test]
    fn prices_cached_reads_and_cache_writes_at_their_own_rates() {
        let prices = listed();
        // 1M input: 600k read from cache, 300k written to it, 100k neither.
        let usage = Usage { input: 1_000_000, cache_read: 600_000, cache_write: 300_000, output: 10_000, image: 0, searches: 0 };
        assert!(close(price_in(&prices, "claude-opus-5-6", usage), 100_000.0 * 0.000004 + 600_000.0 * 0.0000002 + 300_000.0 * 0.000005 + 10_000.0 * 0.00002));
        // No cache-write price: writes cost the prompt rate.
        assert!(close(price_in(&prices, "gemini-helium", usage), 400_000.0 * 0.0000015 + 600_000.0 * 0.00000015 + 10_000.0 * 0.0000075));
    }

    #[test]
    fn prices_pictures_at_their_own_rate() {
        let usage = Usage { output: 1_100, image: 1_000, ..Usage::default() };
        assert!(close(price_in(&listed(), "gemini-nano-banana-3", usage), 100.0 * 0.0000075 + 1_000.0 * 0.00003));
        assert!(close(price_in(&listed(), "gemini-helium", usage), 1_100.0 * 0.0000075), "no listed picture price: they cost the output rate");
    }

    #[test]
    fn prices_web_searches_per_search() {
        let prices = listed();
        let usage = Usage { searches: 3, ..Usage::default() };
        assert!(close(price_in(&prices, "claude-opus-5-6", usage), 0.03));
        assert_eq!(price_in(&prices, "gpt-6.3-astra", usage), None, "no listed search price: what it cost isn't known");
        assert_eq!(price_in(&prices, "claude-opus-5-6", Usage::default()), None, "a reply without usage wasn't free");
    }

    #[test]
    fn reads_each_provider_s_usage_without_double_counting() {
        // nanocode's ModelCallCompleted: input_tokens already counts the cache, output_tokens reasoning.
        let event = json!({ "input_tokens": 1_000, "input_tokens_details": { "cached_tokens": 600, "cache_write_tokens": 300 }, "output_tokens": 50, "output_tokens_details": { "reasoning_tokens": 20 } });
        assert_eq!(Usage::event(&event), Usage { input: 1_000, cache_read: 600, cache_write: 300, output: 50, image: 0, searches: 0 });
        let anthropic = json!({ "input_tokens": 100, "cache_read_input_tokens": 600, "cache_creation_input_tokens": 300, "output_tokens": 50, "server_tool_use": { "web_search_requests": 3 } });
        assert_eq!(Usage::anthropic(&anthropic), Usage { input: 1_000, cache_read: 600, cache_write: 300, output: 50, image: 0, searches: 3 });
        let openai = json!({
            "usage": { "input_tokens": 1_000, "input_tokens_details": { "cached_tokens": 600 }, "output_tokens": 50, "output_tokens_details": { "reasoning_tokens": 20 } },
            "output": [{ "type": "web_search_call" }, { "type": "web_search_call" }, { "type": "message" }]
        });
        assert_eq!(Usage::openai(&openai), Usage { input: 1_000, cache_read: 600, cache_write: 0, output: 50, image: 0, searches: 2 });
        let gemini = json!({
            "usageMetadata": { "promptTokenCount": 1_000, "cachedContentTokenCount": 600, "candidatesTokenCount": 30, "thoughtsTokenCount": 20,
                "candidatesTokensDetails": [{ "modality": "TEXT", "tokenCount": 20 }, { "modality": "IMAGE", "tokenCount": 10 }] },
            "candidates": [{ "groundingMetadata": { "webSearchQueries": ["one", "", "one"] } }]
        });
        assert_eq!(Usage::gemini(&gemini), Usage { input: 1_000, cache_read: 600, cache_write: 0, output: 50, image: 10, searches: 1 });
        let page = json!({ "usageMetadata": { "promptTokenCount": 100, "toolUsePromptTokenCount": 900 }, "candidates": [{ "urlContextMetadata": {} }] });
        assert_eq!(Usage::gemini(&page).input, 1_000, "the page it read is input too");
        let chat = json!({ "prompt_tokens": 1_000, "prompt_tokens_details": { "cached_tokens": 600 }, "completion_tokens": 50 });
        assert_eq!(Usage::chat(&chat), Usage { input: 1_000, cache_read: 600, output: 50, ..Usage::default() });
        assert_eq!(Usage::event(&json!({})), Usage::default());
    }

    #[test]
    fn writes_claude_ids_as_openrouter_does() {
        assert_eq!(openrouter_id("claude-opus-5-6"), "anthropic/claude-opus-5.6");
        assert_eq!(dotted("claude-opus-5"), "claude-opus-5");
        assert_eq!(openrouter_id("gemini-helium"), "google/gemini-helium");
        assert_eq!(openrouter_id("gpt-6.3-astra"), "openai/gpt-6.3-astra");
    }
}
