use std::{future::Future, pin::Pin, sync::Arc};

use nanocode::{
    Tool,
    tool_contract::{ToolContext, ToolDefinition, ToolInput, ToolOutput, ToolResult},
};
use serde_json::{Value, json};

use crate::{
    app::{App, Turn},
    db::{Message, SearchFilter},
    discord::{Id, rest::File},
    text,
};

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

fn output_schema(name: &str) -> Value {
    let message = json!({
        "type": "object",
        "properties": {
            "at": { "type": "string" },
            "attachments": { "type": "array", "items": { "type": "string" } },
            "author": { "type": "string" },
            "author_id": { "type": "string" },
            "channel": { "type": "string" },
            "message_id": { "type": "string" },
            "reply_to": { "type": ["string", "null"] },
            "text": { "type": "string", "description": "The message, or for search a snippet with matches in **bold**." },
            "url": { "type": "string" },
        },
    });
    match name {
        "discord_search" => json!({ "type": "object", "properties": { "error": { "type": "string" }, "results": { "type": "array", "items": message } } }),
        "discord_read" => json!({ "type": "object", "properties": { "channel": { "type": ["string", "null"] }, "error": { "type": "string" }, "messages": { "type": "array", "items": message } } }),
        "discord_react" => json!({ "type": "object", "properties": { "reacted": { "type": "boolean" } } }),
        "discord_poll" => json!({ "type": "object", "properties": { "message_id": { "type": "string" } } }),
        _ => json!({ "type": "object", "properties": { "attached": { "type": "string" }, "bytes": { "type": "integer" } } }),
    }
}

fn definitions() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "discord_search",
            "Full-text search over messages in this Discord server, limited to channels everyone in the current channel can read. \
             Returns the best matches with their channel, author, time, message_id and link. Leave query empty to list the latest messages that match the filters.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words or \"quoted phrases\"; any word may match, best matches first." },
                    "channel": { "type": "string", "description": "Channel name or id to search in." },
                    "author": { "type": "string", "description": "Author display name, username or user id." },
                    "after": { "type": "string", "description": "ISO date or time; only messages after it." },
                    "before": { "type": "string", "description": "ISO date or time; only messages before it." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": RESULT_LIMIT },
                },
            }),
        ),
        (
            "discord_read",
            "Read messages in order from one channel or thread (default: the current one), such as the conversation around a search hit. \
             Give around to center on a message, or before/after for paging.",
            json!({
                "type": "object",
                "properties": {
                    "channel": { "type": "string", "description": "Channel name or id." },
                    "around": { "type": "string", "description": "A message_id to read around." },
                    "before": { "type": "string", "description": "A message_id or ISO time; read messages before it." },
                    "after": { "type": "string", "description": "A message_id or ISO time; read messages after it." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": RESULT_LIMIT },
                },
            }),
        ),
        (
            "discord_react",
            "Add an emoji reaction to a message in the current channel (default: the message you are answering).",
            json!({
                "type": "object",
                "properties": {
                    "emoji": { "type": "string", "description": "A unicode emoji or a custom emoji as name:id." },
                    "message_id": { "type": "string" },
                },
                "required": ["emoji"],
            }),
        ),
        (
            "discord_poll",
            "Post a native Discord poll in the current channel.",
            json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "maxLength": 300 },
                    "answers": { "type": "array", "items": { "type": "string", "maxLength": 55 }, "minItems": 2, "maxItems": 10 },
                    "hours": { "type": "integer", "minimum": 1, "maximum": 768 },
                    "multiselect": { "type": "boolean" },
                },
                "required": ["question", "answers"],
            }),
        ),
        (
            "attach_file",
            "Attach a workspace file (an image, chart, CSV or document you made) to your reply.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path, or relative to the workspace." },
                    "name": { "type": "string", "description": "File name shown in Discord." },
                },
                "required": ["path"],
            }),
        ),
    ]
}

impl Tool for HostTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        matches!(self.name, "discord_search" | "discord_read")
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

pub async fn call(app: &App, turn: &Turn, name: &str, input: &Value) -> Result<Value, String> {
    match name {
        "discord_search" => search(app, turn, input).await,
        "discord_read" => read(app, turn, input).await,
        "discord_react" => react(app, turn, input).await,
        "discord_poll" => poll(app, turn, input).await,
        "attach_file" => attach(turn, input).await,
        _ => Err(format!("unknown tool {name}")),
    }
}

async fn search(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let allowed = turn.searchable(app);
    let channels = match string(input, "channel") {
        Some(reference) => vec![channel(app, turn, &allowed, reference)?.to_string()],
        None => allowed,
    };
    let authors = match string(input, "author") {
        Some(reference) => {
            let found = app.cache().guild_of(turn.channel).map(|guild| guild.find_members(reference)).unwrap_or_default();
            if found.is_empty() {
                return Ok(json!({ "error": format!("No member matches {reference}") }));
            }
            Some(found)
        }
        None => None,
    };

    let results = app
        .db()
        .search(&SearchFilter {
            after: time(input, "after")?,
            author_ids: authors.as_deref(),
            before: time(input, "before")?,
            channel_ids: &channels,
            limit: limit(input, 20),
            query: string(input, "query"),
        })
        .await?;

    Ok(json!({ "results": results.iter().map(|(message, snippet)| view(app, message, snippet)).collect::<Vec<_>>() }))
}

