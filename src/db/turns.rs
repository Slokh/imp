//! Turns, the sessions they run in, and looking back at one.

use nanocode::durability::{SqlAccess, SqlRow};
use serde_json::Value;

use super::{Db, ROW_CHARS, Result, cut, number, text, value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Delivered,
    Pending,
    Steered,
    /// Finished, but Discord refused some or all of the reply; the turn's error says why.
    Undelivered,
}

impl TurnStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Pending => "pending",
            Self::Steered => "steered",
            Self::Undelivered => "undelivered",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "delivered" => Some(Self::Delivered),
            "pending" => Some(Self::Pending),
            "steered" => Some(Self::Steered),
            "undelivered" => Some(Self::Undelivered),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingTurn {
    pub channel_id: String,
    pub guild_id: String,
    pub images: Vec<String>,
    pub prompt: String,
    pub request_id: String,
    /// The reply chain's first message, which names the turn's session.
    pub thread_id: String,
}

/// The newest session of the reply chain a request ran in. A message with no turn of its own has none: other sessions
/// that hold it may be someone's private question about it, or a channel fewer people can read.
const TRACE_SESSION: &str = "SELECT id FROM nanocode.states WHERE id IN
   (SELECT session FROM sessions WHERE guild_id = $1 AND channel_id = $2 AND thread_id = $3) ORDER BY ord DESC LIMIT 1";
