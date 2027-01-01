//! A server's settings, changed by asking imp: its web address, its default time zone, the role whose members are its
//! admins, and deleting an Imprint. What can't be taken back, or hands someone power, waits for a button.

use serde_json::{Value, json};

use crate::{
    actions::{Used, button, settle},
    app::{App, Turn},
    discord::Id,
    imprints::{address as written, free_form, label, origin},
};

const LATER: &str = "That didn't save. Try again in a minute.";
/// Discord's limit on a button's label.
const LABEL: usize = 80;

enum Who {
    Manager,
    Admin,
    Maintainer,
}

/// Checked when someone asks and again when someone presses, who may be someone else.
async fn permit(app: &App, guild: Id, user: Id, who: Who) -> Result<(), String> {
    let (allowed, refused) = match who {
        Who::Manager => (app.runs(guild, user), "Only someone who can manage this server can pick who my admins are."),
        Who::Admin => (app.admin(guild, user).await, "Only one of my admins in this server can do that."),
        Who::Maintainer => (user == app.config.maintainer, "Only my maintainer can do that in another server."),
    };
    if allowed { Ok(()) } else { Err(refused.to_owned()) }
}

/// The server_settings tool: shows the settings, makes a change, or puts its button under the reply.
pub async fn ask(app: &App, turn: &Turn, user: Option<Id>, input: &Value) -> Result<Value, String> {
    let get = |key: &str| input[key].as_str().map(str::trim).filter(|value| !value.is_empty());
    let (address, role, zone, imprint, server) = (get("address"), get("admin_role"), get("time_zone"), get("delete_imprint"), get("server"));
    match [address, role, zone, imprint].into_iter().flatten().count() {
        0 if server.is_some() => return Err("server only goes with delete_imprint".into()),
        0 => return show(app, turn.guild, user).await,
        1 => {}
        _ => return Err("Make one change per call".into()),
    }
    let user = user.filter(|_| turn.request != 0 && turn.asker.is_none()).ok_or("Settings change only when someone asks for it in a message to you")?;
    let (db, guild) = (app.db(), turn.guild.to_string());
    if let Some(zone) = zone {
        permit(app, turn.guild, user, Who::Admin).await?;
        db.set_server_zone(&guild, zone, crate::agent::now()).await?;
        changed("time_zone", turn.guild, user);
        return show(app, turn.guild, Some(user)).await;
    }
    let (style, text, change, will) = if let Some(role) = role {
        permit(app, turn.guild, user, Who::Manager).await?;
        if role.eq_ignore_ascii_case("none") {
            (
                2,
                "Remove the admin role".to_owned(),
                "admins:".to_owned(),
                "Only people who can manage this server will be able to change these settings.".to_owned(),
            )
        } else {
            let (id, name) = app.cache().guild(turn.guild).ok_or("Not connected to this server yet")?.find_role(role)?;
            (
                1,
                format!("Make admins: {name}"),
                format!("admins:{id}"),
                format!("Everyone with {name} will be able to change these settings and delete Imprints."),
            )
        }
    } else {
        permit(app, turn.guild, user, if server.is_some() { Who::Maintainer } else { Who::Admin }).await?;
        if app.imprints.get().is_none() {
            return Err("Imprints are off".into());
        }
        if let Some(wanted) = address {
            let name = written(wanted).filter(|name| free_form(name)).ok_or("Pick another name: up to 40 letters, digits and hyphens")?;
            let (current, permanent) = db.imprint_address(&guild).await?;
            if name == current {
                return Err(format!("This server is already at {}", origin(&name)));
            }
            if db.imprint_address_taken(&name).await? {
                return Err("Another server has that name".into());
            }
            if current == permanent {
                if !db.set_imprint_vanity(&guild, &name).await? {
                    return Err("Another server has that name".into());
                }
                changed("address", turn.guild, user);
                return show(app, turn.guild, Some(user)).await;
            }
            let will = format!("Links to {} stop working and another server can take that name. {} always works.", origin(&current), origin(&permanent));
            (1, format!("Move to {name}.imp.house"), format!("address:{name}"), will)
        } else {
            // People may give a title, so "Pocket Putt" finds pocket-putt.
            let slug = imprint.unwrap_or_default().to_lowercase().replace(' ', "-");
            let elsewhere = server.map(|server| written(server).ok_or("Give the other server's address, like the name in name.imp.house")).transpose()?;
            let found = if label(&slug) { db.imprint_named(elsewhere.as_deref(), &guild, &slug).await? } else { None };
            let id = found.ok_or("No Imprint with that name there. Use the name in its link, like pocket-putt")?;
            let from = elsewhere.map(|server| format!(" from {server}")).unwrap_or_default();
            (
                4,
                format!("Delete {slug}{from}"),
                format!("delete:{id}"),
                format!("Deletes {slug}{from} with every version and everything saved in it, for good."),
            )
        }
    };
    let text: String = text.chars().take(LABEL).collect();
    let press = button(style, &text, format!("set:{change}"));
    let mut confirm = turn.confirm.lock().expect("confirm lock");
    if confirm.as_ref().is_some_and(|other| *other != press) {
        return Err("Your reply already has a button for another change. Do this one after it".into());
    }
    *confirm = Some(press);
    Ok(json!({ "confirm": text, "will": will }))
}

