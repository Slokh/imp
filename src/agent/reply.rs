//! Posting a turn's reply to Discord.

use serde_json::{Value, json};

use super::{Agents, fingerprint, now};

use crate::{
    actions,
    app::App,
    db::{PendingTurn, TurnStatus},
    discord::{Id, components, rest::File},
    menu, text,
};

/// SUPPRESS_EMBEDS, as rest.rs sets on what it posts.
const NO_EMBEDS: u64 = 1 << 2;

/// One part of a reply. The first answers the request; the rest follow it, and the last carries any buttons.
struct Post<'a> {
    content: &'a str,
    files: &'a [File],
    first: bool,
    last: bool,
    /// The reply's messages already posted.
    earlier: &'a [Id],
    nonce: String,
}

/// Where a reply's parts go: Discord, or a test's stand-in. Gives the messages a part became.
trait Poster {
    fn send(&self, post: Post<'_>) -> impl Future<Output = Result<Vec<Id>, String>> + Send;
}

/// Posts to Discord, logging what it refuses.
struct Reply<'a> {
    agents: &'a Agents,
    channel: Id,
    request: &'a str,
    buttons: Buttons,
}

/// What goes under a reply. Most have nothing to press.
pub(super) enum Buttons {
    None,
    /// The reply only says the turn failed: Try again and Delete, which name its messages.
    Failed,
    Row(Value),
    Library,
}

impl Poster for Reply<'_> {
    async fn send(&self, post: Post<'_>) -> Result<Vec<Id>, String> {
        if matches!(self.buttons, Buttons::Library) {
            return self
                .agents
                .post(self.channel, self.request, json!({"components":[actions::library_row()]}), &post, &[], &post.nonce)
                .await
                .map(|sent| sent.into_iter().collect());
        }
        let buttons = match &self.buttons {
            Buttons::Failed if post.last => menu::row(self.request, post.earlier),
            Buttons::Row(row) if post.last => Some(row.clone()),
            _ => None,
        };
        if let Some(components) = components::rich(post.content, post.files, buttons.as_ref()) {
            let body = json!({ "components": components, "flags": components::FLAG });
            match self.agents.post(self.channel, self.request, body, &post, post.files, &post.nonce).await {
                Ok(posted) => return Ok(posted.into_iter().collect()),
                // The words matter more than how they look, so they go out plain.
                Err(error) => crate::log(json!({ "event": "components.refused", "request": self.request, "files": post.files.len(), "error": error })),
            }
        }
        let mut pieces = text::split(&components::flat(post.content), text::REPLY_LIMIT);
        if pieces.is_empty() {
            pieces.push(String::new());
        }
        let mut posted = Vec::new();
        for (index, piece) in pieces.iter().enumerate() {
            let mut body = json!({ "content": piece });
            if let Some(row) = buttons.as_ref().filter(|_| index + 1 == pieces.len()) {
                body["components"] = json!([row]);
            }
            let (part, files, nonce) = match index {
                0 => (&post, post.files, post.nonce.clone()),
                _ => (
                    &Post { content: piece, files: &[], first: false, last: false, earlier: &[], nonce: String::new() },
                    &[][..],
                    format!("{}.{index}", post.nonce),
                ),
            };
            let sent = self.agents.post(self.channel, self.request, body, part, files, &nonce).await;
            posted.extend(sent.inspect_err(|error| {
                crate::log(json!({ "event": "deliver.failed", "request": self.request, "files": files.len(), "error": error }));
            })?);
        }
        Ok(posted)
    }
}