/// What a nanocode record says: long ones are kept as a list of the chunks they are cut into.
macro_rules! record {
    () => {
        "CASE left(r.value, 1) WHEN '=' THEN substr(r.value, 2) WHEN '%' THEN (
           SELECT string_agg(c.value, '' ORDER BY part) FROM generate_series(0, length(r.value) / 64 - 1) AS part
           JOIN nanocode.records c ON c.key = 'c:' || substr(r.value, 2 + part * 64, 64)) END"
    };
}
/// A session's transcript from the prompt that carried the message on: what imp thought,
/// the tools it called and what they returned (both backends' record shapes).
///
/// Records alone don't say what order things happened in: those saved together get their ids in no order, and sessions
/// share equal ones, so an answer someone got before is an old record of another session. The session's latest checkpoint
/// lists its messages in order, the older ones in groups of groups. What it leaves out (a turn that failed or still runs,
/// or what came before a summary) goes by id.
pub(super) const TRACE_TRANSCRIPT: &str = concat!(
    "WITH RECURSIVE head AS (
  SELECT coalesce(body #> '{messages,tail}', body #> '{history,tail}') AS tail FROM (
    SELECT (",
    record!(),
    ")::jsonb AS body FROM nanocode.states s
    JOIN nanocode.records r ON r.key = s.payload::jsonb #>> '{nanocode_durable_state,latest_checkpoint}' WHERE s.id = $1) AS checkpoint
), listed (key, place) AS (
  SELECT key, ARRAY[0, n] FROM head, jsonb_array_elements_text(tail->'items') WITH ORDINALITY AS item (key, n)
  UNION ALL
  SELECT key, ARRAY[-level, n] FROM head, jsonb_array_elements(tail->'levels') WITH ORDINALITY AS groups (keys, level),
    jsonb_array_elements_text(keys) WITH ORDINALITY AS item (key, n)
  UNION ALL
  SELECT item.key, place || n FROM listed JOIN nanocode.records r ON r.key = listed.key,
    jsonb_array_elements_text(CASE WHEN r.value LIKE '={\"entries\"%' THEN substr(r.value, 2)::jsonb->'entries' ELSE '[]' END) WITH ORDINALITY AS item (key, n)
), held AS (
  SELECT r.id, place, ",
    record!(),
    r#" AS said FROM nanocode.records r LEFT JOIN listed ON listed.key = r.key WHERE r.holder = $1 OR place IS NOT NULL
), timed AS (
  SELECT *, CASE WHEN place IS NULL THEN id ELSE max(id) OVER (PARTITION BY place IS NULL ORDER BY place) END AS since FROM held
), entries AS (
  SELECT row_number() OVER (ORDER BY since, place, id) AS id, said::jsonb AS body FROM timed
  WHERE said LIKE '{"role"%' OR said LIKE '{"calls"%' OR said LIKE '{"type"%'
), codex AS (
  SELECT id, CASE body->>'type' WHEN 'message' THEN body->>'role' WHEN 'reasoning' THEN 'assistant' WHEN 'custom_tool_call' THEN 'assistant'
                                WHEN 'function_call' THEN 'assistant' ELSE 'tool' END AS role,
    CASE body->>'type'
      WHEN 'message' THEN CASE jsonb_typeof(body->'content') WHEN 'array' THEN (
        SELECT string_agg(c->>'text', E'\n') FROM jsonb_array_elements(body->'content') c) ELSE body->>'content' END
      WHEN 'reasoning' THEN '[thinking] ' || coalesce(CASE jsonb_typeof(body->'content') WHEN 'array' THEN (
        SELECT string_agg(c->>'text', E'\n') FROM jsonb_array_elements(body->'content') c) ELSE body->>'content' END, '')
      WHEN 'custom_tool_call' THEN '[' || (body->>'name') || '] ' || (body->>'input')
      WHEN 'function_call' THEN '[' || (body->>'name') || '] ' || (body->>'arguments')
      ELSE '[result] ' || CASE jsonb_typeof(body->'output') WHEN 'array' THEN (
        SELECT string_agg(coalesce(x->>'text', x::text), ' ') FROM jsonb_array_elements(body->'output') x) ELSE body->>'output' END
    END AS content
  FROM entries WHERE body ? 'type'
), shown AS (
  SELECT id, role, content FROM codex WHERE role <> 'developer' AND content NOT LIKE '<environment_context>%'
  UNION ALL
  SELECT id, coalesce(body->>'role', 'calls') AS role,
    CASE WHEN body ? 'calls' THEN (
      SELECT string_agg(format('%s %s %s', c->>'name', c->>'status', c->'input'), E'\n') FROM jsonb_array_elements(body->'calls') c)
    ELSE (
      SELECT string_agg(CASE c->>'type'
        WHEN 'text' THEN c->>'text'
        WHEN 'thinking' THEN '[thinking] ' || (c->>'thinking')
        WHEN 'tool_use' THEN '[' || (c->>'name') || '] ' || coalesce(c#>>'{input,code}', (c->'input')::text)
        WHEN 'tool_result' THEN '[result] ' || coalesce((
          SELECT string_agg(x->>'text', ' ') FROM jsonb_array_elements(CASE jsonb_typeof(c->'content') WHEN 'array' THEN c->'content' ELSE '[]' END) x), c->>'content')
        ELSE c::text END, E'\n')
      FROM jsonb_array_elements(CASE jsonb_typeof(body->'content') WHEN 'array' THEN body->'content'
                                ELSE jsonb_build_array(jsonb_build_object('type', 'text', 'text', body->>'content')) END) c)
    END AS content
  FROM entries WHERE NOT body ? 'type'
)
SELECT role, left(content, 1500) FROM shown
WHERE id >= coalesce((SELECT min(id) FROM shown WHERE role = 'user' AND content LIKE '%message_id="' || $2 || '"%'), 0)
ORDER BY id LIMIT 40"#
);

impl Db {
    /// When a session last built a prompt.
    pub async fn seen_at(&self, guild: &str, session: &str) -> Result<Option<i64>> {
        let rows =
            self.query(SqlAccess::Read, "imp.seen_at", "SELECT seen_at::text FROM sessions WHERE guild_id = $1 AND session = $2", &[guild, session]).await?;
        Ok(rows.first().and_then(|row| number(row, 0)))
    }

    /// Keeps which server and reply chain a session belongs to.
    pub async fn save_session(&self, session: &str, turn: &PendingTurn) -> Result<()> {
        const SQL: &str = "INSERT INTO sessions (guild_id, session, seen_at, channel_id, thread_id) VALUES ($1, $2, 0, $3, $4)
             ON CONFLICT (session) DO UPDATE SET channel_id = excluded.channel_id, thread_id = excluded.thread_id";
        self.execute("imp.save_session", SQL, &[&turn.guild_id, session, &turn.channel_id, &turn.thread_id]).await
    }

    pub async fn save_seen_at(&self, guild: &str, session: &str, seen_at: i64) -> Result<()> {
        self.execute(
            "imp.save_seen_at",
            "INSERT INTO sessions (guild_id, session, seen_at) VALUES ($1, $2, $3::bigint)
             ON CONFLICT (session) DO UPDATE SET seen_at = excluded.seen_at",
            &[guild, session, &seen_at.to_string()],
        )
        .await
    }

    /// Notes that a session never saw its last prompt, so the next one says it all again.
    pub async fn unsee(&self, guild: &str, session: &str) -> Result<()> {
        const SQL: &str = "UPDATE sessions SET seen_at = 0, emojis = '', roster = '' WHERE guild_id = $1 AND session = $2";
        self.execute("imp.unsee", SQL, &[guild, session]).await
    }

    pub async fn emojis_seen(&self, guild: &str, session: &str) -> Result<String> {
        let rows =
            self.query(SqlAccess::Read, "imp.emojis_seen", "SELECT emojis FROM sessions WHERE guild_id = $1 AND session = $2", &[guild, session]).await?;
        Ok(rows.first().map(|row| text(row, 0)).unwrap_or_default())
    }

    pub async fn save_emojis_seen(&self, guild: &str, session: &str, emojis: &str) -> Result<()> {
        self.execute(
            "imp.save_emojis_seen",
            "INSERT INTO sessions (guild_id, session, seen_at, emojis) VALUES ($1, $2, 0, $3) ON CONFLICT (session) DO UPDATE SET emojis = excluded.emojis",
            &[guild, session, emojis],
        )
        .await
    }

    pub async fn generations(&self) -> Result<Vec<(String, u32)>> {
        let rows = self.query(SqlAccess::Read, "imp.generations", "SELECT thread, generation::text FROM generations", &[]).await?;
        Ok(rows.iter().map(|row| (text(row, 0), text(row, 1).parse().unwrap_or(0))).collect())
    }

    pub async fn save_generation(&self, guild: &str, thread: &str, generation: u32) -> Result<()> {
        self.execute(
            "imp.save_generation",
            "INSERT INTO generations (guild_id, thread, generation) VALUES ($1, $2, $3::bigint) ON CONFLICT (thread) DO UPDATE SET generation = excluded.generation RETURNING thread",
            &[guild, thread, &generation.to_string()],
        ).await
    }

    /// The roster a session was last shown.
    pub async fn roster_seen(&self, guild: &str, session: &str) -> Result<String> {
        let rows =
            self.query(SqlAccess::Read, "imp.roster_seen", "SELECT roster FROM sessions WHERE guild_id = $1 AND session = $2", &[guild, session]).await?;
        Ok(rows.first().map(|row| text(row, 0)).unwrap_or_default())
    }

    pub async fn save_roster_seen(&self, guild: &str, session: &str, roster: &str) -> Result<()> {
        self.execute(
            "imp.save_roster_seen",
            "INSERT INTO sessions (guild_id, session, seen_at, roster) VALUES ($1, $2, 0, $3) ON CONFLICT (session) DO UPDATE SET roster = excluded.roster",
            &[guild, session, roster],
        )
        .await
    }

    /// Keeps a turn as pending; false when it was already started.
    pub async fn start_turn(&self, turn: &PendingTurn, now: i64) -> Result<bool> {
        let images = serde_json::to_string(&turn.images).unwrap_or_else(|_| "[]".to_owned());
        self.changed(
            "imp.start_turn",
            "INSERT INTO turns (request_id, channel_id, status, prompt, images, created_at, thread_id, guild_id)
             VALUES ($1, $2, 'pending', $3, $4::jsonb, $5::bigint, $6, $7) ON CONFLICT (request_id) DO NOTHING RETURNING request_id",
            &[&turn.request_id, &turn.channel_id, &turn.prompt, &images, &now.to_string(), &turn.thread_id, &turn.guild_id],
        )
        .await
    }

    pub async fn finish_turn(&self, turn: &PendingTurn, status: TurnStatus, now: i64) -> Result<()> {
        self.execute(
            "imp.finish_turn",
            "INSERT INTO turns (request_id, channel_id, thread_id, status, created_at, guild_id) VALUES ($1, $2, $3, $4, $5::bigint, $6)
             ON CONFLICT (request_id) DO UPDATE SET status = excluded.status, prompt = NULL, images = NULL",
            &[&turn.request_id, &turn.channel_id, &turn.thread_id, status.as_str(), &now.to_string(), &turn.guild_id],
        )
        .await
    }

    /// Finishes a turn whose reply Discord refused, adding why to any error it already has.
    pub async fn undelivered_turn(&self, turn: &PendingTurn, error: &str, now: i64) -> Result<()> {
        let error = cut(error);
        self.execute(
            "imp.undelivered_turn",
            "INSERT INTO turns (request_id, channel_id, thread_id, status, error, created_at, guild_id) VALUES ($1, $2, $3, $4, $5, $6::bigint, $7)
             ON CONFLICT (request_id) DO UPDATE SET status = excluded.status, error = concat_ws('; then ', turns.error, excluded.error), prompt = NULL, images = NULL",
            &[&turn.request_id, &turn.channel_id, &turn.thread_id, TurnStatus::Undelivered.as_str(), &error, &now.to_string(), &turn.guild_id],
        ).await
    }

    /// Keeps the tools a turn called beside it, those of an attempt that failed included.
    pub async fn note_tools(&self, guild: &str, request_id: &str, tools: &str) -> Result<()> {
        const SQL: &str = "UPDATE turns SET tools = concat_ws(',', tools, $3) WHERE guild_id = $1 AND request_id = $2";
        self.execute("imp.note_tools", SQL, &[guild, request_id, tools]).await
    }

    /// Keeps why a turn failed beside it, so it outlives the pod's logs.
    pub async fn fail_turn(&self, guild: &str, request_id: &str, error: &str) -> Result<()> {
        let error = cut(error);
        const SQL: &str = "UPDATE turns SET error = $3 WHERE guild_id = $1 AND request_id = $2";
        self.execute("imp.fail_turn", SQL, &[guild, request_id, &error]).await
    }

    /// Keeps one log line; a line over ROW_CHARS is kept as its start, in a JSON string.
    pub async fn save_event(&self, at: i64, event: &str, line: &str) -> Result<()> {
        let line = if line.chars().count() > ROW_CHARS { Value::String(cut(line)).to_string() } else { line.to_owned() };
        self.execute("imp.save_event", "INSERT INTO events (at, event, line) VALUES ($1::bigint, $2, $3::jsonb)", &[&at.to_string(), event, &line]).await
    }

    /// What imp did for one request in a server, for imp_debug: its turn, the replies it posted, the
    /// session transcript from that request's prompt on, and the log lines that name it.
    pub async fn trace(&self, guild: &str, channel: &str, thread: &str, request: &str) -> Result<Value> {
        let turn = self
            .query(
                SqlAccess::Read,
                "imp.trace_turn",
                "SELECT status, coalesce(error, ''), created_at::text, thread_id FROM turns
                 WHERE guild_id = $2 AND (request_id IN ($1, 'a' || $1) OR request_id LIKE $1 || '~%') ORDER BY turns.created_at DESC",
                &[request, guild],
            )
            .await?;
        let replies = self
            .query(
                SqlAccess::Read,
                "imp.trace_replies",
                "SELECT id, created_at::text, left(content, 300), jsonb_array_length(attachments)::text FROM messages
                 WHERE guild_id = $2 AND reply_to = $1 AND bot ORDER BY messages.created_at",
                &[request, guild],
            )
            .await?;
        let session = self.query(SqlAccess::Read, "imp.trace_session", TRACE_SESSION, &[guild, channel, thread]).await?;
        let session = session.first().map(|row| text(row, 0)).unwrap_or_default();
        let transcript =
            if session.is_empty() { Vec::new() } else { self.query(SqlAccess::Read, "imp.trace_transcript", TRACE_TRANSCRIPT, &[&session, request]).await? };
        let events = self
            .query(
                SqlAccess::Read,
                "imp.trace_events",
                // Not who used the Apps menu on it, which only they see.
                "SELECT at::text, event, left(line::text, 600) FROM events
                 WHERE strpos(line::text, $1) > 0 AND event NOT IN ('action.used', 'action.filled') ORDER BY events.at DESC LIMIT 30",
                &[request],
            )
            .await?;
        let time = |row: &SqlRow, index| number(row, index).map(crate::text::timestamp);
        Ok(serde_json::json!({
            "turn": turn.first().map(|row| serde_json::json!({
                "status": text(row, 0), "error": Some(text(row, 1)).filter(|error| !error.is_empty()), "at": time(row, 2), "thread": text(row, 3),
            })),
            "replies": replies.iter().map(|row| serde_json::json!({ "message_id": text(row, 0), "at": time(row, 1), "text": text(row, 2), "files": number(row, 3) })).collect::<Vec<_>>(),
            "session": Some(session).filter(|session| !session.is_empty()),
            "transcript": transcript.iter().map(|row| serde_json::json!({ "role": text(row, 0), "content": text(row, 1) })).collect::<Vec<_>>(),
            "log": events.iter().rev().map(|row| serde_json::json!({ "at": time(row, 0), "event": text(row, 1), "line": text(row, 2) })).collect::<Vec<_>>(),
        }))
    }

    pub async fn turn_thread(&self, guild: &str, request_id: &str) -> Result<Option<String>> {
        let rows =
            self.query(SqlAccess::Read, "imp.turn_thread", "SELECT thread_id FROM turns WHERE guild_id = $1 AND request_id = $2", &[guild, request_id]).await?;
        Ok(rows.first().and_then(|row| value(row, 0)))
    }

    pub async fn turn_status(&self, guild: &str, request_id: &str) -> Result<Option<TurnStatus>> {
        let rows =
            self.query(SqlAccess::Read, "imp.turn_status", "SELECT status FROM turns WHERE guild_id = $1 AND request_id = $2", &[guild, request_id]).await?;
        Ok(rows.first().and_then(|row| value(row, 0)).as_deref().and_then(TurnStatus::parse))
    }

    pub async fn pending_turns(&self, guild: &str) -> Result<Vec<PendingTurn>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.pending_turns",
                "SELECT request_id, channel_id, prompt, images::text, thread_id FROM turns WHERE guild_id = $1 AND status = 'pending' ORDER BY created_at",
                &[guild],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|row| PendingTurn {
                channel_id: text(row, 1),
                guild_id: guild.to_owned(),
                images: value(row, 3).and_then(|images| serde_json::from_str(&images).ok()).unwrap_or_default(),
                prompt: text(row, 2),
                request_id: text(row, 0),
                thread_id: text(row, 4),
            })
            .collect())
    }
}
