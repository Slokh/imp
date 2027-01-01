//! The archive: channels and the messages in them.

use std::collections::HashMap;

use nanocode::durability::{SqlAccess, SqlRow};
use serde::{Deserialize, Serialize};

use super::{Db, Result, array, number, text, value};

use crate::discord::cache::Readable;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Attachment {
    pub name: String,
    pub size: u64,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub attachments: Vec<Attachment>,
    pub author_id: String,
    pub author_name: String,
    pub bot: bool,
    pub channel_id: String,
    pub content: String,
    pub created_at: i64,
    pub guild_id: String,
    pub id: String,
    pub reply_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Author {
    pub author_id: String,
    pub author_name: String,
}

#[derive(Debug, Default)]
pub struct SearchFilter<'a> {
    pub after: Option<i64>,
    pub author_ids: Option<&'a [String]>,
    pub before: Option<i64>,
    pub limit: usize,
    pub query: Option<&'a str>,
}

const SAVE: &str = "INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, reply_to, created_at)
     VALUES ($1, $2, $3, $4, $5, $6::boolean, $7, $8::jsonb, NULLIF($9, ''), $10::bigint)
     ON CONFLICT (id) DO UPDATE SET content = excluded.content, attachments = excluded.attachments, author_name = excluded.author_name,
       reply_to = coalesce(messages.reply_to, excluded.reply_to)
     RETURNING (xmax = 0)::text";

macro_rules! select {
    ($rest:literal) => {
        concat!("SELECT id, guild_id, channel_id, author_id, author_name, bot::text, content, attachments::text, reply_to, created_at::text ", $rest)
    };
}

const MESSAGE: &str = select!("FROM messages WHERE guild_id = $1 AND id = $2");
const ANCESTORS: &str = select!(
    "FROM (WITH RECURSIVE chain AS (
             SELECT messages.*, 0 AS depth FROM messages WHERE guild_id = $1 AND id = $2
             UNION ALL
             SELECT messages.*, chain.depth + 1 FROM messages JOIN chain ON messages.id = chain.reply_to
             WHERE messages.guild_id = $1 AND chain.depth < 1000)
           SELECT * FROM chain) chain ORDER BY depth"
);
const RECENT: &str = select!(
    "FROM (SELECT * FROM messages WHERE guild_id = $1 AND channel_id = $2 AND created_at > $3::bigint AND created_at < $4::bigint
           ORDER BY created_at DESC LIMIT $5::bigint) recent ORDER BY recent.created_at ASC"
);
const LATEST: &str = select!(
    ", content AS snippet FROM messages
     WHERE guild_id = $5 AND channel_id = ANY($1::text[]) AND created_at > $2::bigint AND created_at < $3::bigint
     ORDER BY messages.created_at DESC LIMIT $4::bigint"
);
/// LATEST from some authors: each one's newest come straight off messages_newest_by, where one scan for them all would read and sort everything they ever wrote.
const LATEST_BY: &str = select!(
    ", content AS snippet FROM unnest($6::text[]) wanted(author) CROSS JOIN LATERAL (
       SELECT * FROM messages
       WHERE guild_id = $5 AND author_id = wanted.author AND channel_id = ANY($1::text[]) AND created_at > $2::bigint AND created_at < $3::bigint
       ORDER BY messages.created_at DESC LIMIT $4::bigint) latest
     ORDER BY latest.created_at DESC LIMIT $4::bigint"
);
const MATCHING: &str = select!(
    ", ts_headline('english', content, query, 'StartSel=**, StopSel=**, MaxWords=35, MinWords=12, MaxFragments=1') AS snippet
     FROM messages, websearch_to_tsquery('english', $6) query
     WHERE search @@ query AND guild_id = $7
       AND channel_id = ANY($1::text[])
       AND (cardinality($2::text[]) = 0 OR author_id = ANY($2::text[]))
       AND created_at > $3::bigint AND created_at < $4::bigint
     ORDER BY ts_rank_cd(search, query) DESC, messages.created_at DESC LIMIT $5::bigint"
);

