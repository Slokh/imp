//! Public static snapshots from a server's conversations. Discord is the only issuer of player grants.

pub mod arcade;
pub mod db;
mod http;
mod metadata;
mod thumbnail;
pub use http::listen;

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use graviola::hashing::{Sha256, hmac::Hmac};
use nanocode_shell::Kind;
use serde_json::{Value, json};

use crate::{
    app::{App, Turn},
    db::Db,
    discord::Id,
};

const DOMAIN: &str = "imp.house";
const MAX_BYTES: usize = 20 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;
const GRANT: &str = "imp grant v1";
const GRANT_SECONDS: i64 = 60 * 60 * 12;
/// Longer than any token imp signs.
const TOKEN_BYTES: usize = 270;

pub struct Sites {
    key: Vec<u8>,
}

impl Sites {
    pub async fn open(db: &Db) -> Result<Self, String> {
        let key = db.sites_signing_key(&random::<32>()?).await?;
        let key = BASE64.decode(key).map_err(|_| "Invalid site signing key")?;
        Ok(Self { key })
    }

    fn mac(&self, context: &str, payload: &str) -> Hmac<Sha256> {
        let mut mac = Hmac::new(&self.key);
        mac.update(context);
        mac.update(b"\0");
        mac.update(payload);
        mac
    }

    /// A token holding claims until a time (in seconds), good only where the same context is checked.
    fn sign(&self, context: &str, claims: &str, until: i64) -> String {
        let claims = format!("{claims}.{until}");
        format!("{claims}.{}", BASE64.encode(self.mac(context, &claims).finish().as_ref()))
    }

    /// The claims of a token signed for this context that hasn't expired.
    fn verify<'a>(&self, context: &str, token: &'a str, now: i64) -> Option<&'a str> {
        if token.len() > TOKEN_BYTES {
            return None;
        }
        let (signed, signature) = token.rsplit_once('.')?;
        let (claims, until) = signed.rsplit_once('.')?;
        (until.parse::<i64>().is_ok_and(|until| until > now) && BASE64.decode(signature).is_ok_and(|tag| self.mac(context, signed).verify(&tag).is_ok()))
            .then_some(claims)
    }

    fn grant(&self, site: &str, user: Id, now: i64) -> (String, String) {
        let player = BASE64.encode(self.mac("imp player v1", &format!("{site}:{user}")).finish().as_ref());
        let token = self.sign(GRANT, &format!("{site}.{player}"), now + GRANT_SECONDS);
        (player, token)
    }

    fn authorized_player<'a>(&self, token: &'a str, site: &str, now: i64) -> Option<&'a str> {
        let (granted, player) = self.verify(GRANT, token, now)?.split_once('.')?;
        (granted == site).then_some(player)
    }

    pub fn player_url(&self, site: &db::Site, user: Id) -> String {
        let (_, grant) = self.grant(&site.id, user, crate::agent::now() / 1000);
        format!("{}#imp={grant}", url(site))
    }
}

pub fn server_url(subdomain: &str) -> String {
    format!("https://{subdomain}.{DOMAIN}/")
}

pub(super) fn catalog_items(entries: impl Iterator<Item = db::CatalogEntry>) -> Vec<Value> {
    entries
        .map(|entry| {
            json!({
                "name": entry.site.slug, "url": url(&entry.site), "activity": entry.site.activity, "version": entry.version
            })
        })
        .collect()
}

async fn visible(app: &App, turn: &Turn, guild: &str) -> Result<Vec<db::CatalogEntry>, String> {
    let scope = turn.searchable(app);
    let entries = app.db().site_catalog(guild).await?;
    let cache = app.cache();
    let server = cache.guild_of(turn.channel).ok_or("Use this tool in a server conversation")?;
    Ok(entries
        .into_iter()
        .filter(|row| {
            [&row.origin, &row.latest]
                .into_iter()
                .all(|channel| scope.contains(channel) && channel.parse().ok().zip(cache.me).is_some_and(|(id, me)| cache.can_discover(server, id, me, None)))
        })
        .collect())
}

