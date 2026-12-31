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

/// The keys that would run a model routed to OpenRouter: its own provider's, when it has one, or OpenRouter's.
fn keys(model: &Model) -> &'static str {
    match model.id().split_once('/') {
        Some(("anthropic", _)) => "ANTHROPIC_API_KEY or OPENROUTER_API_KEY",
        Some(("google", name)) if name.starts_with("gemini-") => "GEMINI_API_KEY or OPENROUTER_API_KEY",
        Some(("openai", name)) if name.starts_with("gpt-") => "OPENAI_API_KEY or OPENROUTER_API_KEY",
        _ => "OPENROUTER_API_KEY",
    }
}

const DEFAULT_FALLBACK: &str = "openai/gpt-6.3-astra";

#[derive(Clone)]
pub struct Config {
    pub anthropic_key: Option<String>,
    pub compact_at: u64,
    pub context_messages: usize,
    pub database_url: String,
    pub discord_api: String,
    pub discord_gateway: String,
    pub discord_token: String,
    pub endpoint: String,
    /// Turns on 3D models to print (generate_model).
    pub fal_key: Option<String>,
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
    /// The zone for people who have none set or guessed, such as America/New_York.
    pub time_zone: String,
    pub web_port: Option<u16>,
    pub discord_client_secret: Option<String>,
    /// Where new reports go (reports.rs); they only stay in the database without it.
    pub reports_hook: Option<crate::reports::Hook>,
}

impl Config {
    /// Who bills imp for a model's calls.
    pub fn provider(&self, model: &Model) -> &'static str {
        match model {
            Model::Claude(_) | Model::ClaudeId(_) if self.endpoint.contains("openrouter.ai") => crate::spend::OPENROUTER,
            Model::Claude(_) | Model::ClaudeId(_) => crate::spend::ANTHROPIC,
            Model::Gemini(_) => crate::spend::GOOGLE,
            Model::OpenAi(_) => crate::spend::OPENAI,
            Model::OpenRouter(_) => crate::spend::OPENROUTER,
        }
    }

    /// A model id as imp will run it: parsed, then routed to its own provider (llm::route).
    pub fn resolve(&self, id: &str) -> Result<Model, String> {
        let model = crate::llm::route(Model::parse(id)?, self.anthropic_key.is_some(), self.gemini_key.is_some(), self.openai_key.is_some());
        if matches!(model, Model::OpenRouter(_)) && self.openrouter_key.is_none() {
            return Err(format!("{} needs {}", model.id(), keys(&model)));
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
            anthropic_key: env("ANTHROPIC_API_KEY").filter(|key| !key.is_empty()),
            compact_at: number("IMP_COMPACT_AT_TOKENS", 50_000)?,
            context_messages: number("IMP_CONTEXT_MESSAGES", 40)? as usize,
            database_url: required("DATABASE_URL")?,
            discord_api: env("IMP_DISCORD_API").unwrap_or_else(|| crate::discord::rest::API.to_owned()),
            discord_gateway: env("IMP_DISCORD_GATEWAY").unwrap_or_else(|| crate::discord::gateway::GATEWAY.to_owned()),
            discord_token: required("DISCORD_TOKEN")?,
            endpoint: env("IMP_ANTHROPIC_URL").unwrap_or_else(|| "https://api.anthropic.com/v1/messages".to_owned()),
            fal_key: env("FAL_KEY").filter(|key| !key.is_empty()),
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
            discord_client_secret: env("IMP_DISCORD_CLIENT_SECRET").filter(|secret| !secret.is_empty()),
            reports_hook: env("IMP_REPORTS_HOOK").filter(|hook| !hook.is_empty()).map(|hook| crate::reports::Hook::parse(&hook)).transpose()?,
            thinking: env("IMP_THINKING").unwrap_or_else(|| "low".to_owned()).parse().map_err(|error| format!("IMP_THINKING: {error}"))?,
        };
        let (claude, gemini, openai) = (config.anthropic_key.is_some(), config.gemini_key.is_some(), config.openai_key.is_some());
        config.model = crate::llm::route(config.model, claude, gemini, openai);
        config.fallback_model = config.fallback_model.map(|model| crate::llm::route(model, claude, gemini, openai));
        if let Some(model @ Model::OpenRouter(_)) = &config.fallback_model
            && config.openrouter_key.is_none()
        {
            return Err(format!("IMP_FALLBACK_MODEL {} needs {}", model.id(), keys(model)));
        }
        if matches!(config.model, Model::OpenRouter(_)) && config.openrouter_key.is_none() {
            return Err(format!("IMP_MODEL {} needs {}", config.model.id(), keys(&config.model)));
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
        assert_eq!(config.anthropic_key.as_deref(), Some("sk-ant-x"));
        assert_eq!(config.gemini_key.as_deref(), Some("key"));
        assert_eq!((config.discord_token.as_str(), config.maintainer), ("t", 42));
        assert_eq!(config.model, Model::Gemini("gemini-helium".into()));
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
        assert!(load(&[("IMP_MAINTAINER", "")]).is_err());
        assert!(load(&[("IMP_MAINTAINER", "0")]).is_err());
        assert!(load(&[("IMP_MAINTAINER", "someone")]).is_err());
    }

    #[test]
    fn a_model_needs_only_a_key_that_runs_it() {
        let load = |model: &'static str, key: &'static str| {
            Config::load(move |name| match name {
                "DATABASE_URL" => Some("postgres://u@h/d".into()),
                "DISCORD_TOKEN" => Some("t".into()),
                "IMP_MAINTAINER" => Some("42".into()),
                "IMP_MODEL" => Some(model.into()),
                name => (name == key).then(|| "k".into()),
            })
        };
        assert_eq!(load("google/gemini-helium", "GEMINI_API_KEY").unwrap().model, Model::Gemini("gemini-helium".into()));
        assert_eq!(load("gpt-6.3-astra", "OPENAI_API_KEY").unwrap().model, Model::OpenAi("gpt-6.3-astra".into()));
        assert!(matches!(load("claude-opus-5-5", "ANTHROPIC_API_KEY").unwrap().model, Model::Claude(_)));
        assert_eq!(load("claude-opus-5-5", "OPENROUTER_API_KEY").unwrap().model, Model::OpenRouter("anthropic/claude-opus-5.5".into()));
        let error = load("claude-opus-5-5", "GEMINI_API_KEY").err().unwrap();
        assert!(error.ends_with("needs ANTHROPIC_API_KEY or OPENROUTER_API_KEY"), "{error}");
        assert!(load("google/gemini-helium", "GEMINI_API_KEY").unwrap().resolve("claude-opus-5-5").is_err());
    }
}
