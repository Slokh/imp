use serde_json::json;

use crate::{app::App, db::Message, discord::Id};

pub async fn crawl(app: &App, guild: Id, full: bool) -> usize {
    let mut channels = {
        let cache = app.cache();
        cache.guild(guild).map(|guild| cache.readable_by_me(guild)).unwrap_or_default()
    };
    if let Ok(threads) = app.rest.active_threads(guild).await {
        channels.extend(threads.iter().map(|thread| thread.id.get()));
    }
    // A catch-up also reads the threads archived most recently, which may have had
    // messages while imp was away; a backfill reads every archived thread.
    {
        let parents = app.cache().thread_parents(guild);
        for parent in parents {
            if let Ok(threads) = app.rest.archived_threads(parent, full).await {
                for thread in &threads {
                    app.cache().put_any(thread);
                    let name = thread.name.clone().unwrap_or_default();
                    let parent = parent.to_string();
                    let _ = app.db().save_channel(&thread.id.to_string(), &guild.to_string(), &name, "thread", Some(&parent)).await;
                    // A catch-up reads a thread only when its last message isn't archived yet.
                    let missing = match thread.last_message_id {
                        Some(last) => !matches!(app.db().message(&guild.to_string(), &last.to_string()).await, Ok(Some(_))),
                        None => false,
                    };
                    if full || missing {
                        channels.push(thread.id.get());
                    }
                }
            }
        }
    }

    let mut total = 0;
    for channel in channels {
        total += crawl_channel(app, guild, channel, full).await;
    }
    total
}

async fn crawl_channel(app: &App, guild: Id, channel: Id, full: bool) -> usize {
    let guild = guild.to_string();
    let mut saved = 0;
    let mut before: Option<Id> = None;

    loop {
        let batch = match app.rest.messages(channel, before).await {
            Ok(batch) => batch,
            Err(error) => {
                crate::log(json!({ "event": "crawl.failed", "channel": channel, "error": error.to_string() }));
                break;
            }
        };
        if batch.is_empty() {
            break;
        }

        let converted: Vec<_> = {
            let cache = app.cache();
            batch.iter().map(|message| Message { guild_id: guild.clone(), ..cache.convert(message) }).collect()
        };
        let mut known = false;
        for message in &converted {
            known |= matches!(app.db().save_message(message).await, Ok(false));
            saved += 1;
        }

        before = batch.last().map(|message| message.id.get());
        if known && !full {
            break;
        }
        if known && full {
            let oldest = app.db().oldest(&guild, &channel.to_string()).await.ok().flatten();
            before = oldest.and_then(|message| message.id.parse().ok()).or(before);
        }
        if batch.len() < 100 {
            break;
        }
    }

    if saved > 0 {
        crate::log(json!({ "event": "crawl.channel", "channel": channel, "saved": saved }));
    }
    saved
}
