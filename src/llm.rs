//! One-off calls to the model imp runs on, on that model's own provider: Anthropic's Messages
//! API for Claude, Gemini's API for Gemini, OpenAI's Responses API for GPT and OpenRouter's chat
//! API for any other model. Web
//! search, page reads, the archive readers and replay's judge all go through here, so a turn
//! never pays a second model and switching models switches all of them.

use std::time::Duration;

use nanocode_http::Client;
use serde_json::{Value, json};

use crate::config::{Config, Model};

const TIMEOUT: Duration = Duration::from_secs(180);
const GEMINI: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const OPENAI_RESPONSES: &str = "https://api.openai.com/v1/responses";
const OPENROUTER_CHAT: &str = "https://openrouter.ai/api/v1/chat/completions";
const MAX_SEARCHES: u32 = 5;
const MAX_FETCHES: u32 = 2;
const MAX_SOURCES: usize = 10;
const THINKING_BUDGET: u32 = 1_024;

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
}

#[derive(Debug, Default, PartialEq)]
pub struct Reply {
    pub text: String,
    pub sources: Vec<(String, String)>,
    pub cost: f64,
}

impl Reply {
    fn source(&mut self, url: Option<&str>, title: Option<&str>) {
        let Some(url) = url.filter(|url| url.starts_with("https://") || url.starts_with("http://")) else { return };
        if self.sources.len() < MAX_SOURCES && !self.sources.iter().any(|(seen, _)| seen == url) {
            self.sources.push((url.to_owned(), title.unwrap_or_default().trim().to_owned()));
        }
    }
}

/// Asks the main model once and returns its text, the pages it rests on and what it cost.
pub async fn ask(config: &Config, ask: Ask<'_>) -> Result<Reply, String> {
    ask_on(config, &config.model, ask).await
}

/// Asks a given model once, on its own provider: for the few calls pinned to a model of their own
/// whatever the main model is (the noticer's cheap one).
pub async fn ask_on(config: &Config, model: &Model, ask: Ask<'_>) -> Result<Reply, String> {
    let client = Client::builder().build().map_err(|error| error.to_string())?;
    let (model, reply) = match model {
        Model::Claude(model) => (model.as_str().to_owned(), claude(config, &client, model.as_str(), &ask).await?),
        Model::ClaudeId(model) => (model.clone(), claude(config, &client, model, &ask).await?),
        Model::Gemini(model) => (model.clone(), gemini(config, &client, model, &ask).await?),
        Model::OpenAi(model) => (model.clone(), openai(config, &client, model, &ask).await?),
        Model::OpenRouter(model) => (model.clone(), openrouter(config, &client, model, &ask).await?),
    };
    crate::log(json!({ "event": "llm.call", "model": model, "search": ask.web.as_ref().map(|web| matches!(web, Web::Search { .. })), "cost": reply.cost }));
    if reply.text.trim().is_empty() {
        return Err("the model returned no text".into());
    }
    Ok(reply)
}

