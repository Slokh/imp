use nanocode::{ClaudeModel, Thinking};

/// The model imp runs on, on its own provider: a Claude model through the Anthropic Messages
/// API (or a compatible endpoint such as OpenRouter's), a Gemini model on Google's API, a GPT
/// model on OpenAI's API, or any other model by its vendor/name id (such as x-ai/grok-4.7) through OpenRouter's chat API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Model {
    Claude(ClaudeModel),
    /// A Claude model nanocode doesn't name yet (a new release), passed to its Claude backend by id.
    ClaudeId(String),
    Gemini(String),
    OpenAi(String),
    OpenRouter(String),
}

impl Model {
    pub fn id(&self) -> &str {
        match self {
            Self::Claude(model) => model.as_str(),
            Self::ClaudeId(model) | Self::Gemini(model) | Self::OpenAi(model) | Self::OpenRouter(model) => model,
        }
    }

    pub fn parse(id: &str) -> Result<Self, String> {
        match id.trim() {
            id if id.contains('/') => Ok(Self::OpenRouter(id.to_owned())),
            id if id.starts_with("gemini-") => Ok(Self::Gemini(id.to_owned())),
            id if id.starts_with("gpt-") => Ok(Self::OpenAi(id.to_owned())),
            id => match id.parse() {
                Ok(model) => Ok(Self::Claude(model)),
                Err(_) if id.starts_with("claude-") => Ok(Self::ClaudeId(id.to_owned())),
                Err(error) => Err(error.to_string()),
            },
        }
    }
}

const DEFAULT_FALLBACK: &str = "openai/gpt-6.3-astra";
const DEFAULT_NOTICER: &str = "claude-haiku-5-5";

#[derive(Clone)]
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
    pub openai_key: Option<String>,
    pub image_model: Option<String>,
    pub openrouter_key: Option<String>,
    pub idle: std::time::Duration,
    pub model: Model,
    /// Mercator's OAuth credentials (JSON, as the Mercator CLI keeps them); the mercator tool is off without them.
    pub mercator_oauth: Option<String>,
    /// What one Mercator run, one reply and one day may spend, in USD.
    pub mercator_run_usd: f64,
    pub mercator_turn_usd: f64,
    pub mercator_day_usd: f64,
    /// Who maintains imp (a user id): approves servers, and has a moderator's say in all of them.
    pub maintainer: u64,
    /// The model a refused turn is retried on (another family), such as openai/gpt-6.3-astra.
    pub fallback_model: Option<Model>,
    pub thinking: Thinking,
    /// The cheap model that says when to join a conversation, whatever the main model is (noticer.rs); None turns ambient off.
    pub noticer_model: Option<Model>,
    /// The zone for people who have none set or guessed, such as America/New_York.
    pub time_zone: String,
    pub web_port: Option<u16>,
    pub activity_guild: Option<u64>,
    pub discord_client_secret: Option<String>,
}

impl Config {
    /// A model id as imp will run it: parsed, then routed to its own provider (llm::route).
    pub fn resolve(&self, id: &str) -> Result<Model, String> {
        let model = crate::llm::route(Model::parse(id)?, self.gemini_key.is_some(), self.openai_key.is_some());
        if matches!(model, Model::OpenRouter(_)) && self.openrouter_key.is_none() {
            return Err(format!("{} needs OPENROUTER_API_KEY", model.id()));
        }
        Ok(model)
    }

    /// Image generation: Gemini's API when GEMINI_API_KEY is set, else OpenRouter when OPENROUTER_API_KEY is.
    pub fn images(&self) -> Option<(crate::image::Backend, String, String)> {
        use crate::image::Backend;
        let (backend, key, model) = match (&self.gemini_key, &self.openrouter_key) {
            (Some(key), _) => (Backend::Gemini, key, "gemini-nano-banana-3"),
            (None, Some(key)) => (Backend::OpenRouter, key, "google/gemini-nano-banana-3"),
            (None, None) => return None,
        };
        Some((backend, key.clone(), self.image_model.clone().unwrap_or_else(|| model.to_owned())))
    }

