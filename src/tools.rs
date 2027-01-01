mod definitions;
mod events;
mod files;
mod memory;
mod messages;
mod profile;
mod reports;
mod schedules;

use std::{future::Future, pin::Pin, sync::Arc};

use nanocode::{
    Tool,
    tool_contract::{ToolContext, ToolDefinition, ToolInput, ToolOutput, ToolResult},
};
use serde_json::{Value, json};

use crate::{
    app::{App, Turn},
    db::{Author, Message},
    discord::{Id, cache::Readable},
    text,
};

pub use definitions::{BRIEF, WORKSPACE};
use definitions::{brief, definitions, output_schema};
use events::{event, poll};
use files::{attach, attachment, avatar, crop_image, fetch_url, image};
use memory::{memory, store, zone};
use messages::{ask, own_message, react, read, search, sql};
use profile::{emoji, profile};
use reports::{debug, report_issue};
use schedules::schedule;

const RESULT_LIMIT: u64 = 50;

#[derive(Clone)]
pub struct HostTool {
    app: Arc<App>,
    definition: ToolDefinition,
    name: &'static str,
}

pub fn all(app: &Arc<App>) -> Vec<HostTool> {
    definitions()
        .into_iter()
        .filter(|(name, _, _)| *name != "generate_image" || app.images.is_some())
        .filter(|(name, _, _)| *name != "mercator" || app.mercator.get().is_some())
        .filter(|(name, _, _)| {
            !matches!(*name, "publish" | "imprint_guide" | "imprint_list" | "imprint_state" | "imprint_checkout" | "imprint_errors")
                || app.imprints.get().is_some()
        })
        .map(
            |(name, description, parameters)| {
                if BRIEF.contains(&name) { brief(name, description, parameters) } else { (name, description.to_owned(), parameters) }
            },
        )
        .map(|(name, description, parameters)| HostTool {
            app: Arc::clone(app),
            definition: serde_json::from_value(json!({
                "type": "function",
                "name": name,
                "description": description,
                "strict": false,
                "parameters": parameters,
                "output_schema": output_schema(name),
            }))
            .expect("tool definitions are valid"),
            name,
        })
        .collect()
}

impl Tool for HostTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        matches!(self.name, "discord_search" | "discord_read" | "discord_sql")
    }

    fn execute<'tool, 'context, 'call>(
        &'tool self,
        input: ToolInput,
        context: ToolContext<'context>,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'call>>
    where
        'tool: 'call,
        'context: 'call,
        Self: 'call,
    {
        let session = context.session_id().to_owned();
        Box::pin(async move {
            let arguments = match input {
                ToolInput::Freeform(text) => Value::String(text),
                function => function.decode_json::<Value>()?,
            };
            let Some(turn) = self.app.turn(&session) else {
                return Ok(ToolOutput::error("No Discord turn is running in this session"));
            };
            Ok(match call(&self.app, &turn, self.name, &arguments).await {
                Ok(value) => ToolOutput::json(&value),
                Err(error) => ToolOutput::error(error),
            })
        })
    }
}

/// The same call failing this often in one turn is refused, so a stuck loop stops early.
const SAME_FAILURES: u32 = 5;

pub async fn call(app: &App, turn: &Turn, name: &str, input: &Value) -> Result<Value, String> {
    let key = crate::agent::fingerprint(&format!("{name}\n{input}"));
    if turn.failures.lock().expect("failures lock").get(&key).copied().unwrap_or(0) >= SAME_FAILURES {
        crate::log(json!({ "event": "tool.repeated_failure", "tool": name, "request": turn.request }));
        return Err(format!("This exact {name} call already failed {SAME_FAILURES} times this turn. Change the input or answer without it."));
    }
    let result = dispatch(app, turn, name, input).await;
    if result.is_err() {
        *turn.failures.lock().expect("failures lock").entry(key).or_insert(0) += 1;
    }
    result
}