async fn send(request: nanocode_http::RequestBuilder) -> Result<Value, String> {
    let response = nanocode_executor::timeout(TIMEOUT, request.send())
        .await
        .map_err(|_| format!("timed out after {} seconds", TIMEOUT.as_secs()))?
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let text = response.text().await.map_err(|error| error.to_string())?;
    if !status.is_success() {
        return Err(format!("HTTP {status}: {}", text.chars().take(300).collect::<String>()));
    }
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

async fn claude(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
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
            .header("x-api-key", config.api_key.as_str())
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", "web-fetch-2025-09-10")
            .json(body)
    };
    let reply = match send(post(&body)).await {
        // Newer models (Opus 5.6) take only adaptive thinking with an effort level, not a budget.
        Err(error) if error.contains("thinking.type.adaptive") => {
            body["thinking"] = json!({ "type": "adaptive" });
            body["output_config"] = json!({ "effort": "low" });
            send(post(&body)).await?
        }
        other => other?,
    };
    let mut out = Reply { cost: reply["usage"]["cost"].as_f64().unwrap_or_default(), ..Reply::default() };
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

async fn gemini(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.gemini_key.as_deref().ok_or("GEMINI_API_KEY is required for a Gemini model")?;
    let mut user = ask.user.clone();
    let tools = match &ask.web {
        Some(Web::Search { domains }) => {
            if !domains.is_empty() {
                let sites: Vec<String> = domains.iter().map(|domain| format!("site:{domain}")).collect();
                user = format!("{user}\n\nSearch only these sites: {}", sites.join(" OR "));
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
    let reply = send(request).await?;
    let candidate = &reply["candidates"][0];
    let mut out = Reply::default();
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
    let usage = &reply["usageMetadata"];
    let output = usage["candidatesTokenCount"].as_u64().unwrap_or(0) + usage["thoughtsTokenCount"].as_u64().unwrap_or(0);
    out.cost = list_price(model, usage["promptTokenCount"].as_u64().unwrap_or(0), output).unwrap_or_default();
    crate::log(json!({ "event": "llm.usage", "model": model, "usage": usage }));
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
    let reply = send(request).await?;
    let mut out = Reply::default();
    for item in reply["output"].as_array().into_iter().flatten().filter(|item| item["type"] == "message") {
        for content in item["content"].as_array().into_iter().flatten().filter(|content| content["type"] == "output_text") {
            out.text.push_str(content["text"].as_str().unwrap_or_default());
            for note in content["annotations"].as_array().into_iter().flatten() {
                out.source(note["url"].as_str(), note["title"].as_str());
            }
        }
    }
    crate::log(json!({ "event": "llm.usage", "model": model, "usage": reply["usage"] }));
    Ok(out)
}

async fn openrouter(config: &Config, client: &Client, model: &str, ask: &Ask<'_>) -> Result<Reply, String> {
    let key = config.openrouter_key.as_deref().ok_or("OPENROUTER_API_KEY is required for an OpenRouter model")?;
    let mut user = ask.user.clone();
    let mut body = json!({
        "model": model,
        "max_tokens": ask.max_tokens,
        "usage": { "include": true },
    });
    match &ask.web {
        Some(Web::Search { domains }) => {
            if !domains.is_empty() {
                user = format!("{user}\n\nSearch only these sites: {}", domains.join(", "));
            }
            body["plugins"] = json!([{ "id": "web", "max_results": MAX_SEARCHES }]);
        }
        Some(Web::Fetch { .. }) => body["plugins"] = json!([{ "id": "web", "max_results": MAX_FETCHES }]),
        None => {}
    }
    body["messages"] = json!([{ "role": "system", "content": ask.system }, { "role": "user", "content": user }]);
    let request = client.post(OPENROUTER_CHAT).header("authorization", format!("Bearer {key}")).json(&body);
    let reply = send(request).await?;
    let message = &reply["choices"][0]["message"];
    let mut out = Reply {
        text: message["content"].as_str().unwrap_or_default().to_owned(),
        cost: reply["usage"]["cost"].as_f64().unwrap_or_default(),
        ..Reply::default()
    };
    for note in message["annotations"].as_array().into_iter().flatten() {
        out.source(note["url_citation"]["url"].as_str(), note["url_citation"]["title"].as_str());
    }
    Ok(out)
}

/// What a call cost at list price, in USD, for models whose provider reports tokens but no
/// dollars. Input is counted at the uncached rate (an upper bound when part was cached), and
/// output includes thinking tokens. None for a model without a known price.
pub fn list_price(model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
    // USD per million tokens (input, output), from the provider's pricing page.
    let (input, output) = match model.trim_start_matches("models/") {
        "gemini-helium" => (1.50, 7.50),
        _ => return None,
    };
    Some((input_tokens as f64 * input + output_tokens as f64 * output) / 1_000_000.0)
}

/// Routes a model to where it runs: Claude on the Anthropic endpoint, Gemini on Google's API and
/// GPT on OpenAI's when there's a key for them, anything else on OpenRouter.
pub fn route(model: Model, gemini_key: bool, openai_key: bool) -> Model {
    match model {
        Model::OpenRouter(id) => {
            if let Some(name) = id.strip_prefix("google/").filter(|name| gemini_key && name.starts_with("gemini-")) {
                return Model::Gemini(name.to_owned());
            }
            if let Some(name) = id.strip_prefix("openai/").filter(|name| openai_key && name.starts_with("gpt-")) {
                return Model::OpenAi(name.to_owned());
            }
            if let Some(name) = id.strip_prefix("anthropic/").map(|name| name.replace('.', "-")).filter(|name| name.starts_with("claude-")) {
                return match name.parse() {
                    Ok(claude) => Model::Claude(claude),
                    Err(_) => Model::ClaudeId(name),
                };
            }
            Model::OpenRouter(id)
        }
        Model::Gemini(name) if !gemini_key => Model::OpenRouter(format!("google/{name}")),
        Model::OpenAi(name) if !openai_key => Model::OpenRouter(format!("openai/{name}")),
        model => model,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_each_model_to_its_own_provider() {
        let gemini = Model::OpenRouter("google/gemini-helium".into());
        assert_eq!(route(gemini.clone(), true, false), Model::Gemini("gemini-helium".into()));
        assert_eq!(route(gemini, false, false), Model::OpenRouter("google/gemini-helium".into()));
        assert_eq!(route(Model::Gemini("gemini-helium".into()), false, false), Model::OpenRouter("google/gemini-helium".into()));
        let gpt = Model::OpenRouter("openai/gpt-6.3-astra".into());
        assert_eq!(route(gpt.clone(), false, true), Model::OpenAi("gpt-6.3-astra".into()));
        assert_eq!(route(gpt, false, false), Model::OpenRouter("openai/gpt-6.3-astra".into()));
        assert!(matches!(route(Model::OpenRouter("anthropic/claude-opus-5.5".into()), false, false), Model::Claude(_)));
        assert_eq!(route(Model::OpenRouter("anthropic/claude-opus-5.6".into()), false, false), Model::ClaudeId("claude-opus-5-6".into()));
        assert_eq!(Model::parse("claude-opus-5-6"), Ok(Model::ClaudeId("claude-opus-5-6".into())));
        assert!(Model::parse("gpt-x").is_ok() && Model::parse("nonsense").is_err());
        assert_eq!(route(Model::OpenRouter("x-ai/grok-4.7".into()), true, true), Model::OpenRouter("x-ai/grok-4.7".into()));
    }

    #[test]
    fn prices_gemini_calls_from_tokens() {
        assert_eq!(list_price("gemini-helium", 1_000_000, 1_000_000), Some(9.0));
        assert_eq!(list_price("models/gemini-helium", 2_000, 0), Some(0.003));
        assert_eq!(list_price("some-model", 10, 10), None);
    }
}
