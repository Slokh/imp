use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use nanocode_sync::{SinkExt, StreamExt, unbounded};
use nanocode_websocket::{Connector, Message, connect_async_tls_with_config};
use serde::de::DeserializeSeed;
use serde_json::{Value, json};
use twilight_model::gateway::event::{DispatchEvent, GatewayEvent, GatewayEventDeserializer};
use twilight_model::guild::Permissions;

use crate::agent::now;

pub const GATEWAY: &str = "wss://gateway.discord.gg";
/// GUILDS, GUILD_MEMBERS, GUILD_MESSAGES and MESSAGE_CONTENT.
const INTENTS: u64 = (1 << 0) | (1 << 1) | (1 << 9) | (1 << 15);
const FATAL: [u16; 6] = [4004, 4010, 4011, 4012, 4013, 4014];
/// When Discord last sent an event or answered a heartbeat, which it does about every 41 seconds.
static HEARD: AtomicI64 = AtomicI64::new(0);

/// Whether the connection to Discord is up: heard from in the last two minutes.
pub fn connected() -> bool {
    now() - HEARD.load(Ordering::Relaxed) < 120_000
}

struct Resume {
    seq: u64,
    session: String,
    url: String,
}

/// Runs the gateway connection, sending each payload from commands (such as a
/// presence update) as it arrives.
pub async fn run(token: String, gateway: String, events: unbounded::Sender<DispatchEvent>, mut commands: unbounded::Receiver<Value>) -> Result<(), String> {
    let mut resume: Option<Resume> = None;
    let mut backoff = Duration::from_secs(1);

    loop {
        match connect(&token, &gateway, &mut resume, &events, &mut commands).await {
            Ok(Ending::Reconnect) => backoff = Duration::from_secs(1),
            Ok(Ending::Fresh) => {
                resume = None;
                backoff = Duration::from_secs(1);
            }
            Err(Failure::Fatal(reason)) => return Err(reason),
            Err(Failure::Retry(reason)) => {
                log(json!({ "event": "gateway.retry", "reason": reason, "wait_ms": backoff.as_millis() as u64 }));
                nanocode_executor::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
        if events.is_closed() {
            return Ok(());
        }
    }
}

enum Ending {
    Fresh,
    Reconnect,
}

enum Failure {
    Fatal(String),
    Retry(String),
}

async fn connect(
    token: &str,
    gateway: &str,
    resume: &mut Option<Resume>,
    events: &unbounded::Sender<DispatchEvent>,
    commands: &mut unbounded::Receiver<Value>,
) -> Result<Ending, Failure> {
    let base = resume.as_ref().map_or(gateway, |resume| resume.url.as_str());
    let url = format!("{}/?v=10&encoding=json", base.trim_end_matches('/'));
    let tls = nanocode_tls::native_client_config().await.map_err(|error| Failure::Retry(error.to_string()))?;
    let (mut socket, _) =
        connect_async_tls_with_config(url.as_str(), None, true, Connector::Rustls(tls)).await.map_err(|error| Failure::Retry(error.to_string()))?;

    let interval = match next_event(&mut socket, &mut Vec::new()).await? {
        Some(GatewayEvent::Hello(hello)) => Duration::from_millis(hello.heartbeat_interval),
        _ => return Err(Failure::Retry("the gateway did not send hello".to_owned())),
    };

    let hello = match resume {
        Some(resume) => json!({ "op": 6, "d": { "seq": resume.seq, "session_id": resume.session, "token": token } }),
        None => json!({
            "op": 2,
            "d": {
                "intents": INTENTS,
                "properties": { "browser": "imp", "device": "imp", "os": std::env::consts::OS },
                "token": token,
            },
        }),
    };
    send(&mut socket, &hello).await?;

    let mut seq = resume.as_ref().map(|resume| resume.seq);
    let mut acknowledged = true;
    let mut beat = Box::pin(nanocode_executor::sleep(interval / 2));
    // Member requests Discord rate limited, to ask again once it allows: until a
    // guild's members arrive, imp keeps search to the current channel.
    let (retry, mut retries) = unbounded::channel::<String>();
    let mut limited = Vec::new();

    loop {
        for (guild, wait) in limited.drain(..) {
            let retry = retry.clone();
            nanocode_executor::spawn(async move {
                nanocode_executor::sleep(wait).await;
                let _ = retry.send(guild);
            });
        }
        nanocode_sync::select! {
            Some(command) = commands.next() => {
                send(&mut socket, &command).await?;
            }
            Some(guild) = retries.next() => {
                send(&mut socket, &request_members(&guild)).await?;
            }
            () = &mut beat => {
                if !acknowledged {
                    return Ok(Ending::Reconnect);
                }
                acknowledged = false;
                send(&mut socket, &json!({ "op": 1, "d": seq })).await?;
                beat = Box::pin(nanocode_executor::sleep(interval));
            }
            event = next_event(&mut socket, &mut limited) => match event? {
                None => return Ok(Ending::Reconnect),
                Some(GatewayEvent::HeartbeatAck) => {
                    acknowledged = true;
                    HEARD.store(now(), Ordering::Relaxed);
                }
                Some(GatewayEvent::Heartbeat(_)) => send(&mut socket, &json!({ "op": 1, "d": seq })).await?,
                Some(GatewayEvent::Reconnect) => return Ok(Ending::Reconnect),
                Some(GatewayEvent::InvalidateSession(resumable)) => {
                    nanocode_executor::sleep(Duration::from_secs(2)).await;
                    return Ok(if resumable { Ending::Reconnect } else { Ending::Fresh });
                }
                Some(GatewayEvent::Hello(_)) => {}
                Some(GatewayEvent::Dispatch(sequence, event)) => {
                    seq = Some(sequence);
                    HEARD.store(now(), Ordering::Relaxed);
                    match &event {
                        DispatchEvent::Ready(ready) => {
                            *resume = Some(Resume { seq: sequence, session: ready.session_id.clone(), url: ready.resume_gateway_url.clone() });
                        }
                        DispatchEvent::GuildCreate(guild) => {
                            send(&mut socket, &request_members(&guild.id().to_string())).await?;
                        }
                        _ => {}
                    }
                    if let Some(resume) = resume.as_mut() {
                        resume.seq = sequence;
                    }
                    if events.send(event).is_err() {
                        return Ok(Ending::Reconnect);
                    }
                }
            },
        }
    }
}

type Socket = nanocode_websocket::WebSocketStream<nanocode_websocket::MaybeTlsStream<nanocode_executor::TcpStream>>;

async fn send(socket: &mut Socket, value: &Value) -> Result<(), Failure> {
    socket.send(Message::text(value.to_string())).await.map_err(|error| Failure::Retry(error.to_string()))
}

fn request_members(guild: &str) -> Value {
    json!({ "op": 8, "d": { "guild_id": guild, "limit": 0, "query": "" } })
}

/// Reads Discord's RATE_LIMITED dispatch for a member request (twilight-model 0.16
/// doesn't know it): the guild and how long to wait before asking again.
fn member_request_limited(text: &str) -> Option<(String, Duration)> {
    if !text.contains("RATE_LIMITED") {
        return None;
    }
    let value: Value = serde_json::from_str(text).ok()?;
    if value["t"] != "RATE_LIMITED" || value["d"]["opcode"] != 8 {
        return None;
    }
    let guild = value["d"]["meta"]["guild_id"].as_str()?.to_owned();
    let wait = value["d"]["retry_after"].as_f64().unwrap_or(30.0).clamp(1.0, 300.0);
    Some((guild, Duration::from_secs_f64(wait)))
}

/// An event rewritten where twilight can't read it: messages made of components (components.rs), filled forms, and
/// roles that may create events.
fn folded(text: String) -> String {
    if text.contains("\"t\":\"GUILD_CREATE\"") || text.contains("\"t\":\"GUILD_ROLE_") {
        let Ok(mut event) = serde_json::from_str::<Value>(&text) else { return text };
        event["d"]["roles"].as_array_mut().into_iter().flatten().for_each(event_makers);
        if event["d"]["role"].is_object() {
            event_makers(&mut event["d"]["role"]);
        }
        return envelope(&event);
    }
    let interaction = text.contains("\"t\":\"INTERACTION_CREATE\"");
    if !interaction && !(text.contains("\"components\":[{") && text.contains("\"t\":\"MESSAGE_")) {
        return text;
    }
    let Ok(mut event) = serde_json::from_str::<Value>(&text) else { return text };
    let data = &mut event["d"];
    if !interaction {
        super::components::fold(data);
    } else {
        if data["message"].is_object() {
            super::components::fold(&mut data["message"]);
        }
        // The message a command was used on is fetched when it's needed.
        if let Some(sent) = data["data"].as_object_mut() {
            sent.remove("resolved");
        }
        for field in data["data"]["components"].as_array_mut().into_iter().flatten() {
            filled(field);
        }
    }
    envelope(&event)
}

/// An event as text with its data last, as Discord sends it: twilight takes the first "t", "s" and "op" it finds,
/// which could otherwise be something's inside the data.
fn envelope(event: &Value) -> String {
    format!(r#"{{"t":{},"s":{},"op":{},"d":{}}}"#, event["t"], event["s"], event["op"], event["d"])
}

/// twilight drops the Create Events permission, so a role with it is read as having Manage Events. imp only asks
/// either one to decide who may have it make an event.
fn event_makers(role: &mut Value) {
    const CREATE_EVENTS: u64 = 1 << 44;
    if let Some(held) = role["permissions"].as_str().and_then(|held| held.parse::<u64>().ok()).filter(|held| held & CREATE_EVENTS != 0) {
        role["permissions"] = json!((held | Permissions::MANAGE_EVENTS.bits()).to_string());
    }
}

/// Rewrites a form's labeled field as the action row and text input twilight reads, whatever kind of field it was.
fn filled(field: &mut Value) {
    if field["type"] != 18 {
        return;
    }
    let part = &field["component"];
    let value = match &part["value"] {
        Value::Bool(ticked) => ticked.to_string(),
        Value::String(text) => text.clone(),
        _ => part["values"][0].as_str().unwrap_or_default().to_owned(),
    };
    *field = json!({ "type": 1, "components": [{ "type": 4, "custom_id": part["custom_id"], "value": value }] });
}

async fn next_event(socket: &mut Socket, limited: &mut Vec<(String, Duration)>) -> Result<Option<GatewayEvent>, Failure> {
    loop {
        let Some(message) = socket.next().await else { return Ok(None) };
        let text = match message.map_err(|error| Failure::Retry(error.to_string()))? {
            Message::Text(text) => folded(text.to_string()),
            Message::Close(frame) => {
                let code = frame.as_ref().map_or(1000, |frame| u16::from(frame.code));
                let reason = frame.map(|frame| frame.reason.to_string()).unwrap_or_default();
                if FATAL.contains(&code) {
                    return Err(Failure::Fatal(format!("the gateway closed with {code}: {reason}")));
                }
                return Ok(None);
            }
            _ => continue,
        };

        if let Some(found) = member_request_limited(&text) {
            log(json!({ "event": "gateway.members_limited", "guild": found.0, "wait_ms": found.1.as_millis() as u64 }));
            limited.push(found);
            continue;
        }
        let Some(deserializer) = GatewayEventDeserializer::from_json(&text) else { continue };
        let kind = deserializer.event_type().map(str::to_owned);
        match deserializer.deserialize(&mut serde_json::Deserializer::from_str(&text)) {
            Ok(event) => return Ok(Some(event)),
            Err(error) => log(json!({ "event": "gateway.unreadable", "type": kind, "error": error.to_string() })),
        }
    }
}

fn log(value: Value) {
    crate::log(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(event: Value) -> DispatchEvent {
        let text = folded(event.to_string());
        let event = GatewayEventDeserializer::from_json(&text).unwrap().deserialize(&mut serde_json::Deserializer::from_str(&text)).unwrap();
        let GatewayEvent::Dispatch(7, event) = event else { panic!("not a dispatch") };
        event
    }

    #[test]
    fn a_role_that_may_create_events_is_read_as_one_that_may() {
        let role = |permissions: u64| {
            let event = read(json!({ "op": 0, "s": 7, "t": "GUILD_ROLE_UPDATE", "d": { "guild_id": "1", "role": {
                "id": "2", "name": "r", "permissions": permissions.to_string(), "color": 0, "hoist": false, "managed": false,
                "mentionable": false, "position": 0, "flags": 0, "colors": { "primary_color": 0, "secondary_color": null, "tertiary_color": null },
            } } }));
            let DispatchEvent::RoleUpdate(update) = event else { panic!("not a role") };
            update.role.permissions
        };
        assert_eq!(role(1 << 44 | 1 << 11), Permissions::MANAGE_EVENTS | Permissions::SEND_MESSAGES);
        assert_eq!(role(1 << 11), Permissions::SEND_MESSAGES);
        let event = folded(json!({ "op": 0, "s": 7, "t": "GUILD_CREATE", "d": { "roles": [], "x": { "op": 9, "s": 8, "t": "y" } } }).to_string());
        let read = GatewayEventDeserializer::from_json(&event).unwrap();
        assert_eq!((read.op(), read.sequence(), read.event_type()), (0, Some(7), Some("GUILD_CREATE")));
    }

    fn components_message() -> Value {
        let menu = json!({ "type": 1, "id": 3, "components": [{ "type": 25, "id": 4, "groups": [{ "label": "This reply", "components": [{ "type": 26, "id": 5, "custom_id": "remind:1", "label": "Remind me", "style": 1 }] }] }] });
        let section = json!({ "type": 24, "id": 2, "items": [{ "label": "Friday", "expanded": false, "components": [{ "type": 10, "id": 6, "content": "Train at 5" }] }] });
        json!({
            "attachments": [], "author": { "avatar": null, "bot": true, "discriminator": "0", "id": "123456789012345678", "username": "imp" },
            "channel_id": "2", "components": [{ "type": 10, "id": 1, "content": "Go." }, section, menu], "content": "", "edited_timestamp": null, "embeds": [],
            "flags": 32772, "id": "3", "mention_everyone": false, "mention_roles": [], "mentions": [], "pinned": false,
            "timestamp": "2026-12-22T17:00:00.000000+00:00", "tts": false, "type": 0,
        })
    }

    #[test]
    fn a_message_of_components_arrives_with_its_words() {
        let mut message = components_message();
        message["guild_id"] = "1".into();
        let DispatchEvent::MessageCreate(message) = read(json!({ "t": "MESSAGE_CREATE", "s": 7, "op": 0, "d": message })) else { panic!("not a message") };
        assert_eq!(message.content, "Go.\n<details><summary>Friday</summary>\nTrain at 5\n</details>");
    }

    #[test]
    fn a_pick_from_the_menu_arrives_with_its_message() {
        let user = json!({ "avatar": null, "discriminator": "0", "id": "4", "username": "ana" });
        let member = json!({ "avatar": null, "communication_disabled_until": null, "deaf": false, "flags": 0, "joined_at": "2026-01-01T00:00:00.000000+00:00", "mute": false, "nick": null, "pending": false, "permissions": "0", "premium_since": null, "roles": [], "user": user });
        let pick = json!({
            "app_permissions": "0", "application_id": "5", "authorizing_integration_owners": { "0": "1" }, "channel": { "id": "2", "type": 0 }, "channel_id": "2", "context": 0,
            "data": { "component_type": 26, "custom_id": "remind:1", "id": 5 }, "entitlements": [], "guild_id": "1", "guild_locale": "en-US", "id": "6",
            "locale": "en-US", "member": member, "message": components_message(), "token": "t", "type": 3, "version": 1,
        });
        let DispatchEvent::InteractionCreate(pick) = read(json!({ "t": "INTERACTION_CREATE", "s": 7, "op": 0, "d": pick })) else { panic!("not a pick") };
        assert_eq!((pick.author_id().unwrap().get(), pick.guild_id.unwrap().get(), pick.message.as_ref().unwrap().id.get()), (4, 1, 3));
        let Some(twilight_model::application::interaction::InteractionData::MessageComponent(data)) = &pick.data else { panic!("no data") };
        assert_eq!(data.custom_id, "remind:1");
    }

    fn interaction(kind: u8, data: Value) -> Box<twilight_model::gateway::payload::incoming::InteractionCreate> {
        let user = json!({ "avatar": null, "discriminator": "0", "id": "4", "username": "ana" });
        let member = json!({ "avatar": null, "communication_disabled_until": null, "deaf": false, "flags": 0, "joined_at": "2026-01-01T00:00:00.000000+00:00", "mute": false, "nick": null, "pending": false, "permissions": "0", "premium_since": null, "roles": [], "user": user });
        let sent = json!({
            "app_permissions": "0", "application_id": "5", "authorizing_integration_owners": { "0": "1" }, "channel": { "id": "2", "type": 0 }, "channel_id": "2", "context": 0,
            "data": data, "entitlements": [], "guild_id": "1", "guild_locale": "en-US", "id": "6", "locale": "en-US", "member": member, "token": "t", "type": kind, "version": 1,
        });
        let DispatchEvent::InteractionCreate(read) = read(json!({ "t": "INTERACTION_CREATE", "s": 7, "op": 0, "d": sent })) else {
            panic!("not an interaction")
        };
        read
    }

    #[test]
    fn a_command_on_a_message_and_its_form_arrive() {
        use twilight_model::application::interaction::InteractionData;
        let used =
            interaction(2, json!({ "id": "7", "name": "Ask imp", "type": 3, "target_id": "3", "resolved": { "messages": { "3": components_message() } } }));
        let Some(InteractionData::ApplicationCommand(command)) = &used.data else { panic!("no command") };
        assert_eq!((command.name.as_str(), command.target_id.unwrap().get()), ("Ask imp", 3));

        let field = |component: Value| json!({ "type": 18, "id": 1, "component": component });
        let fields = json!([
            field(json!({ "type": 4, "id": 2, "custom_id": "question", "value": "why?" })),
            field(json!({ "type": 23, "id": 3, "custom_id": "private", "value": true })),
            field(json!({ "type": 3, "id": 4, "custom_id": "when", "values": ["hour"] })),
        ]);
        let sent = interaction(5, json!({ "custom_id": "ask:3", "components": fields }));
        let Some(InteractionData::ModalSubmit(form)) = &sent.data else { panic!("no form") };
        let read: Vec<_> =
            form.components.iter().flat_map(|row| &row.components).map(|field| (field.custom_id.as_str(), field.value.as_deref().unwrap())).collect();
        assert_eq!(read, [("question", "why?"), ("private", "true"), ("when", "hour")]);
    }

    #[test]
    fn reads_a_rate_limited_member_request() {
        let text = r#"{"op":0,"s":4,"t":"RATE_LIMITED","d":{"opcode":8,"retry_after":12.5,"meta":{"guild_id":"42","nonce":null}}}"#;
        assert_eq!(member_request_limited(text), Some(("42".to_owned(), Duration::from_millis(12_500))));
        assert_eq!(member_request_limited(r#"{"op":0,"t":"MESSAGE_CREATE","d":{"content":"RATE_LIMITED"}}"#), None);
    }
}