/// Supply canonical links without searching chat or widening the reply's visibility.
pub async fn list(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = site_guild(app, turn)?;
    let hostname = app.db().site_hostname(&guild).await?;
    let catalog = hostname.filter(|_| arcade::enabled(app)).map(|host| server_url(&host));
    if input["hub"].as_bool() == Some(true)
        && !turn.unprompted
        && turn.asker.is_none()
        && turn.as_of.is_none()
        && turn.request != 0
        && guild.parse().is_ok_and(|id| arcade::available(app, id))
        && catalog.is_some()
    {
        *turn.library.lock().expect("library lock") = true;
        return Ok(json!({ "hub_button": true }));
    }
    let entries = visible(app, turn, &guild).await?;
    Ok(json!({ "catalog": catalog, "imprints": catalog_items(entries.into_iter()), "hub_button": false }))
}

pub async fn shared_state(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    if turn.as_of.is_some() {
        return Err("Live Imprint state is not available in replays.".into());
    }
    let guild = site_guild(app, turn)?;
    let slug = site_slug(input)?;
    let entry = visible(app, turn, &guild)
        .await?
        .into_iter()
        .find(|entry| entry.site.slug == slug)
        .ok_or("No readable Imprint with that name in this conversation.")?;
    let site = &entry.site;
    if let Some(key) = input.get("key") {
        let key = key.as_str().filter(|key| http::state_key(key)).ok_or("Use a valid shared state key.")?;
        let value = app.db().site_state(&site.id, Some(key)).await?;
        Ok(json!({ "name": site.slug, "url": url(site), "key": key, "value": value }))
    } else {
        let keys = app.db().site_state_keys(&site.id).await?;
        Ok(json!({ "name": site.slug, "url": url(site), "keys": keys }))
    }
}

pub fn url(site: &db::Site) -> String {
    format!("https://{}.{DOMAIN}/i/{}/", site.subdomain, site.slug)
}

fn random<const N: usize>() -> Result<String, String> {
    let mut bytes = [0u8; N];
    nanocode_platform::fill_random(&mut bytes).map_err(|e| e.to_string())?;
    Ok(BASE64.encode(bytes))
}

