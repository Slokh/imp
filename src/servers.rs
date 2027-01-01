//! Which servers imp is on in. Anyone can invite it, but it reads, keeps and says nothing in a server until the
//! maintainer approves it, asked in a direct message. Then it says hello there, before it keeps anything. The maintainer
//! can suspend one later and resume it (the console does both). After imp is removed from one, its data leaves the database in a week.

use std::sync::Arc;

use serde_json::json;
use twilight_model::gateway::{event::DispatchEvent, payload::incoming::GuildCreate};

use crate::{
    actions::{self, Used},
    agent::now,
    app::App,
    archive,
    discord::Id,
};

/// How long a server's data outlives imp's removal from it, in case that was a mistake.
pub const KEPT: i64 = 7 * 24 * 3_600_000;

/// Someone else picks a server's name, so it shows as plain text: no links or formatting.
fn plain(name: &str) -> String {
    format!("`{}`", name.replace('`', "'"))
}

/// Follows imp into and out of servers. `created` is the server Discord just said imp is in, if it did.
pub async fn on_event(app: &Arc<App>, event: &DispatchEvent, created: Option<Id>, name: Option<String>) {
    match event {
        DispatchEvent::GuildCreate(guild) => {
            let (Some(id), GuildCreate::Available(guild)) = (created, guild.as_ref()) else { return };
            match returned(app, id).await {
                Some(approved) => app.set_active(id, approved),
                None => {
                    let app = Arc::clone(app);
                    let about = format!("{} ({} members, owned by <@{}>)", plain(&guild.name), guild.member_count.unwrap_or_default(), guild.owner_id);
                    nanocode_executor::spawn(async move { ask(&app, id, &about).await });
                }
            }
        }
        DispatchEvent::GuildDelete(deleted) => {
            app.set_active(deleted.id.get(), false);
            // Unavailable is an outage at Discord, and it says when that is over.
            if deleted.unavailable != Some(true) {
                left(app, deleted.id.get(), name).await;
            }
        }
        // imp may have been removed from some while it was away.
        DispatchEvent::Ready(ready) => match app.db().servers().await {
            Ok(known) => {
                for id in known.iter().filter_map(|guild| guild.parse::<Id>().ok()) {
                    if !ready.guilds.iter().any(|guild| guild.id.get() == id) {
                        app.set_active(id, false);
                        left(app, id, None).await;
                    }
                }
            }
            Err(error) => crate::log(json!({ "event": "server.unread", "error": error })),
        },
        _ => {}
    }
}

/// Whether a server imp is in is approved, or None for a new one. Nothing works without the database, so this waits for it.
async fn returned(app: &App, guild: Id) -> Option<bool> {
    loop {
        match app.db().server_joined(&guild.to_string()).await {
            Ok(known) => return known,
            Err(error) => crate::log(json!({ "event": "server.unread", "error": error })),
        }
        nanocode_executor::sleep(std::time::Duration::from_secs(5)).await;
    }
}

/// Asks the maintainer about a new server, once. One that couldn't be asked about is asked about on the next connection.
async fn ask(app: &App, guild: Id, about: &str) {
    let content = format!("I was added to {about}. I read, keep and say nothing there until you approve it.");
    let row = actions::row(&[actions::button(3, "Approve", format!("approve:{guild}"))]);
    let payload = json!({ "allowed_mentions": { "parse": [] }, "content": content, "components": [row] });
    let asked = match app.rest.send_private(app.config.maintainer, &payload).await {
        Ok(_) => app.db().add_server(&guild.to_string()).await,
        Err(error) => Err(error.to_string()),
    };
    match asked {
        Ok(()) => crate::log(json!({ "event": "server.asked", "guild": guild })),
        Err(error) => crate::log(json!({ "event": "server.unasked", "guild": guild, "error": error })),
    }
}

async fn left(app: &Arc<App>, guild: Id, name: Option<String>) {
    let now = now();
    match app.db().server_left(&guild.to_string(), now).await {
        Ok(Some(true)) => {}
        Ok(_) => return,
        Err(error) => return crate::log(json!({ "event": "server.unsaved", "guild": guild, "error": error })),
    }
    crate::log(json!({ "event": "server.left", "guild": guild }));
    let name = name.map_or_else(|| format!("a server (`{guild}`)"), |name| plain(&name));
    let content = format!("I was removed from {name}. I'll delete everything I kept for it <t:{}:R>, unless I'm added back before then.", (now + KEPT) / 1000);
    let row = actions::row(&[actions::button(4, "Delete now", format!("forget:{guild}"))]);
    let payload = json!({ "allowed_mentions": { "parse": [] }, "content": content, "components": [row] });
    let app = Arc::clone(app);
    nanocode_executor::spawn(async move {
        if let Err(error) = app.rest.send_private(app.config.maintainer, &payload).await {
            crate::log(json!({ "event": "server.untold", "guild": guild, "error": error.to_string() }));
        }
    });
}

/// What imp says in a server before it keeps anything there. Three weeks is `KEPT` and room for backups made until then.
const HELLO: &str = "Hi, I'm imp, an AI bot. Mention me or reply to me and I'll answer. I can dig up old conversations, look things up, set reminders, run polls, and make little games and pages.\n\n\
    I'm now saving this server's full message history, old and new, from every channel I can see. When I answer, I only search channels that everyone reading can already see. \
    If I'm removed, everything I kept for this server is deleted within about three weeks.\n\n\
    Server admins can ask me to set our web address or time zone, or to let a role help run me.";

