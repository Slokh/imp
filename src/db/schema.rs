//! The tables, and the views of them that discord_sql reads.

pub(super) const SCHEMA: &[&str] = &[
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
    // Each person's IANA time zone in a server, set when they say it.
    "CREATE TABLE IF NOT EXISTS zones (guild_id TEXT NOT NULL, user_id TEXT NOT NULL, zone TEXT NOT NULL, updated_at BIGINT NOT NULL, PRIMARY KEY (guild_id, user_id))",
    // The zone of a server's people who set none; null for IMP_TIME_ZONE.
    "ALTER TABLE servers ADD COLUMN IF NOT EXISTS time_zone TEXT",
    "ALTER TABLE zones DROP COLUMN IF EXISTS source",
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
    // The emojis imp made, each offered only in the server it was made in.
    "CREATE TABLE IF NOT EXISTS emojis (emoji TEXT PRIMARY KEY, guild_id TEXT NOT NULL)",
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