/// Posts a reply's parts in order, stopping at the first one Discord won't take. Gives the messages posted.
async fn post_parts(parts: &[String], files: &[File], nonce: &str, to: &impl Poster) -> Result<Vec<Id>, String> {
    if parts.is_empty() && files.is_empty() {
        return Ok(Vec::new());
    }
    let first = parts.first().map_or("", String::as_str);
    let post = |content, files, last| Post { content, files, first: true, last, earlier: &[], nonce: nonce.to_owned() };
    let only = parts.len() < 2;
    let mut posted = match to.send(post(first, files, only)).await {
        Ok(posted) => posted,
        Err(error) if files.is_empty() => return Err(error),
        // Discord refuses an upload that is too large; the words still go out.
        Err(_) => {
            let names = files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>().join(", ");
            let note = format!("(Discord would not take {names}, most likely because it is too large to upload.)");
            if first.is_empty() {
                to.send(post(&note, &[], only)).await?
            } else {
                let mut posted = to.send(post(first, &[], false)).await?;
                let note = Post { content: &note, files: &[], first: false, last: only, earlier: &posted, nonce: format!("{nonce}-f") };
                let noted = to.send(note).await?;
                posted.extend(noted);
                posted
            }
        }
    };
    for (index, part) in parts.iter().enumerate().skip(1) {
        let post = Post { content: part, files: &[], first: false, last: index + 1 == parts.len(), earlier: &posted, nonce: format!("{nonce}-{index}") };
        let sent = to.send(post).await.map_err(|error| format!("part {} of {}: {error}", index + 1, parts.len()))?;
        posted.extend(sent);
    }
    Ok(posted)
}

/// The Discord nonce for a turn's messages (at most 25 characters).
fn nonce(request: &str) -> String {
    menu::mark(request).unwrap_or_else(|| format!("s{:08x}", fingerprint(request)))
}

/// Who a scheduled turn (request id s<schedule>.<due>.<author>[_<ping>...]) may ping.
fn scheduled_mentions(request: &str) -> Vec<&str> {
    let Some(rest) = request.strip_prefix('s') else { return Vec::new() };
    let people = rest.rsplit('.').next().unwrap_or_default();
    let mut found: Vec<&str> = Vec::new();
    for id in people.split('_').filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())) {
        // Discord refuses allowed_mentions that name a user twice, as when the scheduler also pings themself.
        if !found.contains(&id) {
            found.push(id);
        }
    }
    found
}

/// Rewrites every Discord link in a reply to one of the server's messages (or channels) from the
/// archive, so one the model wrote with @me, a missing channel or the wrong server still opens it.
pub async fn fix_links(app: &App, guild: &str, text: &str) -> String {
    let links = text::discord_links(text);
    if links.is_empty() {
        return text.to_owned();
    }
    let db = app.db();
    let mut fixed = String::with_capacity(text.len());
    let mut last = 0;
    for (span, id) in links {
        let canonical = match db.message(guild, &id).await.ok().flatten() {
            Some(message) => Some(format!("https://discord.com/channels/{guild}/{}/{id}", message.channel_id)),
            None => id
                .parse::<Id>()
                .ok()
                .filter(|channel| app.cache().guild_of(*channel).is_some_and(|found| found.id.to_string() == guild))
                .map(|channel| format!("https://discord.com/channels/{guild}/{channel}")),
        };
        fixed.push_str(&text[last..span.start]);
        match canonical {
            Some(canonical) => {
                if canonical != text[span.clone()] {
                    crate::log(json!({ "event": "link.fixed", "from": &text[span.clone()], "to": canonical }));
                }
                fixed.push_str(&canonical);
            }
            None => fixed.push_str(&text[span.clone()]),
        }
        last = span.end;
    }
    fixed.push_str(&text[last..]);
    fixed
}

