mod actions;
mod agent;
mod app;
mod archive;
mod awaited;
mod config;
mod db;
mod discord;
mod fetch;
mod image;
mod imprints;
mod llm;
mod math;
mod memory;
mod menu;
mod mercator;
mod mesh;
mod postgres;
mod reader;
mod render;
mod reports;
mod servers;
mod settings;
mod spend;
mod sql_guard;
mod text;
mod tools;
mod watch;
mod web;
mod workspace;

use std::{
    collections::HashSet,
    sync::{Arc, OnceLock},
};

use nanocode_executor::signal::unix::{SignalKind, signal};
use nanocode_sync::{StreamExt, mpsc, unbounded};
use serde_json::{Value, json};
use twilight_model::gateway::event::DispatchEvent;

use crate::{app::App, config::Config, db::Db, discord::Rest};

/// Log lines worth keeping past the pod go here, to be saved in `imp.events`.
static EVENTS: OnceLock<mpsc::Sender<(i64, String, String)>> = OnceLock::new();
/// Lines too frequent and too ordinary to keep.
const ROUTINE: [&str; 4] = ["crawl.channel", "catchup.done", "turn.completed", "spend"];

fn private(message: &twilight_model::channel::Message) -> bool {
    message.flags.is_some_and(|flags| flags.contains(twilight_model::channel::message::MessageFlags::EPHEMERAL))
}

pub fn log(value: Value) {
    let now = agent::now();
    let mut line = json!({ "at": text::timestamp(now) });
    if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), value) {
        line.extend(fields);
    }
    println!("{line}");
    let event = line["event"].as_str().unwrap_or_default();
    if let Some(events) = EVENTS.get()
        && !ROUTINE.contains(&event)
    {
        // Dropped when the saver falls 1024 lines behind, so a stuck database can't fill memory.
        let _ = events.try_send((now, event.to_owned(), line.to_string()));
    }
}

/// Saves kept log lines one at a time. A line that fails to save goes only to stdout, so it can't loop.
async fn keep_events(app: Arc<App>, mut kept: mpsc::Receiver<(i64, String, String)>) {
    while let Some((at, event, line)) = kept.recv().await {
        if let Err(error) = app.db().save_event(at, &event, &line).await {
            println!("{}", json!({ "at": text::timestamp(agent::now()), "event": "event.unsaved", "error": error }));
        }
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "revise") {
        let outcome = nanocode_executor::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())
            .and_then(|runtime| runtime.block_on(revise(&args[1..])));
        return match outcome {
            Ok(published) => {
                println!("{published}");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    let runtime = nanocode_executor::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    let outcome = runtime.map_err(|error| error.to_string()).and_then(|runtime| runtime.block_on(run()));
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            log(json!({ "event": "fatal", "error": error }));
            std::process::ExitCode::FAILURE
        }
    }
}

async fn revise(args: &[String]) -> Result<Value, String> {
    let (server, slug, activity) = match args {
        [server, slug] => (server, slug, false),
        [server, slug, flag] if flag == "--activity" => (server, slug, true),
        _ => return Err("usage: imp revise <server> <imprint> [--activity] < files.json".into()),
    };
    let changes = std::io::read_to_string(std::io::stdin()).map_err(|error| error.to_string())?;
    let (sql, options) = postgres::app(&std::env::var("DATABASE_URL").map_err(|_| "Set DATABASE_URL")?).await?;
    let db = Db::open(sql, options).await?;
    imprints::revise(&db, server, slug, activity, &changes).await
}

async fn save_channels(app: &App, event: &DispatchEvent, created: Option<discord::Id>) {
    let (guild, only) = match event {
        DispatchEvent::ChannelCreate(channel) => (channel.0.guild_id, Some(vec![channel.0.id.get()])),
        DispatchEvent::ChannelUpdate(channel) => (channel.0.guild_id, Some(vec![channel.0.id.get()])),
        DispatchEvent::ThreadCreate(channel) => (channel.0.guild_id, Some(vec![channel.0.id.get()])),
        DispatchEvent::ThreadUpdate(channel) => (channel.0.guild_id, Some(vec![channel.0.id.get()])),
        DispatchEvent::ThreadListSync(sync) => (Some(sync.guild_id), Some(sync.threads.iter().map(|thread| thread.id.get()).collect())),
        _ => (None, None),
    };
    let Some(guild) = guild.map(|guild| guild.get()).or(created) else { return };
    if app.active(guild) {
        servers::save_channels(app, guild, only.as_deref()).await;
    }
}

