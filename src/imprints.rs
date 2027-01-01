//! Public static snapshots from a server's conversations. Discord is the only issuer of player grants.

pub mod db;
mod http;
pub mod launcher;
mod metadata;
mod thumbnail;
pub use http::listen;

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use graviola::hashing::{Sha256, hmac::Hmac};
use nanocode_shell::Kind;
use nanocode_workspace_fs::{Digest, Manifest};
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

pub struct Imprints {
    key: Vec<u8>,
}

impl Imprints {
    pub async fn open(db: &Db) -> Result<Self, String> {
        let key = db.signing_key(&random::<32>()?).await?;
        let key = BASE64.decode(key).map_err(|_| "Invalid signing key")?;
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

    fn grant(&self, imprint: &str, user: Id, now: i64) -> (String, String) {
        let player = BASE64.encode(self.mac("imp player v1", &format!("{imprint}:{user}")).finish().as_ref());
        let token = self.sign(GRANT, &format!("{imprint}.{player}"), now + GRANT_SECONDS);
        (player, token)
    }

    fn authorized_player<'a>(&self, token: &'a str, imprint: &str, now: i64) -> Option<&'a str> {
        let (granted, player) = self.verify(GRANT, token, now)?.split_once('.')?;
        (granted == imprint).then_some(player)
    }
}

/// A server's address, which its library and Imprints are under: the name it picked, else the id it always has.
pub fn origin(subdomain: &str) -> String {
    format!("https://{subdomain}.{DOMAIN}")
}

fn library_items(entries: &[db::LibraryEntry], people: &std::collections::HashMap<String, Value>) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            json!({
                "name": entry.imprint.slug, "url": url(&entry.imprint), "activity": entry.imprint.activity, "version": entry.version,
                "people": people.get(&entry.imprint.id),
            })
        })
        .collect()
}

async fn visible(app: &App, turn: &Turn, guild: &str) -> Result<Vec<db::LibraryEntry>, String> {
    let scope = turn.searchable(app);
    let entries = app.db().imprint_library(guild).await?;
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
    let guild = server_of(app, turn)?;
    let library = if launcher::enabled(app) { Some(format!("{}/", origin(&app.db().imprint_address(&guild).await?.0))) } else { None };
    if input["library"].as_bool() == Some(true) && turn.asker.is_none() && turn.request != 0 && library.is_some() {
        *turn.library.lock().expect("library lock") = true;
        return Ok(json!({ "library_button": true }));
    }
    let entries = visible(app, turn, &guild).await?;
    let people = app.db().imprint_openers(&guild).await?;
    Ok(json!({ "library": library, "imprints": library_items(&entries, &people), "library_button": false }))
}

async fn readable(app: &App, turn: &Turn, guild: &str, slug: &str) -> Result<db::Imprint, String> {
    let found = visible(app, turn, guild).await?.into_iter().map(|entry| entry.imprint).find(|imprint| imprint.slug == slug);
    found.ok_or_else(|| "No readable Imprint with that name in this conversation.".into())
}

pub async fn shared_state(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = server_of(app, turn)?;
    let imprint = &readable(app, turn, &guild, name_of(input)?).await?;
    if let Some(key) = input.get("key") {
        let key = key.as_str().filter(|key| http::state_key(key)).ok_or("Use a valid shared state key.")?;
        let value = app.db().imprint_state(&imprint.id, Some(key)).await?;
        Ok(json!({ "name": imprint.slug, "url": url(imprint), "key": key, "value": value }))
    } else {
        let keys = app.db().imprint_state_keys(&imprint.id).await?;
        Ok(json!({ "name": imprint.slug, "url": url(imprint), "keys": keys }))
    }
}