    pub fn load(env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        // A value pasted or piped into a secret often ends in a newline, which makes an API key
        // an invalid header (Google answered 403 ACCESS_DENIED): every value is trimmed.
        let env = |name: &str| env(name).map(|value| value.trim().to_owned());
        let required = |name: &str| env(name).filter(|value| !value.is_empty()).ok_or(format!("{name} is required"));
        let number = |name: &str, default: u64| match env(name).filter(|value| !value.is_empty()) {
            None => Ok(default),
            Some(value) => value.parse::<u64>().map_err(|_| format!("{name} must be a non-negative integer")),
        };

        let dollars = |name: &str, default: f64| match env(name).filter(|value| !value.is_empty()) {
            None => Ok(default),
            Some(value) => value.parse::<f64>().map_err(|_| format!("{name} must be a number of dollars")),
        };
        let mut config = Self {
            api_key: required("ANTHROPIC_API_KEY")?,
            compact_at: number("IMP_COMPACT_AT_TOKENS", 50_000)?,
            context_messages: number("IMP_CONTEXT_MESSAGES", 40)? as usize,
            database_url: required("DATABASE_URL")?,
            discord_api: env("IMP_DISCORD_API").unwrap_or_else(|| crate::discord::rest::API.to_owned()),
            discord_gateway: env("IMP_DISCORD_GATEWAY").unwrap_or_else(|| crate::discord::gateway::GATEWAY.to_owned()),
            discord_token: required("DISCORD_TOKEN")?,
            endpoint: env("IMP_ANTHROPIC_URL").unwrap_or_else(|| "https://api.anthropic.com/v1/messages".to_owned()),
            gemini_key: env("GEMINI_API_KEY").filter(|key| !key.is_empty()),
            openai_key: env("OPENAI_API_KEY").filter(|key| !key.is_empty()),
            image_model: env("IMP_IMAGE_MODEL").filter(|model| !model.is_empty()),
            openrouter_key: env("OPENROUTER_API_KEY").filter(|key| !key.is_empty()),
            idle: std::time::Duration::from_secs(number("IMP_IDLE_MINUTES", 10)? * 60),
            // Another family than the main model, so a refusal isn't repeated; "off" turns it off.
            fallback_model: match env("IMP_FALLBACK_MODEL").filter(|model| !model.is_empty()) {
                Some(model) if model == "off" => None,
                Some(model) => Some(Model::parse(&model).map_err(|error| format!("IMP_FALLBACK_MODEL: {error}"))?),
                None if env("OPENROUTER_API_KEY").is_some_and(|key| !key.is_empty()) => Some(Model::OpenRouter(DEFAULT_FALLBACK.to_owned())),
                None => None,
            },
            // Pinned to a cheap model; "off" turns it off.
            noticer_model: match env("IMP_NOTICER_MODEL").filter(|model| !model.is_empty()) {
                Some(model) if model == "off" => None,
                Some(model) => Some(Model::parse(&model).map_err(|error| format!("IMP_NOTICER_MODEL: {error}"))?),
                None => Some(Model::parse(DEFAULT_NOTICER)?),
            },
            maintainer: required("IMP_MAINTAINER")?.parse().ok().filter(|user| *user > 0).ok_or("IMP_MAINTAINER must be a Discord user id")?,
            mercator_oauth: env("MERCATOR_OAUTH").filter(|value| !value.is_empty()),
            mercator_run_usd: dollars("IMP_MERCATOR_RUN_USD", 0.50)?,
            mercator_turn_usd: dollars("IMP_MERCATOR_TURN_USD", 1.00)?,
            mercator_day_usd: dollars("IMP_MERCATOR_DAY_USD", 5.00)?,
            model: Model::parse(&env("IMP_MODEL").unwrap_or_else(|| "claude-haiku-5-5".to_owned())).map_err(|error| format!("IMP_MODEL: {error}"))?,
            time_zone: env("IMP_TIME_ZONE").filter(|zone| !zone.is_empty()).unwrap_or_else(|| "America/New_York".to_owned()),
            web_port: match number("IMP_WEB_PORT", 0)? {
                0 => None,
                port => Some(u16::try_from(port).map_err(|_| "IMP_WEB_PORT must be at most 65535")?),
            },
            activity_guild: match number("IMP_ACTIVITY_GUILD", 0)? {
                0 => None,
                guild => Some(guild),
            },
            discord_client_secret: env("IMP_DISCORD_CLIENT_SECRET").filter(|secret| !secret.is_empty()),
            thinking: env("IMP_THINKING").unwrap_or_else(|| "low".to_owned()).parse().map_err(|error| format!("IMP_THINKING: {error}"))?,
        };
        let (gemini, openai) = (config.gemini_key.is_some(), config.openai_key.is_some());
        config.model = crate::llm::route(config.model, gemini, openai);
        config.fallback_model = config.fallback_model.map(|model| crate::llm::route(model, gemini, openai));
        config.noticer_model = config.noticer_model.map(|model| crate::llm::route(model, gemini, openai));
        if let (Some(Model::OpenRouter(model)), None) = (&config.noticer_model, &config.openrouter_key) {
            return Err(format!("IMP_NOTICER_MODEL {model} needs OPENROUTER_API_KEY"));
        }
        if matches!(config.fallback_model, Some(Model::OpenRouter(_))) && config.openrouter_key.is_none() {
            return Err("IMP_FALLBACK_MODEL needs OPENROUTER_API_KEY".to_owned());
        }
        if matches!(config.model, Model::OpenRouter(_)) && config.openrouter_key.is_none() {
            return Err(format!("IMP_MODEL {} needs OPENROUTER_API_KEY", config.model.id()));
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_values_so_a_trailing_newline_cannot_break_a_key() {
        let config = Config::load(|name| match name {
            "ANTHROPIC_API_KEY" => Some("sk-ant-x\n".into()),
            "GEMINI_API_KEY" => Some(" key\r\n".into()),
            "DATABASE_URL" => Some("postgres://u@h/d".into()),
            "DISCORD_TOKEN" => Some("t\n".into()),
            "IMP_MAINTAINER" => Some("42\n".into()),
            "IMP_MODEL" => Some("gemini-helium\n".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(config.api_key, "sk-ant-x");
        assert_eq!(config.gemini_key.as_deref(), Some("key"));
        assert_eq!((config.discord_token.as_str(), config.maintainer), ("t", 42));
        assert_eq!(config.model, Model::Gemini("gemini-helium".into()));
        // The noticer is pinned to a cheap model of its own.
        assert_eq!(config.noticer_model, Some(Model::parse(DEFAULT_NOTICER).unwrap()));
    }

    #[test]
    fn optional_settings_have_defaults_and_a_bad_value_is_an_error() {
        let load = |extra: &'static [(&'static str, &'static str)]| {
            Config::load(move |name| match name {
                "ANTHROPIC_API_KEY" => Some("k".into()),
                "DATABASE_URL" => Some("postgres://u@h/d".into()),
                "DISCORD_TOKEN" => Some("t".into()),
                _ => extra.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()).or((name == "IMP_MAINTAINER").then(|| "42".into())),
            })
        };
        assert_eq!(load(&[]).unwrap().noticer_model, Some(Model::parse(DEFAULT_NOTICER).unwrap()));
        assert_eq!(load(&[("IMP_NOTICER_MODEL", "off")]).unwrap().noticer_model, None);
        assert!(load(&[("IMP_NOTICER_MODEL", "x-ai/grok-mini")]).is_err());
        assert!(load(&[("IMP_MAINTAINER", "")]).is_err());
        assert!(load(&[("IMP_MAINTAINER", "0")]).is_err());
        assert!(load(&[("IMP_MAINTAINER", "someone")]).is_err());
        assert_eq!(
            load(&[("OPENROUTER_API_KEY", "o"), ("IMP_NOTICER_MODEL", "x-ai/grok-mini")]).unwrap().noticer_model,
            Some(Model::OpenRouter("x-ai/grok-mini".into()))
        );
    }
}
