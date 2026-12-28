//! Which servers imp is on in. Anyone can invite it, but it reads, keeps and says nothing in a server until the
//! maintainer approves it, asked in a direct message. The maintainer can suspend one later and resume it (the console
//! does both). After imp is removed from one, its data goes in a week.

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

/// Turns imp on in a server, new or suspended, and reads what it hasn't. False when imp isn't in it any more.
pub async fn approve(app: &Arc<App>, guild: Id) -> Result<bool, String> {
    if !app.db().approve_server(&guild.to_string()).await? {
        return Ok(false);
    }
    crate::log(json!({ "event": "server.approved", "guild": guild }));
    // During an outage it goes on when Discord says the server is back.
    if app.cache().guild(guild).is_some() {
        app.set_active(guild, true);
        let app = Arc::clone(app);
        nanocode_executor::spawn(async move {
            save_channels(&app, guild, None).await;
            archive::catch_up(&app, guild).await;
        });
    }
    Ok(true)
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
    let (done, said, refused) = match action {
        "approve" => (approve(app, guild).await, "Approved. I'm reading its history now.", "I'm not in that server any more."),
        "forget" => (app.db().expire_server(&guild.to_string()).await, "Deleting it all now.", "I'm back in that server, or its data is already gone."),
        _ => return,
    };
    match done {
        Ok(true) => {}
        Ok(false) => return used.say(refused).await,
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

/// Deletes the data of servers imp was removed from long enough ago.
pub async fn tick(app: &App, now: i64) {
    let due = match app.db().removed_servers(now - KEPT).await {
        Ok(due) => due,
        Err(error) => return crate::log(json!({ "event": "server.unread", "error": error })),
    };
    for guild in due {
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