async fn dispatch(app: &App, turn: &Turn, name: &str, input: &Value) -> Result<Value, String> {
    match name {
        "publish" => crate::imprints::publish(app, turn, input).await,
        "imprint_guide" => Ok(json!({ "guide": include_str!("imprints/guide.md") })),
        "imprint_list" => crate::imprints::list(app, turn, input).await,
        "imprint_state" => crate::imprints::shared_state(app, turn, input).await,
        "imprint_checkout" => crate::imprints::checkout(app, turn, input).await,
        "imprint_errors" => crate::imprints::errors(app, turn, input).await,
        "discord_search" => search(app, turn, input).await,
        "discord_read" => read(app, turn, input).await,
        "discord_sql" => sql(app, turn, input).await,
        "discord_ask" => ask(app, turn, input).await,
        "discord_attachment" => attachment(app, turn, input).await,
        "discord_avatar" => avatar(app, turn, input).await,
        "generate_image" => image(app, turn, input).await,
        "discord_react" => react(app, turn, input).await,
        "discord_poll" => poll(app, turn, input).await,
        "discord_event" => event(app, turn, input).await,
        "discord_profile" => profile(app, turn, input).await,
        "discord_message" => own_message(app, turn, input).await,
        "discord_emoji" => emoji(app, turn, input).await,
        "server_memory" => memory(app, turn, input).await,
        "server_store" => store(app, turn, input).await,
        "time_zone" => zone(app, turn, input).await,
        "schedule" => schedule(app, turn, input).await,
        "fetch_url" => fetch_url(turn, input).await,
        "report_issue" => report_issue(app, turn, input).await,
        "server_settings" => {
            let user = requester(app, turn).await.and_then(|person| person.author_id.parse().ok());
            crate::settings::ask(app, turn, user, input).await
        }
        "switch_model" => switch_model(app, turn, input).await,
        "imp_debug" => debug(app, turn, input).await,
        "attach_file" => attach(turn, input).await,
        "crop_image" => crop_image(app, turn, input).await,
        "mercator" => match app.mercator.get() {
            Some(mercator) => mercator.call(app, turn, input).await,
            None => Err("Mercator isn't connected".into()),
        },
        _ => Err(format!("unknown tool {name}")),
    }
}

fn server(app: &App, turn: &Turn) -> Result<Id, String> {
    Ok(app.cache().guild_of(turn.channel).ok_or("This channel is in no server")?.id)
}

/// The channel a post goes to: one named in channel that the asker can post in, or this one.
async fn target(app: &App, turn: &Turn, input: &Value) -> Result<Id, String> {
    let Some(reference) = string(input, "channel") else { return Ok(turn.channel) };
    let asker = requester(app, turn).await.ok_or("Only a message from someone can post in another channel")?;
    let asker: Id = asker.author_id.parse().map_err(|_| "bad author id")?;
    let cache = app.cache();
    let guild = cache.guild_of(turn.channel).ok_or("This channel is in no server")?;
    match guild.find_channel(reference) {
        Some(id) if id == turn.channel => Ok(id),
        Some(id) if cache.can_post(guild, id, asker) => Ok(id),
        Some(_) => Err(format!("The person asking can't post in {reference}")),
        None => Err(format!("No channel {reference} here")),
    }
}

/// Who asked for this turn: whoever filled in its form, or wrote the message it answers; None for a turn nobody started.
async fn requester(app: &App, turn: &Turn) -> Option<Author> {
    if let Some(asker) = turn.asker {
        let name = app.cache().guild(turn.guild).and_then(|guild| guild.member_name(asker)).unwrap_or_default().to_owned();
        return Some(Author { author_id: asker.to_string(), author_name: name });
    }
    if turn.request == 0 {
        return None;
    }
    app.db().author(&turn.guild.to_string(), &turn.request.to_string()).await.ok().flatten()
}

/// Whom this turn acts for: whoever asked, or for a scheduled turn the schedule's author.
async fn on_behalf(app: &App, turn: &Turn) -> Option<String> {
    match requester(app, turn).await {
        Some(asker) => Some(asker.author_id),
        None => app.scheduled(&turn.session).map(|scheduled| scheduled.author_id),
    }
}

/// The members of this server a user_id, @mention or name may mean.
fn members(app: &App, turn: &Turn, reference: &str) -> Vec<String> {
    app.cache().guild_of(turn.channel).map(|guild| guild.find_members(reference)).unwrap_or_default()
}

/// The person a call names, or whoever asked.
async fn person(app: &App, turn: &Turn, reference: Option<&str>) -> Result<String, String> {
    match reference {
        Some(reference) => member(app, turn, reference),
        None => Ok(requester(app, turn).await.ok_or("No one asked in this turn; name the person")?.author_id),
    }
}

/// One member of this server by user_id, @mention or name.
fn member(app: &App, turn: &Turn, reference: &str) -> Result<String, String> {
    match members(app, turn, reference).as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("No member matches {reference}")),
        _ => Err(format!("More than one member matches {reference}; give their user_id")),
    }
}

/// A list of strings in the input.
fn strings(input: &Value, key: &str) -> Vec<String> {
    input[key].as_array().into_iter().flatten().filter_map(|item| item.as_str().map(str::to_owned)).collect()
}

