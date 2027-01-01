//! Building the prompt a message becomes.

use nanocode::agent::input::{Prompt, UserInput};
use twilight_model::channel::Message as DiscordMessage;

use super::{Agents, now};

use crate::{discord::Id, text};

const IMAGE_BYTES: u64 = 5 << 20;
/// Images shown to the model with one message, its own first.
const SHOWN_IMAGES: usize = 8;
const ATTACHMENT_BYTES: u64 = 25 << 20;
const EMOJIS: usize = 60;
/// How long a server's roster is reused before it is built again, and how far back its activity counts.
const ROSTER_MS: i64 = 10 * 60_000;
const ROSTER_ACTIVE_MS: i64 = 30 * 24 * 3_600_000;

/// The message a reply chain starts from: the oldest archived ancestor, or the
/// message it replies to when that one isn't archived.
pub fn thread_root(message: &str, reply_to: Option<&str>, ancestors: &[crate::db::Message]) -> String {
    match (reply_to, ancestors.last()) {
        (None, _) => message.to_owned(),
        (Some(parent), None) => parent.to_owned(),
        (Some(_), Some(oldest)) => oldest.reply_to.clone().unwrap_or_else(|| oldest.id.clone()),
    }
}

/// The messages shown before the one being answered, oldest first: the channel's
/// recent messages for a new session, then the reply chain above the message,
/// skipping what the session has already seen and its own replies.
fn context(recent: Vec<crate::db::Message>, ancestors: &[crate::db::Message], seen: Option<i64>, me: &str, limit: usize) -> Vec<crate::db::Message> {
    let mut chat = recent;
    let unseen = ancestors.iter().filter(|entry| seen.is_none_or(|seen| entry.created_at > seen && entry.author_id != me)).take(limit);
    for entry in unseen {
        if !chat.iter().any(|known| known.id == entry.id) {
            chat.push(entry.clone());
        }
    }
    chat.sort_by_key(|entry| entry.created_at);
    chat
}

pub(super) fn input(prompt: &str, images: &[String]) -> Prompt {
    if images.is_empty() {
        return Prompt::new(prompt.to_owned());
    }
    let mut content = vec![UserInput::Text { text: prompt.to_owned() }];
    content.extend(images.iter().map(|image_url| UserInput::Image { image_url: image_url.clone(), detail: None }));
    Prompt::content(content)
}

impl Agents {
    /// The custom emojis imp can use: its own, then the server's, most used in the
    /// last 90 days first, so the ones the server actually uses come first.
    pub async fn emojis(&self, channel: u64) -> String {
        let found = self.app.cache().guild_of(channel).map(|guild| (guild.id.to_string(), guild.emojis.clone()));
        let (guild, mut server) = found.unwrap_or_default();
        if let Ok(counts) = self.app.db().emoji_counts(&guild, now() - 90 * 24 * 3_600_000).await {
            let used = |emoji: &String| emoji.trim_end_matches('>').rsplit(':').next().and_then(|id| counts.get(id)).copied().unwrap_or(0);
            server.sort_by_key(|emoji| std::cmp::Reverse(used(emoji)));
        }
        let mut all = self.app.bot_emojis.lock().expect("bot emojis lock").clone();
        all.extend(server);
        all.truncate(EMOJIS);
        all.join(" ")
    }

    /// The asker's zone and where it came from: set by them, guessed from when they post, or the server default.
    async fn zone(&self, guild: &str, user: &str) -> (String, String) {
        match self.app.db().zone(guild, user).await {
            Ok(Some(found)) => found,
            _ => (self.app.config.time_zone.clone(), "default".to_owned()),
        }
    }

