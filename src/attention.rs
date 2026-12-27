//! What people and imp do with the server's memories (memory.rs), matched on every message: imp
//! using one is kept, so "again?" in reply to it makes it join_only.

use std::sync::Arc;

use serde_json::json;

use crate::{
    agent::now,
    app::App,
    db::Message,
    discord::Id,
    memory::{self, Memory, Said},
    noticer,
};

/// How long a server's memories are reused for matching messages.
const MEMORIES_MS: i64 = 60_000;

async fn server_memories(app: &App, guild: &str) -> Result<Arc<Vec<Memory>>, String> {
    let at = now();
    if let Some((read, found)) = app.memories.lock().expect("memories lock").get(guild)
        && at - read < MEMORIES_MS
    {
        return Ok(Arc::clone(found));
    }
    let found = Arc::new(app.db().guild_memories(guild).await?);
    app.memories.lock().expect("memories lock").insert(guild.to_owned(), (at, Arc::clone(&found)));
    Ok(found)
}

/// Every message in a server: imp's uses of memories, and people tiring of them.
pub async fn on_message(app: &App, message: &Message, stickers: &[String]) {
    if let Err(error) = track(app, message, stickers).await {
        crate::log(json!({ "event": "memory.untracked", "message": message.id, "error": error }));
    }
}

async fn track(app: &App, message: &Message, stickers: &[String]) -> Result<(), String> {
    let guild = message.guild_id.as_str();
    let me = app.cache().me.map(|id| id.to_string()).unwrap_or_default();
    let mine = !me.is_empty() && message.author_id == me;
    if message.bot && !mine {
        return Ok(());
    }
    let db = app.db();
    if mine {
        for found in memory::mentioned(&server_memories(app, guild).await?, &Said::new(&message.content, stickers)) {
            if db.save_use(guild, &found.id, &message.channel_id, &message.id, "message", message.created_at).await? {
                crate::log(json!({ "event": "memory.used", "memory": found.id, "channel": message.channel_id, "message": message.id, "how": "message" }));
            }
        }
    }
    // "again?" or "we get it" in reply to imp's callback: imp stops starting that bit.
    if !mine
        && let Some(parent) = &message.reply_to
        && noticer::tired(&message.content)
    {
        for found in db.uses_in(guild, parent).await? {
            tire(app, guild, &found, &message.id).await?;
        }
    }
    Ok(())
}

async fn tire(app: &App, guild: &str, memory: &str, by: &str) -> Result<(), String> {
    if app.db().set_join_only(guild, memory).await? {
        app.memories_changed(guild);
        crate::log(json!({ "event": "memory.tired", "memory": memory, "message": by }));
    }
    Ok(())
}

/// A reaction someone added.
pub struct Reaction {
    pub message_id: String,
    pub channel_id: String,
    pub user_id: String,
    /// A unicode emoji, or a custom one as <:name:id>.
    pub emoji: String,
}

/// A reaction someone added: imp reacting with a memory's custom emoji uses it, and a 👎 or 😐 on
/// imp's callback makes it join_only.
pub async fn on_reaction(app: &App, reaction: &Reaction, guild: &str) {
    if let Err(error) = reacted(app, reaction, guild).await {
        crate::log(json!({ "event": "memory.untracked", "message": reaction.message_id, "error": error }));
    }
}

async fn reacted(app: &App, reaction: &Reaction, guild: &str) -> Result<(), String> {
    let me = app.cache().me.map(|id| id.to_string()).unwrap_or_default();
    let db = app.db();
    if !me.is_empty() && reaction.user_id == me {
        let Some(memory::Alias::Id(id)) = memory::alias(&reaction.emoji) else { return Ok(()) };
        let memories = server_memories(app, guild).await?;
        for found in memory::with_id(&memories, &id) {
            if db.save_use(guild, &found.id, &reaction.channel_id, &reaction.message_id, "reaction", crate::agent::now()).await? {
                crate::log(
                    json!({ "event": "memory.used", "memory": found.id, "channel": reaction.channel_id, "message": reaction.message_id, "how": "reaction" }),
                );
            }
        }
        return Ok(());
    }
    if noticer::tired_reaction(&reaction.emoji) {
        for found in db.uses_in(guild, &reaction.message_id).await? {
            tire(app, guild, &found, &reaction.message_id).await?;
        }
    }
    Ok(())
}

/// What a turn's prompt gets about memories: what the messages it answers refer to (memory.rs).
pub async fn recall(app: &App, channel: Id, asker: &str, said: &[Said]) -> Option<String> {
    let readable = app.cache().readable(channel);
    let memories = app.db().memories(&readable).await.ok()?;
    memory::references_note(&memory::referenced(&memories, said, asker))
}