/// Says hello in a new server, or gives why it couldn't. Discord posts it once if this runs again within a few minutes.
async fn greet(app: &App, guild: Id) -> Result<(), &'static str> {
    let channel = {
        let cache = app.cache();
        if cache.guild(guild).is_none() {
            return Err("I can't see that server right now. If I'm still in it, approve it again in a few minutes.");
        }
        cache.hello_channel(guild)
    };
    let Some(channel) = channel else {
        return Err("I can't post in any text channel there, so I couldn't tell people what I keep. Let me post in one, then approve it again.");
    };
    let payload = json!({ "allowed_mentions": { "parse": [] }, "content": HELLO, "enforce_nonce": true, "nonce": format!("h{guild}") });
    if let Err(error) = app.rest.send(channel, &payload, &[]).await {
        crate::log(json!({ "event": "server.ungreeted", "guild": guild, "channel": channel, "error": error.to_string() }));
        return Err("I couldn't post there to tell people what I keep, so I'm still off. Approve it again to retry.");
    }
    crate::log(json!({ "event": "server.greeted", "guild": guild, "channel": channel }));
    Ok(())
}

/// Turns imp on in a server, new or suspended, and reads what it hasn't. A new one gets a hello first. Gives why when it stays off.
pub async fn approve(app: &Arc<App>, guild: Id) -> Result<Result<(), &'static str>, String> {
    const GONE: &str = "I'm not in that server any more.";
    let id = guild.to_string();
    match app.db().server_was_on(&id).await? {
        None => return Ok(Err(GONE)),
        Some(true) => {}
        Some(false) => {
            if let Err(why) = greet(app, guild).await {
                return Ok(Err(why));
            }
        }
    }
    if !app.db().approve_server(&id).await? {
        return Ok(Err(GONE));
    }
    crate::log(json!({ "event": "server.approved", "guild": guild }));
    // During an outage it goes on when Discord says the server is back.
    if app.cache().guild(guild).is_some() {
        app.set_active(guild, true);
        let app = Arc::clone(app);
        nanocode_executor::spawn(async move {
            save_channels(&app, guild, None).await;
            archive::catch_up(&app, guild, None).await;
        });
    }
    Ok(Ok(()))
}

/// Turns imp off in a server and keeps its data. False when it wasn't on there.
pub async fn suspend(app: &App, guild: Id) -> Result<bool, String> {
    let was = app.active(guild);
    // First, so nothing new starts while the turns that wait are dropped.
    app.set_active(guild, false);
    let suspended = app.db().suspend_server(&guild.to_string()).await;
    match suspended {
        Ok(true) => crate::log(json!({ "event": "server.suspended", "guild": guild })),
        Ok(false) => {}
        Err(_) => app.set_active(guild, was),
    }
    suspended
}

/// A press in a direct message: the maintainer's answer about a server.
pub async fn pressed(used: &Used<'_>, content: &str, button: &str) {
    let app = used.app;
    let Some((action, Ok(guild))) = button.split_once(':').map(|(action, guild)| (action, guild.parse::<Id>())) else { return };
    if used.user != app.config.maintainer {
        return used.say("Only imp's maintainer can do that.").await;
    }
    let (done, said) = match action {
        "approve" => (approve(app, guild).await, "Approved. I said hello there, and I'm reading its history now."),
        "forget" => {
            let expired = app.db().expire_server(&guild.to_string()).await;
            (expired.map(|due| due.then_some(()).ok_or("I'm back in that server, or its data is already gone.")), "Deleting it all now.")
        }
        _ => return,
    };
    match done {
        Ok(Ok(())) => {}
        Ok(Err(why)) => return used.say(why).await,
        Err(error) => {
            crate::log(json!({ "event": "server.unsaved", "guild": guild, "error": error }));
            return used.say("That didn't save. Try again in a minute.").await;
        }
    }
    let edited = json!({ "type": 7, "data": { "allowed_mentions": { "parse": [] }, "content": format!("{content}\n-# {said}"), "components": [] } });
    used.respond(&edited).await;
    if action == "forget" {
        crate::log(json!({ "event": "server.forgotten", "guild": guild }));
        tick(app, now()).await;
    }
}

/// Saves the names of a server's channels, or only of some.
pub async fn save_channels(app: &App, guild: Id, only: Option<&[Id]>) {
    let rows = app.cache().channel_rows(guild, only);
    for row in rows {
        if let Err(error) = app.db().save_channel(&row.id, &row.guild, &row.name, &row.kind, row.parent.as_deref()).await {
            crate::log(json!({ "event": "channel.unsaved", "channel": row.id, "error": error }));
        }
    }
}

/// Takes a server's emojis off Discord, before the list of them is deleted.
async fn delete_emojis(app: &App, guild: &str) {
    let Some(application) = app.cache().application else { return };
    let Ok(emojis) = app.db().own_emojis(guild).await else { return };
    for emoji in emojis {
        if let Err(error) = app.rest.delete_application_emoji(application, &emoji).await {
            crate::log(json!({ "event": "emoji.undeleted", "error": error.to_string() }));
        }
    }
}

/// Deletes the data of servers imp was removed from long enough ago.
pub async fn tick(app: &App, now: i64) {
    let due = match app.db().removed_servers(now - KEPT).await {
        Ok(due) => due,
        Err(error) => return crate::log(json!({ "event": "server.unread", "error": error })),
    };
    for guild in due {
        delete_emojis(app, &guild).await;
        match app.db().delete_server(&guild).await {
            Ok(()) => {
                app.forget_server(guild.parse().unwrap_or_default());
                crate::log(json!({ "event": "server.deleted", "guild": guild }));
            }
            Err(error) => crate::log(json!({ "event": "server.undeleted", "guild": guild, "error": error })),
        }
    }
    if let Err(error) = app.db().sweep().await {
        crate::log(json!({ "event": "sweep.failed", "error": error }));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_server_name_shows_as_plain_text() {
        assert_eq!(super::plain("[a](https://b) `c`"), "`[a](https://b) 'c'`");
    }
}