    /// What every prompt starts with: the time in the asker's zone, the place, and the emojis and
    /// roster when they changed since the session last saw them. Also gives the asker's zone.
    pub(super) async fn header(&self, guild: &str, channel: Id, session: &str, asker: &str) -> (Vec<String>, String) {
        let place = {
            let cache = self.app.cache();
            let guild = cache.guild_of(channel);
            let maintainer = self.app.config.maintainer;
            let maintainer_name = guild.and_then(|guild| guild.member_name(maintainer)).unwrap_or_default();
            format!(
                "<place server=\"{}\" server_id=\"{}\" channel=\"#{}\" channel_id=\"{channel}\" you=\"{}\" maintainer=\"{}\" maintainer_id=\"{maintainer}\"/>",
                text::escape(guild.map_or("", |guild| guild.name.as_str())),
                guild.map_or(0, |guild| guild.id),
                text::escape(guild.and_then(|guild| guild.channel_name(channel)).unwrap_or_default()),
                text::escape(&cache.my_name),
                text::escape(maintainer_name),
            )
        };
        let at = now();
        let (zone, from) = self.zone(guild, asker).await;
        let now_line = match self.app.db().local(at, &zone).await {
            Ok(local) => format!("<now utc=\"{}\" zone=\"{}\" zone_from=\"{from}\">{local}</now>", text::timestamp(at), text::escape(&zone)),
            Err(_) => format!("<now>{}</now>", text::timestamp(at)),
        };
        let mut lines = vec![now_line, place];
        lines.extend(self.unread(channel));
        let db = self.app.db();
        let emojis = self.emojis(channel).await;
        if !emojis.is_empty() && db.emojis_seen(guild, session).await.ok().as_deref() != Some(emojis.as_str()) {
            lines.push(format!("<server_emojis>Custom emojis you can use, yours first, then the server's most used first. Write one as shown in a reply, or give it to discord_react: {emojis}</server_emojis>"));
            let _ = db.save_emojis_seen(guild, session, &emojis).await;
        }
        if let Some(roster) = self.roster(channel).await
            && db.roster_seen(guild, session).await.ok().as_deref() != Some(roster.as_str())
        {
            lines.push(roster.clone());
            let _ = db.save_roster_seen(guild, session, &roster).await;
        }
        (lines, zone)
    }

    /// Says which channels a search from here may miss old messages of, while imp reads them for the first time.
    fn unread(&self, channel: Id) -> Option<String> {
        const NAMED: usize = 5;
        let unread = self.app.unread();
        if unread.is_empty() {
            return None;
        }
        let cache = self.app.cache();
        let guild = cache.guild_of(channel)?;
        let from = cache.readable(channel);
        let names: Vec<String> = from
            .ids()
            .iter()
            .filter_map(|id| id.parse().ok())
            .filter(|id| unread.contains(id))
            .map(|id| format!("#{}", text::escape(guild.channel_name(id).unwrap_or_default())))
            .collect();
        let more = if names.len() > NAMED { format!(" and {} more", names.len() - NAMED) } else { String::new() };
        let named = names.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ");
        (!names.is_empty()).then(|| {
            format!("<reading>Right now you are still reading the old messages of {named}{more} for the first time, so searches and counts can miss some. If that may change your answer, say you're still reading.</reading>")
        })
    }

    /// The server's roster (memory.rs), rebuilt at most every ROSTER_MS or when someone changes
    /// their nicknames.
    async fn roster(&self, channel: Id) -> Option<String> {
        let guild = self.app.cache().guild_of(channel).map(|guild| guild.id)?;
        let at = now();
        if let Some((made, roster)) = self.app.rosters.lock().expect("rosters lock").get(&guild)
            && at - made < ROSTER_MS
        {
            return Some(roster.clone());
        }
        let found = self.app.db().roster(&guild.to_string(), at - ROSTER_ACTIVE_MS, crate::memory::ROSTER * 2).await.ok()?;
        let members: Vec<crate::memory::Member> = {
            let cache = self.app.cache();
            let guild = cache.guild(guild)?;
            found
                .into_iter()
                .filter_map(|member| {
                    let name = guild.member_name(member.user_id.parse().ok()?)?.to_owned();
                    Some(crate::memory::Member { name, ..member })
                })
                .take(crate::memory::ROSTER)
                .collect()
        };
        if members.is_empty() {
            return None;
        }
        let roster = crate::memory::roster(&members);
        self.app.rosters.lock().expect("rosters lock").insert(guild, (at, roster.clone()));
        Some(roster)
    }

    /// A session's first prompt carries the channel's recent messages (yours from other
    /// conversations included) and the reply chain above the message. Later prompts
    /// carry the chain messages the session has not seen and others' channel messages since.
    pub(super) async fn prompt(
        &self,
        message: &DiscordMessage,
        stored: &crate::db::Message,
        session: &str,
        ancestors: &[crate::db::Message],
    ) -> (String, Vec<String>) {
        let channel = message.channel_id.get();
        let me = self.app.cache().me.map(|id| id.to_string()).unwrap_or_default();
        let created = stored.created_at;

        let (db, guild) = (self.app.db(), stored.guild_id.as_str());
        let key = session;
        let seen = db.seen_at(guild, key).await.ok().flatten();
        let limit = self.app.config.context_messages;
        // A later turn also catches up on what others posted in the channel since the last one
        // (not only replies in the chain), so a reply that leans on a plain message isn't misread.
        let recent = match seen {
            None => db.recent(guild, &channel.to_string(), None, Some(created), limit).await.unwrap_or_default(),
            Some(seen) => db
                .recent(guild, &channel.to_string(), Some(seen), Some(created), limit)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry.author_id != me && !self.asked.lock().expect("asked lock").contains(&entry.id))
                .collect(),
        };
        // A message answered again is older than what the session has seen since.
        let _ = db.save_seen_at(guild, key, seen.map_or(created, |seen| seen.max(created))).await;
        let chat = context(recent, ancestors, seen, &me, limit);

