mod actions;
mod agent;
mod ambient;
mod app;
mod archive;
mod attention;
mod awaited;
mod config;
mod db;
mod discord;
mod fetch;
mod hangout;
mod image;
mod llm;
mod memory;
mod menu;
mod mercator;
mod noticer;
mod postgres;
mod reader;
mod render;
mod replay;
mod sites;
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

use nanocode_sync::{StreamExt, mpsc, unbounded};
use serde_json::{Value, json};
use twilight_model::gateway::event::DispatchEvent;

use crate::{app::App, config::Config, db::Db, discord::Rest};

/// Log lines worth keeping past the pod go here, to be saved in `imp.events`.
static EVENTS: OnceLock<mpsc::Sender<(i64, String, String)>> = OnceLock::new();
/// Lines too frequent and too ordinary to keep.
const ROUTINE: [&str; 8] = ["crawl.channel", "catchup.done", "turn.completed", "web.call", "image.call", "backfill.guild", "llm.call", "llm.usage"];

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
    let backfill = args.iter().any(|arg| arg == "--backfill");
    let replay = match args.first().map(String::as_str) {
        Some("replay") => match replay::Options::parse(&args[1..]) {
            Ok(options) => Some(options),
            Err(error) => {
                log(json!({ "event": "fatal", "error": error }));
                return std::process::ExitCode::FAILURE;
            }
        },
        _ => None,
    };
    let runtime = nanocode_executor::Builder::new_multi_thread().worker_threads(2).enable_all().build();
    let outcome = runtime.map_err(|error| error.to_string()).and_then(|runtime| runtime.block_on(run(backfill, replay)));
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
    sites::revise(&db, server, slug, activity, &changes).await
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
    let rows = app.cache().channel_rows(guild, only.as_deref());
    for row in rows {
        if let Err(error) = app.db().save_channel(&row.id, &row.guild, &row.name, &row.kind, row.parent.as_deref()).await {
            log(json!({ "event": "channel.unsaved", "channel": row.id, "error": error }));
        }
    }
}

async fn save_reaction(app: &App, reaction: &twilight_model::gateway::GatewayReaction, added: bool) -> db::Reaction {
    let saved = db::Reaction {
        message_id: reaction.message_id.to_string(),
        channel_id: reaction.channel_id.to_string(),
        user_id: reaction.user_id.to_string(),
        emoji: reaction_emoji(&reaction.emoji),
        added,
        at: agent::now(),
    };
    if let Err(error) = app.db().save_reaction(&saved).await {
        log(json!({ "event": "reaction.unsaved", "message": saved.message_id, "error": error }));
    }
    saved
}

/// A reaction's emoji as text: the unicode emoji, or a custom one as <:name:id>.
fn reaction_emoji(emoji: &twilight_model::channel::message::EmojiReactionType) -> String {
    use twilight_model::channel::message::EmojiReactionType;
    match emoji {
        EmojiReactionType::Unicode { name } => name.clone(),
        EmojiReactionType::Custom { animated, id, name } => format!("<{}:{}:{id}>", if *animated { "a" } else { "" }, name.as_deref().unwrap_or("_")),
    }
}