impl Agents {
    /// Posts one message of a turn's reply: body is its content, or its components. The first is a
    /// reply to the message it answers, or for a scheduled turn a new message that may ping only the
    /// person who scheduled it and the people it names.
    async fn post(&self, channel: Id, request_id: &str, body: Value, post: &Post<'_>, files: &[File], nonce: &str) -> Result<Option<Id>, String> {
        if let Some(answer) = self.answer(request_id) {
            let mut payload = json!({ "allowed_mentions": { "parse": [] } });
            for (field, value) in body.as_object().into_iter().flatten() {
                payload[field] = value.clone();
            }
            // Only the first answers the form itself, which already says who sees it.
            let private = if answer.private && !post.first { actions::PRIVATE } else { 0 };
            payload["flags"] = (payload["flags"].as_u64().unwrap_or(0) | NO_EMBEDS | private).into();
            let sent =
                self.app.rest.answer_deferred(answer.application, &answer.token, post.first, &payload, files).await.map_err(|error| error.to_string())?;
            return Ok(sent["id"].as_str().and_then(|id| id.parse().ok()));
        }
        let answers = menu::answers(request_id).filter(|_| post.first);
        let users = if post.first { scheduled_mentions(request_id) } else { Vec::new() };
        // Discord posts one message per nonce for a few minutes, so a reply sent again after a restart doesn't appear twice.
        let mut payload = json!({
            "allowed_mentions": { "parse": [], "replied_user": answers.is_some(), "users": users },
            "enforce_nonce": true,
            "nonce": nonce,
        });
        if let Some(message) = answers {
            payload["message_reference"] = json!({ "fail_if_not_exists": false, "message_id": message.to_string() });
        }
        for (field, value) in body.as_object().into_iter().flatten() {
            payload[field] = value.clone();
        }
        let sent = self.app.rest.send(channel, &payload, files).await.map_err(|error| error.to_string())?;
        Ok(sent["id"].as_str().and_then(|id| id.parse().ok()))
    }

    /// Archives each later message of a reply as a reply to the one before it. Discord shows only the first as a
    /// reply, so without this, answering a later one would start a conversation that knows nothing of this one.
    async fn link_parts(&self, channel: Id, posted: &[Id]) {
        for pair in posted.windows(2) {
            let Ok(message) = self.app.rest.message(channel, pair[1]).await else { continue };
            let mut stored = self.app.cache().convert(&message);
            stored.reply_to = Some(pair[0].to_string());
            let _ = self.app.db().save_message(&stored).await;
        }
    }