        let (saved, mut images) = self.save_files(message, session).await;
        let (above, above_images) = match message.referenced_message.as_deref() {
            Some(parent) => self.save_files(parent, session).await,
            None => (Vec::new(), Vec::new()),
        };
        images.extend(above_images);
        images.truncate(SHOWN_IMAGES);
        let (mut lines, zone) = self.header(guild, channel, key, &stored.author_id).await;
        lines.extend(chat.iter().map(|entry| text::render(entry, "chat")));
        lines.push(text::render_in(stored, "message", Some(&zone)));
        if !saved.is_empty() {
            lines.push(format!("Its files, custom emojis and stickers, saved in the workspace: {}", saved.join(", ")));
        }
        if !above.is_empty() {
            lines.push(format!("Files, custom emojis and stickers of the message it replies to, saved in the workspace: {}", above.join(", ")));
        }
        let stickers = |message: &DiscordMessage| message.sticker_items.iter().map(|sticker| sticker.id.to_string()).collect::<Vec<_>>();
        let mut said = vec![crate::memory::Said::new(&stored.content, &stickers(message))];
        said.extend(message.referenced_message.as_deref().map(|parent| crate::memory::Said::new(&parent.content, &stickers(parent))));
        lines.extend(crate::memory::recall(&self.app, channel, &stored.author_id, &said).await);
        (lines.join("\n"), images)
    }

    /// Saves what a message carries (attachments, custom emojis, stickers) under
    /// attachments/<message_id>/, returning the paths and the images to show the model.
    async fn save_files(&self, message: &DiscordMessage, session: &str) -> (Vec<String>, Vec<String>) {
        let Ok((root, workspace)) = self.app.workspace(session) else { return (Vec::new(), Vec::new()) };
        let (mut saved, mut images) = (Vec::new(), Vec::new());
        for file in crate::discord::cache::carried(message) {
            let Ok(bytes) = self.app.rest.download(&file.url, ATTACHMENT_BYTES).await else { continue };
            let path = format!("{}/attachments/{}/{}", root.display(), message.id, file.name.replace('/', "_"));
            self.app.note_posted(&bytes, &message.author.id.to_string());
            if workspace.write(path.as_bytes(), &bytes).await.is_ok() {
                saved.push(path);
            }
            if let Some(kind) = crate::image::image_type(&bytes)
                && bytes.len() as u64 <= IMAGE_BYTES
            {
                images.push(format!("data:{kind};base64,{}", text::base64(&bytes)));
            }
        }
        (saved, images)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, author: &str, reply_to: Option<&str>, at: i64) -> crate::db::Message {
        crate::db::Message {
            attachments: Vec::new(),
            author_id: author.into(),
            author_name: author.into(),
            bot: false,
            channel_id: "c".into(),
            content: String::new(),
            created_at: at,
            guild_id: "g1".into(),
            id: id.into(),
            reply_to: reply_to.map(str::to_owned),
        }
    }

    #[test]
    fn a_reply_chain_is_one_thread_and_a_top_level_message_starts_its_own() {
        // 1 <- 2 (imp) <- 3: replying anywhere in the chain lands on 1.
        let ancestors = [message("2", "imp", Some("1"), 2), message("1", "sam", None, 1)];
        assert_eq!(thread_root("3", Some("2"), &ancestors), "1");
        assert_eq!(thread_root("1", None, &[]), "1");
        assert_eq!(thread_root("4", None, &[]), "4");
        // A parent outside the archive starts the chain itself.
        assert_eq!(thread_root("5", Some("0"), &[]), "0");
        let cut = [message("2", "imp", Some("1"), 2)];
        assert_eq!(thread_root("3", Some("2"), &cut), "1");
    }

    #[test]
    fn a_new_session_sees_the_channel_and_a_continuing_one_only_unseen_chain_messages() {
        let recent = vec![message("10", "ann", None, 10), message("11", "imp", Some("9"), 11)];
        let ancestors = [message("12", "bob", Some("1"), 12), message("1", "sam", None, 1)];
        let ids = |chat: Vec<crate::db::Message>| chat.into_iter().map(|entry| entry.id).collect::<Vec<_>>();
        assert_eq!(ids(context(recent, &ancestors, None, "imp", 40)), ["1", "10", "11", "12"]);

        let ancestors = [message("13", "imp", Some("12"), 13), message("12", "bob", Some("1"), 12), message("1", "sam", None, 1)];
        assert_eq!(ids(context(Vec::new(), &ancestors, Some(5), "imp", 40)), ["12"]);
    }
}
