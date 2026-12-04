use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};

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
    pub guild_id: Option<String>,
    pub id: String,
    pub reply_to: Option<String>,
}

#[derive(Debug, Default)]
pub struct SearchFilter<'a> {
    pub after: Option<i64>,
    pub author_ids: Option<&'a [String]>,
    pub before: Option<i64>,
    pub channel_ids: &'a [String],
    pub limit: usize,
    pub query: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Delivered,
    Pending,
    Steered,
}

impl TurnStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Pending => "pending",
            Self::Steered => "steered",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "delivered" => Some(Self::Delivered),
            "pending" => Some(Self::Pending),
            "steered" => Some(Self::Steered),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingTurn {
    pub channel_id: String,
    pub images: Vec<String>,
    pub prompt: String,
    pub request_id: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY,
  guild_id TEXT,
  channel_id TEXT NOT NULL,
  author_id TEXT NOT NULL,
  author_name TEXT NOT NULL,
  bot INTEGER NOT NULL,
  content TEXT NOT NULL,
  attachments TEXT NOT NULL,
  reply_to TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_channel ON messages (channel_id, created_at);
CREATE INDEX IF NOT EXISTS messages_author ON messages (author_id, created_at);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5 (
  content, author_name, content = 'messages', content_rowid = 'rowid', tokenize = 'porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts (rowid, content, author_name) VALUES (new.rowid, new.content, new.author_name);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts (messages_fts, rowid, content, author_name) VALUES ('delete', old.rowid, old.content, old.author_name);
END;
CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts (messages_fts, rowid, content, author_name) VALUES ('delete', old.rowid, old.content, old.author_name);
  INSERT INTO messages_fts (rowid, content, author_name) VALUES (new.rowid, new.content, new.author_name);
END;
CREATE TABLE IF NOT EXISTS sessions (
  channel_id TEXT PRIMARY KEY,
  seen_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS turns (
  request_id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL,
  status TEXT NOT NULL,
  prompt TEXT,
  images TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS turns_pending ON turns (status, created_at);
";

pub struct Db {
    connection: Connection,
}

impl Db {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "busy_timeout", 10_000)?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self { connection })
    }

    #[cfg(test)]
    pub fn memory() -> rusqlite::Result<Self> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self { connection })
    }

    pub fn save_message(&self, message: &Message) -> rusqlite::Result<()> {
        let attachments = serde_json::to_string(&message.attachments).unwrap_or_else(|_| "[]".to_owned());
        self.connection
            .prepare_cached(
                "INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, reply_to, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (id) DO UPDATE SET content = excluded.content, attachments = excluded.attachments, author_name = excluded.author_name",
            )?
            .execute(params![
                message.id,
                message.guild_id,
                message.channel_id,
                message.author_id,
                message.author_name,
                message.bot,
                message.content,
                attachments,
                message.reply_to,
                message.created_at,
            ])?;
        Ok(())
    }

    pub fn delete_message(&self, id: &str) -> rusqlite::Result<()> {
        self.connection.execute("DELETE FROM messages WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn message(&self, id: &str) -> rusqlite::Result<Option<Message>> {
        self.connection
            .prepare_cached("SELECT * FROM messages WHERE id = ?1")?
            .query_row([id], to_message)
            .optional()
    }

    pub fn oldest(&self, channel_id: &str) -> rusqlite::Result<Option<Message>> {
        self.connection
            .prepare_cached("SELECT * FROM messages WHERE channel_id = ?1 ORDER BY created_at ASC LIMIT 1")?
            .query_row([channel_id], to_message)
            .optional()
    }

    pub fn recent(
        &self,
        channel_id: &str,
        after: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> rusqlite::Result<Vec<Message>> {
        let mut found = self
            .connection
            .prepare_cached(
                "SELECT * FROM messages WHERE channel_id = ?1 AND created_at > ?2 AND created_at < ?3
                 ORDER BY created_at DESC LIMIT ?4",
            )?
            .query_map(
                params![channel_id, after.unwrap_or(-1), before.unwrap_or(i64::MAX), limit as i64],
                to_message,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        found.reverse();
        Ok(found)
    }

    pub fn search(&self, filter: &SearchFilter<'_>) -> rusqlite::Result<Vec<(Message, String)>> {
        if filter.channel_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut values: Vec<Value> = Vec::new();
        let query = filter.query.map(fts_query).filter(|query| !query.is_empty());
        if let Some(query) = &query {
            values.push(Value::Text(query.clone()));
        }

        let mut clauses = vec![format!("m.channel_id IN ({})", marks(filter.channel_ids.len()))];
        values.extend(filter.channel_ids.iter().cloned().map(Value::Text));
        if let Some(authors) = filter.author_ids.filter(|authors| !authors.is_empty()) {
            clauses.push(format!("m.author_id IN ({})", marks(authors.len())));
            values.extend(authors.iter().cloned().map(Value::Text));
        }
        if let Some(after) = filter.after {
            clauses.push("m.created_at > ?".to_owned());
            values.push(Value::Integer(after));
        }
        if let Some(before) = filter.before {
            clauses.push("m.created_at < ?".to_owned());
            values.push(Value::Integer(before));
        }
        values.push(Value::Integer(filter.limit as i64));

        let sql = match query {
            Some(_) => format!(
                "SELECT m.*, snippet(messages_fts, 0, '**', '**', '…', 48) AS snippet
                 FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid
                 WHERE messages_fts MATCH ? AND {} ORDER BY bm25(messages_fts) LIMIT ?",
                clauses.join(" AND ")
            ),
            None => format!(
                "SELECT m.*, m.content AS snippet FROM messages m WHERE {} ORDER BY m.created_at DESC LIMIT ?",
                clauses.join(" AND ")
            ),
        };

        self.connection
            .prepare(&sql)?
            .query_map(params_from_iter(values), |row| Ok((to_message(row)?, row.get::<_, String>("snippet")?)))?
            .collect()
    }

    pub fn seen_at(&self, channel_id: &str) -> rusqlite::Result<Option<i64>> {
        self.connection
            .prepare_cached("SELECT seen_at FROM sessions WHERE channel_id = ?1")?
            .query_row([channel_id], |row| row.get(0))
            .optional()
    }

    pub fn save_seen_at(&self, channel_id: &str, seen_at: i64) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT INTO sessions (channel_id, seen_at) VALUES (?1, ?2)
             ON CONFLICT (channel_id) DO UPDATE SET seen_at = excluded.seen_at",
            params![channel_id, seen_at],
        )?;
        Ok(())
    }

    pub fn start_turn(&self, turn: &PendingTurn, now: i64) -> rusqlite::Result<()> {
        let images = serde_json::to_string(&turn.images).unwrap_or_else(|_| "[]".to_owned());
        self.connection.execute(
            "INSERT INTO turns (request_id, channel_id, status, prompt, images, created_at) VALUES (?1, ?2, 'pending', ?3, ?4, ?5)
             ON CONFLICT (request_id) DO NOTHING",
            params![turn.request_id, turn.channel_id, turn.prompt, images, now],
        )?;
        Ok(())
    }

    pub fn finish_turn(&self, request_id: &str, channel_id: &str, status: TurnStatus, now: i64) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT INTO turns (request_id, channel_id, status, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (request_id) DO UPDATE SET status = excluded.status, prompt = NULL, images = NULL",
            params![request_id, channel_id, status.as_str(), now],
        )?;
        Ok(())
    }

    pub fn turn_status(&self, request_id: &str) -> rusqlite::Result<Option<TurnStatus>> {
        let status: Option<String> = self
            .connection
            .prepare_cached("SELECT status FROM turns WHERE request_id = ?1")?
            .query_row([request_id], |row| row.get(0))
            .optional()?;
        Ok(status.as_deref().and_then(TurnStatus::parse))
    }

    pub fn pending_turns(&self) -> rusqlite::Result<Vec<PendingTurn>> {
        self.connection
            .prepare("SELECT request_id, channel_id, prompt, images FROM turns WHERE status = 'pending' ORDER BY created_at")?
            .query_map([], |row| {
                let images: Option<String> = row.get(3)?;
                Ok(PendingTurn {
                    channel_id: row.get(1)?,
                    images: images.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default(),
                    prompt: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    request_id: row.get(0)?,
                })
            })?
            .collect()
    }
}