async fn run(backfill: bool, mut replay: Option<replay::Options>) -> Result<(), String> {
    if let Some(text) = replay.as_mut().and_then(|options| options.instructions.take()) {
        agent::use_instructions(text);
    }
    // A replay reads like production but changes nothing: no schedules, triggers, catch-up or answers.
    let quiet = backfill || replay.is_some();
    let mut config = Config::load(|name| std::env::var(name).ok())?;
    config.dry = replay.is_some();
    let (sql, options) = postgres::app(&config.database_url).await?;
    let db = Db::open(sql, options).await?;
    // List prices for turns and calls whose provider reports tokens but no dollars, loaded before
    // the first turn so none goes unpriced; on failure keep starting and retry in the background.
    if !llm::load_prices_once(1).await {
        nanocode_executor::spawn(llm::retry_prices());
    }
    // The maintainer can switch the model from Discord (`switch_model`); it holds across restarts.
    if let Some(saved) = db.setting("model").await?.filter(|saved| !saved.trim().is_empty()) {
        match config.resolve(&saved) {
            Ok(model) => config.model = model,
            Err(error) => log(json!({ "event": "model.unusable", "model": saved, "error": error })),
        }
    }
    let images = match config.images() {
        Some((backend, key, model)) => Some(image::Images::new(backend, key, model)?),
        None => None,
    };
    // A replay keeps its sessions and workspaces apart, so it never touches production's.
    let suffix = if replay.is_some() { "_replay" } else { "" };
    let store = postgres::workspaces(&config.database_url, suffix).await?;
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
    app.load_maintainer(app.db().setting("maintainer").await?);
    app.load_ambient(app.db().setting("ambient").await?);
    app.load_pauses(app.db().setting("ambient_paused").await?);
    if !quiet && let Some(port) = app.config.sites_port {
        let sites = sites::Sites::open(app.db()).await?;
        let _ = app.sites.set(sites);
        sites::listen(Arc::clone(&app), port).await?;
    }
    if app.config.noticer_model.is_none() {
        log(json!({ "event": "noticer.off" }));
    }
    if let Some(connected) = mercator::Mercator::new(&app.config, app.db().setting("mercator_oauth").await?)? {
        let _ = app.mercator.set(connected);
    }
    let (runtime, sessions) = agent::runtime(&app, suffix).await?;
    let fallback = agent::fallback(&app, &sessions).await?;
    let backup = agent::backup(&app, &sessions).await?;
    let agents = agent::Agents::new(Arc::clone(&app), (runtime, sessions), fallback, backup);
    if !quiet {
        agents.run_schedules();
    }

    let (events, mut inbox) = unbounded::channel();
    let gateway = nanocode_executor::spawn(discord::gateway::run(token, gateway_url, events, outbox));
    let mut expected: Option<usize> = None;
    // Guilds caught up since the last READY: a fresh gateway session (not a resume)
    // may have missed messages, so every READY catches each guild up again.
    let mut caught_up = HashSet::new();
    // Unfinished turns resume once per process, on the guild's first GUILD_CREATE.
    let mut resumed = HashSet::new();

    while let Some(event) = inbox.next().await {
        let created = app.cache().apply(&event);
        save_channels(&app, &event, created).await;
        match &event {
            DispatchEvent::Ready(ready) => {
                expected = Some(ready.guilds.len());
                caught_up.clear();
                log(json!({ "event": "ready", "user": ready.user.name, "guilds": ready.guilds.len() }));
                // A fresh session starts with Discord's default presence: set the saved one again.
                if replay.is_none()
                    && let Ok(Some(presence)) = app.db().setting("presence").await
                    && let Ok(presence) = serde_json::from_str::<Value>(&presence)
                {
                    let _ = app.gateway.send(json!({ "op": 3, "d": presence }));
                }
                let emojis_app = Arc::clone(&app);
                let application = ready.application.id.get();
                if !quiet {
                    let app = Arc::clone(&app);
                    nanocode_executor::spawn(async move {
                        let commands = actions::commands(app.sites.get().is_some());
                        if let Err(error) = app.rest.register_commands(application, &commands).await {
                            log(json!({ "event": "commands.unregistered", "error": error.to_string() }));
                        }
                    });
                }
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
            DispatchEvent::MessageCreate(message) if message.guild_id.is_some() => {
                let (stored, addressed) = {
                    let cache = app.cache();
                    (cache.convert(message), cache.addresses_me(message))
                };
                let _ = app.db().save_message(&stored).await;
                if addressed && !quiet {
                    agents.enqueue(message.0.clone());
                }
                if !quiet {
                    let triggers = Arc::clone(&agents);
                    let stickers: Vec<String> = message.sticker_items.iter().map(|sticker| sticker.id.to_string()).collect();
                    nanocode_executor::spawn(async move {
                        triggers.on_message(&stored).await;
                        attention::on_message(triggers.app(), &stored, &stickers).await;
                        hangout::on_message(&triggers, &stored, addressed).await;
                    });
                }
            }
            DispatchEvent::InteractionCreate(used) if !quiet => {
                nanocode_executor::spawn(actions::on_interaction(Arc::clone(&agents), used.0.clone()));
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
            // Kept as signals; one on something imp brought up or said on its own also says how it landed.
            DispatchEvent::ReactionAdd(reaction) if reaction.guild_id.is_some() && !app.config.dry => {
                let saved = save_reaction(&app, &reaction.0, true).await;
                if let (false, Some(guild)) = (quiet, reaction.guild_id) {
                    let app = Arc::clone(&app);
                    nanocode_executor::spawn(async move {
                        let guild = guild.to_string();
                        attention::on_reaction(&app, &saved, &guild).await;
                        hangout::on_reaction(&app, &saved, &guild).await;
                    });
                }
            }
            DispatchEvent::ReactionRemove(reaction) if reaction.guild_id.is_some() && !app.config.dry => drop(save_reaction(&app, &reaction.0, false).await),
            _ => {}
        }

        let Some(guild) = created else { continue };
        if !caught_up.insert(guild) {
            continue;
        }
        if let Some(options) = replay.take() {
            let (replay_app, replaying) = (Arc::clone(&app), Arc::clone(&agents));
            nanocode_executor::spawn(async move {
                let outcome = replay::run(replay_app, replaying, options).await;
                if let Err(error) = &outcome {
                    log(json!({ "event": "replay.failed", "error": error }));
                }
                std::process::exit(i32::from(outcome.is_err()));
            });
            continue;
        }
        if quiet && !backfill {
            continue;
        }
        if backfill {
            let saved = archive::crawl(&app, guild, true).await;
            log(json!({ "event": "backfill.guild", "guild": guild, "saved": saved }));
            if expected.is_some_and(|expected| caught_up.len() >= expected) {
                log(json!({ "event": "backfill.done" }));
                return Ok(());
            }
            continue;
        }

        if resumed.insert(guild) {
            let cache_app = Arc::clone(&app);
            let resuming = Arc::clone(&agents);
            nanocode_executor::spawn(async move {
                resuming.resume(move |channel| cache_app.cache().guild_of(channel).is_some_and(|found| found.id == guild)).await;
            });
        }
        let crawl_app = Arc::clone(&app);
        nanocode_executor::spawn(async move {
            let saved = archive::crawl(&crawl_app, guild, false).await;
            log(json!({ "event": "catchup.done", "guild": guild, "saved": saved }));
        });
    }

    gateway.await.map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use twilight_model::{channel::message::EmojiReactionType, id::Id};

    #[test]
    fn reactions_keep_their_emoji_as_written() {
        assert_eq!(super::reaction_emoji(&EmojiReactionType::Unicode { name: "🔥".into() }), "🔥");
        let custom = EmojiReactionType::Custom { animated: false, id: Id::new(42), name: Some("pog".into()) };
        assert_eq!(super::reaction_emoji(&custom), "<:pog:42>");
        let gone = EmojiReactionType::Custom { animated: true, id: Id::new(7), name: None };
        assert_eq!(super::reaction_emoji(&gone), "<a:_:7>");
    }
}
