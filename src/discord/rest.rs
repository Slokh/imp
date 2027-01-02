use std::time::Duration;

use nanocode_http::{Client, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use twilight_model::channel::{Channel, Message};

use super::{Id, components};
use crate::text;

const SUPPRESS_EMBEDS: u64 = 1 << 2;

pub const API: &str = "https://discord.com/api/v10";
const ATTEMPTS: usize = 5;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub struct File {
    pub bytes: Vec<u8>,
    pub name: String,
    /// Hidden behind Discord's spoiler cover until tapped.
    pub spoiler: bool,
}

pub struct Rest {
    api: String,
    client: Client,
    token: String,
}

enum Body<'a> {
    Empty,
    Json(&'a Value),
    Multipart(&'a Value, &'a [File]),
}

/// An interaction's token can post as imp for a while, so it stays out of errors and logs.
fn without(Error(error): Error, token: &str) -> Error {
    Error(error.replace(token, "<token>"))
}

impl Rest {
    pub fn new(token: &str, api: &str) -> Result<Self> {
        let client = Client::builder().user_agent("DiscordBot (https://github.com/Slokh/imp, 0.1)").build().map_err(|error| Error(error.to_string()))?;
        Ok(Self { api: api.trim_end_matches('/').to_owned(), client, token: token.to_owned() })
    }

    /// Sends a request, waiting out rate limits and retrying Discord's own failures
    /// (5xx or no response). Every write imp retries is safe to repeat: reactions and
    /// typing are idempotent and messages carry a nonce.
    async fn call(&self, method: Method, path: &str, body: Body<'_>) -> Result<Value> {
        self.call_with(method, path, body, true).await
    }

    /// Like call; a write that isn't safe to repeat (no nonce) only waits out rate limits,
    /// and fails instead of retrying when Discord errors or doesn't answer.
    async fn call_with(&self, method: Method, path: &str, body: Body<'_>, repeatable: bool) -> Result<Value> {
        let mut failure = String::new();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 && !failure.is_empty() {
                if !repeatable {
                    return Err(Error(failure));
                }
                nanocode_executor::sleep(Duration::from_millis(500 << attempt)).await;
            }
            let mut request = self.client.request(method.clone(), format!("{}{path}", self.api)).header("authorization", format!("Bot {}", self.token));
            request = match &body {
                Body::Empty => request,
                Body::Json(value) => request.json(value),
                Body::Multipart(payload, files) => {
                    let (boundary, bytes) = multipart(payload, files);
                    request.header("content-type", format!("multipart/form-data; boundary={boundary}")).body(bytes)
                }
            };

            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => {
                    failure = error.to_string();
                    continue;
                }
            };
            let status = response.status();
            let text = match response.text().await {
                Ok(text) => text,
                Err(error) => {
                    failure = error.to_string();
                    continue;
                }
            };
            if status.is_server_error() {
                failure = format!("{method} {path} returned {status}");
                continue;
            }
            failure.clear();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let wait = serde_json::from_str::<Value>(&text).ok().and_then(|value| value["retry_after"].as_f64()).unwrap_or(1.0);
                nanocode_executor::sleep(Duration::from_secs_f64(wait.max(0.05))).await;
                continue;
            }
            if !status.is_success() {
                return Err(Error(format!("{method} {path} returned {status}: {text}")));
            }
            if text.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text).map_err(|error| Error(error.to_string()));
        }
        Err(Error(if failure.is_empty() { format!("{method} {path} stayed rate limited") } else { failure }))
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let value = self.call(Method::GET, path, Body::Empty).await?;
        serde_json::from_value(value).map_err(|error| Error(error.to_string()))
    }

    /// Posts a message. Link embeds stay collapsed (SUPPRESS_EMBEDS), so a reply
    /// that cites links doesn't fill the channel with previews.
    pub async fn send(&self, channel: Id, payload: &Value, files: &[File]) -> Result<Value> {
        let path = format!("/channels/{channel}/messages");
        let mut payload = payload.clone();
        // A forward shows its message as it is.
        if payload["message_reference"]["type"] != 1 {
            payload["flags"] = (payload["flags"].as_u64().unwrap_or(0) | SUPPRESS_EMBEDS).into();
        }
        let payload = &payload;
        match files.is_empty() {
            true => self.call(Method::POST, &path, Body::Json(payload)).await,
            false => self.call(Method::POST, &path, Body::Multipart(payload, files)).await,
        }
    }

    /// Messages someone privately.
    pub async fn send_private(&self, user: Id, payload: &Value) -> Result<Value> {
        let opened = self.call(Method::POST, "/users/@me/channels", Body::Json(&json!({ "recipient_id": user.to_string() }))).await?;
        let channel = opened["id"].as_str().and_then(|id| id.parse().ok()).ok_or_else(|| Error("Discord opened no channel".to_owned()))?;
        self.send(channel, payload, &[]).await
    }

    pub async fn react(&self, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{message}/reactions/{}/@me", text::encode(&reaction(emoji)));
        self.call(Method::PUT, &path, Body::Empty).await.map(drop)
    }

    pub async fn unreact(&self, channel: Id, message: Id, emoji: &str) -> Result<()> {
        let path = format!("/channels/{channel}/messages/{message}/reactions/{}/@me", text::encode(&reaction(emoji)));
        self.call(Method::DELETE, &path, Body::Empty).await.map(drop)
    }

    /// Changes the bot's own account: avatar and banner (data: image URIs).
    pub async fn set_user(&self, fields: &Value) -> Result<()> {
        self.call(Method::PATCH, "/users/@me", Body::Json(fields)).await.map(drop)
    }

    /// What someone goes by outside any server.
    pub async fn user_name(&self, user: Id) -> Result<String> {
        let user: Value = self.get(&format!("/users/{user}")).await?;
        user["global_name"].as_str().or(user["username"].as_str()).map(str::to_owned).ok_or_else(|| Error("Discord returned no name".to_owned()))
    }

    /// Changes the bot's member profile in one server, such as its nickname.
    pub async fn set_member(&self, guild: Id, fields: &Value) -> Result<()> {
        self.call(Method::PATCH, &format!("/guilds/{guild}/members/@me"), Body::Json(fields)).await.map(drop)
    }

    /// Changes the bot's application, such as the About Me text on its profile.
    pub async fn set_application(&self, fields: &Value) -> Result<()> {
        self.call(Method::PATCH, "/applications/@me", Body::Json(fields)).await.map(drop)
    }

    pub async fn edit(&self, channel: Id, message: Id, content: &str) -> Result<()> {
        self.update(channel, message, &json!({ "allowed_mentions": { "parse": [] }, "content": content })).await
    }

    /// Changes the fields given of one of imp's messages.
    pub async fn update(&self, channel: Id, message: Id, payload: &Value) -> Result<()> {
        self.call(Method::PATCH, &format!("/channels/{channel}/messages/{message}"), Body::Json(payload)).await.map(drop)
    }

    /// Replaces the words of one of imp's messages, keeping its images and buttons when it is made of components.
    pub async fn rewrite(&self, channel: Id, message: Id, content: &str) -> Result<()> {
        let now = self.message_json(channel, message).await?;
        if now["flags"].as_u64().unwrap_or(0) & components::FLAG == 0 {
            return self.edit(channel, message, &components::flat(content)).await;
        }
        let payload = json!({ "allowed_mentions": { "parse": [] }, "components": components::edited(&now["components"], content) });
        self.update(channel, message, &payload).await
    }

    /// Answers a click, which Discord waits 3 seconds for. Gives the id of the message the answer made, if it made one.
    pub async fn answer_interaction(&self, id: Id, token: &str, answer: &Value) -> Result<Option<Id>> {
        let sent = self.call(Method::POST, &format!("/interactions/{id}/{token}/callback?with_response=true"), Body::Json(answer)).await;
        let sent = sent.map_err(|error| without(error, token))?;
        Ok(sent["interaction"]["response_message_id"].as_str().and_then(|id| id.parse().ok()))
    }

    /// Fills in a deferred answer, or adds a message after it. Discord takes these for 15 minutes.
    pub async fn answer_deferred(&self, application: Id, token: &str, first: bool, payload: &Value, files: &[File]) -> Result<Value> {
        let (method, path) = match first {
            true => (Method::PATCH, format!("/webhooks/{application}/{token}/messages/@original")),
            false => (Method::POST, format!("/webhooks/{application}/{token}?wait=true")),
        };
        let body = if files.is_empty() { Body::Json(payload) } else { Body::Multipart(payload, files) };
        self.call_with(method, &path, body, first).await.map_err(|error| without(error, token))
    }

    /// Sets the app's commands, replacing the ones there.
    pub async fn register_commands(&self, application: Id, commands: &Value) -> Result<()> {
        let path = format!("/applications/{application}/commands");
        let registered: Value = self.get(&path).await?;
        self.call(Method::PUT, &path, Body::Json(&with_entry_point(commands, &registered))).await.map(drop)
    }

    pub async fn delete(&self, channel: Id, message: Id) -> Result<()> {
        self.call(Method::DELETE, &format!("/channels/{channel}/messages/{message}"), Body::Empty).await.map(drop)
    }

    /// Makes an emoji of the bot's own, as <:name:id>. Discord lets it be used in any server.
    pub async fn create_application_emoji(&self, application: Id, name: &str, data_uri: &str) -> Result<String> {
        let created = self.call(Method::POST, &format!("/applications/{application}/emojis"), Body::Json(&json!({ "image": data_uri, "name": name }))).await?;
        emoji_mention(&created).ok_or_else(|| Error("Discord returned no emoji".to_owned()))
    }

    pub async fn delete_application_emoji(&self, application: Id, emoji: &str) -> Result<()> {
        let id = emoji.trim_end_matches('>').rsplit(':').next().unwrap_or_default();
        self.call(Method::DELETE, &format!("/applications/{application}/emojis/{id}"), Body::Empty).await.map(drop)
    }

    pub async fn typing(&self, channel: Id) -> Result<()> {
        self.call(Method::POST, &format!("/channels/{channel}/typing"), Body::Empty).await.map(drop)
    }

    /// The server's scheduled events, with how many people marked each Interested.
    pub async fn events(&self, guild: Id) -> Result<Vec<Value>> {
        self.get(&format!("/guilds/{guild}/scheduled-events?with_user_count=true")).await
    }

    pub async fn event(&self, guild: Id, event: Id) -> Result<Value> {
        self.get(&format!("/guilds/{guild}/scheduled-events/{event}?with_user_count=true")).await
    }

    /// Creates an event. Discord takes no nonce for events, so this is never retried.
    pub async fn create_event(&self, guild: Id, fields: &Value) -> Result<Value> {
        self.call_with(Method::POST, &format!("/guilds/{guild}/scheduled-events"), Body::Json(fields), false).await
    }

    pub async fn edit_event(&self, guild: Id, event: Id, fields: &Value) -> Result<Value> {
        self.call(Method::PATCH, &format!("/guilds/{guild}/scheduled-events/{event}"), Body::Json(fields)).await
    }

    /// Everyone who marked an event Interested.
    pub async fn event_users(&self, guild: Id, event: Id) -> Result<Vec<Value>> {
        let mut users: Vec<Value> = Vec::new();
        loop {
            let after = users.last().and_then(|entry| entry["user"]["id"].as_str()).map(|id| format!("&after={id}")).unwrap_or_default();
            let page: Vec<Value> = self.get(&format!("/guilds/{guild}/scheduled-events/{event}/users?limit=100{after}")).await?;
            let full = page.len() == 100;
            users.extend(page);
            if !full || users.len() >= 1000 {
                return Ok(users);
            }
        }
    }

    pub async fn activity_instance(&self, application: Id, instance: &str) -> Result<Value> {
        self.get(&format!("/applications/{application}/activity-instances/{instance}")).await
    }

    pub async fn member(&self, guild: Id, user: Id) -> Result<Value> {
        self.get(&format!("/guilds/{guild}/members/{user}")).await
    }

    pub async fn message(&self, channel: Id, message: Id) -> Result<Message> {
        let mut found = self.message_json(channel, message).await?;
        components::fold(&mut found);
        serde_json::from_value(found).map_err(|error| Error(error.to_string()))
    }

    /// A message as Discord sends it, with the fields the typed message leaves out (a poll's results).
    pub async fn message_json(&self, channel: Id, message: Id) -> Result<Value> {
        self.get(&format!("/channels/{channel}/messages/{message}")).await
    }

    /// The users who voted for one answer of a poll, up to 1000.
    pub async fn poll_voters(&self, channel: Id, message: Id, answer: u64) -> Result<Vec<Value>> {
        let mut voters: Vec<Value> = Vec::new();
        loop {
            let after = voters.last().and_then(|user| user["id"].as_str()).map(|id| format!("&after={id}")).unwrap_or_default();
            let page: Value = self.get(&format!("/channels/{channel}/polls/{message}/answers/{answer}?limit=100{after}")).await?;
            let users = page["users"].as_array().cloned().unwrap_or_default();
            let full = users.len() == 100;
            voters.extend(users);
            if !full || voters.len() >= 1000 {
                return Ok(voters);
            }
        }
    }

    /// Every archived public thread under a channel, newest first.
    pub async fn archived_threads(&self, channel: Id) -> Result<Vec<Channel>> {
        let mut found = Vec::new();
        let mut before = String::new();
        loop {
            let value: Value = self.get(&format!("/channels/{channel}/threads/archived/public?limit=100{before}")).await?;
            let threads: Vec<Channel> = serde_json::from_value(value["threads"].clone()).map_err(|error| Error(error.to_string()))?;
            let last = value["threads"]
                .as_array()
                .and_then(|threads| threads.last())
                .and_then(|thread| thread["thread_metadata"]["archive_timestamp"].as_str())
                .map(str::to_owned);
            let more = value["has_more"].as_bool().unwrap_or(false);
            found.extend(threads);
            match last {
                Some(last) if more => before = format!("&before={}", text::encode(&last)),
                _ => return Ok(found),
            }
        }
    }

    pub async fn messages(&self, channel: Id, before: Option<Id>) -> Result<Vec<Message>> {
        let before = before.map(|id| format!("&before={id}")).unwrap_or_default();
        let mut found: Value = self.get(&format!("/channels/{channel}/messages?limit=100{before}")).await?;
        found.as_array_mut().into_iter().flatten().for_each(components::fold);
        serde_json::from_value(found).map_err(|error| Error(error.to_string()))
    }

    pub async fn active_threads(&self, guild: Id) -> Result<Vec<Channel>> {
        let value: Value = self.get(&format!("/guilds/{guild}/threads/active")).await?;
        serde_json::from_value(value["threads"].clone()).map_err(|error| Error(error.to_string()))
    }

    pub async fn download(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let response = self.client.get(url).send().await.map_err(|error| Error(error.to_string()))?;
        if !response.status().is_success() {
            return Err(Error(format!("download returned {}", response.status())));
        }
        if response.content_length().is_some_and(|length| length > limit) {
            return Err(Error("the file is too large".to_owned()));
        }
        let bytes = response.bytes().await.map_err(|error| Error(error.to_string()))?;
        Ok(bytes.to_vec())
    }
}