pub fn fts_query(query: &str) -> String {
    let mut terms = Vec::new();
    let mut rest = query;
    while let Some(start) = rest.find(|c: char| c == '"' || is_word(c)) {
        rest = &rest[start..];
        if let Some(stripped) = rest.strip_prefix('"')
            && let Some(end) = stripped.find('"')
        {
            let phrase = stripped[..end].trim();
            if !phrase.is_empty() {
                terms.push(format!("\"{phrase}\""));
            }
            rest = &stripped[end + 1..];
            continue;
        }
        let rest_word = rest.trim_start_matches('"');
        let end = rest_word.find(|c: char| !is_word(c)).unwrap_or(rest_word.len());
        if end > 0 {
            terms.push(format!("\"{}\"", &rest_word[..end]));
        }
        rest = &rest_word[end.max(1).min(rest_word.len())..];
    }
    terms.join(" OR ")
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '\'' | '-')
}

fn marks(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn to_message(row: &Row<'_>) -> rusqlite::Result<Message> {
    let attachments: String = row.get("attachments")?;
    Ok(Message {
        attachments: serde_json::from_str(&attachments).unwrap_or_default(),
        author_id: row.get("author_id")?,
        author_name: row.get("author_name")?,
        bot: row.get("bot")?,
        channel_id: row.get("channel_id")?,
        content: row.get("content")?,
        created_at: row.get("created_at")?,
        guild_id: row.get("guild_id")?,
        id: row.get("id")?,
        reply_to: row.get("reply_to")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, channel: &str, content: &str, at: i64) -> Message {
        Message {
            attachments: Vec::new(),
            author_id: "u1".into(),
            author_name: "sam".into(),
            bot: false,
            channel_id: channel.into(),
            content: content.into(),
            created_at: at,
            guild_id: Some("g1".into()),
            id: id.into(),
            reply_to: None,
        }
    }

    #[test]
    fn fts_query_quotes_terms_so_user_text_cannot_inject_syntax() {
        assert_eq!(
            fts_query("game night NEAR \"board games\" -x"),
            "\"game\" OR \"night\" OR \"NEAR\" OR \"board games\" OR \"-x\""
        );
        assert_eq!(fts_query("  ** ( ) "), "");
    }

    #[test]
    fn search_ranks_matches_and_only_returns_allowed_channels() {
        let db = Db::memory().unwrap();
        db.save_message(&message("1", "general", "board game night is on thursday", 1)).unwrap();
        db.save_message(&message("2", "general", "lunch is at noon", 2)).unwrap();
        db.save_message(&message("3", "mods", "game night ban list", 3)).unwrap();
        let general = ["general".to_owned()];

        let search = |query: &str| {
            db.search(&SearchFilter { channel_ids: &general, limit: 10, query: Some(query), ..Default::default() })
                .unwrap()
        };
        assert_eq!(search("game night").iter().map(|(m, _)| m.id.as_str()).collect::<Vec<_>>(), ["1"]);

        db.save_message(&message("1", "general", "board game night moved to friday", 1)).unwrap();
        assert!(search("friday")[0].1.contains("**friday**"));
        assert!(search("thursday").is_empty());

        db.delete_message("1").unwrap();
        assert!(search("friday").is_empty());
    }

    #[test]
    fn recent_returns_messages_in_time_order_inside_the_window() {
        let db = Db::memory().unwrap();
        for index in 1..=5 {
            db.save_message(&message(&index.to_string(), "general", "m", index)).unwrap();
        }
        let ids: Vec<_> = db.recent("general", Some(1), Some(5), 2).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["3", "4"]);
    }

    #[test]
    fn turns_keep_their_prompt_until_finished() {
        let db = Db::memory().unwrap();
        let turn = PendingTurn { channel_id: "c".into(), images: vec!["data:x".into()], prompt: "hi".into(), request_id: "r".into() };
        db.start_turn(&turn, 1).unwrap();
        assert_eq!(db.pending_turns().unwrap(), [turn]);
        db.finish_turn("r", "c", TurnStatus::Delivered, 2).unwrap();
        assert!(db.pending_turns().unwrap().is_empty());
        assert_eq!(db.turn_status("r").unwrap(), Some(TurnStatus::Delivered));
    }
}