pub fn url(imprint: &db::Imprint) -> String {
    format!("{}/i/{}/", origin(&imprint.subdomain), imprint.slug)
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

/// The first part of a server's address, however someone writes it.
pub fn address(written: &str) -> Option<String> {
    let name = written.trim().to_lowercase();
    let name = name.trim_start_matches("https://").trim_end_matches('/').trim_end_matches(DOMAIN).trim_end_matches('.').replace(' ', "-");
    label(&name).then_some(name)
}

/// Whether a server can take a name for its address. Nobody can take an id (db::SCHEMA), whoever's it is or was.
pub fn free_form(name: &str) -> bool {
    !matches!(name, "www" | "admin" | "api" | "mail" | "status" | "open") && !(name.starts_with("s-") && name.len() == 18)
}

fn path_part(s: &str) -> bool {
    (1..=96).contains(&s.len()) && !s.starts_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn server_of(app: &App, turn: &Turn) -> Result<String, String> {
    app.cache().guild_of(turn.channel).map(|guild| guild.id.to_string()).ok_or_else(|| "Use this tool in a server conversation".into())
}

fn name_of(input: &Value) -> Result<&str, String> {
    input["name"].as_str().filter(|s| label(s)).ok_or_else(|| "Use a lowercase URL name with letters, digits or hyphens (up to 40)".into())
}

pub async fn publish(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    if app.imprints.get().is_none() {
        return Err("Publishing is off".into());
    }
    let guild = server_of(app, turn)?;
    let channel = turn.channel.to_string();
    let chain = turn.root.file_name().and_then(|path| path.to_str()).ok_or("Invalid workspace path")?;
    let activity = input["activity"].as_bool();
    if activity == Some(true) && !launcher::enabled(app) {
        return Err("Discord Activities are off. Publish as a browser Imprint instead.".into());
    }
    let request = turn.request.to_string();
    let author = app.db().message(&guild, &request).await?.filter(|m| m.channel_id == channel && !m.bot);
    if turn.asker.is_some() || author.is_none() {
        return Err("Only publish an Imprint when asked directly in a server conversation".into());
    }
    let slug = name_of(input)?;
    let folder = input["folder"].as_str().ok_or("Give a folder relative to your workspace")?;
    let (files, bytes) = snapshot(&turn.workspace, turn.root.to_str().ok_or("Invalid workspace path")?, folder).await?;
    let metadata = metadata::read(&files)?;
    let files = serde_json::to_string(&files).map_err(|e| e.to_string())?;
    let id = random::<16>()?;
    let draft = db::Draft { guild: &guild, channel: &channel, chain, slug, request: &request, files: &files, bytes, activity, metadata: &metadata };
    let (imprint, version) = app.db().publish_imprint(draft, &id).await?.ok_or("This message already published an Imprint; ask again in a new one")?;
    Ok(json!({ "url": url(&imprint), "version": version, "activity": imprint.activity }))
}

/// Publishes changed files over an existing Imprint's latest version, for the operator and without a Discord message:
/// `imp revise <server> <imprint> [--activity]` with a JSON object of paths to URL-safe base64 on stdin.
pub async fn revise(db: &Db, server: &str, slug: &str, activity: bool, changes: &str) -> Result<Value, String> {
    let changes: BTreeMap<String, String> = serde_json::from_str(changes).map_err(|e| e.to_string())?;
    let (guild, _) = db.imprint_server(server).await?.ok_or("No server has that address")?;
    let (_, files) = db.imprint_snapshot(&guild, slug).await?.ok_or("No Imprint with that name in this server")?;
    let mut files: BTreeMap<String, String> = serde_json::from_str(&files).map_err(|e| e.to_string())?;
    for (path, data) in changes {
        let parts: Vec<_> = path.split('/').collect();
        if parts.len() > 8 || !parts.iter().all(|part| path_part(part)) || matches!(parts[0], "v" | "_imp") {
            return Err(format!("Unsupported path: {path}"));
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
    let (imprint, version) = db.publish_imprint(draft, "").await?.ok_or("That didn't publish")?;
    Ok(json!({ "url": url(&imprint), "version": version, "activity": imprint.activity }))
}

pub async fn checkout(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = server_of(app, turn)?;
    let name = input["name"].as_str().filter(|name| !name.is_empty());
    if let Some(message) = input["message_id"].as_str().filter(|id| !id.is_empty()) {
        return draft(app, turn, message, name).await;
    }
    let slug = name_of(input)?;
    let (version, files) = app.db().imprint_snapshot(&guild, slug).await?.ok_or("No Imprint with that name in this server")?;
    let files: BTreeMap<String, String> = serde_json::from_str(&files).map_err(|e| e.to_string())?;
    let (folder, root) = new_folder(turn, slug)?;
    for (path, data) in files {
        if !path.split('/').all(path_part) {
            return Err("Invalid path in published Imprint".into());
        }
        let bytes = BASE64.decode(data).map_err(|_| "Invalid file in published Imprint")?;
        turn.workspace.write(format!("{root}/{path}").as_bytes(), &bytes).await?;
    }
    Ok(json!({ "folder": folder, "version": version }))
}

/// A new folder in this workspace for a copy, and its full path.
fn new_folder(turn: &Turn, name: &str) -> Result<(String, String), String> {
    let folder = format!("{name}-{}", random::<9>()?);
    let root = turn.root.to_str().ok_or("Invalid workspace path")?;
    Ok((folder.clone(), format!("{root}/{folder}")))
}

/// Copies a page someone was building in another reply chain, found by any message of that chain. The message has to be
/// readable by everyone this reply reaches, as for any other tool, and the chain's workspace is only read.
async fn draft(app: &App, turn: &Turn, message: &str, name: Option<&str>) -> Result<Value, String> {
    let channels = turn.searchable(app);
    let message = app.db().message_in(&channels, message).await?.ok_or(format!("No message {message} in a channel readable from here"))?;
    let above = match message.reply_to.as_deref() {
        Some(parent) => app.db().ancestors(channels.guild(), parent).await?,
        None => Vec::new(),
    };
    let chain = crate::agent::thread_root(&message.id, message.reply_to.as_deref(), &above);
    let channel = message.channel_id.parse().map_err(|_| "Invalid channel")?;
    let root = crate::workspace::root(channel, &chain);
    let manifest = app.store.load(root.to_str().ok_or("Invalid workspace path")?).await.map_err(|error| error.to_string())?;
    let mut drafts = drafts(&manifest, root.to_str().unwrap_or_default());
    let found = match name {
        Some(name) => drafts.remove_entry(name),
        None if drafts.len() == 1 => drafts.pop_first(),
        None => None,
    };
    let Some((name, files)) = found else {
        let names: Vec<_> = drafts.into_keys().collect();
        return Err(match names.is_empty() {
            true => "Nobody was building an Imprint in that message's reply chain. Try a message from the chain where imp was asked for it.".into(),
            false => format!("Give one of that reply chain's folders as name: {}", names.join(", ")),
        });
    };
    let (folder, root) = new_folder(turn, name.rsplit('/').next().unwrap_or(&name))?;
    for (path, digest) in files {
        let blob = app.store.blob(&digest).await.map_err(|error| error.to_string())?;
        turn.workspace.write(format!("{root}/{path}").as_bytes(), blob.bytes()).await?;
    }
    Ok(json!({ "folder": folder }))
}

/// The folders of a workspace with an index.html at their top, and the files in each.
fn drafts(manifest: &Manifest, root: &str) -> BTreeMap<String, Vec<(String, Digest)>> {
    let prefix = format!("{}/", root.trim_start_matches('/'));
    let files: Vec<_> = manifest.entries().iter().filter_map(|(path, entry)| Some((path.strip_prefix(&prefix)?, entry.digest()?))).collect();
    let folders: Vec<_> = files.iter().filter_map(|(path, _)| path.strip_suffix("/index.html")).collect();
    let inside = |path: &str, folder: &str| path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
    folders
        .iter()
        // A page within another belongs to that one.
        .filter(|folder| !folders.iter().any(|outer| inside(folder, outer)))
        .map(|folder| {
            let own = files.iter().filter(|(path, _)| inside(path, folder)).map(|(path, digest)| (path[folder.len() + 1..].to_owned(), *digest));
            ((*folder).to_owned(), own.collect())
        })
        .collect()
}

pub async fn errors(app: &App, turn: &Turn, input: &Value) -> Result<Value, String> {
    let guild = server_of(app, turn)?;
    let imprint = readable(app, turn, &guild, name_of(input)?).await?;
    Ok(json!({ "browser_errors": app.db().imprint_errors(&guild, &imprint.slug).await? }))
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
                return Err("An Imprint can contain at most 128 files and folders, up to 8 levels deep".into());
            }
            let part = std::str::from_utf8(&name).map_err(|_| "Use ASCII file names")?;
            if !path_part(part) || (relative.is_empty() && matches!(part, "v" | "_imp")) {
                return Err(format!("Unsupported path: {relative}{part}"));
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
                Kind::Symlink => return Err("Folders can't contain symlinks".into()),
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
    fn an_address_is_read_however_written_and_an_id_is_never_a_name() {
        for wanted in ["paper-club", " Paper Club ", "https://paper-club.imp.house/", "paper-club.imp.house"] {
            assert_eq!(address(wanted).as_deref(), Some("paper-club"), "{wanted}");
        }
        for wanted in ["a.b", "-a", "", "imp.house", "café"] {
            assert_eq!(address(wanted), None, "{wanted}");
        }
        assert!(free_form("s-tier") && !free_form("open") && !free_form("s-0123456789abcdef"));
    }

    #[test]
    fn snapshot_caps_the_whole_version_at_twenty_mebibytes() {
        nanocode_sync::block_on(async {
            let root = "/imp/1/test";
            let workspace = crate::workspace::start(std::sync::Arc::new(nanocode_workspace_fs::MemStore::new()), std::path::Path::new(root)).unwrap();
            let html = b"<!doctype html>";
            let cap = 20 * 1024 * 1024;
            workspace.write(b"/imp/1/test/page/index.html", html).await.unwrap();
            workspace.write(b"/imp/1/test/page/generated.bin", &vec![42; cap - html.len()]).await.unwrap();
            let (files, bytes) = snapshot(&workspace, root, "page").await.unwrap();
            assert_eq!(bytes, cap);
            assert_eq!(files.len(), 2);
            drop(files);
            workspace.write(b"/imp/1/test/page/one-more.txt", b"!").await.unwrap();
            assert_eq!(snapshot(&workspace, root, "page").await.unwrap_err(), "A published version can be at most 20 MiB");
        });
    }

    #[test]
    fn drafts_are_the_folders_with_a_page_in_one_workspace() {
        use nanocode_workspace_fs::Store;
        nanocode_sync::block_on(async {
            let store = std::sync::Arc::new(nanocode_workspace_fs::MemStore::new());
            let root = "/imp/1/test";
            let workspace = crate::workspace::start(store.clone(), std::path::Path::new(root)).unwrap();
            for path in ["planes/index.html", "planes/art/index.html", "planes-2/index.html", "planes-2/a.js", "notes/todo.txt", "index.html"] {
                workspace.write(format!("{root}/{path}").as_bytes(), b"x").await.unwrap();
            }
            let found = drafts(&store.load(root).await.unwrap(), root);
            let found: Vec<_> =
                found.iter().map(|(folder, files)| (folder.as_str(), files.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>())).collect();
            assert_eq!(found, [("planes", vec!["art/index.html", "index.html"]), ("planes-2", vec!["a.js", "index.html"])]);
            // A chain with no workspace has none, and looking doesn't make one.
            assert!(drafts(&store.load("/imp/1/tes").await.unwrap(), "/imp/1/tes").is_empty());
        });
    }

    #[test]
    fn grants_expire_and_belong_to_one_imprint_and_player() {
        let imprints = Imprints { key: vec![42; 32] };
        let (one, token) = imprints.grant("one", 1, 5);
        assert_eq!(imprints.authorized_player(&token, "one", 8), Some(one.as_str()));
        assert_eq!(imprints.authorized_player(&token, "two", 8), None);
        assert_eq!(imprints.authorized_player(&token, "one", 5 + GRANT_SECONDS), None);
        assert_eq!(imprints.authorized_player(&token.replace("one", "two"), "two", 8), None);
        assert_eq!(imprints.grant("one", 1, 7).0, one);
        assert_ne!(imprints.grant("two", 1, 5).0, one);
        assert_ne!(imprints.grant("one", 2, 5).0, one);
    }
}
