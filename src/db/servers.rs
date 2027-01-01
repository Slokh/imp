//! The servers imp is in, and deleting everything kept for one.

use nanocode::durability::{SqlAccess, SqlStatement};

use super::{Db, Result, text};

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
    "DELETE FROM emojis WHERE guild_id = $1",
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

impl Db {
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

    /// The emojis imp made in a server.
    pub async fn own_emojis(&self, guild: &str) -> Result<Vec<String>> {
        let rows = self.query(SqlAccess::Read, "imp.own_emojis", "SELECT emoji FROM emojis WHERE guild_id = $1 ORDER BY emoji", &[guild]).await?;
        Ok(rows.iter().map(|row| text(row, 0)).collect())
    }

    pub async fn save_emoji(&self, guild: &str, emoji: &str) -> Result<()> {
        self.execute("imp.save_emoji", "INSERT INTO emojis (emoji, guild_id) VALUES ($1, $2) ON CONFLICT DO NOTHING", &[emoji, guild]).await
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
}
