use std::time::Duration;

use nanocode_sync::{SinkExt, StreamExt, unbounded};
use nanocode_websocket::{Connector, Message, connect_async_tls_with_config};
use serde::de::DeserializeSeed;
use serde_json::{Value, json};
use twilight_model::gateway::event::{DispatchEvent, GatewayEvent, GatewayEventDeserializer};

pub const GATEWAY: &str = "wss://gateway.discord.gg";
const INTENTS: u64 = (1 << 0) | (1 << 1) | (1 << 9) | (1 << 15);
const FATAL: [u16; 6] = [4004, 4010, 4011, 4012, 4013, 4014];

struct Resume {
    seq: u64,
    session: String,
    url: String,
}

pub async fn run(token: String, gateway: String, events: unbounded::Sender<DispatchEvent>) -> Result<(), String> {
    let mut resume: Option<Resume> = None;
    let mut backoff = Duration::from_secs(1);

    loop {
        match connect(&token, &gateway, &mut resume, &events).await {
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

async fn connect(token: &str, gateway: &str, resume: &mut Option<Resume>, events: &unbounded::Sender<DispatchEvent>) -> Result<Ending, Failure> {
    let base = resume.as_ref().map_or(gateway, |resume| resume.url.as_str());
    let url = format!("{}/?v=10&encoding=json", base.trim_end_matches('/'));
    let tls = nanocode_tls::native_client_config().await.map_err(|error| Failure::Retry(error.to_string()))?;
    let (mut socket, _) = connect_async_tls_with_config(url.as_str(), None, true, Connector::Rustls(tls))
        .await
        .map_err(|error| Failure::Retry(error.to_string()))?;

    let interval = match next_event(&mut socket).await? {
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

    loop {
        nanocode_sync::select! {
            () = &mut beat => {
                if !acknowledged {
                    return Ok(Ending::Reconnect);
                }
                acknowledged = false;
                send(&mut socket, &json!({ "op": 1, "d": seq })).await?;
                beat = Box::pin(nanocode_executor::sleep(interval));
            }
            event = next_event(&mut socket) => match event? {
                None => return Ok(Ending::Reconnect),
                Some(GatewayEvent::HeartbeatAck) => acknowledged = true,
                Some(GatewayEvent::Heartbeat(_)) => send(&mut socket, &json!({ "op": 1, "d": seq })).await?,
                Some(GatewayEvent::Reconnect) => return Ok(Ending::Reconnect),
                Some(GatewayEvent::InvalidateSession(resumable)) => {
                    nanocode_executor::sleep(Duration::from_secs(2)).await;
                    return Ok(if resumable { Ending::Reconnect } else { Ending::Fresh });
                }
                Some(GatewayEvent::Hello(_)) => {}
                Some(GatewayEvent::Dispatch(sequence, event)) => {
                    seq = Some(sequence);
                    match &event {
                        DispatchEvent::Ready(ready) => {
                            *resume = Some(Resume { seq: sequence, session: ready.session_id.clone(), url: ready.resume_gateway_url.clone() });
                        }
                        DispatchEvent::GuildCreate(guild) => {
                            send(&mut socket, &json!({ "op": 8, "d": { "guild_id": guild.id().to_string(), "limit": 0, "query": "" } })).await?;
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

async fn next_event(socket: &mut Socket) -> Result<Option<GatewayEvent>, Failure> {
    loop {
        let Some(message) = socket.next().await else { return Ok(None) };
        let text = match message.map_err(|error| Failure::Retry(error.to_string()))? {
            Message::Text(text) => text.to_string(),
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
