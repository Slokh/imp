use std::{collections::HashMap, sync::Arc};

use nanocode::durability::{Sql, SqlAccess, SqlRow, SqlStatement};
use nanocode_store_sql::{PgConnection, PgOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    discord::cache::Readable,
    llm::Usage,
    memory::{Boundary, Kind, Member, Memory},
    spend::{Call, DAY, Spend},
    watch::Watch,
};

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

pub type Result<T> = std::result::Result<T, String>;

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS messages (
       id TEXT PRIMARY KEY,
       guild_id TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       author_id TEXT NOT NULL,
       author_name TEXT NOT NULL,
       bot BOOLEAN NOT NULL,
       content TEXT NOT NULL,
       attachments JSONB NOT NULL,
       reply_to TEXT,
       created_at BIGINT NOT NULL,
       search TSVECTOR GENERATED ALWAYS AS (to_tsvector('english', author_name || ' ' || content)) STORED
     )",
    "CREATE INDEX IF NOT EXISTS messages_channel ON messages (channel_id, created_at)",
    // The newest messages of a server or a person, from some channels: with the channel in the index, those elsewhere are skipped without being read.
    "CREATE INDEX IF NOT EXISTS messages_newest ON messages (guild_id, created_at, channel_id)",
    "CREATE INDEX IF NOT EXISTS messages_newest_by ON messages (author_id, created_at, channel_id)",
    "CREATE INDEX IF NOT EXISTS messages_search ON messages USING GIN (search)",
    "CREATE TABLE IF NOT EXISTS sessions (
       session TEXT PRIMARY KEY,
       guild_id TEXT NOT NULL,
       seen_at BIGINT NOT NULL,
       emojis TEXT NOT NULL DEFAULT '',
       -- The roster the session was last shown.
       roster TEXT NOT NULL DEFAULT '',
       -- The reply chain it holds.
       channel_id TEXT,
       thread_id TEXT
     )",
    "ALTER TABLE sessions ADD COLUMN IF NOT EXISTS channel_id TEXT, ADD COLUMN IF NOT EXISTS thread_id TEXT",
    "CREATE TABLE IF NOT EXISTS turns (
       request_id TEXT PRIMARY KEY,
       guild_id TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       status TEXT NOT NULL,
       prompt TEXT,
       images JSONB,
       created_at BIGINT NOT NULL,
       thread_id TEXT NOT NULL,
       error TEXT,
       -- The tools it called.
       tools TEXT
     )",
    "CREATE TABLE IF NOT EXISTS channels (id TEXT PRIMARY KEY, guild_id TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, parent_id TEXT)",
    // Everything a channel had before this time (ms), back to its start, is archived (archive.rs).
    "ALTER TABLE channels ADD COLUMN IF NOT EXISTS archived_to BIGINT",
    "DO $$ BEGIN CREATE ROLE imp_reader NOLOGIN NOBYPASSRLS; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$",
    "GRANT imp_reader TO CURRENT_USER",
    "CREATE SCHEMA IF NOT EXISTS discord",
    "GRANT USAGE ON SCHEMA discord TO imp_reader",
    "CREATE OR REPLACE VIEW discord.messages WITH (security_barrier) AS
       SELECT id AS message_id, channel_id, author_id, author_name, bot, content, attachments, reply_to,
              to_timestamp(created_at / 1000.0) AS sent_at, search
       FROM messages
       WHERE guild_id = current_setting('imp.guild', true) AND channel_id IN (SELECT unnest(string_to_array(current_setting('imp.channels', true), ',')))",
    "CREATE OR REPLACE VIEW discord.channels WITH (security_barrier) AS
       SELECT id AS channel_id, name, kind, parent_id
       FROM channels
       WHERE guild_id = current_setting('imp.guild', true) AND id IN (SELECT unnest(string_to_array(current_setting('imp.channels', true), ',')))",
    "GRANT SELECT ON discord.messages, discord.channels TO imp_reader",
    // The whole bot's settings, then the servers it knows.
    "CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS servers (guild_id TEXT PRIMARY KEY)",
    // A server from before approval was needed keeps going; a new one waits for it (servers.rs).
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS approved BOOLEAN NOT NULL DEFAULT true",
    "ALTER TABLE servers ALTER COLUMN approved SET DEFAULT false",
    // Approved once, and turned off by the maintainer until they approve it again.
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS suspended BOOLEAN NOT NULL DEFAULT false",
    // When imp was removed from it, until its data is deleted or imp is back.
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS removed_at BIGINT",
    // The role whose members are imp's admins there, besides whoever runs the server (App::admin).
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS admin_role TEXT NOT NULL DEFAULT ''",
    // What imp may spend there in a day (UTC), in USD, and in every server together (Db::left_today).
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS day_usd DOUBLE PRECISION NOT NULL DEFAULT 10",
    "INSERT INTO settings (key, value) VALUES ('day_usd', '50') ON CONFLICT DO NOTHING",
    // discord.messages exposes sent_at as this expression, so discord_sql's time filters need indexes on it.
    "CREATE INDEX IF NOT EXISTS messages_author_sent ON messages (author_id, (to_timestamp(created_at / 1000.0)))",
    "CREATE INDEX IF NOT EXISTS messages_sent ON messages ((to_timestamp(created_at / 1000.0)))",
    // imp's log lines that outlive the pod (all but the routine ones); each start drops those over 30 days old.
    "CREATE TABLE IF NOT EXISTS events (id BIGSERIAL PRIMARY KEY, at BIGINT NOT NULL, event TEXT NOT NULL, line JSONB NOT NULL)",
    "CREATE INDEX IF NOT EXISTS events_at ON events (at)",
    "DELETE FROM events WHERE at < (extract(epoch FROM now() - interval '30 days') * 1000)::bigint",
    // Regex search for discord_sql. The discord views are security barriers, so a regex on their rows can't use an index;
    // matching() applies the regex and the channel filter to the table itself, where the trigram index serves it.
    "CREATE EXTENSION IF NOT EXISTS pg_trgm WITH SCHEMA public",
    "CREATE INDEX IF NOT EXISTS messages_trgm ON messages USING GIN (content public.gin_trgm_ops)",
    "CREATE OR REPLACE FUNCTION discord.matching(pattern TEXT) RETURNS SETOF discord.messages
       LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path FROM CURRENT AS $$
       BEGIN
         RETURN QUERY EXECUTE
           'SELECT id, channel_id, author_id, author_name, bot, content, attachments, reply_to, to_timestamp(created_at / 1000.0), search
            FROM messages
            WHERE content ~* $1 AND guild_id = current_setting(''imp.guild'', true)
              AND channel_id IN (SELECT unnest(string_to_array(current_setting(''imp.channels'', true), '','')))'
           USING pattern;
       END $$",
    // Each person's IANA time zone in a server: set when they say it (source set), or guessed from when they post (source guess).
    "CREATE TABLE IF NOT EXISTS zones (guild_id TEXT NOT NULL, user_id TEXT NOT NULL, zone TEXT NOT NULL, source TEXT NOT NULL, updated_at BIGINT NOT NULL, PRIMARY KEY (guild_id, user_id))",
    // Turns imp runs later on its own: reminders and recurring posts. A one-off row goes when it runs; a recurring one moves to its next time.
    "CREATE TABLE IF NOT EXISTS schedules (
       id BIGSERIAL PRIMARY KEY,
       guild_id TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       author_id TEXT NOT NULL,
       author_name TEXT NOT NULL,
       due_at BIGINT NOT NULL,
       every_ms BIGINT,
       prompt TEXT NOT NULL,
       created_at BIGINT NOT NULL,
       -- A watch checks a URL each run without the model and runs a turn only when its condition holds (watch.rs).
       watch TEXT,
       last_value TEXT,
       expires_at BIGINT,
       -- Who else the post may ping, as space-separated user ids.
       pings TEXT NOT NULL DEFAULT '',
       -- Set by a scheduled turn (such as a reminder before a poll's winning slot); it can't set another.
       follow_up BOOLEAN NOT NULL DEFAULT false,
       -- Sends its prompt as written, with no model turn (a plain reminder costs nothing).
       post BOOLEAN NOT NULL DEFAULT false,
       -- A message trigger (JSON OnMessage) fires on matching messages instead of at a time; due_at is when it expires.
       on_message TEXT,
       -- Failures in a row (a scheduled turn or a watch check); at 3 the schedule ends and its author is told.
       failures INT NOT NULL DEFAULT 0
     )",
    "CREATE INDEX IF NOT EXISTS schedules_due ON schedules (due_at)",
    // What people report as broken or want changed in imp, for its maintainer (scripts/debug.sh feedback).
    "CREATE TABLE IF NOT EXISTS feedback (
       id BIGSERIAL PRIMARY KEY,
       guild_id TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       author_id TEXT NOT NULL,
       request_id TEXT NOT NULL,
       text TEXT NOT NULL,
       created_at BIGINT NOT NULL,
       -- How it was dealt with (a PR, or why nothing changed); open while null.
       resolved TEXT,
       resolved_at BIGINT,
       related_to BIGINT REFERENCES feedback(id) ON DELETE SET NULL
     )",
    "CREATE UNIQUE INDEX IF NOT EXISTS feedback_related_request ON feedback (related_to, request_id) WHERE related_to IS NOT NULL",
    "CREATE TABLE IF NOT EXISTS feedback_followups (
        feedback_id BIGINT NOT NULL REFERENCES feedback(id) ON DELETE CASCADE,
        author_id TEXT NOT NULL,
        request_id TEXT NOT NULL,
        text TEXT NOT NULL,
        created_at BIGINT NOT NULL,
        PRIMARY KEY (feedback_id, request_id)
    )",
    "CREATE OR REPLACE VIEW feedback_activity AS
        SELECT f.id, f.channel_id, f.author_id, f.request_id, f.text, f.created_at, f.resolved, f.resolved_at, f.related_to,
               greatest(f.created_at, f.resolved_at, n.last_at) AS updated_at, n.followups, f.guild_id
        FROM feedback f
        LEFT JOIN LATERAL (
            SELECT max(created_at) AS last_at,
                   jsonb_agg(jsonb_build_object('at', to_timestamp(created_at / 1000.0),
                             'author_id', author_id, 'request_id', request_id, 'text', text)
                             ORDER BY created_at, request_id) AS followups
            FROM feedback_followups WHERE feedback_id = f.id
        ) n ON true",
    // A reply chain's session generation: bumped when its session can't go on (a model refusal
    // or a session that won't resume), so the chain's next turn starts a fresh session.
    "CREATE TABLE IF NOT EXISTS generations (thread TEXT PRIMARY KEY, guild_id TEXT NOT NULL, generation BIGINT NOT NULL)",
    // Every paid call (spend.rs): each total of what imp spends is a sum over these rows.
    "CREATE TABLE IF NOT EXISTS spend (
       call TEXT PRIMARY KEY,
       at BIGINT NOT NULL,
       -- Null once the server's data is deleted.
       guild_id TEXT,
       channel_id TEXT,
       thread_id TEXT,
       request_id TEXT,
       kind TEXT NOT NULL,
       provider TEXT NOT NULL,
       -- The model's OpenRouter id, or the endpoints a Mercator run called.
       model TEXT,
       -- input counts cached tokens, and output reasoning.
       input BIGINT,
       cache_read BIGINT,
       cache_write BIGINT,
       output BIGINT,
       -- Null when what it cost isn't known.
       usd DOUBLE PRECISION,
       -- charged (the provider said), list (tokens at list price), or quote (Mercator's).
       basis TEXT
     )",
    "CREATE INDEX IF NOT EXISTS spend_guild ON spend (guild_id, at)",
    "CREATE INDEX IF NOT EXISTS spend_at ON spend (at)",
    "CREATE INDEX IF NOT EXISTS spend_request ON spend (request_id)",
    // The server store: JSON values imp keeps under keys it names (bets, leaderboards, queues). Like a memory,
    // a key is readable from the channels that can read the one it was made in.
    "CREATE TABLE IF NOT EXISTS store (
       guild_id TEXT NOT NULL,
       key TEXT NOT NULL,
       value TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       updated_at BIGINT NOT NULL,
       updated_by TEXT NOT NULL,
       PRIMARY KEY (guild_id, key)
     )",
    // Server memory (memory.rs): what people asked imp to remember, seen from channels that can read the one it was
    // made in. aliases is a JSON array; about holds user ids separated by spaces.
    "CREATE TABLE IF NOT EXISTS memories (
       id BIGSERIAL PRIMARY KEY,
       guild_id TEXT NOT NULL,
       channel_id TEXT NOT NULL,
       text TEXT NOT NULL,
       aliases TEXT NOT NULL DEFAULT '[]',
       about TEXT NOT NULL DEFAULT '',
       join_only BOOLEAN NOT NULL DEFAULT false,
       sensitive BOOLEAN NOT NULL DEFAULT false,
       created_by TEXT NOT NULL,
       created_at BIGINT NOT NULL
     )",
    // The nicknames each person gave themselves (a JSON array), for the roster.
    "CREATE TABLE IF NOT EXISTS nicknames (guild_id TEXT NOT NULL, user_id TEXT NOT NULL, nicknames TEXT NOT NULL, updated_at BIGINT NOT NULL, PRIMARY KEY (guild_id, user_id))",
    // Boundaries people set about themselves: lasting (until null) or a hold until a time; each start drops ended holds.
    "CREATE TABLE IF NOT EXISTS boundaries (
       guild_id TEXT NOT NULL,
       user_id TEXT NOT NULL,
       kind TEXT NOT NULL,
       until BIGINT,
       created_by TEXT NOT NULL,
       created_at BIGINT NOT NULL,
       PRIMARY KEY (guild_id, user_id, kind)
     )",
    "DELETE FROM boundaries WHERE until < (extract(epoch FROM now()) * 1000)::bigint",
    // Reports made in private before they kept the whole id of their turn.
    "UPDATE feedback f SET request_id = t.request_id FROM turns t WHERE f.request_id NOT LIKE '%~%' AND t.guild_id = f.guild_id
       AND t.request_id LIKE f.request_id || '~p%' AND split_part(t.request_id, '_', 2) = f.author_id",
    // imp's own polls and events, until one closes or starts (awaited.rs).
    "CREATE TABLE IF NOT EXISTS awaited (id TEXT PRIMARY KEY, poll BOOLEAN NOT NULL, guild_id TEXT NOT NULL, channel_id TEXT NOT NULL, author_id TEXT NOT NULL, due_at BIGINT NOT NULL, plan BOOLEAN NOT NULL)",
];