pub fn search_query(query: &str) -> String {
    let mut terms = Vec::new();
    let mut rest = query;
    while let Some(start) = rest.find(|c: char| c == '"' || is_word(c)) {
        rest = &rest[start..];
        if let Some(stripped) = rest.strip_prefix('"')
            && let Some(end) = stripped.find('"')
        {
            let phrase: Vec<&str> = stripped[..end].split(|c: char| !is_word(c)).filter(|word| !word.is_empty()).collect();
            if !phrase.is_empty() {
                terms.push(format!("\"{}\"", phrase.join(" ")));
            }
            rest = &stripped[end + 1..];
            continue;
        }
        let word = rest.trim_start_matches('"');
        let end = word.find(|c: char| !is_word(c)).unwrap_or(word.len());
        if end > 0 && !word[..end].eq_ignore_ascii_case("or") {
            terms.push(word[..end].to_owned());
        }
        rest = &word[end.max(1).min(word.len())..];
    }
    terms.join(" or ")
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn to_message(row: &SqlRow) -> Result<Message> {
    Ok(Message {
        attachments: serde_json::from_str(&text(row, 7)).unwrap_or_default(),
        author_id: text(row, 3),
        author_name: text(row, 4),
        bot: text(row, 5) == "true",
        channel_id: text(row, 2),
        content: text(row, 6),
        created_at: number(row, 9).ok_or("a message row has no created_at")?,
        guild_id: text(row, 1),
        id: text(row, 0),
        reply_to: value(row, 8),
    })
}

impl Db {
    pub async fn save_channel(&self, id: &str, guild: &str, name: &str, kind: &str, parent: Option<&str>) -> Result<()> {
        self.execute(
            "imp.save_channel",
            "INSERT INTO channels (id, guild_id, name, kind, parent_id) VALUES ($1, $2, $3, $4, NULLIF($5, ''))
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, kind = excluded.kind, parent_id = excluded.parent_id",
            &[id, guild, name, kind, parent.unwrap_or_default()],
        )
        .await
    }

    /// How far each channel of a server is archived.
    pub async fn read_marks(&self, guild: &str) -> Result<HashMap<String, i64>> {
        let rows = self
            .query(SqlAccess::Read, "imp.read_marks", "SELECT id, archived_to::text FROM channels WHERE guild_id = $1 AND archived_to IS NOT NULL", &[guild])
            .await?;
        Ok(rows.iter().map(|row| (text(row, 0), number(row, 1).unwrap_or_default())).collect())
    }

    pub async fn mark_read(&self, guild: &str, channel: &str, to: i64) -> Result<()> {
        let sql = "UPDATE channels SET archived_to = $3::bigint WHERE guild_id = $1 AND id = $2";
        self.execute("imp.mark_read", sql, &[guild, channel, &to.to_string()]).await
    }

    /// Saves or updates a message; true when it was new to the archive.
    pub async fn save_message(&self, message: &Message) -> Result<bool> {
        let attachments = serde_json::to_string(&message.attachments).unwrap_or_else(|_| "[]".to_owned());
        let created = message.created_at.to_string();
        self.query(
            SqlAccess::Write,
            "imp.save_message",
            SAVE,
            &[
                &message.id,
                &message.guild_id,
                &message.channel_id,
                &message.author_id,
                &message.author_name,
                if message.bot { "true" } else { "false" },
                &message.content,
                &attachments,
                message.reply_to.as_deref().unwrap_or_default(),
                &created,
            ],
        )
        .await
        .map(|rows| rows.first().and_then(|row| value(row, 0)).as_deref() == Some("true"))
    }

    pub async fn delete_message(&self, guild: &str, id: &str) -> Result<()> {
        self.execute("imp.delete_message", "DELETE FROM messages WHERE guild_id = $1 AND id = $2", &[guild, id]).await
    }

    pub async fn message(&self, guild: &str, id: &str) -> Result<Option<Message>> {
        let rows = self.query(SqlAccess::Read, "imp.message", MESSAGE, &[guild, id]).await?;
        rows.first().map(to_message).transpose()
    }

    /// A message in one of these channels, for tools: they never see one from elsewhere.
    pub async fn message_in(&self, channels: &Readable, id: &str) -> Result<Option<Message>> {
        Ok(self.message(channels.guild(), id).await?.filter(|message| channels.contains(&message.channel_id)))
    }

    /// Who wrote a message, wherever in the server it is: the author is all it gives.
    pub async fn author(&self, guild: &str, id: &str) -> Result<Option<Author>> {
        Ok(self.message(guild, id).await?.map(|message| Author { author_id: message.author_id, author_name: message.author_name }))
    }

    /// A message and the messages it replies to, nearest first, as far as the
    /// archive reaches.
    pub async fn ancestors(&self, guild: &str, id: &str) -> Result<Vec<Message>> {
        let rows = self.query(SqlAccess::Read, "imp.ancestors", ANCESTORS, &[guild, id]).await?;
        rows.iter().map(to_message).collect()
    }

    pub async fn recent(&self, guild: &str, channel_id: &str, after: Option<i64>, before: Option<i64>, limit: usize) -> Result<Vec<Message>> {
        let (after, before, limit) = (after.unwrap_or(-1).to_string(), before.unwrap_or(i64::MAX).to_string(), limit.to_string());
        let rows = self.query(SqlAccess::Read, "imp.recent", RECENT, &[guild, channel_id, &after, &before, &limit]).await?;
        rows.iter().map(to_message).collect()
    }

    /// A channel's messages for tools: none when it isn't one of these channels.
    pub async fn recent_in(&self, channels: &Readable, channel_id: &str, after: Option<i64>, before: Option<i64>, limit: usize) -> Result<Vec<Message>> {
        if !channels.contains(channel_id) {
            return Ok(Vec::new());
        }
        self.recent(channels.guild(), channel_id, after, before, limit).await
    }

    pub async fn search(&self, channels: &Readable, filter: &SearchFilter<'_>) -> Result<Vec<(Message, String)>> {
        let (guild, channels) = (channels.guild(), array(channels.ids()));
        let authors = array(filter.author_ids.unwrap_or_default());
        let after = filter.after.unwrap_or(-1).to_string();
        let before = filter.before.unwrap_or(i64::MAX).to_string();
        let limit = filter.limit.to_string();
        let query = filter.query.map(search_query).filter(|query| !query.is_empty());

        let rows = match &query {
            Some(query) => self.query(SqlAccess::Read, "imp.search", MATCHING, &[&channels, &authors, &after, &before, &limit, query, guild]).await?,
            None if filter.author_ids.is_some() => {
                self.query(SqlAccess::Read, "imp.latest_by", LATEST_BY, &[&channels, &after, &before, &limit, guild, &authors]).await?
            }
            None => self.query(SqlAccess::Read, "imp.latest", LATEST, &[&channels, &after, &before, &limit, guild]).await?,
        };
        rows.iter().map(|row| Ok((to_message(row)?, text(row, 10)))).collect()
    }

    /// How often each custom emoji id appears in a server's messages since the given time (ms).
    pub async fn emoji_counts(&self, guild: &str, since: i64) -> Result<HashMap<String, u64>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.emoji_counts",
                r"SELECT found[1], count(*)::text FROM messages, regexp_matches(content, '<a?:\w+:(\d+)>', 'g') AS found
                 WHERE guild_id = $1 AND created_at > $2::bigint AND content LIKE '%<%:%>%' GROUP BY 1",
                &[guild, &since.to_string()],
            )
            .await?;
        Ok(rows.iter().map(|row| (text(row, 0), text(row, 1).parse().unwrap_or(0))).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_queries_keep_words_and_phrases_and_drop_syntax() {
        assert_eq!(search_query("game night \"board games\" -x OR y"), "game or night or \"board games\" or x or y");
        assert_eq!(search_query("  ** ( ) "), "");
    }
}
