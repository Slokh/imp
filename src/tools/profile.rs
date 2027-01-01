//! imp's own profile, and the server's emojis.

use serde_json::{Value, json};

use super::{by_admin, by_maintainer, files::image_uri, server, string};

use crate::app::{App, Turn};

pub(super) async fn profile(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    if !input["nickname"].is_null() && !by_admin(app, turn).await {
        return Err("Only a server admin can change the nickname".into());
    }
    if ["avatar", "banner", "about", "status", "activity"].iter().any(|field| !input[*field].is_null()) && !by_maintainer(app, turn).await {
        return Err("Only your maintainer can change your picture, banner, About Me, status or activity, since every server sees the same ones".into());
    }
    let mut changed = Vec::new();
    let mut errors = Vec::new();

    let mut user = serde_json::Map::new();
    for (field, side) in [("avatar", 1024), ("banner", 1500)] {
        if let Some(path) = string(input, field) {
            match image_uri(app, turn, path, side).await {
                Ok(uri) => drop(user.insert(field.to_owned(), uri.into())),
                Err(error) => errors.push(error),
            }
        }
    }
    if !user.is_empty() {
        let fields: Vec<String> = user.keys().cloned().collect();
        match app.rest.set_user(&Value::Object(user)).await {
            Ok(()) => changed.extend(fields),
            Err(error) => errors.push(error.to_string()),
        }
    }

    if let Some(nickname) = input["nickname"].as_str() {
        let guild = server(app, turn)?;
        let nick = nickname.trim();
        match app.rest.set_member(guild, &json!({ "nick": if nick.is_empty() { Value::Null } else { nick.into() } })).await {
            Ok(()) => changed.push("nickname".to_owned()),
            Err(error) => errors.push(error.to_string()),
        }
    }

    if let Some(about) = input["about"].as_str() {
        match app.rest.set_application(&json!({ "description": about.trim() })).await {
            Ok(()) => changed.push("about".to_owned()),
            Err(error) => errors.push(error.to_string()),
        }
    }

    if input["status"].is_string() || input["activity"].is_object() {
        let saved = app.db().setting("presence").await?.and_then(|saved| serde_json::from_str::<Value>(&saved).ok());
        let presence = presence(saved, input)?;
        app.db().save_setting("presence", &presence.to_string()).await?;
        app.gateway.send(json!({ "op": 3, "d": presence })).map_err(|_| "The gateway is not running")?;
        changed.push("presence".to_owned());
    }

    if changed.is_empty() && errors.is_empty() {
        return Err("Give at least one field to change".into());
    }
    crate::log(json!({ "event": "profile.updated", "changed": changed, "errors": errors, "request": turn.request }));
    Ok(json!({ "changed": changed, "errors": errors }))
}

/// The presence to send: the saved one with this call's status and activity on top.
fn presence(saved: Option<Value>, input: &Value) -> Result<Value, String> {
    let mut presence = saved.unwrap_or_else(|| json!({ "activities": [], "afk": false, "since": null, "status": "online" }));
    if let Some(status) = input["status"].as_str() {
        presence["status"] = status.into();
    }
    if input["activity"].is_object() {
        let kind = input["activity"]["type"].as_str().unwrap_or("none");
        let label = input["activity"]["text"].as_str().map(str::trim).unwrap_or_default();
        presence["activities"] = match (kind, label) {
            ("none", _) => json!([]),
            (_, "") => return Err("activity text is required".into()),
            ("custom", label) => json!([{ "name": "Custom Status", "state": label, "type": 4 }]),
            (kind, label) => {
                let code = match kind {
                    "playing" => 0,
                    "listening" => 2,
                    "watching" => 3,
                    "competing" => 5,
                    other => return Err(format!("Unknown activity type {other}")),
                };
                json!([{ "name": label, "type": code }])
            }
        };
    }
    Ok(presence)
}

pub(super) async fn emoji(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let name: String = string(input, "name")
        .ok_or("name is required")?
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() { character } else { '_' })
        .take(32)
        .collect();
    if name.len() < 2 {
        return Err("name needs at least 2 letters or digits".into());
    }
    let path = string(input, "path").ok_or("path is required")?;
    let uri = image_uri(app, turn, path, 128).await?;
    if uri.len() > 350_000 {
        return Err("The emoji image is over Discord's 256 KB limit; use a smaller or simpler image".into());
    }
    let application = app.cache().application.ok_or("Not connected to Discord yet")?;
    let created = app.rest.create_application_emoji(application, &name, &uri).await.map_err(|error| error.to_string())?;
    app.db().save_emoji(&turn.guild.to_string(), &created).await?;
    crate::log(json!({ "event": "emoji.created", "emoji": created, "request": turn.request }));
    Ok(json!({ "emoji": created }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn presence_keeps_what_a_call_leaves_out() {
        let set = super::presence(None, &serde_json::json!({ "activity": { "type": "custom", "text": "plotting" } })).unwrap();
        assert_eq!(set["status"], "online");
        assert_eq!(set["activities"][0]["state"], "plotting");
        let idle = super::presence(Some(set), &serde_json::json!({ "status": "idle" })).unwrap();
        assert_eq!(idle["activities"][0]["type"], 4);
        assert_eq!(idle["status"], "idle");
        let cleared = super::presence(Some(idle), &serde_json::json!({ "activity": { "type": "none" } })).unwrap();
        assert_eq!(cleared["activities"], serde_json::json!([]));
        assert!(super::presence(None, &serde_json::json!({ "activity": { "type": "playing" } })).is_err());
    }
}