/// A poll or event of imp's that it comes back to when it closes or starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Awaited {
    /// The poll's message, or the event.
    pub id: String,
    pub poll: bool,
    pub guild_id: String,
    /// Where to say it.
    pub channel_id: String,
    /// Who asked for it.
    pub author_id: String,
    pub due_at: i64,
    /// A poll about something people will do together, so its winner can become an event.
    pub plan: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub author_id: String,
    pub author_name: String,
    pub due_at: i64,
    pub every_ms: Option<i64>,
    pub prompt: String,
    pub watch: Option<Watch>,
    pub last_value: Option<String>,
    pub expires_at: Option<i64>,
    pub pings: Vec<String>,
    pub follow_up: bool,
    pub post: bool,
    pub on_message: Option<OnMessage>,
}

/// What a message trigger waits for: a message in a channel, from someone, containing some text, or sharing a kind of file or a link to a site.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct OnMessage {
    pub channel_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains: Option<String>,
    /// File name endings, lowercase and without the dot: one of the message's files has one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Sites, such as printables.com: the message links to one. With files too, either will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<String>,
    /// Reactions to add to each matching message, with no turn: votes on what people post.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub react: Vec<String>,
}

impl OnMessage {
    pub fn narrow(&self) -> bool {
        self.from.is_some() || self.contains.is_some() || self.shares()
    }

    fn shares(&self) -> bool {
        !self.files.is_empty() || !self.links.is_empty()
    }

    pub fn matches(&self, message: &Message) -> bool {
        message.channel_id == self.channel_id
            && self.from.as_ref().is_none_or(|from| *from == message.author_id)
            && self.contains.as_ref().is_none_or(|text| message.content.to_lowercase().contains(&text.to_lowercase()))
            && (!self.shares() || self.has_file(message) || self.has_link(message))
    }

    /// Whether a message could still ask for an entry in words: all that keeps it from matching is having no such file or link.
    pub fn in_words(&self, message: &Message) -> bool {
        self.shares() && !self.matches(message) && OnMessage { files: Vec::new(), links: Vec::new(), ..self.clone() }.matches(message)
    }

    fn has_file(&self, message: &Message) -> bool {
        message.attachments.iter().any(|file| {
            let name = file.name.to_lowercase();
            self.files.iter().any(|ending| name.strip_suffix(ending.as_str()).is_some_and(|stem| stem.ends_with('.')))
        })
    }

    fn has_link(&self, message: &Message) -> bool {
        let words = message.content.split(|c: char| c.is_whitespace() || "<>()[]\"".contains(c));
        words
            .filter_map(crate::web::page_url)
            .any(|(_, host)| self.links.iter().any(|site| host.strip_suffix(site.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))))
    }
}

pub struct NewSchedule<'a> {
    pub guild: &'a str,
    pub channel: &'a str,
    pub author_id: &'a str,
    pub author_name: &'a str,
    pub due_at: i64,
    pub every_ms: Option<i64>,
    pub prompt: &'a str,
    pub watch: Option<&'a Watch>,
    pub expires_at: Option<i64>,
    pub pings: &'a str,
    pub follow_up: bool,
    pub post: bool,
    pub on_message: Option<&'a OnMessage>,
}

/// A memory to keep (see memory::Memory).
pub struct NewMemory<'a> {
    pub text: &'a str,
    pub aliases: &'a [String],
    pub about: &'a [String],
    pub join_only: bool,
    pub sensitive: bool,
    pub created_by: &'a str,
}

/// The server store's limits: a key's length and a value's size (as JSON).
pub const STORE_KEY_CHARS: usize = 100;
pub const STORE_VALUE_BYTES: usize = 8 << 10;
/// Keys one list returns.
const STORE_LISTED: usize = 200;

/// A kept value and who set it when.
#[derive(Debug, PartialEq)]
pub struct Stored {
    pub key: String,
    pub value: String,
    pub updated_at: i64,
    pub updated_by: String,
}

/// Checks a store key and value against the limits; the value as the JSON text to keep.
pub fn store_entry(key: &str, value: &Value) -> Result<String> {
    let chars = key.chars().count();
    if chars == 0 || chars > STORE_KEY_CHARS || key.chars().any(char::is_control) {
        return Err(format!("key must be 1 to {STORE_KEY_CHARS} characters, without line breaks"));
    }
    let text = value.to_string();
    if text.len() > STORE_VALUE_BYTES {
        return Err(format!("value is {} bytes as JSON; at most {STORE_VALUE_BYTES} fit, so split it over several keys", text.len()));
    }
    Ok(text)
}

pub const READ_ROWS: usize = 200;
/// Longest row text read back, so one huge value can't fill imp's memory.
pub const ROW_CHARS: usize = 8_000;

const SAVE: &str = "INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, reply_to, created_at)
     VALUES ($1, $2, $3, $4, $5, $6::boolean, $7, $8::jsonb, NULLIF($9, ''), $10::bigint)
     ON CONFLICT (id) DO UPDATE SET content = excluded.content, attachments = excluded.attachments, author_name = excluded.author_name,
       reply_to = coalesce(messages.reply_to, excluded.reply_to)
     RETURNING (xmax = 0)::text";

/// Everything kept for server $1. A session's states and owners are named after it, some with a suffix (":cells"), and
/// a workspace is /imp/<channel>/<thread>.
const DELETE_SERVER: &[&str] = &[
    // First, so that imp being added back meanwhile waits for this to finish and then counts as a new server.
    "DELETE FROM servers WHERE guild_id = $1",
    // nanocode adds ":cells" and the like to a session's name. Splitting it off keeps this quick with thousands of sessions.
    "UPDATE nanocode.records SET holder = NULL WHERE holder IN
       (SELECT o.id FROM nanocode.owners o JOIN sessions s ON s.session = split_part(o.id, ':', 1) WHERE s.guild_id = $1)",
    "DELETE FROM nanocode.state_records WHERE state_id IN
       (SELECT o.id FROM nanocode.states o JOIN sessions s ON s.session = split_part(o.id, ':', 1) WHERE s.guild_id = $1)",
    "DELETE FROM nanocode.states o USING sessions s WHERE s.guild_id = $1 AND s.session = split_part(o.id, ':', 1)",
    "DELETE FROM nanocode.owners o USING sessions s WHERE s.guild_id = $1 AND s.session = split_part(o.id, ':', 1)",
    "DELETE FROM workspaces.nanocode_workspace_refs WHERE split_part(workspace, '/', 3) IN
       (SELECT id FROM channels WHERE guild_id = $1 UNION SELECT channel_id FROM turns WHERE guild_id = $1)",
    "DELETE FROM workspaces.nanocode_workspace_entries WHERE split_part(workspace, '/', 3) IN
       (SELECT id FROM channels WHERE guild_id = $1 UNION SELECT channel_id FROM turns WHERE guild_id = $1)",
    "DELETE FROM workspaces.nanocode_workspace_heads WHERE split_part(workspace, '/', 3) IN
       (SELECT id FROM channels WHERE guild_id = $1 UNION SELECT channel_id FROM turns WHERE guild_id = $1)",
    // Log lines name their server, or something in it. One that names neither can't be told apart, and goes at 30 days.
    "DELETE FROM events WHERE id IN (
       SELECT id FROM events WHERE line->>'guild' = $1
       UNION ALL SELECT e.id FROM events e JOIN channels c ON c.id = e.line->>'channel' WHERE c.guild_id = $1
       UNION ALL SELECT e.id FROM events e JOIN turns t ON t.request_id = e.line->>'request' WHERE t.guild_id = $1
       UNION ALL SELECT e.id FROM events e JOIN messages m ON m.id = e.line->>'message' WHERE m.guild_id = $1
       UNION ALL SELECT e.id FROM events e JOIN schedules p ON p.id::text = e.line->>'schedule' WHERE p.guild_id = $1)",
    "DELETE FROM messages WHERE guild_id = $1",
    "DELETE FROM sessions WHERE guild_id = $1",
    "DELETE FROM turns WHERE guild_id = $1",
    "DELETE FROM channels WHERE guild_id = $1",
    "DELETE FROM zones WHERE guild_id = $1",
    "DELETE FROM schedules WHERE guild_id = $1",
    "DELETE FROM feedback WHERE guild_id = $1",
    "DELETE FROM generations WHERE guild_id = $1",
    // What the server cost stays in the total: only the day, what it was for, who was paid and the dollars.
    "UPDATE spend SET call = gen_random_uuid()::text, at = at - at % 86400000, guild_id = NULL, channel_id = NULL, thread_id = NULL,
       request_id = NULL, model = NULL, input = NULL, cache_read = NULL, cache_write = NULL, output = NULL WHERE guild_id = $1",
    "DELETE FROM store WHERE guild_id = $1",
    "DELETE FROM memories WHERE guild_id = $1",
    "DELETE FROM nicknames WHERE guild_id = $1",
    "DELETE FROM boundaries WHERE guild_id = $1",
    "DELETE FROM awaited WHERE guild_id = $1",
    "DELETE FROM imprints WHERE guild = $1",
    "DELETE FROM imprint_servers WHERE guild = $1",
];

/// Marks what nothing uses any more with the time, as nanocode does, for SWEEP.
const ORPHAN: &[&str] = &[
    "UPDATE nanocode.records r SET orphaned = (extract(epoch FROM clock_timestamp()) * 1000)::bigint
     WHERE holder IS NULL AND orphaned IS NULL AND NOT EXISTS (SELECT 1 FROM nanocode.state_records s WHERE s.record = r.id)",
    "UPDATE workspaces.nanocode_workspace_blobs b SET orphaned = (extract(epoch FROM clock_timestamp()) * 1000)::bigint
     WHERE orphaned IS NULL AND NOT EXISTS (SELECT 1 FROM workspaces.nanocode_workspace_refs f WHERE f.digest = b.digest)",
];

const SWEEP: &[&str] = &[
    "DELETE FROM nanocode.records r WHERE holder IS NULL AND orphaned < (extract(epoch FROM now() - interval '1 day') * 1000)::bigint
       AND NOT EXISTS (SELECT 1 FROM nanocode.state_records s WHERE s.record = r.id)",
    "DELETE FROM workspaces.nanocode_workspace_blobs b WHERE orphaned < (extract(epoch FROM now() - interval '1 day') * 1000)::bigint
       AND NOT EXISTS (SELECT 1 FROM workspaces.nanocode_workspace_refs f WHERE f.digest = b.digest)",
];

macro_rules! select {
    ($rest:literal) => {
        concat!("SELECT id, guild_id, channel_id, author_id, author_name, bot::text, content, attachments::text, reply_to, created_at::text ", $rest)
    };
}

/// The columns to_schedule reads.
macro_rules! select_schedule {
    ($rest:literal) => {
        concat!("SELECT id::text, channel_id, author_id, author_name, due_at::text, every_ms::text, prompt, watch, last_value, expires_at::text, pings, follow_up::text, post::text, on_message, guild_id FROM schedules ", $rest)
    };
}

