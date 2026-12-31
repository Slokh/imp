//! What imp spends. Every call that costs money becomes one row of the spend table as soon as its
//! answer arrives, so a restart, a retry or a failed reply can't lose it, and every total comes from there.

use std::time::Duration;

use nanocode_http::RequestBuilder;
use serde_json::{Value, json};

use crate::{
    db::{Db, PendingTurn},
    llm::{Usage, list_price, openrouter_id},
};

/// A day of spending, in UTC: every limit is for one.
pub const DAY: i64 = 24 * 3_600_000;

pub const ANTHROPIC: &str = "anthropic";
pub const FAL: &str = "fal";
pub const GOOGLE: &str = "google";
pub const MERCATOR: &str = "mercator";
pub const OPENAI: &str = "openai";
pub const OPENROUTER: &str = "openrouter";

/// What a call was for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Reply,
    /// Summing up a long reply chain so it can go on.
    Compaction,
    WebSearch,
    ReadPage,
    /// discord_ask's readers.
    History,
    Image,
    Model3d,
    Mercator,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::Compaction => "compaction",
            Self::WebSearch => "web_search",
            Self::ReadPage => "read_page",
            Self::History => "history",
            Self::Image => "image",
            Self::Model3d => "model_3d",
            Self::Mercator => "mercator",
        }
    }
}

/// What a call cost in USD, by how it is known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cost {
    /// The provider said so.
    Charged(f64),
    /// Its tokens at the model's list price.
    Listed(f64),
    /// What Mercator quoted, until the job says what it paid.
    Quoted(f64),
    Unknown,
}

impl Cost {
    /// What the provider says it charged, or else the list price.
    pub fn of(charged: Option<f64>, model: &str, usage: Usage) -> Self {
        match charged {
            Some(usd) => Self::Charged(usd),
            None => list_price(model, usage).map_or(Self::Unknown, Self::Listed),
        }
    }

    pub const fn usd(self) -> Option<f64> {
        match self {
            Self::Charged(usd) | Self::Listed(usd) | Self::Quoted(usd) => Some(usd),
            Self::Unknown => None,
        }
    }

    pub const fn basis(self) -> &'static str {
        match self {
            Self::Charged(_) => "charged",
            Self::Listed(_) => "list",
            Self::Quoted(_) => "quote",
            Self::Unknown => "",
        }
    }
}

/// One paid call.
pub struct Call<'a> {
    /// Names the call, when it could be reported twice.
    pub id: Option<&'a str>,
    pub kind: Kind,
    pub provider: &'a str,
    /// The model, or the endpoints a Mercator run called.
    pub model: &'a str,
    pub usage: Usage,
    pub cost: Cost,
}

/// The turn a call is made for.
#[derive(Clone)]
pub struct Spend {
    db: Db,
    pub guild: String,
    pub channel: String,
    pub thread: String,
    pub request: String,
}

impl Spend {
    pub fn new(db: &Db, turn: &PendingTurn) -> Self {
        Self {
            db: db.clone(),
            guild: turn.guild_id.clone(),
            channel: turn.channel_id.clone(),
            thread: turn.thread_id.clone(),
            request: turn.request_id.clone(),
        }
    }

    pub async fn record(&self, call: Call<'_>) {
        let model = openrouter_id(call.model);
        crate::log(json!({ "event": "spend", "request": self.request, "kind": call.kind.as_str(), "model": model, "usd": call.cost.usd() }));
        if let Err(error) = self.db.save_spend(self, &Call { model: &model, ..call }, crate::agent::now()).await {
            crate::log(json!({ "event": "spend.unsaved", "request": self.request, "kind": call.kind.as_str(), "usd": call.cost.usd(), "error": error }));
        }
    }

    /// Sends one model call outside a reply's own run and records what it cost. `read` finds what the
    /// provider charged, when it says, and the tokens. A refused call costs nothing; one that got no
    /// readable answer may have, so it is recorded at an unknown price.
    pub async fn ask(
        &self,
        kind: Kind,
        (provider, model): (&'static str, &str),
        limit: Duration,
        request: RequestBuilder,
        read: impl Fn(&Value) -> (Option<f64>, Usage),
    ) -> Result<(Value, Cost), String> {
        let reply = async {
            let (status, text) = exchange(request, limit).await?;
            if !(200..300).contains(&status) {
                return Err(Failed::unpaid(format!("HTTP {status}: {}", text.chars().take(300).collect::<String>())));
            }
            serde_json::from_str::<Value>(&text).map_err(Failed::unsure)
        }
        .await;
        let (usage, cost) = match &reply {
            Ok(reply) => match read(reply) {
                // OpenRouter always says what it charged. Without that, its web plugin's fee would go missing from a list price.
                (None, usage) if provider == OPENROUTER => (usage, Cost::Unknown),
                (charged, usage) => (usage, Cost::of(charged, model, usage)),
            },
            Err(failed) if failed.unsure => (Usage::default(), Cost::Unknown),
            Err(failed) => return Err(failed.message.clone()),
        };
        self.record(Call { id: None, kind, provider, model, usage, cost }).await;
        reply.map(|reply| (reply, cost)).map_err(|failed| failed.message)
    }

    /// Evens a run's calls up with what the provider says the whole run cost.
    pub async fn settle(&self, key: &str, (provider, model): (&str, &str), total: f64) {
        if let Err(error) = self.db.settle_spend(self, key, (provider, &openrouter_id(model)), total, crate::agent::now()).await {
            crate::log(json!({ "event": "spend.unsettled", "request": self.request, "usd": total, "error": error }));
        }
    }

    /// What a Mercator job says it paid, when its run was saved at the quoted price.
    pub async fn paid(&self, job: &str, usd: f64) {
        if let Err(error) = self.db.pay_spend(&self.guild, job, usd).await {
            crate::log(json!({ "event": "spend.unsaved", "request": self.request, "kind": "mercator", "usd": usd, "error": error }));
        }
    }

    /// Drops a Mercator run saved at an unknown price once its job is known.
    pub async fn found(&self, id: &str) {
        let _ = self.db.drop_unknown_spend(&self.guild, id).await;
    }
}

/// Why a paid call gave no answer, and whether it may have been charged for anyway.
pub struct Failed {
    pub message: String,
    pub unsure: bool,
}

impl Failed {
    pub fn unpaid(message: impl ToString) -> Self {
        Self { message: message.to_string(), unsure: false }
    }

    pub fn unsure(message: impl ToString) -> Self {
        Self { message: message.to_string(), unsure: true }
    }
}

/// Sends a request and reads its whole answer.
pub async fn exchange(request: RequestBuilder, limit: Duration) -> Result<(u16, String), Failed> {
    let response = nanocode_executor::timeout(limit, request.send())
        .await
        .map_err(|_| Failed::unsure(format!("timed out after {} seconds", limit.as_secs())))?
        .map_err(|error| Failed { unsure: !error.is_connect(), message: error.to_string() })?;
    let status = response.status().as_u16();
    Ok((status, response.text().await.map_err(Failed::unsure)?))
}
