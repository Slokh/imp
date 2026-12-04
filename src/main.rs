mod agent;
mod app;
mod archive;
mod config;
mod db;
mod discord;
mod postgres;
mod text;
mod tools;
mod web;
mod workspace;

use std::{collections::HashSet, sync::Arc};

use nanocode_sync::{StreamExt, unbounded};
use serde_json::{Value, json};
use twilight_model::gateway::event::DispatchEvent;

use crate::{app::App, config::Config, db::Db, discord::Rest};

pub fn log(value: Value) {
    let mut line = json!({ "at": text::timestamp(agent::now()) });
    if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), value) {
        line.extend(fields);
    }
    println!("{line}");
}

fn main() -> std::process::ExitCode {
    let backfill = std::env::args().any(|arg| arg == "--backfill");
    let runtime = nanocode_executor::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    let outcome = runtime.map_err(|error| error.to_string()).and_then(|runtime| runtime.block_on(run(backfill)));
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            log(json!({ "event": "fatal", "error": error }));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(backfill: bool) -> Result<(), String> {
    let config = Config::load(|name| std::env::var(name).ok())?;
    let db = Db::open(postgres::app(&config.database_url).await?).await?;
    let store = postgres::workspaces(&config.database_url).await?;
    let web = web::Web::new(&config)?;
    let rest = Rest::new(&config.discord_token, &config.discord_api).map_err(|error| error.to_string())?;
    let token = config.discord_token.clone();
    let gateway_url = config.discord_gateway.clone();
    let app = Arc::new(App::new(config, db, rest, store, web));
    let agents = agent::Agents::new(Arc::clone(&app), agent::runtime(&app).await?);

    let (events, mut inbox) = unbounded::channel();
    let gateway = nanocode_executor::spawn(discord::gateway::run(token, gateway_url, events));
    let mut expected: Option<usize> = None;
    let mut ready_guilds = HashSet::new();

    while let Some(event) = inbox.next().await {
        let created = app.cache().apply(&event);
        match &event {
            DispatchEvent::Ready(ready) => {
                expected = Some(ready.guilds.len());
                log(json!({ "event": "ready", "user": ready.user.name, "guilds": ready.guilds.len() }));
            }
            DispatchEvent::MessageCreate(message) if message.guild_id.is_some() => {
                let (stored, addressed) = {
                    let cache = app.cache();
                    let me = cache.me;
                    let addressed = !message.author.bot
                        && me.is_some_and(|me| {
                            message.mentions.iter().any(|user| user.id.get() == me)
                                || message.referenced_message.as_ref().is_some_and(|parent| parent.author.id.get() == me)
                        });
                    (cache.convert(message), addressed)
                };
                let _ = app.db().save_message(&stored).await;
                if addressed && !backfill {
                    let agents = Arc::clone(&agents);
                    let message = message.0.clone();
                    nanocode_executor::spawn(async move { agents.handle(message).await });
                }
            }
            DispatchEvent::MessageUpdate(message) if message.guild_id.is_some() => {
                let stored = app.cache().convert(&message.0);
                let _ = app.db().save_message(&stored).await;
            }
            DispatchEvent::MessageDelete(deleted) => {
                let _ = app.db().delete_message(&deleted.id.to_string()).await;
            }
            DispatchEvent::MessageDeleteBulk(deleted) => {
                for id in &deleted.ids {
                    let _ = app.db().delete_message(&id.to_string()).await;
                }
            }
            _ => {}
        }

        let Some(guild) = created else { continue };
        if !ready_guilds.insert(guild) {
            continue;
        }
        if backfill {
            let saved = archive::crawl(&app, guild, true).await;
            log(json!({ "event": "backfill.guild", "guild": guild, "saved": saved }));
            if expected.is_some_and(|expected| ready_guilds.len() >= expected) {
                log(json!({ "event": "backfill.done" }));
                return Ok(());
            }
            continue;
        }

        let cache_app = Arc::clone(&app);
        let resuming = Arc::clone(&agents);
        nanocode_executor::spawn(async move {
            resuming.resume(move |channel| cache_app.cache().guild_of(channel).is_some_and(|found| found.id == guild)).await;
        });
        let crawl_app = Arc::clone(&app);
        nanocode_executor::spawn(async move {
            let saved = archive::crawl(&crawl_app, guild, false).await;
            log(json!({ "event": "catchup.done", "guild": guild, "saved": saved }));
        });
    }

    gateway.await.map_err(|error| error.to_string())?
}