/// The columns to_memory reads.
macro_rules! select_memory {
    ($rest:literal) => {
        concat!("SELECT id::text, text, aliases, about, join_only::text, sensitive::text, channel_id, created_by, created_at::text FROM memories ", $rest)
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

#[derive(Clone)]
pub struct Db {
    options: PgOptions,
    sql: Arc<dyn Sql>,
}

pub struct ReadRows {
    pub rows: Vec<Value>,
    pub truncated: bool,
}

impl Db {
    pub async fn open(sql: Arc<dyn Sql>, options: PgOptions) -> Result<Self> {
        let statements: Vec<SqlStatement<'_>> = SCHEMA.iter().chain(crate::imprints::db::SCHEMA).map(|sql| SqlStatement { params: Vec::new(), sql }).collect();
        sql.run(SqlAccess::Schema, "imp.migrate", &statements).await.map_err(|error| error.to_string())?;
        Ok(Self { options, sql })
    }

    /// Runs a model's query as imp_reader over the channels it may read.
    pub async fn read_only(&self, channels: &Readable, query: &str) -> Result<ReadRows> {
        let query = crate::sql_guard::check(query)?;
        let digits = |id: &&str| id.bytes().all(|byte| byte.is_ascii_digit());
        let guild = Some(channels.guild()).filter(|id| id.bytes().all(|byte| byte.is_ascii_alphanumeric())).unwrap_or_default();
        let channels: Vec<&str> = channels.ids().iter().map(String::as_str).filter(digits).collect();
        let batch = format!(
            "BEGIN READ ONLY; \
             SET LOCAL statement_timeout = '5s'; \
             SELECT set_config('imp.guild', '{guild}', true), set_config('imp.channels', '{}', true); \
             SET LOCAL ROLE imp_reader; \
             SET LOCAL search_path = discord, pg_catalog; \
             SELECT current_user::text; \
             SELECT left(row_to_json(read)::text, {ROW_CHARS}) FROM (\n{query}\n) read LIMIT {}; \
             ROLLBACK",
            channels.join(","),
            READ_ROWS + 1,
        );
        let mut connection = PgConnection::connect(&self.options).await.map_err(|error| error.to_string())?;
        let results = connection.simple(&batch).await.map_err(|error| error.to_string());
        let _ = connection.close().await;
        let results = results?;

        let role = results.iter().position(|rows| rows.len() == 1 && rows[0].first().cloned().flatten().as_deref() == Some("imp_reader"));
        let Some(role) = role else { return Err("the reader role was not in effect, so nothing was returned".into()) };
        let mut rows: Vec<Value> = results
            .get(role + 1)
            .into_iter()
            .flatten()
            .filter_map(|row| row.first().cloned().flatten())
            .map(|text| serde_json::from_str(&text).unwrap_or(Value::String(text)))
            .collect();
        let truncated = rows.len() > READ_ROWS;
        rows.truncate(READ_ROWS);
        Ok(ReadRows { rows, truncated })
    }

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

    pub(crate) async fn query(&self, access: SqlAccess, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<Vec<SqlRow>> {
        let statement = [SqlStatement { params: params.to_vec(), sql }];
        let mut results = self.sql.run(access, operation, &statement).await.map_err(|error| error.to_string())?;
        Ok(results.pop().unwrap_or_default())
    }

    async fn execute(&self, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<()> {
        self.query(SqlAccess::Write, operation, sql, params).await.map(drop)
    }

    /// Runs a statement that returns the rows it changed; false when there were none.
    async fn changed(&self, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<bool> {
        self.query(SqlAccess::Write, operation, sql, params).await.map(|rows| !rows.is_empty())
    }

    pub(crate) async fn transaction(&self, operation: &'static str, statements: &[SqlStatement<'_>]) -> Result<Vec<Vec<SqlRow>>> {
        self.sql.transaction(operation, statements).await.map_err(|error| error.to_string())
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

    /// Fails when the database can't answer.
    pub async fn ping(&self) -> Result<()> {
        self.query(SqlAccess::Read, "imp.ping", "SELECT 1::text", &[]).await.map(drop)
    }

    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        let rows = self.query(SqlAccess::Read, "imp.setting", "SELECT value FROM settings WHERE key = $1", &[key]).await?;
        Ok(rows.first().map(|row| text(row, 0)))
    }

    pub async fn save_setting(&self, key: &str, value: &str) -> Result<()> {
        self.execute(
            "imp.save_setting",
            "INSERT INTO settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            &[key, value],
        )
        .await
    }

    /// Every server imp knows.
    pub async fn servers(&self) -> Result<Vec<String>> {
        let rows = self.query(SqlAccess::Read, "imp.servers", "SELECT guild_id FROM servers", &[]).await?;
        Ok(rows.iter().map(|row| text(row, 0)).collect())
    }

    /// The role whose members are imp's admins in a server; empty when it has none.
    pub async fn admin_role(&self, guild: &str) -> Result<String> {
        let rows = self.query(SqlAccess::Read, "imp.admin_role", "SELECT admin_role FROM servers WHERE guild_id = $1", &[guild]).await?;
        Ok(rows.first().map(|row| text(row, 0)).unwrap_or_default())
    }

    pub async fn save_admin_role(&self, guild: &str, role: &str) -> Result<()> {
        self.execute("imp.save_admin_role", "UPDATE servers SET admin_role = $2 WHERE guild_id = $1", &[guild, role]).await
    }

    /// Notes that imp is in a server, and gives whether it is approved. None when imp doesn't know it.
    pub async fn server_joined(&self, guild: &str) -> Result<Option<bool>> {
        let sql = "UPDATE servers SET removed_at = NULL WHERE guild_id = $1 RETURNING approved::text";
        let rows = self.query(SqlAccess::Write, "imp.server_joined", sql, &[guild]).await?;
        Ok(rows.first().map(|row| text(row, 0) == "true"))
    }

    /// Keeps a server its maintainer was asked about.
    pub async fn add_server(&self, guild: &str) -> Result<()> {
        self.execute("imp.add_server", "INSERT INTO servers (guild_id) VALUES ($1) ON CONFLICT DO NOTHING", &[guild]).await
    }

    /// Whether a server was ever approved. None when imp isn't in it any more.
    pub async fn server_was_on(&self, guild: &str) -> Result<Option<bool>> {
        let sql = "SELECT (approved OR suspended)::text FROM servers WHERE guild_id = $1 AND removed_at IS NULL";
        let rows = self.query(SqlAccess::Read, "imp.server_was_on", sql, &[guild]).await?;
        Ok(rows.first().map(|row| text(row, 0) == "true"))
    }

    /// False when imp isn't in it any more.
    pub async fn approve_server(&self, guild: &str) -> Result<bool> {
        let sql = "UPDATE servers SET approved = true, suspended = false WHERE guild_id = $1 AND removed_at IS NULL RETURNING guild_id";
        self.changed("imp.approve_server", sql, &[guild]).await
    }

    /// Turns an approved server off, and drops the turns still waiting there. False when it wasn't approved, or imp isn't in it.
    pub async fn suspend_server(&self, guild: &str) -> Result<bool> {
        let sql =
            "WITH off AS (UPDATE servers SET approved = false, suspended = true WHERE guild_id = $1 AND approved AND removed_at IS NULL RETURNING guild_id),
                 dropped AS (UPDATE turns SET status = 'undelivered', error = 'suspended', prompt = NULL, images = NULL
                   WHERE status = 'pending' AND guild_id IN (SELECT off.guild_id FROM off))
             SELECT off.guild_id FROM off";
        self.changed("imp.suspend_server", sql, &[guild]).await
    }

    /// Notes that imp was removed from a server, and gives whether it was ever approved. None when that was known.
    pub async fn server_left(&self, guild: &str, now: i64) -> Result<Option<bool>> {
        let sql = "UPDATE servers SET removed_at = $2::bigint WHERE guild_id = $1 AND removed_at IS NULL RETURNING (approved OR suspended)::text";
        let rows = self.query(SqlAccess::Write, "imp.server_left", sql, &[guild, &now.to_string()]).await?;
        Ok(rows.first().map(|row| text(row, 0) == "true"))
    }

    /// Makes a removed server's data due for deletion now. False when imp is back in it.
    pub async fn expire_server(&self, guild: &str) -> Result<bool> {
        let sql = "UPDATE servers SET removed_at = 0 WHERE guild_id = $1 AND removed_at IS NOT NULL RETURNING guild_id";
        self.changed("imp.expire_server", sql, &[guild]).await
    }

    /// The servers imp was removed from before a time.
    pub async fn removed_servers(&self, before: i64) -> Result<Vec<String>> {
        let sql = "SELECT guild_id FROM servers WHERE removed_at < $1::bigint";
        let rows = self.query(SqlAccess::Read, "imp.removed_servers", sql, &[&before.to_string()]).await?;
        Ok(rows.iter().map(|row| text(row, 0)).collect())
    }

    /// Deletes everything imp keeps for a server: its sessions and workspaces, which nanocode stores, then its rows here.
    pub async fn delete_server(&self, guild: &str) -> Result<()> {
        let statements: Vec<_> = DELETE_SERVER
            .iter()
            .map(|&sql| SqlStatement { sql, params: vec![guild] })
            .chain(ORPHAN.iter().map(|&sql| SqlStatement { sql, params: vec![] }))
            .collect();
        self.transaction("imp.delete_server", &statements).await.map(drop)
    }

    /// Drops session records and workspace files nothing has used for a day. Sessions share equal ones, so nanocode
    /// wants the wait: one being written now may be about to use them.
    pub async fn sweep(&self) -> Result<()> {
        let statements: Vec<_> = SWEEP.iter().map(|&sql| SqlStatement { sql, params: vec![] }).collect();
        self.transaction("imp.sweep", &statements).await.map(drop)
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

    /// Keeps a memory and gives its id.
    pub async fn remember(&self, guild: &str, channel: &str, memory: &NewMemory<'_>, now: i64) -> Result<String> {
        let text_kept: String = memory.text.chars().take(crate::memory::MEMORY_CHARS).collect();
        let aliases = serde_json::to_string(memory.aliases).unwrap_or_else(|_| "[]".to_owned());
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.remember",
                "INSERT INTO memories (guild_id, channel_id, text, aliases, about, join_only, sensitive, created_by, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6::boolean, $7::boolean, $8, $9::bigint)
                 RETURNING id::text",
                &[
                    guild,
                    channel,
                    &text_kept,
                    &aliases,
                    &memory.about.join(" "),
                    &memory.join_only.to_string(),
                    &memory.sensitive.to_string(),
                    memory.created_by,
                    &now.to_string(),
                ],
            )
            .await?;
        rows.first().map(|row| text(row, 0)).ok_or_else(|| "the memory has no id".into())
    }

    /// Drops a memory made in one of these channels; false when there is none.
    pub async fn forget(&self, id: &str, channels: &Readable) -> Result<bool> {
        self.changed(
            "imp.forget",
            "DELETE FROM memories WHERE guild_id = $1 AND id::text = $2 AND channel_id = ANY($3::text[]) RETURNING id::text",
            &[channels.guild(), id, &array(channels.ids())],
        )
        .await
    }

    /// The memories made in these channels, oldest first.
    pub async fn memories(&self, channels: &Readable) -> Result<Vec<Memory>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.memories",
                select_memory!("WHERE guild_id = $1 AND channel_id = ANY($2::text[]) ORDER BY memories.id"),
                &[channels.guild(), &array(channels.ids())],
            )
            .await?;
        Ok(rows.iter().map(to_memory).collect())
    }

    /// Keeps the nicknames someone gave themselves; none clears them.
    pub async fn set_nicknames(&self, guild: &str, user: &str, nicknames: &[String], now: i64) -> Result<()> {
        if nicknames.is_empty() {
            return self.execute("imp.clear_nicknames", "DELETE FROM nicknames WHERE guild_id = $1 AND user_id = $2", &[guild, user]).await;
        }
        self.execute(
            "imp.set_nicknames",
            "INSERT INTO nicknames (guild_id, user_id, nicknames, updated_at) VALUES ($1, $2, $3, $4::bigint)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET nicknames = excluded.nicknames, updated_at = excluded.updated_at",
            &[guild, user, &serde_json::to_string(nicknames).unwrap_or_default(), &now.to_string()],
        )
        .await
    }

    /// The people a roster lists, without their names: whoever gave themselves a nickname, then
    /// whoever posted most since a time, with their nicknames and zone.
    pub async fn roster(&self, guild: &str, since: i64, limit: usize) -> Result<Vec<Member>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.roster",
                "WITH active AS (SELECT author_id AS user_id, count(*) AS posts FROM messages WHERE guild_id = $1 AND NOT bot AND created_at > $2::bigint GROUP BY 1),
                      people AS (SELECT user_id FROM active UNION SELECT user_id FROM nicknames WHERE guild_id = $1)
                 SELECT people.user_id, nicknames.nicknames, zones.zone, zones.source FROM people
                 LEFT JOIN active ON active.user_id = people.user_id
                 LEFT JOIN nicknames ON nicknames.guild_id = $1 AND nicknames.user_id = people.user_id
                 LEFT JOIN zones ON zones.guild_id = $1 AND zones.user_id = people.user_id
                 ORDER BY (nicknames.user_id IS NULL), active.posts DESC NULLS LAST, people.user_id LIMIT $3::bigint",
                &[guild, &since.to_string(), &limit.to_string()],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|row| Member {
                user_id: text(row, 0),
                name: String::new(),
                nicknames: value(row, 1).and_then(|saved| serde_json::from_str(&saved).ok()).unwrap_or_default(),
                zone: value(row, 2).map(|zone| (zone, text(row, 3))),
            })
            .collect())
    }

    /// Keeps a boundary. A hold never shortens a lasting boundary or a longer hold of the same kind,
    /// and a lasting one replaces a hold. Returns when it ends now (None: lasting).
    pub async fn set_boundary(&self, guild: &str, boundary: &Boundary) -> Result<Option<i64>> {
        let until = boundary.until.map(|until| until.to_string()).unwrap_or_default();
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.set_boundary",
                "INSERT INTO boundaries (guild_id, user_id, kind, until, created_by, created_at) VALUES ($1, $2, $3, NULLIF($4, '')::bigint, $5, $6::bigint)
                 ON CONFLICT (guild_id, user_id, kind) DO UPDATE SET
                   until = CASE WHEN excluded.until IS NULL OR boundaries.until IS NULL THEN NULL ELSE GREATEST(boundaries.until, excluded.until) END,
                   created_by = excluded.created_by, created_at = excluded.created_at
                 RETURNING until::text",
                &[guild, &boundary.user_id, boundary.kind.as_str(), &until, &boundary.created_by, &boundary.created_at.to_string()],
            )
            .await?;
        Ok(rows.first().and_then(|row| number(row, 0)))
    }

    /// Lifts a boundary or hold; false when there was none.
    pub async fn lift_boundary(&self, guild: &str, user: &str, kind: Kind) -> Result<bool> {
        self.changed(
            "imp.lift_boundary",
            "DELETE FROM boundaries WHERE guild_id = $1 AND user_id = $2 AND kind = $3 RETURNING kind",
            &[guild, user, kind.as_str()],
        )
        .await
    }

    /// The boundaries in force now for these people (everyone in the server when users is empty).
    pub async fn boundaries(&self, guild: &str, users: &[String], now: i64) -> Result<Vec<Boundary>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.boundaries",
                "SELECT user_id, kind, until::text, created_by, created_at::text FROM boundaries
                 WHERE guild_id = $1 AND (cardinality($2::text[]) = 0 OR user_id = ANY($2::text[])) AND (until IS NULL OR until > $3::bigint)
                 ORDER BY user_id, kind",
                &[guild, &array(users), &now.to_string()],
            )
            .await?;
        Ok(rows
            .iter()
            .filter_map(|row| {
                Some(Boundary {
                    user_id: text(row, 0),
                    kind: Kind::parse(&text(row, 1))?,
                    until: number(row, 2),
                    created_by: text(row, 3),
                    created_at: number(row, 4).unwrap_or_default(),
                })
            })
            .collect())
    }

    /// A store value, when the key exists in one of these channels.
    pub async fn store_get(&self, guild: &str, key: &str, channels: &Readable) -> Result<Option<Stored>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.store_get",
                "SELECT key, value, updated_at::text, updated_by FROM store WHERE guild_id = $1 AND key = $2 AND channel_id = ANY($3::text[])",
                &[guild, key, &array(channels.ids())],
            )
            .await?;
        Ok(rows.first().map(to_stored))
    }

    /// Keeps a value under a key (value already checked by store_entry), made in channel. An existing key must have
    /// been made in one of these channels, and stays in its channel; false when it wasn't.
    pub async fn store_set(&self, guild: &str, channel: &str, entry: &Stored, channels: &Readable) -> Result<bool> {
        let Stored { key, value, updated_at: now, updated_by: by } = entry;
        self.changed(
            "imp.store_set",
            "INSERT INTO store (guild_id, key, value, channel_id, updated_at, updated_by)
                 VALUES ($1, $2, $3, $4, $5::bigint, $6)
                 ON CONFLICT (guild_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at, updated_by = excluded.updated_by
                   WHERE store.channel_id = ANY($7::text[])
                 RETURNING key",
            &[guild, key, value, channel, &now.to_string(), by, &array(channels.ids())],
        )
        .await
    }

    /// Drops a key made in one of these channels; false when there is none.
    pub async fn store_delete(&self, guild: &str, key: &str, channels: &Readable) -> Result<bool> {
        self.changed(
            "imp.store_delete",
            "DELETE FROM store WHERE guild_id = $1 AND key = $2 AND channel_id = ANY($3::text[]) RETURNING key",
            &[guild, key, &array(channels.ids())],
        )
        .await
    }

    /// The keys starting with a prefix made in these channels, in key order, at most STORE_LISTED.
    pub async fn store_list(&self, guild: &str, prefix: &str, channels: &Readable) -> Result<Vec<Stored>> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.store_list",
                "SELECT key, value, updated_at::text, updated_by FROM store
                 WHERE guild_id = $1 AND left(key, length($2)) = $2 AND channel_id = ANY($3::text[]) ORDER BY key LIMIT $4::bigint",
                &[guild, prefix, &array(channels.ids()), &STORE_LISTED.to_string()],
            )
            .await?;
        Ok(rows.iter().map(to_stored).collect())
    }

    /// A person's zone in a server and where it came from (set or guess), when known.
    pub async fn zone(&self, guild: &str, user: &str) -> Result<Option<(String, String)>> {
        let rows = self.query(SqlAccess::Read, "imp.zone", "SELECT zone, source FROM zones WHERE guild_id = $1 AND user_id = $2", &[guild, user]).await?;
        Ok(rows.first().map(|row| (text(row, 0), text(row, 1))))
    }

    /// Keeps a person's zone; an unknown zone name is an error.
    pub async fn set_zone(&self, guild: &str, user: &str, zone: &str, source: &str, now: i64) -> Result<()> {
        let unknown = || format!("{zone} is not an IANA zone name such as America/Chicago or Europe/London");
        // Postgres reads UTC+5-style names backwards (POSIX), so only area/city names and UTC pass.
        if zone != "UTC" && !zone.contains('/') {
            return Err(unknown());
        }
        self.local(now, zone).await.map_err(|_| unknown())?;
        self.execute(
            "imp.set_zone",
            "INSERT INTO zones (guild_id, user_id, zone, source, updated_at) VALUES ($1, $2, $3, $4, $5::bigint)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET zone = excluded.zone, source = excluded.source, updated_at = excluded.updated_at",
            &[guild, user, zone, source, &now.to_string()],
        )
        .await
    }

    pub async fn clear_zone(&self, guild: &str, user: &str) -> Result<()> {
        self.execute("imp.clear_zone", "DELETE FROM zones WHERE guild_id = $1 AND user_id = $2", &[guild, user]).await
    }

    /// 9:00 AM tomorrow in a zone.
    pub async fn tomorrow_at_nine(&self, millis: i64, zone: &str) -> Result<i64> {
        const SQL: &str = "SELECT (extract(epoch FROM (date_trunc('day', to_timestamp($1::bigint / 1000.0) AT TIME ZONE $2) + interval '1 day 9 hours') AT TIME ZONE $2) * 1000)::bigint::text";
        let rows = self.query(SqlAccess::Read, "imp.tomorrow", SQL, &[&millis.to_string(), zone]).await?;
        rows.first().and_then(|row| number(row, 0)).ok_or_else(|| "no time".into())
    }

    /// A time in a zone, as "Tue 2026-12-08 12:57 UTC-05:00".
    pub async fn local(&self, millis: i64, zone: &str) -> Result<String> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.local",
                "SELECT to_char(to_timestamp($1::bigint / 1000.0) AT TIME ZONE $2, 'Dy YYYY-MM-DD HH24:MI'),
                        (extract(epoch FROM (to_timestamp($1::bigint / 1000.0) AT TIME ZONE $2) - (to_timestamp($1::bigint / 1000.0) AT TIME ZONE 'UTC')) / 60)::bigint::text",
                &[&millis.to_string(), zone],
            )
            .await?;
        let row = rows.first().ok_or("no time")?;
        let minutes: i64 = text(row, 1).parse().map_err(|_| "bad offset".to_owned())?;
        let sign = if minutes < 0 { '-' } else { '+' };
        Ok(format!("{} UTC{sign}{:02}:{:02}", text(row, 0), minutes.abs() / 60, minutes.abs() % 60))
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

    /// Keeps a paid call. One reported again is kept once, with what it was charged if only now known.
    pub async fn save_spend(&self, turn: &Spend, call: &Call<'_>, now: i64) -> Result<()> {
        let count = |tokens: u64| if call.usage == Usage::default() { String::new() } else { tokens.to_string() };
        self.execute(
            "imp.save_spend",
            "INSERT INTO spend (guild_id, call, at, channel_id, thread_id, request_id, kind, provider, model, input, cache_read, cache_write, output, usd, basis)
             VALUES ($1, coalesce(NULLIF($2, ''), gen_random_uuid()::text), $3::bigint, $4, $5, $6, $7, $8, $9, NULLIF($10, '')::bigint, NULLIF($11, '')::bigint,
                     NULLIF($12, '')::bigint, NULLIF($13, '')::bigint, NULLIF($14, '')::double precision, NULLIF($15, ''))
             ON CONFLICT (call) DO UPDATE SET usd = excluded.usd, basis = excluded.basis
             WHERE spend.basis IS DISTINCT FROM 'charged' AND excluded.usd IS NOT NULL",
            &[
                &turn.guild,
                call.id.unwrap_or_default(),
                &now.to_string(),
                &turn.channel,
                &turn.thread,
                &turn.request,
                call.kind.as_str(),
                call.provider,
                call.model,
                &count(call.usage.input),
                &count(call.usage.cache_read),
                &count(call.usage.cache_write),
                &count(call.usage.output),
                &call.cost.usd().map(|usd| usd.to_string()).unwrap_or_default(),
                call.cost.basis(),
            ],
        ).await
    }

    /// Makes an attempt's calls add up to what the provider says the whole run cost. What is due goes to
    /// the calls it named no charge for, in proportion to their list prices; with none, it was for calls
    /// nobody reported (cut off mid-answer, say), which get a row of their own.
    pub async fn settle_spend(&self, turn: &Spend, key: &str, (provider, model): (&str, &str), total: f64, now: i64) -> Result<()> {
        self.execute(
            "imp.settle_spend",
            "WITH calls AS (SELECT call, usd, basis IS NOT DISTINCT FROM 'charged' AS charged FROM spend
                            WHERE guild_id = $1 AND request_id = $2 AND starts_with(call, $3 || '/')),
             due AS (SELECT $4::double precision - coalesce(sum(usd) FILTER (WHERE charged), 0) AS usd, bool_and(charged) IS NOT FALSE AS none_open FROM calls),
             shares AS (SELECT call, greatest(coalesce(usd, avg(usd) OVER (), 1), 1e-9) AS share FROM calls WHERE NOT charged),
             evened AS (UPDATE spend SET usd = due.usd * share / (SELECT sum(share) FROM shares), basis = 'charged'
                        FROM shares, due WHERE spend.guild_id = $1 AND spend.call = shares.call AND due.usd > 1e-6)
             INSERT INTO spend (guild_id, call, at, channel_id, thread_id, request_id, kind, provider, model, usd, basis)
             SELECT $1, $3 || '/run', $5::bigint, $6, $7, $2, 'reply', $8, $9, usd, 'charged' FROM due WHERE none_open AND usd > 1e-6
             ON CONFLICT (call) DO UPDATE SET usd = spend.usd + excluded.usd",
            &[&turn.guild, &turn.request, key, &total.to_string(), &now.to_string(), &turn.channel, &turn.thread, provider, model],
        )
        .await
    }

    /// Replaces a Mercator run's quote with what its job says it paid.
    pub async fn pay_spend(&self, guild: &str, job: &str, usd: f64) -> Result<()> {
        const SQL: &str = "UPDATE spend SET usd = $3::double precision, basis = 'charged' WHERE guild_id = $1 AND call = $2 AND kind = 'mercator'";
        self.execute("imp.pay_spend", SQL, &[guild, job, &usd.to_string()]).await
    }

    /// Drops a call kept at an unknown price that turned out to have a row of its own.
    pub async fn drop_unknown_spend(&self, guild: &str, call: &str) -> Result<()> {
        const SQL: &str = "DELETE FROM spend WHERE guild_id = $1 AND call = $2 AND usd IS NULL";
        self.execute("imp.drop_unknown_spend", SQL, &[guild, call]).await
    }

    /// What answering a message cost, for imp_debug, with any second try and the turn after a model switch. None when
    /// nothing was paid for it. What was asked about it from the Apps menu isn't counted: that can be private.
    pub async fn turn_cost(&self, guild: &str, channel: &str, request: &str) -> Result<Option<Value>> {
        const SQL: &str = "SELECT jsonb_build_object('usd', round(sum(usd)::numeric, 4), 'unknown', sum(unknown), 'kinds', jsonb_object_agg(kind, round(usd::numeric, 4)))::text
             FROM (SELECT kind, coalesce(sum(usd), 0) AS usd, count(*) - count(usd) AS unknown FROM spend
                   WHERE guild_id = $1 AND channel_id = $2 AND (request_id = $3 OR request_id LIKE $3 || '~a%' OR request_id LIKE $3 || '~m%')
                   GROUP BY kind) AS kinds HAVING count(*) > 0";
        let rows = self.query(SqlAccess::Read, "imp.turn_cost", SQL, &[guild, channel, request]).await?;
        Ok(rows.first().and_then(|row| serde_json::from_str(&text(row, 0)).ok()))
    }

    /// What each server may still spend today, in USD: what is left of its own limit, or of all servers' if that is less.
    pub async fn left_today(&self, now: i64) -> Result<HashMap<String, f64>> {
        let sql = "WITH today AS (SELECT guild_id, sum(usd) AS usd FROM spend WHERE at >= $1::bigint GROUP BY guild_id)
             SELECT servers.guild_id, least(day_usd - coalesce(today.usd, 0),
               (SELECT value::double precision FROM settings WHERE key = 'day_usd') - (SELECT coalesce(sum(usd), 0) FROM today))::text
             FROM servers LEFT JOIN today ON today.guild_id = servers.guild_id";
        let rows = self.query(SqlAccess::Read, "imp.left_today", sql, &[&(now - now % DAY).to_string()]).await?;
        Ok(rows.iter().filter_map(|row| Some((text(row, 0), text(row, 1).parse().ok()?))).collect())
    }

    /// Sets what a server may spend in a day, or all of them together when `guild` is empty. False when there is no such server.
    pub async fn save_day_limit(&self, guild: &str, usd: f64) -> Result<bool> {
        if guild.is_empty() {
            return self.save_setting("day_usd", &usd.to_string()).await.map(|()| true);
        }
        let sql = "UPDATE servers SET day_usd = $2::double precision WHERE guild_id = $1 RETURNING guild_id";
        self.changed("imp.save_day_limit", sql, &[guild, &usd.to_string()]).await
    }

    /// What Mercator runs cost since a time, over every server: the daily cap is the whole bot's.
    pub async fn mercator_spent_since(&self, after: i64) -> Result<f64> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imp.mercator_spent",
                "SELECT coalesce(sum(usd), 0)::text FROM spend WHERE kind = 'mercator' AND at > $1::bigint",
                &[&after.to_string()],
            )
            .await?;
        Ok(rows.first().map(|row| text(row, 0)).and_then(|total| total.parse().ok()).unwrap_or(0.0))
    }

    pub async fn save_feedback(&self, guild: &str, channel: &str, author: &str, request: &str, report: &str, now: i64) -> Result<String> {
        let report = cut(report);
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.save_feedback",
                "INSERT INTO feedback (guild_id, channel_id, author_id, request_id, text, created_at) VALUES ($1, $2, $3, $4, $5, $6::bigint) RETURNING id::text",
                &[guild, channel, author, request, &report, &now.to_string()],
            )
            .await?;
        Ok(rows.first().map(|row| text(row, 0)).unwrap_or_default())
    }

    /// Reports made in these channels that are open or were closed since then, newest first: id, text and how it was closed.
    /// Not one made from a question only its asker sees (menu.rs).
    pub async fn known_feedback(&self, channels: &Readable, since: i64) -> Result<Vec<(String, String, Option<String>)>> {
        const SQL: &str = "SELECT id::text, left(text, 300), left(resolved, 200) FROM feedback
            WHERE guild_id = $1 AND channel_id = ANY($2::text[]) AND (resolved IS NULL OR resolved_at > $3::bigint)
            AND request_id NOT LIKE '%~p%' ORDER BY feedback.id DESC LIMIT 30";
        let rows = self.query(SqlAccess::Read, "imp.known_feedback", SQL, &[channels.guild(), &array(channels.ids()), &since.to_string()]).await?;
        Ok(rows.iter().map(|row| (text(row, 0), text(row, 1), Some(text(row, 2)).filter(|note| !note.is_empty()))).collect())
    }

    /// Append to an open report; a closed report instead gets a new, related report.
    /// The lock orders this with resolution, and the same request never adds feedback twice.
    pub async fn follow_up_feedback(
        &self,
        (guild, channel): (&str, &str),
        id: i64,
        author: &str,
        request: &str,
        report: &str,
        now: i64,
    ) -> Result<Option<(String, bool)>> {
        let id = id.to_string();
        let report = cut(report);
        let now = now.to_string();
        let rows = self
            .transaction(
                "imp.follow_up_feedback",
                &[
                    SqlStatement {
                        sql: "SELECT id::text FROM feedback WHERE id = $1::bigint AND channel_id = $2 AND guild_id = $3 FOR UPDATE",
                        params: vec![&id, channel, guild],
                    },
                    SqlStatement {
                        sql: "WITH target AS (SELECT id, resolved FROM feedback WHERE id = $1::bigint AND channel_id = $2 AND guild_id = $7),
                              already_noted AS (SELECT 1 FROM feedback_followups n JOIN target t ON n.feedback_id=t.id WHERE n.request_id = $4),
                              added AS (INSERT INTO feedback_followups (feedback_id, author_id, request_id, text, created_at)
                                        SELECT id, $3, $4, $5, $6::bigint FROM target WHERE resolved IS NULL ON CONFLICT DO NOTHING),
                              related AS (INSERT INTO feedback (guild_id, channel_id, author_id, request_id, text, created_at, related_to)
                                          SELECT $7, $2, $3, $4, $5, $6::bigint, id FROM target WHERE resolved IS NOT NULL
                                          AND NOT EXISTS (SELECT 1 FROM already_noted) ON CONFLICT DO NOTHING RETURNING id)
                              SELECT id::text, 'true' FROM target WHERE resolved IS NULL OR EXISTS (SELECT 1 FROM already_noted)
                              UNION ALL SELECT id::text, 'false' FROM related
                              UNION ALL SELECT f.id::text, 'false' FROM feedback f JOIN target t ON f.related_to=t.id WHERE f.request_id=$4",
                        params: vec![&id, channel, author, request, &report, &now, guild],
                    },
                ],
            )
            .await?;
        Ok(rows.last().and_then(|rows| rows.first()).map(|row| (text(row, 0), text(row, 1) == "true")))
    }

    /// A server's latest reports besides this one, and how each was dealt with.
    pub async fn other_feedback(&self, guild: &str, id: &str) -> Result<Value> {
        let sql = "SELECT id::text, left(text, 500), left(coalesce(resolved, ''), 300), created_at::text FROM feedback
                   WHERE guild_id = $1 AND id <> $2::bigint ORDER BY feedback.id DESC LIMIT 20";
        let rows = self.query(SqlAccess::Read, "imp.other_feedback", sql, &[guild, id]).await?;
        Ok(rows
            .iter()
            .map(|row| {
                let resolved = Some(text(row, 2)).filter(|resolved| !resolved.is_empty());
                serde_json::json!({ "id": text(row, 0), "text": text(row, 1), "resolved": resolved, "at": number(row, 3).map(crate::text::timestamp) })
            })
            .collect())
    }

    pub async fn resolve_feedback(&self, guild: &str, id: i64, channel: &str, reason: &str, now: i64) -> Result<bool> {
        let reason = cut(reason);
        self.changed(
                "imp.resolve_feedback",
                "UPDATE feedback SET resolved=$3, resolved_at=$4::bigint WHERE id=$1::bigint AND channel_id=$2 AND guild_id=$5 AND resolved IS NULL RETURNING id::text",
                &[&id.to_string(), channel, &reason, &now.to_string(), guild],
            ).await
    }

    /// Saves a schedule and gives its id.
    pub async fn add_schedule(&self, new: &NewSchedule<'_>, now: i64) -> Result<String> {
        let every = new.every_ms.map(|every| every.to_string()).unwrap_or_default();
        let watch = new.watch.and_then(|watch| serde_json::to_string(watch).ok()).unwrap_or_default();
        let expires = new.expires_at.map(|at| at.to_string()).unwrap_or_default();
        let on_message = new.on_message.and_then(|on| serde_json::to_string(on).ok()).unwrap_or_default();
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.add_schedule",
                "INSERT INTO schedules (guild_id, channel_id, author_id, author_name, due_at, every_ms, prompt, created_at, watch, expires_at, pings, follow_up, post, on_message)
                 VALUES ($1, $2, $3, $4, $5::bigint, NULLIF($6, '')::bigint, $7, $8::bigint, NULLIF($9, ''), NULLIF($10, '')::bigint, $11, $12::boolean, $13::boolean, NULLIF($14, ''))
                 RETURNING id::text",
                &[new.guild, new.channel, new.author_id, new.author_name, &new.due_at.to_string(), &every, new.prompt, &now.to_string(), &watch, &expires, new.pings, &new.follow_up.to_string(), &new.post.to_string(), &on_message],
            )
            .await?;
        rows.first().map(|row| text(row, 0)).ok_or_else(|| "the schedule has no id".into())
    }

    /// The schedules in these channels, soonest first.
    pub async fn schedules(&self, channels: &Readable) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!("WHERE guild_id = $1 AND channel_id = ANY($2::text[]) ORDER BY schedules.due_at");
        let rows = self.query(SqlAccess::Read, "imp.schedules", SQL, &[channels.guild(), &array(channels.ids())]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    pub async fn cancel_schedule(&self, id: &str, channels: &Readable) -> Result<bool> {
        self.changed(
            "imp.cancel_schedule",
            "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 AND channel_id = ANY($3::text[]) RETURNING id::text",
            &[channels.guild(), id, &array(channels.ids())],
        )
        .await
    }

    /// The schedules due in these servers. In those that spent their day's limit, one that may start a turn waits.
    pub async fn due_schedules(&self, guilds: &[String], spent: &[String], now: i64) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!(
            "WHERE guild_id = ANY($1::text[]) AND due_at <= $2::bigint
             AND (guild_id <> ALL($3::text[]) OR post OR on_message IS NOT NULL OR watch::jsonb->>'op' = 'live') ORDER BY schedules.due_at LIMIT 20"
        );
        let rows = self.query(SqlAccess::Read, "imp.due_schedules", SQL, &[&array(guilds), &now.to_string(), &array(spent)]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    /// Takes a due schedule's run: moves it to next, or drops it when there is none. False when
    /// it was cancelled or already taken.
    pub async fn claim_schedule(&self, schedule: &Schedule, next: Option<i64>) -> Result<bool> {
        let due = schedule.due_at.to_string();
        let rows = match next {
            Some(next) => {
                self.query(
                    SqlAccess::Write,
                    "imp.advance_schedule",
                    "UPDATE schedules SET due_at = $4::bigint WHERE guild_id = $1 AND id::text = $2 AND due_at = $3::bigint RETURNING id::text",
                    &[&schedule.guild_id, &schedule.id, &due, &next.to_string()],
                )
                .await?
            }
            None => {
                self.query(
                    SqlAccess::Write,
                    "imp.end_schedule",
                    "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 AND due_at = $3::bigint RETURNING id::text",
                    &[&schedule.guild_id, &schedule.id, &due],
                )
                .await?
            }
        };
        Ok(!rows.is_empty())
    }

    /// Keeps what a watch saw for its next check.
    pub async fn watched(&self, guild: &str, id: &str, value: &str) -> Result<()> {
        self.query(SqlAccess::Write, "imp.watched", "UPDATE schedules SET last_value = $3 WHERE guild_id = $1 AND id::text = $2", &[guild, id, value]).await?;
        Ok(())
    }

    /// The message triggers waiting on a channel.
    pub async fn message_triggers(&self, guild: &str, channel_id: &str) -> Result<Vec<Schedule>> {
        const SQL: &str = select_schedule!("WHERE guild_id = $1 AND on_message IS NOT NULL AND (on_message::jsonb)->>'channel_id' = $2");
        let rows = self.query(SqlAccess::Read, "imp.message_triggers", SQL, &[guild, channel_id]).await?;
        Ok(rows.iter().map(to_schedule).collect())
    }

    /// Claims a message trigger's firing unless it fired within its cooldown; false when it did.
    pub async fn fire_trigger(&self, guild: &str, id: &str, cooldown_ms: i64, now: i64) -> Result<bool> {
        self.changed(
                "imp.fire_trigger",
                "UPDATE schedules SET last_value = $4 WHERE guild_id = $1 AND id::text = $2 AND (last_value IS NULL OR last_value::bigint + $3::bigint <= $4::bigint) RETURNING id::text",
                &[guild, id, &cooldown_ms.to_string(), &now.to_string()],
            ).await
    }

    /// Counts a schedule's failure in a row: how many now, who set it and what it does.
    pub async fn schedule_failed(&self, guild: &str, id: &str) -> Result<Option<(i64, String, String)>> {
        let rows = self
            .query(
                SqlAccess::Write,
                "imp.schedule_failed",
                "UPDATE schedules SET failures = failures + 1 WHERE guild_id = $1 AND id::text = $2 RETURNING failures::text, author_id, left(prompt, 120)",
                &[guild, id],
            )
            .await?;
        Ok(rows.first().map(|row| (number(row, 0).unwrap_or(0), text(row, 1), text(row, 2))))
    }

    pub async fn schedule_ok(&self, guild: &str, id: &str) -> Result<()> {
        const SQL: &str = "UPDATE schedules SET failures = 0 WHERE guild_id = $1 AND id::text = $2 AND failures > 0 RETURNING id::text";
        self.execute("imp.schedule_ok", SQL, &[guild, id]).await
    }

    /// Drops a schedule that ended (a watch that fired or expired); false when it was already gone.
    pub async fn end_schedule(&self, guild: &str, id: &str) -> Result<bool> {
        const SQL: &str = "DELETE FROM schedules WHERE guild_id = $1 AND id::text = $2 RETURNING id::text";
        self.changed("imp.drop_schedule", SQL, &[guild, id]).await
    }

    /// Keeps a poll or event to come back to; saving one again moves its time.
    pub async fn save_awaited(&self, awaited: &Awaited) -> Result<()> {
        self.execute(
            "imp.save_awaited",
            "INSERT INTO awaited (id, poll, guild_id, channel_id, author_id, due_at, plan) VALUES ($1, $2::boolean, $3, $4, $5, $6::bigint, $7::boolean)
             ON CONFLICT (id) DO UPDATE SET due_at = excluded.due_at",
            &[
                &awaited.id,
                &awaited.poll.to_string(),
                &awaited.guild_id,
                &awaited.channel_id,
                &awaited.author_id,
                &awaited.due_at.to_string(),
                &awaited.plan.to_string(),
            ],
        )
        .await
    }

    /// The polls and events due in these servers.
    pub async fn due_awaited(&self, guilds: &[String], now: i64) -> Result<Vec<Awaited>> {
        const SQL: &str = "SELECT id, poll::text, guild_id, channel_id, author_id, due_at::text, plan::text FROM awaited WHERE guild_id = ANY($1::text[]) AND due_at <= $2::bigint ORDER BY awaited.due_at LIMIT 20";
        let rows = self.query(SqlAccess::Read, "imp.due_awaited", SQL, &[&array(guilds), &now.to_string()]).await?;
        let awaited = |row: &SqlRow| Awaited {
            id: text(row, 0),
            poll: text(row, 1) == "true",
            guild_id: text(row, 2),
            channel_id: text(row, 3),
            author_id: text(row, 4),
            due_at: number(row, 5).unwrap_or(0),
            plan: text(row, 6) == "true",
        };
        Ok(rows.iter().map(awaited).collect())
    }

    /// Lets go of a poll or event; true for the one caller that then speaks about it.
    pub async fn claim_awaited(&self, guild: &str, id: &str) -> Result<bool> {
        const SQL: &str = "DELETE FROM awaited WHERE guild_id = $1 AND id = $2 RETURNING id";
        self.changed("imp.claim_awaited", SQL, &[guild, id]).await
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
const TRACE_TRANSCRIPT: &str = concat!(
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

fn array(values: &[String]) -> String {
    let quoted: Vec<String> = values.iter().map(|value| format!("\"{}\"", value.replace(['"', '\\'], ""))).collect();
    format!("{{{}}}", quoted.join(","))
}

/// A text as far as a row keeps it.
fn cut(text: &str) -> String {
    text.chars().take(ROW_CHARS).collect()
}

fn value(row: &SqlRow, index: usize) -> Option<String> {
    row.get(index).cloned().flatten()
}

fn text(row: &SqlRow, index: usize) -> String {
    value(row, index).unwrap_or_default()
}

fn to_memory(row: &SqlRow) -> Memory {
    Memory {
        id: text(row, 0),
        text: text(row, 1),
        aliases: serde_json::from_str(&text(row, 2)).unwrap_or_default(),
        about: text(row, 3).split_whitespace().map(str::to_owned).collect(),
        join_only: text(row, 4) == "true",
        sensitive: text(row, 5) == "true",
        channel_id: text(row, 6),
        created_by: text(row, 7),
        created_at: number(row, 8).unwrap_or_default(),
    }
}

fn to_stored(row: &SqlRow) -> Stored {
    Stored { key: text(row, 0), value: text(row, 1), updated_at: number(row, 2).unwrap_or_default(), updated_by: text(row, 3) }
}

fn to_schedule(row: &SqlRow) -> Schedule {
    Schedule {
        id: text(row, 0),
        guild_id: text(row, 14),
        channel_id: text(row, 1),
        author_id: text(row, 2),
        author_name: text(row, 3),
        due_at: number(row, 4).unwrap_or_default(),
        every_ms: number(row, 5),
        prompt: text(row, 6),
        watch: value(row, 7).and_then(|watch| serde_json::from_str(&watch).ok()),
        last_value: value(row, 8),
        expires_at: number(row, 9),
        pings: text(row, 10).split_whitespace().map(str::to_owned).collect(),
        follow_up: text(row, 11) == "true",
        post: text(row, 12) == "true",
        on_message: value(row, 13).and_then(|on| serde_json::from_str(&on).ok()),
    }
}

fn number(row: &SqlRow, index: usize) -> Option<i64> {
    value(row, index)?.parse().ok()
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

#[cfg(test)]
mod trigger_tests {
    use super::*;

    #[test]
    fn message_triggers_match_channel_author_and_text() {
        let message = Message {
            attachments: Vec::new(),
            author_id: "7".into(),
            author_name: "sam".into(),
            bot: false,
            channel_id: "1".into(),
            content: "Who's up for Game Night?".into(),
            created_at: 0,
            guild_id: "g1".into(),
            id: "9".into(),
            reply_to: None,
        };
        let on = |from: Option<&str>, contains: Option<&str>| OnMessage {
            channel_id: "1".into(),
            from: from.map(Into::into),
            contains: contains.map(Into::into),
            files: Vec::new(),
            links: Vec::new(),
            react: Vec::new(),
        };
        assert!(on(Some("7"), None).matches(&message));
        assert!(on(None, Some("game night")).matches(&message));
        assert!(!on(Some("8"), None).matches(&message));
        assert!(!on(Some("7"), Some("movie")).matches(&message));
        assert!(!OnMessage { channel_id: "2".into(), ..on(Some("7"), None) }.matches(&message));

        let prints = OnMessage { files: vec!["stl".into(), "gcode.3mf".into()], ..on(None, None) };
        let file = |name: &str| Message { attachments: vec![Attachment { name: name.into(), size: 1, kind: None, url: String::new() }], ..message.clone() };
        for (name, matched) in [("Dragon.STL", true), ("a.gcode.3mf", true), ("a.3mf", false), ("nostl", false), ("stl.png", false)] {
            assert_eq!(prints.matches(&file(name)), matched, "{name}");
        }
        assert!(!prints.matches(&message));

        let shared = OnMessage { links: vec!["printables.com".into()], ..prints };
        let said = |content: &str| Message { content: content.into(), ..message.clone() };
        assert!(shared.matches(&file("a.stl")));
        for (content, matched) in [
            ("this one https://www.Printables.com/model/1-dragon", true),
            ("[dragon](https://printables.com/model/1)", true),
            ("<https://printables.com>", true),
            ("https://notprintables.com/model/1", false),
            ("https://example.com/printables.com", false),
            ("printables.com is good", false),
            ("i want a 3d printer now", false),
        ] {
            assert_eq!(shared.matches(&said(content)), matched, "{content}");
            assert_eq!(shared.in_words(&said(content)), !matched, "{content}");
        }
        assert!(!OnMessage { from: Some("8".into()), ..shared }.in_words(&message));
        assert!(!on(None, Some("movie")).in_words(&message));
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

    #[test]
    fn store_entries_keep_to_the_limits() {
        assert_eq!(store_entry("bets/game", &serde_json::json!({ "sam": 5 })).unwrap(), r#"{"sam":5}"#);
        assert!(store_entry("", &Value::Null).is_err());
        assert!(store_entry(&"k".repeat(STORE_KEY_CHARS), &Value::Null).is_ok());
        assert!(store_entry(&"k".repeat(STORE_KEY_CHARS + 1), &Value::Null).is_err());
        assert!(store_entry("a\nb", &Value::Null).is_err());
        // A JSON string's quotes count toward the size.
        assert!(store_entry("k", &Value::String("x".repeat(STORE_VALUE_BYTES - 2))).is_ok());
        assert!(store_entry("k", &Value::String("x".repeat(STORE_VALUE_BYTES - 1))).is_err());
    }

    #[test]
    fn arrays_quote_each_value() {
        assert_eq!(array(&["1".into(), "a\"b".into()]), "{\"1\",\"ab\"}");
        assert_eq!(array(&[]), "{}");
    }

    fn message(id: &str, channel: &str, content: &str, at: i64) -> Message {
        Message {
            attachments: Vec::new(),
            author_id: "u1".into(),
            author_name: "sam".into(),
            bot: false,
            channel_id: channel.into(),
            content: content.into(),
            created_at: at,
            guild_id: "g1".into(),
            id: id.into(),
            reply_to: None,
        }
    }

    async fn test_db() -> Option<Db> {
        let url = std::env::var("IMP_TEST_DATABASE_URL").ok()?;
        let (sql, options) = crate::postgres::sql(&url, "imp_test").await.expect("test database");
        let sql: Arc<dyn Sql> = Arc::new(sql);
        let reset =
            [SqlStatement { params: Vec::new(), sql: "DROP SCHEMA imp_test CASCADE" }, SqlStatement { params: Vec::new(), sql: "CREATE SCHEMA imp_test" }];
        sql.run(SqlAccess::Schema, "imp.test_reset", &reset).await.expect("reset");
        Some(Db::open(sql, options).await.expect("schema"))
    }

    /// What each kind of spend adds up to, in dollars to four places, with how it is known.
    async fn spent(db: &Db, request: &str) -> Vec<String> {
        let sql = "SELECT concat_ws(' ', kind, coalesce(basis, 'unknown'), round(sum(usd)::numeric, 4), count(*)) FROM spend
                   WHERE request_id = $1 GROUP BY kind, basis ORDER BY kind, basis";
        db.query(SqlAccess::Read, "imp.test_spent", sql, &[request]).await.unwrap().iter().map(|row| text(row, 0)).collect()
    }

    /// Totals are the sum of the calls through failures, retries, restarts, unknown prices and a deleted server.
    async fn verify_spend(db: &Db) {
        use crate::spend::{Cost, Kind, OPENROUTER};
        let turn = |request: &str, guild: &str| PendingTurn {
            request_id: request.into(),
            guild_id: guild.into(),
            channel_id: "c".into(),
            thread_id: "t".into(),
            prompt: String::new(),
            images: Vec::new(),
        };
        let usage = Usage { input: 100, cache_read: 40, output: 10, ..Usage::default() };
        let save = async |spend: &Spend, id: &str, kind, usage, cost| {
            db.save_spend(spend, &Call { id: Some(id).filter(|id| !id.is_empty()), kind, provider: OPENROUTER, model: "m", usage, cost }, 86_400_123)
                .await
                .unwrap();
        };

        // A failed attempt and its retry both count, and an answer reported again after a restart counts once.
        let retried = Spend::new(db, &turn("retried", "g1"));
        save(&retried, "retried/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.10)).await;
        save(&retried, "retried/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.10)).await;
        save(&retried, "retried.g1/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.30)).await;
        save(&retried, "", Kind::WebSearch, usage, Cost::Charged(0.05)).await;
        save(&retried, "", Kind::WebSearch, usage, Cost::Charged(0.05)).await;
        assert_eq!(spent(db, "retried").await, ["reply list 0.4000 2", "web_search charged 0.1000 2"]);

        // The provider's total for the retry replaces its list prices and nothing else, however often it is told.
        for _ in 0..2 {
            db.settle_spend(&retried, "retried.g1", (OPENROUTER, "m"), 0.25, 2).await.unwrap();
        }
        assert_eq!(spent(db, "retried").await, ["reply charged 0.2500 1", "reply list 0.1000 1", "web_search charged 0.1000 2"]);

        // What a run was charged beyond its known calls: the unknown call's, or a call nobody reported.
        let unknown = Spend::new(db, &turn("unknown", "g1"));
        save(&unknown, "unknown/0/1/100-10", Kind::Reply, usage, Cost::Charged(0.10)).await;
        save(&unknown, "unknown/compact1/0-0", Kind::Compaction, Usage::default(), Cost::Unknown).await;
        assert_eq!(spent(db, "unknown").await, ["compaction unknown 1", "reply charged 0.1000 1"]);
        db.settle_spend(&unknown, "unknown", (OPENROUTER, "m"), 0.16, 2).await.unwrap();
        assert_eq!(spent(db, "unknown").await, ["compaction charged 0.0600 1", "reply charged 0.1000 1"]);
        for _ in 0..2 {
            db.settle_spend(&unknown, "unknown", (OPENROUTER, "m"), 0.20, 2).await.unwrap();
        }
        assert_eq!(spent(db, "unknown").await, ["compaction charged 0.0600 1", "reply charged 0.1400 2"]);

        // A Mercator run whose answer was lost, then found, and then paid.
        let run = Spend::new(db, &turn("run", "g1"));
        save(&run, "key", Kind::Mercator, Usage::default(), Cost::Unknown).await;
        save(&run, "job", Kind::Mercator, Usage::default(), Cost::Quoted(0.50)).await;
        db.drop_unknown_spend("g1", "key").await.unwrap();
        db.pay_spend("g2", "job", 9.0).await.unwrap();
        db.pay_spend("g1", "job", 0.40).await.unwrap();
        assert_eq!(spent(db, "run").await, ["mercator charged 0.4000 1"]);
        assert!((db.mercator_spent_since(1).await.unwrap() - 0.40).abs() < 1e-9);

        // What a message cost takes in its second try, but not a private question about it, and only where it was asked.
        for (request, usd) in [("priced", 0.03), ("priced~a7", 0.02), ("priced~p8_9", 0.0)] {
            save(&Spend::new(db, &turn(request, "g3")), "", Kind::Reply, usage, Cost::Charged(usd)).await;
        }
        save(&Spend::new(db, &turn("priced", "g3")), "", Kind::Image, Usage::default(), Cost::Unknown).await;
        let cost = db.turn_cost("g3", "c", "priced").await.unwrap().unwrap();
        assert_eq!(cost, serde_json::json!({ "usd": 0.05, "unknown": 1, "kinds": { "reply": 0.05, "image": 0.0 } }));
        for (guild, channel, request) in [("g1", "c", "priced"), ("g3", "elsewhere", "priced"), ("g3", "c", "free")] {
            assert_eq!(db.turn_cost(guild, channel, request).await.unwrap(), None);
        }
        db.query(SqlAccess::Write, "imp.test_unpriced", "DELETE FROM spend WHERE guild_id = $1", &["g3"]).await.unwrap();

        // Deleting a server keeps its dollars and days, and nothing that says whose they were.
        save(&Spend::new(db, &turn("other", "g2")), "", Kind::Image, Usage::default(), Cost::Unknown).await;
        // A server stops at its own limit, or at the one all share.
        db.add_server("g1").await.unwrap();
        db.add_server("g2").await.unwrap();
        let left = async |now| {
            let left = db.left_today(now).await.unwrap();
            ["g1", "g2"].map(|guild| (left[guild] * 1e4).round() / 1e4)
        };
        let sum = db.query(SqlAccess::Read, "test.sum", "SELECT sum(usd)::text FROM spend WHERE at >= 86400000", &[]).await.unwrap();
        let sum: f64 = text(&sum[0], 0).parse().unwrap();
        db.save_day_limit("g1", sum + 0.5).await.unwrap();
        assert_eq!(left(86_400_500).await, [0.5, 10.0]);
        db.save_day_limit("", sum + 0.25).await.unwrap();
        assert_eq!(left(86_400_500).await, [0.25, 0.25]);
        assert_eq!(left(2 * 86_400_000).await[1], ((sum + 0.25) * 1e4).round() / 1e4, "a new day starts from nothing");
        assert!(!db.save_day_limit("nowhere", 1.0).await.unwrap());

        let total = "SELECT round(sum(usd)::numeric, 4)::text, count(*)::text FROM spend";
        let before = db.query(SqlAccess::Read, "imp.test_total", total, &[]).await.unwrap();
        assert_eq!(before[0], [Some("1.0500".to_owned()), Some("9".to_owned())]);
        db.delete_server("g1").await.unwrap();
        assert_eq!(db.query(SqlAccess::Read, "imp.test_total", total, &[]).await.unwrap(), before);
        let named = "SELECT count(*)::text FROM spend WHERE guild_id IS NULL AND (num_nonnulls(channel_id, thread_id, request_id, model, input, cache_read, cache_write, output) > 0
                     OR at % 86400000 <> 0 OR length(call) <> 36)";
        assert_eq!(text(&db.query(SqlAccess::Read, "imp.test_named", named, &[]).await.unwrap()[0], 0), "0");
        assert_eq!(spent(db, "other").await, ["image unknown 1"]);
    }

    /// A transcript keeps the order things happened in, whatever ids their records got and whichever session holds them.
    async fn verify_transcript(db: &Db) {
        crate::postgres::sessions(&std::env::var("IMP_TEST_DATABASE_URL").unwrap()).await.unwrap();
        let clear = "WITH gone AS (DELETE FROM nanocode.states WHERE id = 'test-told') DELETE FROM nanocode.records WHERE key LIKE '%test-told%' OR holder = 'test-told'";
        db.query(SqlAccess::Write, "imp.test", clear, &[]).await.unwrap();
        let save = async |key: &str, holder: &str, value: String| {
            let sql = "INSERT INTO nanocode.records (key, value, holder) VALUES ($1, $2, $3)";
            db.query(SqlAccess::Write, "imp.test", sql, &[key, &value, holder]).await.unwrap();
        };
        let said = |role: &str, text: &str| format!(r#"{{"role":"{role}","content":[{{"type":"text","text":{}}}]}}"#, Value::from(text));
        let prompt = said("user", r#"<message message_id="7"> long"#);
        let (start, end) = prompt.split_at(40);
        let hash = |letter: &str| format!("test-told{letter}{}", "0".repeat(54));
        save("test-told-shared", "test-other", format!("={}", said("assistant", "Done."))).await;
        save("test-told-early", "test-told", format!("={}", said("user", "before"))).await;
        save("test-told-second", "test-told", format!("={}", said("assistant", "Looking."))).await;
        save(&format!("c:{}", hash("a")), "test-told", start.into()).await;
        save(&format!("c:{}", hash("b")), "test-told", end.into()).await;
        save("test-told-prompt", "test-told", format!("%{}{}", hash("a"), hash("b"))).await;
        save("test-told-group", "test-told", r#"={"entries":["test-told-early","test-told-prompt"]}"#.into()).await;
        let head = r#"={"messages":{"tail":{"levels":[["test-told-group"]],"items":["test-told-second","test-told-shared"]}}}"#;
        save("test-told-head", "test-told", head.into()).await;
        save("test-told-unlisted", "test-told", format!("={}", said("user", "still running"))).await;
        let state = r#"{"nanocode_durable_state":{"latest_checkpoint":"test-told-head"}}"#;
        db.query(SqlAccess::Write, "imp.test", "INSERT INTO nanocode.states (id, revision, payload) VALUES ('test-told', '1', $1)", &[state]).await.unwrap();
        let rows = db.query(SqlAccess::Read, "imp.test", TRACE_TRANSCRIPT, &["test-told", "7"]).await.unwrap();
        let told: Vec<String> = rows.iter().map(|row| text(row, 1)).collect();
        assert_eq!(told, [r#"<message message_id="7"> long"#, "Looking.", "Done.", "still running"]);
        db.query(SqlAccess::Write, "imp.test", clear, &[]).await.unwrap();
    }

    /// Deleting a server leaves no row of its own in any table, and every row of the others.
    async fn verify_deletion(db: &Db) {
        let url = std::env::var("IMP_TEST_DATABASE_URL").unwrap();
        crate::postgres::sessions(&url).await.unwrap();
        crate::postgres::workspaces(&url).await.unwrap();
        db.save_message(&Message { guild_id: "g2".into(), ..message("g2-1", "2001", "still here", 1) }).await.unwrap();
        db.save_channel("test-1", "g1", "general", "text", None).await.unwrap();
        db.save_channel("test-2", "g2", "general", "text", None).await.unwrap();
        for sql in [
            "INSERT INTO sessions (session, guild_id, seen_at) VALUES ('test-1-1', 'g1', 1), ('test-2-1', 'g2', 1)",
            "INSERT INTO nanocode.states (id, revision, payload) VALUES ('test-1-1', '1', ''), ('test-1-1:cells', '1', ''), ('test-2-1', '1', '')",
            "INSERT INTO nanocode.owners (id, owner, fence) VALUES ('test-1-1', 'o', 'f'), ('test-2-1', 'o', 'f')",
            "INSERT INTO nanocode.records (key, value, holder) VALUES ('test-own', '', NULL), ('test-held', '', 'test-1-1'), ('test-shared', '', NULL)",
            "INSERT INTO nanocode.state_records (record, state_id)
             SELECT r.id, s.id FROM nanocode.records r JOIN nanocode.states s ON (r.key, s.id) IN (('test-own', 'test-1-1:cells'), ('test-shared', 'test-1-1'), ('test-shared', 'test-2-1'))",
            "INSERT INTO workspaces.nanocode_workspace_heads (workspace, version, token) VALUES ('/imp/test-1/1', 1, 't'), ('/imp/test-2/1', 1, 't')",
            "INSERT INTO workspaces.nanocode_workspace_blobs (digest, data) VALUES ('test-own', ''), ('test-shared', '')",
            "INSERT INTO workspaces.nanocode_workspace_refs (digest, workspace) VALUES ('test-own', '/imp/test-1/1'), ('test-shared', '/imp/test-1/1'), ('test-shared', '/imp/test-2/1')",
        ] {
            db.query(SqlAccess::Write, "imp.test", sql, &[]).await.unwrap();
        }
        // A log line for each way to name a server, and one that names none.
        for guild in ["g1", "g2"] {
            for sql in [
                "INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, created_at) VALUES ('log-m-' || $1, $1, 'c', 'u', 'n', false, '', '[]', 1)",
                "INSERT INTO turns (request_id, guild_id, channel_id, status, created_at, thread_id) VALUES ('log-t-' || $1, $1, 'c', 'delivered', 1, 't')",
                "INSERT INTO schedules (guild_id, channel_id, author_id, author_name, due_at, prompt, created_at) VALUES ($1, 'c', 'u', 'n', 1, 'log', 1)",
                "INSERT INTO events (at, event, line) SELECT 1, 'test.' || $1, line FROM (VALUES (jsonb_build_object('guild', $1)), (jsonb_build_object('channel', replace($1, 'g', 'test-'))),
                   (jsonb_build_object('request', 'log-t-' || $1)), (jsonb_build_object('message', 'log-m-' || $1)),
                   ((SELECT jsonb_build_object('schedule', max(id)) FROM schedules WHERE guild_id = $1))) lines (line)",
            ] {
                db.query(SqlAccess::Write, "imp.test", sql, &[guild]).await.unwrap();
            }
        }
        db.save_event(1, "test.nobody", "{}").await.unwrap();
        // Every table with a server's rows, and how many of them each server has.
        let tables = "SELECT c.table_name, c.column_name,
               (xpath('//n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I WHERE %I = %L', c.table_name, c.column_name, 'g1'), false, true, '')))[1]::text,
               (xpath('//n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I WHERE %I = %L', c.table_name, c.column_name, 'g2'), false, true, '')))[1]::text
             FROM information_schema.columns c JOIN information_schema.tables t USING (table_schema, table_name)
             WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE' AND c.column_name IN ('guild_id', 'guild') ORDER BY 1";
        let count = async || {
            let rows = db.query(SqlAccess::Read, "imp.test", tables, &[]).await.unwrap();
            rows.iter().map(|row| (text(row, 0), text(row, 2), text(row, 3))).collect::<Vec<_>>()
        };
        let before = count().await;
        assert!(before.len() > 15 && before.iter().any(|(table, ours, _)| table == "memories" && ours != "0"), "{before:?}");
        db.delete_server("g1").await.unwrap();
        for ((table, ours, others), (_, _, had)) in count().await.iter().zip(&before) {
            assert_eq!((ours.as_str(), others), ("0", had), "{table}");
        }
        let lines = "SELECT string_agg(event, ' ' ORDER BY event) FROM events WHERE event LIKE 'test.%'";
        let lines = text(&db.query(SqlAccess::Read, "imp.test", lines, &[]).await.unwrap()[0], 0);
        assert_eq!(lines, "test.g2 test.g2 test.g2 test.g2 test.g2 test.nobody");
        let left = "SELECT string_agg(name, ' ' ORDER BY name) FROM (
               SELECT 'state ' || id AS name FROM nanocode.states WHERE id LIKE 'test-%' UNION ALL SELECT 'owner ' || id FROM nanocode.owners WHERE id LIKE 'test-%'
               UNION ALL SELECT 'record ' || key FROM nanocode.records WHERE key LIKE 'test-%' UNION ALL SELECT 'head ' || workspace FROM workspaces.nanocode_workspace_heads WHERE workspace LIKE '/imp/test-%'
               UNION ALL SELECT 'blob ' || digest FROM workspaces.nanocode_workspace_blobs WHERE digest LIKE 'test-%') kept";
        // Records and files wait a day before they go, unless something still uses them.
        db.sweep().await.unwrap();
        assert!(text(&db.query(SqlAccess::Read, "imp.test", left, &[]).await.unwrap()[0], 0).contains("record test-own"));
        for sql in [
            "UPDATE nanocode.records SET orphaned = 1 WHERE orphaned IS NOT NULL",
            "UPDATE workspaces.nanocode_workspace_blobs SET orphaned = 1 WHERE orphaned IS NOT NULL",
        ] {
            db.query(SqlAccess::Write, "imp.test", sql, &[]).await.unwrap();
        }
        db.sweep().await.unwrap();
        let kept = text(&db.query(SqlAccess::Read, "imp.test", left, &[]).await.unwrap()[0], 0);
        assert_eq!(kept, "blob test-shared head /imp/test-2/1 owner test-2-1 record test-shared state test-2-1");
        db.delete_server("g2").await.unwrap();
        assert!(count().await.iter().all(|(_, ours, others)| ours == "0" && others == "0"));
    }

    #[test]
    fn database_round_trip() {
        let runtime = nanocode_executor::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let Some(db) = test_db().await else {
                eprintln!("IMP_TEST_DATABASE_URL is not set; skipping the database test");
                return;
            };
            crate::imprints::db::verify_publishing(&db).await;
            assert!(db.save_message(&message("1", "general", "board game night is on thursday", 1)).await.unwrap());
            crate::imprints::db::verify_revisions(&db).await;
            db.save_message(&message("2", "general", "lunch is at noon", 2)).await.unwrap();
            db.save_message(&message("3", "mods", "game night ban list", 3)).await.unwrap();
            let general = Readable::of(&["general"]);
            let ids = |found: Vec<(Message, String)>| found.into_iter().map(|(m, _)| m.id).collect::<Vec<_>>();

            let filter = |query| SearchFilter { limit: 10, query: Some(query), ..Default::default() };
            assert_eq!(ids(db.search(&general, &filter("game nights")).await.unwrap()), ["1"]);

            assert!(!db.save_message(&message("1", "general", "board game night moved to friday", 1)).await.unwrap());
            // A later part of a reply is linked to the one before it whether Discord's echo of it is saved first or last.
            let part = |reply_to: Option<&str>| Message { reply_to: reply_to.map(Into::into), ..message("2", "general", "lunch is at noon", 2) };
            for saved in [part(Some("1")), part(None)] {
                db.save_message(&saved).await.unwrap();
                assert_eq!(db.message("g1", "2").await.unwrap().unwrap().reply_to.as_deref(), Some("1"));
            }
            assert!(db.search(&general, &filter("friday")).await.unwrap()[0].1.contains("**friday**"));
            assert!(db.search(&general, &filter("thursday")).await.unwrap().is_empty());

            let latest = SearchFilter { limit: 10, ..Default::default() };
            assert_eq!(ids(db.search(&general, &latest).await.unwrap()), ["2", "1"]);
            let by = |authors| SearchFilter { author_ids: Some(authors), limit: 1, ..Default::default() };
            let (sam, both) = (["u1".to_owned()], ["u2".to_owned(), "u1".to_owned()]);
            assert_eq!(ids(db.search(&general, &by(&sam)).await.unwrap()), ["2"], "the newest a person wrote here, not in mods");
            assert_eq!(ids(db.search(&general, &by(&both)).await.unwrap()), ["2"]);
            assert!(db.search(&general, &by(&both[..1])).await.unwrap().is_empty());
            let recent: Vec<_> = db.recent("g1", "general", Some(0), Some(5), 1).await.unwrap().into_iter().map(|m| m.id).collect();
            assert_eq!(recent, ["2"]);

            db.delete_message("g1", "1").await.unwrap();
            assert!(db.search(&general, &filter("friday")).await.unwrap().is_empty());

            let turn = PendingTurn {
                channel_id: "c".into(),
                guild_id: "g1".into(),
                images: vec!["data:x".into()],
                prompt: "hi".into(),
                request_id: "r".into(),
                thread_id: "t".into(),
            };
            assert!(db.start_turn(&turn, 1).await.unwrap());
            assert!(!db.start_turn(&turn, 1).await.unwrap(), "a turn starts once");
            let started = turn.clone();

            let winter = 1_765_216_620_000; // 2025-12-08T17:57:00Z
            assert_eq!(db.local(winter, "America/New_York").await.unwrap(), "Mon 2025-12-08 12:57 UTC-05:00");
            assert_eq!(db.local(winter, "Asia/Kolkata").await.unwrap(), "Mon 2025-12-08 23:27 UTC+05:30");
            assert_eq!(db.tomorrow_at_nine(winter, "America/New_York").await.unwrap(), 1_765_288_800_000); // 14:00Z
            // The clocks go forward overnight, so 9:00 AM comes an hour sooner.
            assert_eq!(db.tomorrow_at_nine(1_772_902_800_000, "America/New_York").await.unwrap(), 1_772_974_800_000);
            assert!(db.set_zone("g1", "u1", "Mars/Olympus", "set", 1).await.is_err());
            assert!(db.set_zone("g1", "u1", "EST", "set", 1).await.is_err());
            db.set_zone("g1", "u1", "Europe/London", "guess", 1).await.unwrap();
            db.set_zone("g1", "u1", "America/Chicago", "set", 2).await.unwrap();
            assert_eq!(db.zone("g1", "u1").await.unwrap(), Some(("America/Chicago".into(), "set".into())));
            db.clear_zone("g1", "u1").await.unwrap();
            assert_eq!(db.zone("g1", "u1").await.unwrap(), None);
            assert_eq!(db.pending_turns("g1").await.unwrap(), [turn]);
            db.finish_turn(&started, TurnStatus::Delivered, 2).await.unwrap();
            assert!(db.pending_turns("g1").await.unwrap().is_empty());
            assert_eq!(db.turn_status("g1", "r").await.unwrap(), Some(TurnStatus::Delivered));
            let refused = PendingTurn { request_id: "refused".into(), ..started.clone() };
            db.start_turn(&refused, 1).await.unwrap();
            db.fail_turn("g1", "refused", "HTTP 500").await.unwrap();
            db.undelivered_turn(&refused, "403 Missing Permissions", 2).await.unwrap();
            let unstarted = PendingTurn { request_id: "unstarted".into(), ..started };
            db.undelivered_turn(&unstarted, "403", 2).await.unwrap();
            assert_eq!(db.turn_thread("g1", "unstarted").await.unwrap().as_deref(), Some("t"));
            assert!(db.pending_turns("g1").await.unwrap().is_empty());
            assert_eq!(db.turn_status("g1", "refused").await.unwrap(), Some(TurnStatus::Undelivered));
            let errors =
                db.query(SqlAccess::Read, "imp.test_refused", "SELECT error FROM turns WHERE status = 'undelivered' ORDER BY request_id", &[]).await.unwrap();
            assert_eq!((errors[0][0].as_deref(), errors[1][0].as_deref()), (Some("HTTP 500; then 403 Missing Permissions"), Some("403")));
            db.note_tools("g1", "r", "exec,discord_ask").await.unwrap();
            db.note_tools("g1", "r", "web_search").await.unwrap();
            let tools = db.query(SqlAccess::Read, "imp.test_tools", "SELECT tools FROM turns WHERE request_id = 'r'", &[]).await.unwrap();
            assert_eq!(tools[0][0].as_deref(), Some("exec,discord_ask,web_search"));

            let mut reply = message("21", "general", "reply", 21);
            reply.reply_to = Some("20".into());
            let mut top = message("20", "general", "top", 20);
            top.reply_to = Some("missing".into());
            db.save_message(&top).await.unwrap();
            db.save_message(&reply).await.unwrap();
            let chain: Vec<_> = db.ancestors("g1", "21").await.unwrap().into_iter().map(|m| m.id).collect();
            assert_eq!(chain, ["21", "20"]);

            db.save_seen_at("g1", "c", 7).await.unwrap();
            assert_eq!(db.seen_at("g1", "c").await.unwrap(), Some(7));

            db.save_message(&message("10", "1001", "visible", 10)).await.unwrap();
            db.save_message(&message("11", "1002", "hidden", 11)).await.unwrap();
            db.save_channel("1001", "g1", "general", "text", None).await.unwrap();
            db.save_channel("1002", "g1", "mods", "text", None).await.unwrap();
            let allowed = Readable::of(&["1001"]);
            assert_eq!(db.message_in(&allowed, "10").await.unwrap().map(|m| m.id), Some("10".to_owned()));
            assert_eq!(db.message_in(&allowed, "11").await.unwrap(), None);
            assert_eq!(db.recent_in(&allowed, "1001", None, None, 5).await.unwrap().len(), 1);
            assert!(db.recent_in(&allowed, "1002", None, None, 5).await.unwrap().is_empty());
            let read = db.read_only(&allowed, "SELECT channel_id, count(*) AS n FROM messages GROUP BY 1").await.unwrap();
            assert_eq!(read.rows, [serde_json::json!({ "channel_id": "1001", "n": 1 })]);
            let names = db.read_only(&allowed, "SELECT name FROM channels").await.unwrap();
            assert_eq!(names.rows, [serde_json::json!({ "name": "general" })]);
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.messages").await.is_err());
            assert!(db.read_only(&allowed, "SELECT 1; RESET ROLE").await.is_err());
            let long = db.read_only(&allowed, "SELECT repeat('x', 100000) AS text").await.unwrap();
            assert_eq!(long.rows[0].as_str().map(str::len), Some(ROW_CHARS));
            // These run a query given as text, which could widen what the rest of the query reads.
            let widen = "select to_tsvector(set_config(''imp.channels'', ''1001,1002'', true))";
            for query in [
                format!("WITH w AS MATERIALIZED (SELECT count(*) AS n FROM ts_stat('{widen}')) SELECT m.content FROM w CROSS JOIN LATERAL (SELECT content FROM messages WHERE w.n >= 0) m"),
                "WITH w AS MATERIALIZED (SELECT ts_rewrite('a'::tsquery, 'select ''a''::tsquery, set_config(''imp.channels'', ''1001,1002'', true)::tsquery') AS q) SELECT m.content FROM w CROSS JOIN LATERAL (SELECT content FROM messages WHERE w.q IS NOT NULL) m".to_owned(),
            ] {
                assert!(db.read_only(&allowed, &query).await.is_err_and(|error| error.ends_with("is not allowed")), "{query}");
            }
            db.save_message(&message("12", "1002", "visible elsewhere", 12)).await.unwrap();
            let matched = db.read_only(&allowed, "SELECT message_id FROM matching('VISIB')").await.unwrap();
            assert_eq!(matched.rows, [serde_json::json!({ "message_id": "10" })]);
            let empty = db.read_only(&allowed, "SELECT * FROM messages WHERE false").await.unwrap();
            assert!(empty.rows.is_empty());

            db.save_event(5, "turn.failed", r#"{"event":"turn.failed","error":"402"}"#).await.unwrap();
            db.save_event(6, "turn.failed", &"x".repeat(ROW_CHARS + 10)).await.unwrap();
            let events =
                db.query(SqlAccess::Read, "imp.test_events", "SELECT line->>'error', length(line #>> '{}') FROM events ORDER BY at", &[]).await.unwrap();
            assert_eq!(events[0][0].as_deref(), Some("402"));
            assert_eq!(events[1][1].as_deref(), Some(ROW_CHARS.to_string().as_str()));
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.events").await.is_err());

            let plain = |text| NewMemory { text, aliases: &[], about: &[], join_only: false, sensitive: false, created_by: "u1" };
            let kept = db.remember("g1", "1001", &plain("pizza friday"), 1).await.unwrap();
            db.remember("g1", "1002", &plain("mods only"), 2).await.unwrap();
            let memories = db.memories(&allowed).await.unwrap();
            assert_eq!((memories.len(), memories[0].id.as_str(), memories[0].text.as_str()), (1, kept.as_str(), "pizza friday"));
            let aliases = ["the couch".to_owned(), "<:couch:42>".to_owned()];
            let about = ["7".to_owned()];
            let joke = NewMemory { text: "the couch saga", aliases: &aliases, about: &about, join_only: true, sensitive: true, created_by: "u2" };
            let joke = db.remember("g1", "1001", &joke, 3).await.unwrap();
            let memories = db.memories(&allowed).await.unwrap();
            let saved = &memories[1];
            assert_eq!(
                (saved.aliases.as_slice(), saved.about.as_slice(), saved.join_only, saved.sensitive),
                (aliases.as_slice(), about.as_slice(), true, true)
            );
            assert_eq!((saved.channel_id.as_str(), saved.created_by.as_str(), saved.created_at), ("1001", "u2", 3));
            assert!(db.forget(&joke, &allowed).await.unwrap());
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.memories").await.is_err());
            assert!(!db.forget(&kept, &Readable::of(&["1002"])).await.unwrap());
            assert!(db.forget(&kept, &allowed).await.unwrap());
            assert!(db.memories(&allowed).await.unwrap().is_empty());

            // Nicknames and zones make the roster: whoever named themselves first, then the most active.
            db.set_nicknames("g1", "u9", &["niner".to_owned()], 1).await.unwrap();
            db.set_zone("g1", "u1", "Europe/London", "set", 1).await.unwrap();
            let roster = db.roster("g1", 0, 10).await.unwrap();
            assert_eq!(roster[0], Member { user_id: "u9".into(), name: String::new(), nicknames: vec!["niner".into()], zone: None });
            assert_eq!(roster[1].zone, Some(("Europe/London".into(), "set".into())));
            db.set_nicknames("g1", "u9", &[], 2).await.unwrap();
            assert!(db.roster("g1", 0, 10).await.unwrap().iter().all(|member| member.user_id != "u9"));

            // Boundaries: a hold ends on its own, never shortens a lasting one, and lifting removes either.
            let hold = Boundary { user_id: "u1".into(), kind: Kind::NoReact, until: Some(100), created_by: "u1".into(), created_at: 1 };
            assert_eq!(db.set_boundary("g1", &hold).await.unwrap(), Some(100));
            assert_eq!(db.set_boundary("g1", &Boundary { until: Some(50), ..hold.clone() }).await.unwrap(), Some(100));
            assert_eq!(db.boundaries("g1", &["u1".to_owned()], 99).await.unwrap().len(), 1);
            assert!(db.boundaries("g1", &["u1".to_owned()], 100).await.unwrap().is_empty());
            assert_eq!(db.set_boundary("g1", &Boundary { until: None, ..hold.clone() }).await.unwrap(), None);
            assert_eq!(db.set_boundary("g1", &hold).await.unwrap(), None);
            db.set_boundary("g1", &Boundary { user_id: "u2".into(), kind: Kind::ProtectArt, ..hold.clone() }).await.unwrap();
            assert_eq!(db.boundaries("g1", &[], 0).await.unwrap().len(), 2);
            assert!(db.boundaries("g2", &[], 0).await.unwrap().is_empty());
            assert!(db.lift_boundary("g1", "u1", Kind::NoReact).await.unwrap());
            assert!(!db.lift_boundary("g1", "u1", Kind::NoReact).await.unwrap());
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.boundaries").await.is_err());

            let here = Readable::of(&["1001"]);
            let both = Readable::of(&["1001", "1002"]);
            let entry = |key: &str, value: &str, by: &str, at| Stored { key: key.into(), value: value.into(), updated_at: at, updated_by: by.into() };
            assert!(db.store_set("g1", "1001", &entry("bets/game", r#"{"sam":5}"#, "u1", 10), &here).await.unwrap());
            assert!(db.store_set("g1", "1001", &entry("bets/game", r#"{"sam":6}"#, "u2", 11), &here).await.unwrap());
            assert!(db.store_set("g1", "1002", &entry("bets/mods", "1", "u1", 12), &both).await.unwrap());
            assert!(db.store_set("g1", "1001", &entry("queue", "[]", "u1", 13), &here).await.unwrap());
            let got = db.store_get("g1", "bets/game", &here).await.unwrap().unwrap();
            assert_eq!((got.value.as_str(), got.updated_at, got.updated_by.as_str()), (r#"{"sam":6}"#, 11, "u2"));
            assert_eq!(db.store_get("g1", "bets/mods", &here).await.unwrap(), None);
            assert!(!db.store_set("g1", "1001", &entry("bets/mods", "2", "u1", 14), &here).await.unwrap());
            let listed: Vec<String> = db.store_list("g1", "bets/", &here).await.unwrap().into_iter().map(|kept| kept.key).collect();
            assert_eq!(listed, ["bets/game"]);
            assert_eq!(db.store_list("g1", "", &both).await.unwrap().len(), 3);
            assert!(!db.store_delete("g1", "bets/mods", &here).await.unwrap());
            assert!(db.store_delete("g1", "queue", &here).await.unwrap());
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.store").await.is_err());
            db.save_roster_seen("g1", "s", "a").await.unwrap();
            assert_eq!(db.roster_seen("g1", "s").await.unwrap(), "a");

            let servers = ["g1".to_owned()];
            let new = NewSchedule {
                guild: "g1",
                channel: "1001",
                author_id: "u1",
                author_name: "sam",
                due_at: 100,
                every_ms: Some(50),
                prompt: "standup",
                watch: None,
                expires_at: None,
                pings: "7 8",
                follow_up: false,
                post: false,
                on_message: None,
            };
            let id = db.add_schedule(&new, 1).await.unwrap();
            db.add_schedule(&NewSchedule { channel: "1002", due_at: 300, every_ms: None, ..new }, 1).await.unwrap();
            assert_eq!(db.schedules(&allowed).await.unwrap().len(), 1);
            let due = db.due_schedules(&servers, &[], 150).await.unwrap();
            assert_eq!((due.len(), due[0].every_ms, due[0].prompt.as_str()), (1, Some(50), "standup"));
            assert_eq!(due[0].pings, ["7", "8"]);
            assert!(db.due_schedules(&servers, &servers, 150).await.unwrap().is_empty(), "one that needs the model waits in a server that spent its limit");
            assert!(db.claim_schedule(&due[0], Some(200)).await.unwrap());
            assert!(!db.claim_schedule(&due[0], Some(200)).await.unwrap());
            assert!(db.due_schedules(&servers, &[], 150).await.unwrap().is_empty());
            let later = db.due_schedules(&servers, &[], 400).await.unwrap();
            assert_eq!(later.len(), 2);
            assert!(db.claim_schedule(&later[1], None).await.unwrap());
            assert!(!db.cancel_schedule(&id, &Readable::of(&["1002"])).await.unwrap());
            assert!(db.cancel_schedule(&id, &allowed).await.unwrap());
            assert!(db.due_schedules(&servers, &[], i64::MAX).await.unwrap().is_empty());
            let watch = crate::watch::Watch {
                url: "https://example.com/p".into(),
                path: Some("a.b".into()),
                op: crate::watch::Op::Above,
                value: Some("5".into()),
                template: None,
            };
            let id = db.add_schedule(&NewSchedule { watch: Some(&watch), expires_at: Some(900), ..new }, 1).await.unwrap();
            db.watched("g1", &id, "4").await.unwrap();
            let saved = db.due_schedules(&servers, &[], 150).await.unwrap().remove(0);
            assert_eq!((saved.watch.as_ref(), saved.last_value.as_deref(), saved.expires_at), (Some(&watch), Some("4"), Some(900)));
            assert!(db.end_schedule("g1", &id).await.unwrap());
            assert!(!db.end_schedule("g1", &id).await.unwrap());

            let report = db.save_feedback("g1", "1001", "u1", "r", "search misses threads", 1).await.unwrap();
            let newer = db.save_feedback("g1", "1001", "u1", "s", "second issue", 2).await.unwrap();
            let id = report.parse().unwrap();
            assert_eq!(db.follow_up_feedback(("g1", "1002"), id, "u2", "t", "outside channel", 3).await.unwrap(), None);
            assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "also on mobile", 3).await.unwrap(), Some((report.clone(), true)));
            db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "duplicate request", 4).await.unwrap();
            let ranked = db
                .query(
                    SqlAccess::Read,
                    "test.feedback_order",
                    "SELECT id::text, updated_at::text FROM feedback_activity f WHERE f.resolved IS NULL ORDER BY f.updated_at DESC, f.id DESC",
                    &[],
                )
                .await
                .unwrap();
            assert_eq!(ranked, vec![vec![Some(report.clone()), Some("3".into())], vec![Some(newer.clone()), Some("2".into())]]);

            assert_eq!(db.known_feedback(&allowed, 0).await.unwrap().iter().map(|(id, ..)| id.clone()).collect::<Vec<_>>(), [newer.clone(), report.clone()]);
            assert!(db.known_feedback(&Readable::of(&["1002"]), 0).await.unwrap().is_empty());
            let secret = db.save_feedback("g1", "1001", "u1", "r~p5_u1", "asked in private", 2).await.unwrap();
            assert_eq!(db.known_feedback(&allowed, 0).await.unwrap().len(), 2, "one made in private stays there");
            db.query(SqlAccess::Write, "imp.test", "DELETE FROM feedback WHERE id = $1::bigint", &[&secret]).await.unwrap();
            assert!(!db.resolve_feedback("g1", id, "1002", "wrong channel", 5).await.unwrap());
            assert!(db.resolve_feedback("g1", id, "1001", "fixed", 5).await.unwrap());
            assert_eq!(db.known_feedback(&allowed, 4).await.unwrap()[1].2.as_deref(), Some("fixed"));
            assert_eq!(db.known_feedback(&allowed, 5).await.unwrap().len(), 1, "one closed long ago can be reported again");
            assert!(!db.resolve_feedback("g1", id, "1001", "don't change the resolution", 6).await.unwrap());
            assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "retry from before resolution", 6).await.unwrap(), Some((report.clone(), true)));
            assert_eq!(db.follow_up_feedback(("g1", "1002"), id, "u2", "u", "outside channel", 6).await.unwrap(), None);
            let (related, appended) = db.follow_up_feedback(("g1", "1001"), id, "u1", "u", "new problem after the fix", 6).await.unwrap().unwrap();
            assert!(!appended);
            assert_ne!(related, report);
            assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "u", "duplicate new report", 7).await.unwrap(), Some((related.clone(), false)));

            let notes =
                db.query(SqlAccess::Read, "test.notes", "SELECT text FROM feedback_followups WHERE feedback_id = $1::bigint", &[&report]).await.unwrap();
            assert_eq!(notes.len(), 1);
            assert_eq!(text(&notes[0], 0), "also on mobile");
            let closed = db
                .query(SqlAccess::Read, "test.resolved", "SELECT resolved, updated_at::text FROM feedback_activity WHERE id=$1::bigint", &[&report])
                .await
                .unwrap();
            assert_eq!(closed, vec![vec![Some("fixed".into()), Some("5".into())]]);
            let successor = db
                .query(
                    SqlAccess::Read,
                    "test.related",
                    "SELECT id::text, text, updated_at::text FROM feedback_activity WHERE related_to=$1::bigint AND resolved IS NULL",
                    &[&report],
                )
                .await
                .unwrap();
            assert_eq!(successor, vec![vec![Some(related), Some("new problem after the fix".into()), Some("6".into())]]);
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback").await.is_err());
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback_followups").await.is_err());
            assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback_activity").await.is_err());

            let kept = db.remember("g1", "1001", &plain("taco tuesday"), 30).await.unwrap();

            // Every id above belongs to g1, so from g2 none of them finds anything, whatever channels g2 claims to read.
            let elsewhere = Readable::of(&["general", "1001", "1002"]).within("g2");
            assert_eq!(db.message("g2", "10").await.unwrap(), None);
            assert_eq!(db.message_in(&elsewhere, "10").await.unwrap(), None);
            assert_eq!(db.author("g2", "10").await.unwrap(), None);
            assert!(db.ancestors("g2", "21").await.unwrap().is_empty());
            assert!(db.recent("g2", "1001", None, None, 5).await.unwrap().is_empty());
            assert!(db.search(&elsewhere, &latest).await.unwrap().is_empty());
            assert!(db.search(&elsewhere, &filter("visible")).await.unwrap().is_empty());
            for query in ["SELECT * FROM messages", "SELECT * FROM channels", "SELECT * FROM matching('visib')"] {
                assert!(db.read_only(&elsewhere, query).await.unwrap().rows.is_empty(), "{query}");
            }
            db.delete_message("g2", "10").await.unwrap();
            assert!(db.message("g1", "10").await.unwrap().is_some());
            assert_eq!(db.turn_status("g2", "r").await.unwrap(), None);
            assert_eq!(db.turn_thread("g2", "r").await.unwrap(), None);
            assert_eq!((db.seen_at("g2", "c").await.unwrap(), db.roster_seen("g2", "s").await.unwrap()), (None, String::new()));
            assert_eq!(db.zone("g2", "u1").await.unwrap(), None);
            db.clear_zone("g2", "u1").await.unwrap();
            assert!(db.zone("g1", "u1").await.unwrap().is_some());
            assert!(db.memories(&elsewhere).await.unwrap().is_empty());
            assert!(!db.forget(&kept, &elsewhere).await.unwrap());
            assert_eq!(db.store_get("g2", "bets/game", &here.clone().within("g2")).await.unwrap(), None);
            assert_eq!(db.follow_up_feedback(("g2", "1001"), id, "u1", "v", "from elsewhere", 8).await.unwrap(), None);
            let id = db.add_schedule(&new, 1).await.unwrap();
            assert!(db.schedules(&elsewhere).await.unwrap().is_empty());
            assert!(!db.cancel_schedule(&id, &elsewhere).await.unwrap());
            assert!(!db.end_schedule("g2", &id).await.unwrap());
            assert!(db.due_schedules(&["g2".to_owned()], &[], i64::MAX).await.unwrap().is_empty());
            assert_eq!(db.due_schedules(&servers, &[], i64::MAX).await.unwrap().len(), 1);

            // Each server's settings are its own.
            db.add_server("g1").await.unwrap();
            db.add_server("g2").await.unwrap();
            db.save_admin_role("g1", "7").await.unwrap();
            assert_eq!((db.admin_role("g1").await.unwrap().as_str(), db.admin_role("g2").await.unwrap().as_str()), ("7", ""));
            // A server waits for approval, and the last word on whether imp is in it is Discord's.
            assert_eq!((db.server_joined("g2").await.unwrap(), db.server_joined("g3").await.unwrap()), (Some(false), None));
            assert!(db.approve_server("g2").await.unwrap() && !db.approve_server("g3").await.unwrap());
            assert!(!db.expire_server("g1").await.unwrap());
            assert_eq!((db.server_left("g1", 5).await.unwrap(), db.server_left("g1", 6).await.unwrap()), (Some(true), None));
            assert!(!db.approve_server("g1").await.unwrap());
            assert_eq!((db.removed_servers(5).await.unwrap(), db.removed_servers(6).await.unwrap()), (vec![], vec!["g1".to_owned()]));
            assert_eq!(db.server_joined("g1").await.unwrap(), Some(true));
            assert!(db.removed_servers(i64::MAX).await.unwrap().is_empty());
            // One turned off starts nothing it had waiting, and stays known as approved before.
            let waiting = "INSERT INTO turns (request_id, guild_id, channel_id, status, prompt, created_at, thread_id) VALUES ('w1', 'g1', 'c', 'pending', 'p', 9, 't'), ('w2', 'g2', 'c', 'pending', 'p', 9, 't')";
            db.query(SqlAccess::Write, "imp.test_waiting", waiting, &[]).await.unwrap();
            assert!(db.suspend_server("g1").await.unwrap() && !db.suspend_server("g1").await.unwrap() && !db.suspend_server("g3").await.unwrap());
            let left = "SELECT status, prompt FROM turns WHERE request_id IN ('w1', 'w2') ORDER BY request_id";
            let left = db.query(SqlAccess::Read, "imp.test_waiting_left", left, &[]).await.unwrap();
            assert_eq!(left, [[Some("undelivered".to_owned()), None], [Some("pending".to_owned()), Some("p".to_owned())]]);
            assert_eq!((db.server_left("g1", 5).await.unwrap(), db.server_joined("g1").await.unwrap()), (Some(true), Some(false)));
            assert!(db.approve_server("g1").await.unwrap() && db.suspend_server("g1").await.unwrap());

            verify_deletion(&db).await;
            verify_spend(&db).await;
            verify_transcript(&db).await;
        });
    }
}
