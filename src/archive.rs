//! What people said before imp was there, or while it was away: each channel is read back to its start once, and after
//! that to where the last read got. A channel opened to imp later is read then.

use std::collections::HashSet;

use serde_json::json;
use twilight_model::channel::Channel;

use crate::{agent::now, app::App, db::Message, discord::Id};

/// How far a read reaches into the last one, for messages sent while it started.
const OVERLAP: i64 = 60_000;

/// Reads what a server's channels have that isn't archived: all of them, or only some and their threads.
pub async fn catch_up(app: &App, guild: Id, only: Option<&HashSet<Id>>) {
    let saved = crawl(app, guild, only).await;
    crate::log(json!({ "event": "catchup.done", "guild": guild, "saved": saved }));
}

async fn crawl(app: &App, guild: Id, only: Option<&HashSet<Id>>) -> usize {
    let wanted = |channel: Id| only.is_none_or(|only| only.contains(&channel));
    let started = now();
    let server = guild.to_string();
    let marks = match app.db().read_marks(&server).await {
        Ok(marks) => marks,
        Err(error) => {
            crate::log(json!({ "event": "crawl.failed", "guild": guild, "error": error }));
            return 0;
        }
    };
    let since = |channel: Id| marks.get(&channel.to_string()).copied().unwrap_or_default();

    let mut channels = {
        let cache = app.cache();
        cache.guild(guild).map(|guild| cache.readable_by_me(guild)).unwrap_or_default()
    };
    channels.retain(|channel| wanted(*channel));
    let unread = |channels: &[Id]| channels.iter().copied().filter(|channel| !marks.contains_key(&channel.to_string())).collect::<Vec<_>>();
    // Before the threads are looked up, which can take a while.
    app.set_unread(&unread(&channels), true);
    match app.rest.active_threads(guild).await {
        Ok(threads) => {
            for thread in threads.iter().filter(|thread| thread.parent_id.is_some_and(|parent| wanted(parent.get()))) {
                save_thread(app, &server, thread).await;
                channels.push(thread.id.get());
            }
        }
        Err(error) => crate::log(json!({ "event": "crawl.failed", "guild": guild, "error": error.to_string() })),
    }
    let parents = app.cache().thread_parents(guild);
    for parent in parents.into_iter().filter(|parent| wanted(*parent)) {
        let Ok(threads) = app.rest.archived_threads(parent).await else { continue };
        for thread in &threads {
            app.cache().put_any(thread);
            save_thread(app, &server, thread).await;
            if thread.last_message_id.is_some_and(|last| sent_at(last.get()) >= since(thread.id.get())) {
                channels.push(thread.id.get());
            }
        }
    }
    channels.sort_unstable();
    channels.dedup();
    app.set_unread(&unread(&channels), true);

    let mut total = 0;
    for &channel in &channels {
        // imp can be removed meanwhile.
        if !app.active(guild) {
            break;
        }
        match read(app, guild, channel, since(channel)).await {
            Ok(saved) => {
                total += saved;
                // Not reached on an error or a restart, so the next connection reads that channel again.
                let _ = app.db().mark_read(&server, &channel.to_string(), started - OVERLAP).await;
                if saved > 0 {
                    crate::log(json!({ "event": "crawl.channel", "channel": channel, "saved": saved }));
                }
            }
            Err(error) => crate::log(json!({ "event": "crawl.failed", "channel": channel, "error": error })),
        }
        app.set_unread(&[channel], false);
    }
    app.set_unread(&channels, false);
    total
}

async fn save_thread(app: &App, guild: &str, thread: &Channel) {
    let parent = thread.parent_id.map(|parent| parent.to_string());
    let _ = app.db().save_channel(&thread.id.to_string(), guild, thread.name.as_deref().unwrap_or_default(), "thread", parent.as_deref()).await;
}

/// Archives a channel's messages since a time, newest first, and gives how many were new.
async fn read(app: &App, guild: Id, channel: Id, since: i64) -> Result<usize, String> {
    let server = guild.to_string();
    let mut saved = 0;
    let mut before = None;
    loop {
        let batch = app.rest.messages(channel, before).await.map_err(|error| error.to_string())?;
        let recent: Vec<_> = {
            let cache = app.cache();
            let recent = batch.iter().filter(|message| sent_at(message.id.get()) >= since);
            recent.map(|message| Message { guild_id: server.clone(), ..cache.convert(message) }).collect()
        };
        for message in &recent {
            saved += usize::from(app.db().save_message(message).await?);
        }
        if batch.len() < 100 || recent.len() < batch.len() {
            return Ok(saved);
        }
        if !app.active(guild) {
            return Err("imp was removed from the server".to_owned());
        }
        before = batch.last().map(|message| message.id.get());
    }
}

/// When Discord made an id, in ms.
const fn sent_at(id: Id) -> i64 {
    (id >> 22) as i64 + 1_420_070_400_000
}
