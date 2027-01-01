//! What imp remembers of a server and its members: memories, nicknames, boundaries and time zones.

use nanocode::durability::{SqlAccess, SqlRow};

use super::{Db, Result, array, number, text, value};

use crate::{
    discord::cache::Readable,
    memory::{Boundary, Kind, Member, Memory},
};

/// A memory to keep (see memory::Memory).
pub struct NewMemory<'a> {
    pub text: &'a str,
    pub aliases: &'a [String],
    pub about: &'a [String],
    pub join_only: bool,
    pub sensitive: bool,
    pub created_by: &'a str,
}

/// The columns to_memory reads.
macro_rules! select_memory {
    ($rest:literal) => {
        concat!("SELECT id::text, text, aliases, about, join_only::text, sensitive::text, channel_id, created_by, created_at::text FROM memories ", $rest)
    };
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

impl Db {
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
                 SELECT people.user_id, nicknames.nicknames, zones.zone FROM people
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
                zone: value(row, 2),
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

    /// A person's zone in a server, or the server's own when they set none, and whether it is theirs.
    pub async fn zone(&self, guild: &str, user: &str) -> Result<Option<(String, bool)>> {
        let sql = "SELECT zone, true::text FROM zones WHERE guild_id = $1 AND user_id = $2
             UNION ALL SELECT time_zone, false::text FROM servers WHERE guild_id = $1 AND time_zone IS NOT NULL
             ORDER BY 2 DESC LIMIT 1";
        let rows = self.query(SqlAccess::Read, "imp.zone", sql, &[guild, user]).await?;
        Ok(rows.first().map(|row| (text(row, 0), text(row, 1) == "true")))
    }

    /// Whether Postgres knows a zone name; one it doesn't is an error.
    async fn check_zone(&self, zone: &str, now: i64) -> Result<()> {
        let unknown = || format!("{zone} is not an IANA zone name such as America/Chicago or Europe/London");
        // Postgres reads UTC+5-style names backwards (POSIX), so only area/city names and UTC pass.
        if zone != "UTC" && !zone.contains('/') {
            return Err(unknown());
        }
        self.local(now, zone).await.map(drop).map_err(|_| unknown())
    }

    /// Keeps a person's zone; an unknown zone name is an error.
    pub async fn set_zone(&self, guild: &str, user: &str, zone: &str, now: i64) -> Result<()> {
        self.check_zone(zone, now).await?;
        self.execute(
            "imp.set_zone",
            "INSERT INTO zones (guild_id, user_id, zone, updated_at) VALUES ($1, $2, $3, $4::bigint)
             ON CONFLICT (guild_id, user_id) DO UPDATE SET zone = excluded.zone, updated_at = excluded.updated_at",
            &[guild, user, zone, &now.to_string()],
        )
        .await
    }

    /// Keeps the zone of a server's people who set none; an unknown zone name is an error.
    pub async fn set_server_zone(&self, guild: &str, zone: &str, now: i64) -> Result<()> {
        self.check_zone(zone, now).await?;
        self.execute("imp.set_server_zone", "UPDATE servers SET time_zone = $2 WHERE guild_id = $1", &[guild, zone]).await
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
}