async fn show(app: &App, guild: Id, user: Option<Id>) -> Result<Value, String> {
    let on = app.imprints.get().is_some();
    let role = app.db().admin_role(&guild.to_string()).await?;
    let role = role.parse().ok().and_then(|role| app.cache().guild(guild)?.role_name(role).map(str::to_owned));
    let mut can_change = Vec::new();
    if let Some(user) = user {
        if app.admin(guild, user).await {
            can_change.push("time_zone");
            if on {
                can_change.extend(["address", "delete_imprint"]);
            }
        }
        if app.runs(guild, user) {
            can_change.push("admin_role");
        }
    }
    let (zone, _) = app.zone(&guild.to_string(), "").await;
    let mut settings = json!({ "admin_role": role, "time_zone": zone, "asker_can_change": can_change });
    if on {
        let (current, permanent) = app.db().imprint_address(&guild.to_string()).await?;
        settings["address"] = origin(&current).into();
        settings["permanent_address"] = origin(&permanent).into();
    }
    Ok(settings)
}

fn changed(setting: &str, guild: Id, user: Id) {
    crate::log(json!({ "event": "settings.changed", "setting": setting, "guild": guild, "user": user }));
}

/// Makes the change a button is for.
pub async fn pressed(used: &Used<'_>, message: Id, change: &str) {
    let Some((setting, value)) = change.split_once(':') else { return };
    let (db, guild) = (used.app.db(), used.guild.to_string());
    let who = match setting {
        "admins" => Who::Manager,
        "address" => Who::Admin,
        _ => match db.imprint_owner(value).await {
            Ok(Some(owner)) if owner == guild => Who::Admin,
            Ok(Some(_)) => Who::Maintainer,
            Ok(None) => return used.say("That Imprint is already gone.").await,
            Err(_) => return used.say(LATER).await,
        },
    };
    if let Err(refused) = permit(used.app, used.guild, used.user, who).await {
        return used.say(&refused).await;
    }
    if !used.accept().await {
        return;
    }
    let made = match setting {
        "admins" => db.save_admin_role(&guild, value).await.map(|()| {
            Some(match value {
                "" => "Only people who can manage this server can change my settings now".to_owned(),
                role => format!("People with <@&{role}> can change my settings now"),
            })
        }),
        "address" => db.set_imprint_vanity(&guild, value).await.map(|set| set.then(|| format!("This server is now at {}", origin(value)))),
        _ => db.imprint_delete(value).await.map(|()| Some("Deleted, with everything saved in it".to_owned())),
    };
    match made {
        Ok(Some(note)) => {
            changed(setting, used.guild, used.user);
            settle(used.app, used.channel, message, Some(&note)).await;
        }
        Ok(None) => used.tell("Another server took that name. Ask me for a different one.").await,
        Err(error) => {
            crate::log(json!({ "event": "action.failed", "button": change, "error": error }));
            used.tell(LATER).await;
        }
    }
}