pub fn label(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.starts_with("xn--")
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn path_part(s: &str) -> bool {
    (1..=96).contains(&s.len()) && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn site_guild(app: &App, turn: &Turn) -> Result<String, String> {
    app.cache().guild_of(turn.channel).map(|guild| guild.id.to_string()).ok_or_else(|| "Use this tool in a server conversation".into())
}

fn site_slug(input: &Value) -> Result<&str, String> {
    input["name"].as_str().filter(|s| label(s)).ok_or_else(|| "Use a lowercase URL name with letters, digits or hyphens (up to 40)".into())
}

pub async fn publish(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    if app.sites.get().is_none() || app.config.dry {
        return Err("Site publishing is off".into());
    }
    let guild = site_guild(app, turn)?;
    let channel = turn.channel.to_string();
    let chain = turn.root.file_name().and_then(|path| path.to_str()).ok_or("Invalid workspace path")?;
    let activity = input["activity"].as_bool();
    if activity == Some(true) && !guild.parse().is_ok_and(|guild| arcade::available(app, guild)) {
        return Err("Discord Activities aren't available in this server. Publish as a website instead.".into());
    }
    let request = turn.request.to_string();
    let author = app.db().message(&request).await?.filter(|m| m.channel_id == channel && !m.bot);
    if turn.asker.is_some() || turn.unprompted || author.is_none() {
        return Err("Only publish a public site when asked directly in a server conversation".into());
    }
    let slug = site_slug(input)?;
    if app.db().site_is_hub_redirect(&guild, slug).await? {
        return Err("That address opens the server library. Use the built-in Games button instead.".into());
    }
    let folder = input["folder"].as_str().ok_or("Give a folder relative to your workspace")?;
    let (files, bytes) = snapshot(&turn.workspace, turn.root.to_str().ok_or("Invalid workspace path")?, folder).await?;
    let metadata = metadata::read(&files)?;
    let files = serde_json::to_string(&files).map_err(|e| e.to_string())?;
    let id = random::<16>()?;
    // Use a random DNS label, independent of the server's name or ID.
    let default = format!("s-{}", random::<12>()?.replace('_', "0").replace('-', "1").to_ascii_lowercase());
    let draft = db::Draft { guild: &guild, channel: &channel, chain, slug, request: &request, files: &files, bytes, activity, metadata: &metadata };
    let (site, version) = app.db().publish_site(draft, &id, &default).await?.ok_or("The server hit a site, version, storage or daily publish limit")?;
    Ok(json!({ "url": url(&site), "version": version, "activity": site.activity }))
}

/// Publishes changed files over an existing Imprint's latest version, for the operator and without a Discord message:
/// `imp revise <server> <imprint> [--activity]` with a JSON object of paths to URL-safe base64 on stdin.
pub async fn revise(db: &Db, server: &str, slug: &str, activity: bool, changes: &str) -> Result<Value, String> {
    let changes: BTreeMap<String, String> = serde_json::from_str(changes).map_err(|e| e.to_string())?;
    let (guild, _) = db.site_host(server).await?.ok_or("No server has that subdomain")?;
    let (_, files) = db.site_snapshot(&guild, slug).await?.ok_or("No Imprint with that name in this server")?;
    let mut files: BTreeMap<String, String> = serde_json::from_str(&files).map_err(|e| e.to_string())?;
    for (path, data) in changes {
        let parts: Vec<_> = path.split('/').collect();
        if parts.len() > 8 || !parts.iter().all(|part| path_part(part)) || matches!(parts[0], "v" | "_imp") {
            return Err(format!("Unsupported site path: {path}"));
        }
        files.insert(path, data);
    }
    let mut bytes = 0;
    for (path, data) in &files {
        bytes += BASE64.decode(data).map_err(|_| format!("Invalid file: {path}"))?.len();
    }
    if bytes > MAX_BYTES || files.len() > MAX_ENTRIES {
        return Err("A published version can be at most 20 MiB and 128 files".into());
    }
    let metadata = metadata::read(&files)?;
    let files = serde_json::to_string(&files).map_err(|e| e.to_string())?;
    let request = format!("revision:{}", random::<16>()?);
    // The Imprint already exists, so its channel, conversation and ID stay as they were.
    let draft = db::Draft {
        guild: &guild,
        channel: "",
        chain: "",
        slug,
        request: &request,
        files: &files,
        bytes,
        activity: activity.then_some(true),
        metadata: &metadata,
    };
    let (site, version) = db.publish_site(draft, "", server).await?.ok_or("The server hit a version, storage or daily publish limit")?;
    Ok(json!({ "url": url(&site), "version": version, "activity": site.activity }))
}

pub async fn checkout(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = site_guild(app, turn)?;
    let slug = site_slug(input)?;
    let (version, files) = app.db().site_snapshot(&guild, slug).await?.ok_or("No Imprint with that name in this server")?;
    let files: BTreeMap<String, String> = serde_json::from_str(&files).map_err(|e| e.to_string())?;
    let folder = format!("{slug}-{}", random::<9>()?);
    let root = turn.root.to_str().ok_or("Invalid workspace path")?;
    for (path, data) in files {
        if path == thumbnail::FILE {
            continue;
        }
        if !path.split('/').all(path_part) {
            return Err("Invalid path in published Imprint".into());
        }
        let bytes = BASE64.decode(data).map_err(|_| "Invalid file in published Imprint")?;
        turn.workspace.write(format!("{root}/{folder}/{path}").as_bytes(), &bytes).await?;
    }
    Ok(json!({ "folder": folder, "version": version }))
}

pub async fn errors(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = site_guild(app, turn)?;
    Ok(json!({ "browser_errors": app.db().site_errors(&guild, site_slug(input)?).await? }))
}

async fn snapshot(workspace: &nanocode_workspace::Workspace, root: &str, folder: &str) -> Result<(BTreeMap<String, String>, usize), String> {
    let folder = folder.strip_prefix("./").unwrap_or(folder).trim_end_matches('/');
    let parts: Vec<_> = folder.split('/').collect();
    if parts.len() > 8 || parts.iter().any(|part| !path_part(part)) {
        return Err("Publish a named folder under your workspace, not the workspace itself".into());
    }
    // Walk to the chosen directory without traversing a symlink.
    let mut absolute = root.to_owned();
    for part in parts {
        let entries = workspace.list(absolute.as_bytes()).await?.ok_or("No such folder")?;
        if !entries.iter().any(|(name, kind)| name == part.as_bytes() && *kind == Kind::Dir) {
            return Err("No such folder (symlinks are not supported)".into());
        }
        absolute.push('/');
        absolute.push_str(part);
    }

    let mut stack = vec![(String::new(), 0)];
    let mut bytes = 0;
    let mut count = 0;
    let mut out = BTreeMap::new();
    while let Some((relative, depth)) = stack.pop() {
        let full = format!("{absolute}/{relative}");
        let entries = workspace.list(full.as_bytes()).await?.ok_or("Folder changed during publish")?;
        for (name, kind) in entries {
            count += 1;
            if count > MAX_ENTRIES || depth >= 8 {
                return Err("A site can contain at most 128 files and folders, up to 8 levels deep".into());
            }
            let part = std::str::from_utf8(&name).map_err(|_| "Use ASCII file names")?;
            if !path_part(part) || (relative.is_empty() && matches!(part, "v" | "_imp")) {
                return Err(format!("Unsupported site path: {relative}{part}"));
            }
            let path = format!("{relative}{part}");
            match kind {
                Kind::Dir => stack.push((format!("{path}/"), depth + 1)),
                Kind::File => {
                    let data = workspace.read(format!("{absolute}/{path}").as_bytes()).await?.ok_or("File changed during publish")?;
                    bytes += data.len();
                    if bytes > MAX_BYTES {
                        return Err(format!("A published version can be at most {} MiB", MAX_BYTES >> 20));
                    }
                    out.insert(path, BASE64.encode(data));
                }
                Kind::Symlink => return Err("Site folders can't contain symlinks".into()),
            }
        }
    }
    if !out.contains_key("index.html") {
        return Err("Add an index.html at the top of the folder".into());
    }
    Ok((out, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_caps_the_whole_version_at_twenty_mebibytes() {
        nanocode_sync::block_on(async {
            let root = "/imp/1/test";
            let workspace = crate::workspace::start(std::sync::Arc::new(nanocode_workspace_fs::MemStore::new()), std::path::Path::new(root)).unwrap();
            let html = b"<!doctype html>";
            let cap = 20 * 1024 * 1024;
            workspace.write(b"/imp/1/test/site/index.html", html).await.unwrap();
            workspace.write(b"/imp/1/test/site/generated.bin", &vec![42; cap - html.len()]).await.unwrap();
            let (files, bytes) = snapshot(&workspace, root, "site").await.unwrap();
            assert_eq!(bytes, cap);
            assert_eq!(files.len(), 2);
            drop(files);
            workspace.write(b"/imp/1/test/site/one-more.txt", b"!").await.unwrap();
            assert_eq!(snapshot(&workspace, root, "site").await.unwrap_err(), "A published version can be at most 20 MiB");
        });
    }

    #[test]
    fn grants_expire_and_belong_to_one_site_and_player() {
        let sites = Sites { key: vec![42; 32] };
        let (one, token) = sites.grant("site1", 1, 5);
        assert_eq!(sites.authorized_player(&token, "site1", 8), Some(one.as_str()));
        assert_eq!(sites.authorized_player(&token, "site2", 8), None);
        assert_eq!(sites.authorized_player(&token, "site1", 5 + GRANT_SECONDS), None);
        assert_eq!(sites.authorized_player(&token.replace("site1", "site2"), "site2", 8), None);
        assert_eq!(sites.grant("site1", 1, 7).0, one);
        assert_ne!(sites.grant("site2", 1, 5).0, one);
        assert_ne!(sites.grant("site1", 2, 5).0, one);
    }
}