async fn read(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let allowed = turn.searchable(app);
    let target = match string(input, "channel") {
        Some(reference) => channel(app, turn, &allowed, reference)?,
        None => turn.channel,
    };
    let target_text = target.to_string();
    let count = limit(input, 30);
    let db = app.db();

    let messages = if let Some(around) = string(input, "around") {
        let center = db.message(around).await?;
        let Some(center) = center.filter(|message| message.channel_id == target_text) else {
            return Ok(json!({ "error": format!("No message {around} in that channel") }));
        };
        let half = count.div_ceil(2);
        let mut messages = db.recent(&target_text, None, Some(center.created_at + 1), half).await?;
        messages.extend(db.recent(&target_text, Some(center.created_at), None, count - half).await?);
        messages
    } else {
        let after = point(db, input, "after").await?;
        let before = point(db, input, "before").await?;
        db.recent(&target_text, after, before, count).await?
    };

    let name = app.cache().guild_of(target).and_then(|guild| guild.channel_name(target).map(str::to_owned));
    Ok(json!({ "channel": name, "messages": messages.iter().map(|message| view(app, message, &message.content)).collect::<Vec<_>>() }))
}

async fn react(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let emoji = string(input, "emoji").ok_or("emoji is required")?;
    let message = match string(input, "message_id") {
        Some(id) => id.parse::<Id>().map_err(|_| format!("Not a message id: {id}"))?,
        None => turn.request,
    };
    app.rest.react(turn.channel, message, emoji).await.map_err(|error| error.to_string())?;
    Ok(json!({ "reacted": true }))
}

async fn poll(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let question = string(input, "question").ok_or("question is required")?;
    let answers: Vec<Value> = input["answers"]
        .as_array()
        .ok_or("answers is required")?
        .iter()
        .map(|answer| json!({ "poll_media": { "text": answer.as_str().unwrap_or_default() } }))
        .collect();
    let payload = json!({
        "poll": {
            "allow_multiselect": input["multiselect"].as_bool().unwrap_or(false),
            "answers": answers,
            "duration": input["hours"].as_u64().unwrap_or(24),
            "question": { "text": question },
        },
    });
    let sent = app.rest.send(turn.channel, &payload, &[]).await.map_err(|error| error.to_string())?;
    Ok(json!({ "message_id": sent["id"] }))
}

async fn attach(turn: &Turn, input: &Value) -> Result<Value, String> {
    let path = string(input, "path").ok_or("path is required")?;
    let full = match path.starts_with('/') {
        true => path.to_owned(),
        false => format!("{}/{path}", turn.root.display()),
    };
    let bytes = turn.workspace.read(full.as_bytes()).await?.ok_or(format!("No file at {path}"))?;
    let name = string(input, "name").map(str::to_owned).unwrap_or_else(|| path.rsplit('/').next().unwrap_or("file").to_owned());
    let size = bytes.len();
    turn.files.lock().expect("files lock").push(File { bytes, name: name.clone() });
    Ok(json!({ "attached": name, "bytes": size }))
}

fn channel(app: &App, turn: &Turn, allowed: &[String], reference: &str) -> Result<Id, String> {
    let found = app.cache().guild_of(turn.channel).and_then(|guild| guild.find_channel(reference));
    match found {
        Some(id) if allowed.contains(&id.to_string()) => Ok(id),
        _ => Err(format!("No readable channel {reference} from here")),
    }
}

fn view(app: &App, message: &Message, text: &str) -> Value {
    let guild = message.guild_id.clone().unwrap_or_default();
    let channel_id: Id = message.channel_id.parse().unwrap_or_default();
    let channel = app
        .cache()
        .guild_of(channel_id)
        .and_then(|guild| guild.channel_name(channel_id).map(str::to_owned))
        .unwrap_or_else(|| message.channel_id.clone());
    json!({
        "at": text::timestamp(message.created_at),
        "attachments": message.attachments.iter().map(|file| file.name.as_str()).collect::<Vec<_>>(),
        "author": message.author_name,
        "author_id": message.author_id,
        "channel": channel,
        "message_id": message.id,
        "reply_to": message.reply_to,
        "text": text,
        "url": format!("https://discord.com/channels/{guild}/{}/{}", message.channel_id, message.id),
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

async fn point(db: &crate::db::Db, input: &Value, key: &str) -> Result<Option<i64>, String> {
    if let Some(value) = string(input, key)
        && let Some(message) = db.message(value).await?
    {
        return Ok(Some(message.created_at));
    }
    time(input, key)
}

fn limit(input: &Value, default: usize) -> usize {
    input["limit"].as_u64().map_or(default, |limit| limit.clamp(1, RESULT_LIMIT) as usize)
}
