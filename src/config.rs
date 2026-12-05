use nanocode::{ClaudeModel, Thinking};

pub struct Config {
    pub api_key: String,
    pub compact_at: u64,
    pub context_messages: usize,
    pub database_url: String,
    pub discord_api: String,
    pub discord_gateway: String,
    pub discord_token: String,
    pub endpoint: String,
    pub gemini_key: Option<String>,
    pub image_model: Option<String>,
    pub openrouter_key: Option<String>,
    pub idle: std::time::Duration,
    pub model: ClaudeModel,
    pub search_model: String,
    pub thinking: Thinking,
}

impl Config {
    /// Image generation: Gemini's API when GEMINI_API_KEY is set, else OpenRouter when OPENROUTER_API_KEY is.
    pub fn images(&self) -> Option<(crate::image::Backend, String, String)> {
        use crate::image::Backend;
        let (backend, key, model) = match (&self.gemini_key, &self.openrouter_key) {
            (Some(key), _) => (Backend::Gemini, key, "gemini-3.1-flash-image"),
            (None, Some(key)) => (Backend::OpenRouter, key, "google/gemini-3.1-flash-image"),
            (None, None) => return None,
        };
        Some((backend, key.clone(), self.image_model.clone().unwrap_or_else(|| model.to_owned())))
    }

    pub fn load(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let required = |name: &str| env(name).filter(|value| !value.is_empty()).ok_or(format!("{name} is required"));
        let number = |name: &str, default: u64| match env(name).filter(|value| !value.is_empty()) {
            None => Ok(default),
            Some(value) => value.parse::<u64>().map_err(|_| format!("{name} must be a non-negative integer")),
        };

        Ok(Self {
            api_key: required("ANTHROPIC_API_KEY")?,
            compact_at: number("IMP_COMPACT_AT_TOKENS", 50_000)?,
            context_messages: number("IMP_CONTEXT_MESSAGES", 40)? as usize,
            database_url: required("DATABASE_URL")?,
            discord_api: env("IMP_DISCORD_API").unwrap_or_else(|| crate::discord::rest::API.to_owned()),
            discord_gateway: env("IMP_DISCORD_GATEWAY").unwrap_or_else(|| crate::discord::gateway::GATEWAY.to_owned()),
            discord_token: required("DISCORD_TOKEN")?,
            endpoint: env("IMP_ANTHROPIC_URL").unwrap_or_else(|| "https://api.anthropic.com/v1/messages".to_owned()),
            gemini_key: env("GEMINI_API_KEY").filter(|key| !key.is_empty()),
            image_model: env("IMP_IMAGE_MODEL").filter(|model| !model.is_empty()),
            openrouter_key: env("OPENROUTER_API_KEY").filter(|key| !key.is_empty()),
            idle: std::time::Duration::from_secs(number("IMP_IDLE_MINUTES", 10)? * 60),
            model: env("IMP_MODEL")
                .unwrap_or_else(|| "claude-haiku-5-5".to_owned())
                .parse()
                .map_err(|error| format!("IMP_MODEL: {error}"))?,
            search_model: env("IMP_SEARCH_MODEL").unwrap_or_else(|| "claude-sonnet-4-6".to_owned()),
            thinking: env("IMP_THINKING")
                .unwrap_or_else(|| "low".to_owned())
                .parse()
                .map_err(|error| format!("IMP_THINKING: {error}"))?,
        })
    }
}