    /// Posts a turn's reply and keeps whether all of it reached Discord; the error is Discord's refusal.
    pub(super) async fn deliver(&self, channel: Id, turn: &PendingTurn, text: &str, mut files: Vec<File>, buttons: Buttons) -> Result<Vec<Id>, String> {
        let request = turn.request_id.as_str();
        let form = self.answer(request).is_some();
        let mut text = if matches!(buttons, Buttons::Library) {
            files.clear();
            String::new()
        } else {
            fix_links(&self.app, &turn.guild_id, &crate::math::plain(&text::strip_prompt_tags(text))).await
        };
        if let Some(answer) = self.answer(request) {
            // The form waits for something, even when there is nothing to add.
            let said = if text.trim().is_empty() && files.is_empty() { "Done." } else { text.trim() };
            text = format!("{}\n{said}", answer.lead);
        }
        components::name_images(&mut files);
        let parts = if matches!(buttons, Buttons::Library) { vec![String::new()] } else { components::parts(&text) };
        let posted = post_parts(&parts, &files, &nonce(request), &Reply { agents: self, channel, request, buttons }).await;
        self.answers.lock().expect("answers lock").remove(request);
        // A form's answer may be private, so it stays out of the archive.
        if let (Ok(posted), false) = (&posted, form) {
            self.link_parts(channel, posted).await;
        }
        let db = self.app.db();
        let saved = match &posted {
            Ok(_) => db.finish_turn(turn, TurnStatus::Delivered, now()).await,
            Err(error) => db.undelivered_turn(turn, error, now()).await,
        };
        if let Err(error) = saved {
            crate::log(json!({ "event": "turn.unsaved", "request": request, "error": error }));
        }
        posted
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn scheduled_mentions_are_unique() {
        assert_eq!(scheduled_mentions("s4.100.7_7_8_9_8"), ["7", "8", "9"]);
        assert!(scheduled_mentions("123").is_empty());
        assert_eq!(scheduled_mentions("s7.100.4242"), ["4242"]);
        assert_eq!(scheduled_mentions("s7.100.4242_55_66"), ["4242", "55", "66"]);
        assert!(scheduled_mentions("1234").is_empty());
    }

    #[test]
    fn nonces_fit_discords_limit() {
        assert!(nonce("s7.1765000000000.123456789012345678_223456789012345678_323456789012345678").len() <= 25);
        assert_eq!(nonce("1234"), "r1234");
        assert!(nonce("s7.1765000000000.123456789012345678").len() <= 25);
    }

    /// Discord, refusing the posts "refuse" picks and keeping what was tried.
    struct Fake<F> {
        refuse: F,
        tried: Mutex<Vec<String>>,
    }

    impl<F: Fn(&Post<'_>) -> bool + Sync> Poster for Fake<F> {
        async fn send(&self, post: Post<'_>) -> Result<Vec<Id>, String> {
            let mut tried = self.tried.lock().unwrap();
            let last = if post.last { format!(" last after {:?}", post.earlier) } else { String::new() };
            tried.push(format!("{} {} {}{last}", post.nonce, post.files.len(), post.content));
            if (self.refuse)(&post) { Err("403".to_owned()) } else { Ok(vec![tried.len() as Id]) }
        }
    }

    async fn posting(parts: &[&str], files: &[&str], refuse: impl Fn(&Post<'_>) -> bool + Sync) -> (Vec<String>, Result<Vec<Id>, String>) {
        let parts: Vec<String> = parts.iter().map(|&part| part.to_owned()).collect();
        let files: Vec<File> = files.iter().map(|&name| File { bytes: Vec::new(), name: name.to_owned(), spoiler: false }).collect();
        let discord = Fake { refuse, tried: Mutex::default() };
        let ended = post_parts(&parts, &files, "n", &discord).await;
        (discord.tried.into_inner().unwrap(), ended)
    }

    #[test]
    fn a_reply_discord_refuses_is_not_delivered() {
        nanocode_executor::Runtime::new().unwrap().block_on(async {
            let (tried, ended) = posting(&["one", "two"], &[], |_| false).await;
            assert_eq!((tried, ended), (vec!["n 0 one".into(), "n-1 0 two last after [1]".into()], Ok(vec![1, 2])));
            // Nothing after a refused part goes out on its own.
            let (tried, ended) = posting(&["one", "two"], &[], |post| post.first).await;
            assert_eq!((tried, ended), (vec!["n 0 one".into()], Err("403".into())));
            let (tried, ended) = posting(&["one", "two", "three"], &[], |post| post.content == "two").await;
            assert_eq!((tried.len(), ended), (2, Err("part 2 of 3: 403".into())));
            assert_eq!(posting(&[], &[], |_| true).await, (Vec::new(), Ok(Vec::new())));
        });
    }

    #[test]
    fn words_still_go_out_without_a_refused_file() {
        nanocode_executor::Runtime::new().unwrap().block_on(async {
            let (tried, ended) = posting(&["one"], &["big.png"], |post| !post.files.is_empty()).await;
            assert_eq!((tried.len(), tried[1].as_str(), ended), (3, "n 0 one", Ok(vec![2, 3])));
            assert!(tried[2].starts_with("n-f 0 (Discord would not take big.png") && tried[2].ends_with("last after [2]"));
            let (tried, ended) = posting(&[], &["big.png"], |post| !post.files.is_empty()).await;
            assert_eq!((tried.len(), ended), (2, Ok(vec![2])));
            let (tried, ended) = posting(&["one"], &["big.png"], |_| true).await;
            assert_eq!((tried.len(), ended), (2, Err("403".into())));
        });
    }
}