fn multipart(payload: &Value, files: &[File]) -> (String, Vec<u8>) {
    let boundary = format!("imp{:016x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos()));
    let mut payload = payload.clone();
    let described = files.iter().enumerate().map(|(index, file)| {
        let mut described = json!({ "filename": file.name, "id": index });
        if file.spoiler {
            described["is_spoiler"] = true.into();
        }
        described
    });
    payload["attachments"] = described.collect();

    let mut body = Vec::new();
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(payload.to_string().as_bytes());
    for (index, file) in files.iter().enumerate() {
        let name = file.name.replace(['"', '\r', '\n'], "_");
        body.extend_from_slice(
            format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"files[{index}]\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(&file.bytes);
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (boundary, body)
}

/// A reaction as Discord's path wants it: a unicode emoji as is, a custom one as
/// name:id, whether it was written <:name:id>, <a:name:id>, :name:id: or name:id.
fn reaction(emoji: &str) -> String {
    let trimmed = emoji.trim().trim_matches(['<', '>']);
    let trimmed = trimmed.strip_prefix("a:").filter(|rest| rest.contains(':')).unwrap_or(trimmed);
    trimmed.trim_matches(':').to_owned()
}

/// Discord creates the command that launches the Activity, and refuses an update that leaves it out.
fn with_entry_point(commands: &Value, registered: &Value) -> Value {
    let entry_point = registered.as_array().into_iter().flatten().filter(|command| command["type"] == 4);
    commands.as_array().into_iter().flatten().chain(entry_point).cloned().collect()
}

fn emoji_mention(emoji: &Value) -> Option<String> {
    let (name, id) = (emoji["name"].as_str()?, emoji["id"].as_str()?);
    let animated = if emoji["animated"].as_bool() == Some(true) { "a" } else { "" };
    Some(format!("<{animated}:{name}:{id}>"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registering_commands_keeps_only_the_activity_launcher() {
        let launch = json!({ "id": "1", "name": "launch", "type": 4, "handler": 2 });
        let ask = json!({ "name": "Ask imp", "type": 3 });
        let registered = json!([{ "id": "2", "name": "old", "type": 1 }, launch]);
        assert_eq!(with_entry_point(&json!([ask]), &registered), json!([ask, launch]));
        assert_eq!(with_entry_point(&json!([ask]), &json!([])), json!([ask]));
    }

    #[test]
    fn reactions_take_any_emoji_spelling() {
        assert_eq!(reaction("<:party:123>"), "party:123");
        assert_eq!(reaction("<a:dance:456>"), "dance:456");
        assert_eq!(reaction(":party:123:"), "party:123");
        assert_eq!(reaction("party:123"), "party:123");
        assert_eq!(reaction("👍"), "👍");
    }

    #[test]
    fn multipart_names_each_file_in_the_payload() {
        let file = |name: &str, spoiler| File { bytes: b"a,b".to_vec(), name: name.into(), spoiler };
        let files = [file("x.csv", false), file("end.csv", true)];
        let (boundary, body) = multipart(&json!({ "content": "hi" }), &files);
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("\"attachments\":[{\"filename\":\"x.csv\",\"id\":0},{\"filename\":\"end.csv\",\"id\":1,\"is_spoiler\":true}]"));
        assert!(body.contains("name=\"files[0]\"; filename=\"x.csv\""));
        assert!(body.ends_with(&format!("--{boundary}--\r\n")));
    }
}