/// The refusal a tool returns when a boundary of this kind protects this person now (memory::refusal).
/// A failed read refuses too: a boundary someone set must not lapse because the database hiccuped.
async fn held(app: &App, turn: &Turn, person: Option<&str>, kind: crate::memory::Kind) -> Option<&'static str> {
    let person = person?;
    let guild = app.cache().guild_of(turn.channel).map(|guild| guild.id.to_string())?;
    let now = crate::agent::now();
    let refused = match app.db().boundaries(&guild, &[person.to_owned()], now).await {
        Ok(found) => crate::memory::refusal(&found, Some(person), kind, now),
        Err(_) => Some(kind.refusal()),
    };
    if refused.is_some() {
        crate::log(json!({ "event": "boundary.held", "kind": kind.as_str(), "request": turn.request }));
    }
    refused
}

/// Says which model imp runs on, or switches it for the maintainer: the choice is saved and
/// imp restarts after this turn's reply to load it, unless it already runs on it.
async fn switch_model(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let current = app.config.model.id().to_owned();
    if string(input, "action") != Some("switch") {
        return Ok(json!({ "model": current, "switched": false }));
    }
    if !by_maintainer(app, turn).await {
        return Err("Only the maintainer can switch the model".into());
    }
    let wanted = string(input, "model").ok_or("model is required to switch")?.trim();
    let saved = if wanted == "default" {
        String::new()
    } else {
        let model = app.config.resolve(wanted)?;
        match crate::llm::openrouter_models().await {
            Ok(listed) => {
                if let Some(why) = crate::llm::unusable(&model, &listed) {
                    return Err(why);
                }
            }
            Err(error) if matches!(model, crate::config::Model::OpenRouter(_)) => return Err(error),
            Err(_) => {}
        }
        model.id().to_owned()
    };
    app.db().save_setting("model", &saved).await?;
    if saved == current {
        return Ok(json!({ "model": current, "switched": false }));
    }
    let _ = app.restart.set(turn.request);
    let model = if saved.is_empty() { "the deploy default".to_owned() } else { saved };
    crate::log(json!({ "event": "model.switched", "from": current, "to": model, "request": turn.request }));
    Ok(json!({ "model": model, "switched": true }))
}

/// Whether the person this turn answers is imp's maintainer.
async fn by_maintainer(app: &App, turn: &Turn) -> bool {
    requester(app, turn).await.is_some_and(|message| message.author_id == app.config.maintainer.to_string())
}

/// Whether the person this turn answers is imp's admin in its server.
async fn by_admin(app: &App, turn: &Turn) -> bool {
    match requester(app, turn).await.and_then(|message| message.author_id.parse().ok()) {
        Some(user) => app.admin(turn.guild, user).await,
        None => false,
    }
}

fn channel(app: &App, turn: &Turn, allowed: &Readable, reference: &str) -> Result<Id, String> {
    let found = app.cache().guild_of(turn.channel).and_then(|guild| guild.find_channel(reference));
    match found {
        Some(id) if allowed.contains(&id.to_string()) => Ok(id),
        // The same words whether it is hidden or missing, so asking doesn't reveal a private channel.
        _ => Err(format!(
            "No channel {reference} that everyone who can read this one can also read. It may not exist, or it may be limited to fewer people: then it can only be used by asking there"
        )),
    }
}

fn channel_name(app: &App, id: Id) -> Option<String> {
    app.cache().guild_of(id).and_then(|guild| guild.channel_name(id).map(str::to_owned))
}

fn view(app: &App, message: &Message, text: &str) -> Value {
    let channel_id: Id = message.channel_id.parse().unwrap_or_default();
    let channel = channel_name(app, channel_id).unwrap_or_else(|| message.channel_id.clone());
    json!({
        "at": text::timestamp(message.created_at),
        "attachments": message.attachments.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(),
        "author": message.author_name,
        "author_id": message.author_id,
        "channel": channel,
        "message_id": message.id,
        "reply_to": message.reply_to,
        "text": text,
        "url": format!("https://discord.com/channels/{}/{}/{}", message.guild_id, message.channel_id, message.id),
    })
}

fn string<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input[key].as_str().map(str::trim).filter(|value| !value.is_empty())
}

fn time(input: &Value, key: &str) -> Result<Option<i64>, String> {
    match string(input, key) {
        None => Ok(None),
        Some(value) => text::parse_time(value).map(Some).ok_or(format!("Not a date or time: {value}")),
    }
}

fn limit(input: &Value, default: usize) -> usize {
    input["limit"].as_u64().map_or(default, |limit| limit.clamp(1, RESULT_LIMIT) as usize)
}