/// The saved model, unless imp can't run on it. When OpenRouter's list can't be read the choice stands.
fn saved_model(config: &Config, saved: &str, listed: Result<Value, String>) -> Result<config::Model, String> {
    let model = config.resolve(saved)?;
    match listed.ok().and_then(|listed| llm::unusable(&model, &listed)) {
        Some(why) => Err(why),
        None => Ok(model),
    }
}

async fn run() -> Result<(), String> {
    let mut config = Config::load(|name| std::env::var(name).ok())?;
    let (sql, options) = postgres::app(&config.database_url).await?;
    let db = Db::open(sql, options).await?;
    // List prices for turns and calls whose provider reports tokens but no dollars, loaded before
    // the first turn so none goes unpriced; on failure keep starting and retry in the background.
    if !llm::load_prices_once(1).await {
        nanocode_executor::spawn(llm::retry_prices());
    }
    // The maintainer can switch the model from Discord (`switch_model`); it holds across restarts.
    if let Some(saved) = db.setting("model").await?.filter(|saved| !saved.trim().is_empty()) {
        match saved_model(&config, &saved, llm::openrouter_models().await) {
            Ok(model) => config.model = model,
            Err(error) => log(json!({ "event": "model.unusable", "model": saved, "error": error })),
        }
    }
    let images = match config.images() {
        Some((backend, key, model)) => Some(image::Images::new(backend, key, model)?),
        None => None,
    };
    let store = postgres::workspaces(&config.database_url).await?;
    let web = web::Web::new(&config)?;
    let rest = Rest::new(&config.discord_token, &config.discord_api).map_err(|error| error.to_string())?;
    let token = config.discord_token.clone();
    let gateway_url = config.discord_gateway.clone();
    let (commands, outbox) = unbounded::channel();
    let app = Arc::new(App::new(config, db, rest, store, web, images, commands));
    let (keep, kept) = mpsc::channel(1024);
    if EVENTS.set(keep).is_ok() {
        nanocode_executor::spawn(keep_events(Arc::clone(&app), kept));
    }
    app.load_generations(app.db().generations().await?);
    if let Some(port) = app.config.web_port {
        let imprints = imprints::Imprints::open(app.db()).await?;
        let _ = app.imprints.set(imprints);
        imprints::listen(Arc::clone(&app), port).await?;
    }
    if let Some(connected) = mercator::Mercator::new(&app.config, app.db().setting("mercator_oauth").await?)? {
        let _ = app.mercator.set(connected);
    }
    let (runtime, sessions) = agent::runtime(&app).await?;
    let fallback = agent::fallback(&app, &sessions).await?;
    let backup = agent::backup(&app, &sessions).await?;
    let agents = agent::Agents::new(Arc::clone(&app), (runtime, sessions), fallback, backup);
    agents.run_schedules();
    // A deploy asks imp to stop, and nothing else stops it: as the container's first process it ignores a signal it
    // doesn't handle. It finishes what it's doing; what the cluster cuts short after a minute resumes at the next start.
    let mut stop = signal(SignalKind::terminate()).map_err(|error| error.to_string())?;
    let stopping = Arc::clone(&agents);
    nanocode_executor::spawn(async move {
        stop.recv().await;
        stopping.finished().await;
        std::process::exit(0);
    });

    let (events, mut inbox) = unbounded::channel();
    let gateway = nanocode_executor::spawn(discord::gateway::run(token, gateway_url, events, outbox));
    // Guilds caught up since the last READY: a fresh gateway session (not a resume)
    // may have missed messages, so every READY catches each guild up again.
    let mut caught_up = HashSet::new();
    // Unfinished turns resume once per process, on the guild's first GUILD_CREATE.
    let mut resumed = HashSet::new();

    while let Some(event) = inbox.next().await {
        let (created, name, opened) = {
            let mut cache = app.cache();
            // The cache drops a server imp was removed from.
            let name = if let DispatchEvent::GuildDelete(gone) = &event { cache.guild(gone.id.get()).map(|guild| guild.name.clone()) } else { None };
            let before = cache.access_changed(&event).map(|guild| (guild, cache.open_to_me(guild)));
            let created = cache.apply(&event);
            let opened = before.map(|(guild, before)| (guild, cache.open_to_me(guild).difference(&before).copied().collect::<HashSet<_>>()));
            (created, name, opened)
        };
        servers::on_event(&app, &event, created, name).await;
        save_channels(&app, &event, created).await;
        if let Some((guild, opened)) = opened.filter(|(guild, opened)| !opened.is_empty() && app.active(*guild)) {
            let app = Arc::clone(&app);
            nanocode_executor::spawn(async move { archive::catch_up(&app, guild, Some(&opened)).await });
        }
        match &event {
            DispatchEvent::Ready(ready) => {
                caught_up.clear();
                log(json!({ "event": "ready", "user": ready.user.name, "guilds": ready.guilds.len() }));
                // A fresh session starts with Discord's default presence: set the saved one again.
                if let Ok(Some(presence)) = app.db().setting("presence").await
                    && let Ok(presence) = serde_json::from_str::<Value>(&presence)
                {
                    let _ = app.gateway.send(json!({ "op": 3, "d": presence }));
                }
                let emojis_app = Arc::clone(&app);
                let application = ready.application.id.get();
                let commands_app = Arc::clone(&app);
                nanocode_executor::spawn(async move {
                    if let Err(error) = commands_app.rest.register_commands(application, &actions::commands()).await {
                        log(json!({ "event": "commands.unregistered", "error": error.to_string() }));
                    }
                    if let Err(error) = commands_app.rest.set_application(&actions::install()).await {
                        log(json!({ "event": "install.unset", "error": error.to_string() }));
                    }
                });
                nanocode_executor::spawn(async move {
                    match emojis_app.rest.application_emojis(application).await {
                        Ok(found) => *emojis_app.bot_emojis.lock().expect("bot emojis lock") = found,
                        Err(error) => log(json!({ "event": "bot_emojis.unloaded", "error": error.to_string() })),
                    }
                });
            }
            // Only one person sees it, so it stays out of what everyone's questions search.
            DispatchEvent::MessageCreate(message) if private(message) => {}
            DispatchEvent::MessageUpdate(message) if private(&message.0) => {}
            DispatchEvent::MessageCreate(message) if message.guild_id.is_some_and(|guild| app.active(guild.get())) => {
                let (stored, addressed) = {
                    let cache = app.cache();
                    (cache.convert(message), cache.addresses_me(message))
                };
                let _ = app.db().save_message(&stored).await;
                if addressed {
                    agents.enqueue(message.0.clone());
                }
                let triggers = Arc::clone(&agents);
                nanocode_executor::spawn(async move { triggers.on_message(&stored).await });
            }
            DispatchEvent::InteractionCreate(used) => {
                nanocode_executor::spawn(actions::on_interaction(Arc::clone(&agents), used.0.clone()));
            }
            DispatchEvent::MessageUpdate(message) if message.guild_id.is_some_and(|guild| app.active(guild.get())) => {
                let stored = app.cache().convert(&message.0);
                let _ = app.db().save_message(&stored).await;
            }
            DispatchEvent::MessageDelete(deleted) => {
                let guild = deleted.guild_id.map(|guild| guild.to_string()).unwrap_or_default();
                let _ = app.db().delete_message(&guild, &deleted.id.to_string()).await;
            }
            DispatchEvent::MessageDeleteBulk(deleted) => {
                let guild = deleted.guild_id.map(|guild| guild.to_string()).unwrap_or_default();
                for id in &deleted.ids {
                    let _ = app.db().delete_message(&guild, &id.to_string()).await;
                }
            }
            DispatchEvent::GuildDelete(gone) => {
                caught_up.remove(&gone.id.get());
            }
            _ => {}
        }

        let Some(guild) = created.filter(|guild| app.active(*guild)) else { continue };
        if !caught_up.insert(guild) {
            continue;
        }
        if resumed.insert(guild) {
            let resuming = Arc::clone(&agents);
            nanocode_executor::spawn(async move { resuming.resume(&guild.to_string()).await });
        }
        let crawl_app = Arc::clone(&app);
        nanocode_executor::spawn(async move {
            archive::catch_up(&crawl_app, guild, None).await;
        });
    }

    gateway.await.map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_model_holds_unless_it_is_known_not_to_work() {
        let config = Config::load(|name| {
            matches!(name, "ANTHROPIC_API_KEY" | "DATABASE_URL" | "DISCORD_TOKEN" | "IMP_MAINTAINER" | "OPENROUTER_API_KEY").then(|| "1".to_owned())
        })
        .unwrap();
        let listed =
            || Ok(json!({ "data": [{ "id": "vendor/tools", "supported_parameters": ["tools"] }, { "id": "vendor/plain", "supported_parameters": ["stop"] }] }));
        assert_eq!(saved_model(&config, "vendor/tools", listed()).unwrap().id(), "vendor/tools");
        assert!(saved_model(&config, "vendor/plain", listed()).is_err());
        assert!(saved_model(&config, "vendor/gone", listed()).is_err());
        assert_eq!(saved_model(&config, "vendor/tools", Err("timed out".into())).unwrap().id(), "vendor/tools");
    }
}
