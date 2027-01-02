use std::collections::HashMap;

use nanocode::durability::{SqlAccess, SqlRow, SqlStatement};
use serde_json::Value;

use crate::{db::Db, discord::Id};

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS imprint_servers (
        guild TEXT PRIMARY KEY, subdomain TEXT NOT NULL UNIQUE
    )",
    // The subdomain is the server's id: random, so it says nothing of the server, and never changed. The vanity is the name its admins picked.
    "ALTER TABLE imprint_servers ALTER COLUMN subdomain SET DEFAULT 's-' || left(replace(gen_random_uuid()::text, '-', ''), 16), ADD COLUMN IF NOT EXISTS vanity TEXT UNIQUE",
    "CREATE TABLE IF NOT EXISTS imprints (
        id TEXT PRIMARY KEY, guild TEXT NOT NULL REFERENCES imprint_servers(guild), channel TEXT NOT NULL, chain TEXT NOT NULL, slug TEXT NOT NULL,
        activity BOOLEAN NOT NULL DEFAULT FALSE, tile JSONB,
        UNIQUE (guild, slug)
    )",
    "CREATE TABLE IF NOT EXISTS imprint_versions (
        imprint TEXT NOT NULL REFERENCES imprints(id) ON DELETE CASCADE, version INTEGER NOT NULL, request TEXT NOT NULL UNIQUE,
        bytes INTEGER NOT NULL, files JSONB NOT NULL, metadata JSONB, last_error TEXT, error_at TIMESTAMPTZ,
        PRIMARY KEY (imprint, version)
    )",
    "CREATE TABLE IF NOT EXISTS imprint_state (
        imprint TEXT NOT NULL REFERENCES imprints(id) ON DELETE CASCADE, key TEXT NOT NULL, value JSONB NOT NULL,
        PRIMARY KEY (imprint, key)
    )",
    "CREATE TABLE IF NOT EXISTS imprint_progress (
        imprint TEXT NOT NULL REFERENCES imprints(id) ON DELETE CASCADE,
        player TEXT NOT NULL,
        value JSONB NOT NULL,
        PRIMARY KEY (imprint, player)
    )",
    "CREATE TABLE IF NOT EXISTS imprint_avatars (
        imprint TEXT NOT NULL REFERENCES imprints(id) ON DELETE CASCADE,
        player TEXT NOT NULL,
        avatar_hash TEXT NOT NULL,
        image TEXT NOT NULL,
        PRIMARY KEY (imprint, player)
    )",
    // Who opened it signed in on each UTC day: the player's ID in that Imprint, not their Discord account.
    "CREATE TABLE IF NOT EXISTS imprint_opens (
        imprint TEXT NOT NULL REFERENCES imprints(id) ON DELETE CASCADE,
        day DATE NOT NULL DEFAULT (now() AT TIME ZONE 'UTC')::date,
        player TEXT NOT NULL,
        PRIMARY KEY (imprint, day, player)
    )",
];

#[derive(Clone)]
pub struct Imprint {
    pub id: String,
    pub subdomain: String,
    pub slug: String,
    pub activity: bool,
}

pub struct LibraryEntry {
    pub imprint: Imprint,
    pub origin: String,
    pub latest: String,
    pub version: i32,
    pub updated: i64,
    pub(super) metadata: Option<super::metadata::Card>,
    pub tile: Option<Tile>,
}

/// The line an Imprint last put on its tile, and the player it was set for when we have their picture.
pub struct Tile {
    pub text: String,
    pub face: Option<String>,
}

pub struct Draft<'a> {
    pub guild: &'a str,
    pub channel: &'a str,
    pub chain: &'a str,
    pub slug: &'a str,
    pub request: &'a str,
    pub files: &'a str,
    pub bytes: usize,
    pub activity: Option<bool>,
    pub metadata: &'a str,
}

/// The columns imprint() reads, first in the row, from imprints i and imprint_servers g.
macro_rules! select_imprint {
    ($rest:literal) => {
        concat!("SELECT i.id, COALESCE(g.vanity, g.subdomain), i.slug, i.activity::text", $rest)
    };
}

fn entry(row: &SqlRow, column: usize) -> &str {
    row.get(column).and_then(Option::as_deref).unwrap_or_default()
}

fn imprint(row: &SqlRow) -> Imprint {
    Imprint { id: entry(row, 0).into(), subdomain: entry(row, 1).into(), slug: entry(row, 2).into(), activity: entry(row, 3) == "true" }
}

impl Db {
    pub async fn signing_key(&self, candidate: &str) -> Result<String, String> {
        let rows = self
            .query(
                SqlAccess::Write,
                "imprints.signing_key",
                "INSERT INTO settings (key, value) VALUES ('imprint_signing_key', $1)
                 ON CONFLICT (key) DO UPDATE SET key = EXCLUDED.key RETURNING value",
                &[candidate],
            )
            .await?;
        rows.first().map(|row| entry(row, 0).to_owned()).ok_or_else(|| "No signing key".into())
    }

    pub async fn publish_imprint(&self, d: Draft<'_>, id: &str) -> Result<Option<(Imprint, i32)>, String> {
        // A server publishes one at a time, locked before the next statement takes its READ COMMITTED
        // snapshot, so two publishes of a name get their own version numbers. A message publishes once.
        let bytes = d.bytes.to_string();
        let activity = d.activity.map(|v| if v { "true" } else { "false" }).unwrap_or_default();
        let saved = self
            .transaction(
                "imprints.publish",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1753))", params: vec![d.guild] },
                    SqlStatement { sql: "INSERT INTO imprint_servers (guild) VALUES ($1) ON CONFLICT DO NOTHING", params: vec![d.guild] },
                    SqlStatement {
                        sql: "WITH existing AS (
                                  SELECT id FROM imprints WHERE guild=$1 AND slug=$4
                              ), allowed AS (
                                  SELECT $1 AS guild WHERE NOT EXISTS (SELECT FROM imprint_versions WHERE request=$6)
                              ), created AS (
                                  INSERT INTO imprints (id, guild, channel, chain, slug, activity)
                                  SELECT $5, guild, $2, $3, $4, COALESCE(NULLIF($9, '')::boolean, false)
                                  FROM allowed WHERE NOT EXISTS (SELECT FROM existing) RETURNING id
                              ), updated AS (
                                  UPDATE imprints i SET activity = NULLIF($9, '')::boolean FROM existing e, allowed
                                  WHERE i.id=e.id AND $9 <> '' AND i.activity IS DISTINCT FROM NULLIF($9, '')::boolean
                              ), picked AS (
                                  SELECT id FROM created UNION ALL SELECT id FROM existing
                              )
                              INSERT INTO imprint_versions (imprint, version, request, files, bytes, metadata)
                              SELECT p.id, COALESCE((SELECT max(v.version) FROM imprint_versions v WHERE v.imprint=p.id),0)+1, $6, $7::jsonb, $8::integer, NULLIF($10, '')::jsonb
                              FROM picked p, allowed",
                        params: vec![d.guild, d.channel, d.chain, d.slug, id, d.request, d.files, &bytes, activity, d.metadata],
                    },
                    SqlStatement {
                        sql: select_imprint!(", v.version::text FROM imprint_versions v
                              JOIN imprints i ON i.id=v.imprint JOIN imprint_servers g ON g.guild=i.guild
                              WHERE v.request=$1 AND i.guild=$2 AND i.slug=$3"),
                        params: vec![d.request, d.guild, d.slug],
                    },
                ],
            )
            .await?;
        Ok(saved.last().and_then(|rows| rows.first()).and_then(|row| Some((imprint(row), entry(row, 4).parse().ok()?))))
    }

    /// An Imprint and its server, when imp is on in that server; the lookups by address answer the same way.
    pub async fn imprint_open(&self, id: &str) -> Result<Option<(Id, Imprint)>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.open",
            select_imprint!(", i.guild FROM imprints i JOIN imprint_servers g ON g.guild=i.guild JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL WHERE i.id=$1"),
            &[id],
        )
        .await
        .map(|rows| rows.first().and_then(|row| Some((entry(row, 4).parse().ok()?, imprint(row)))))
    }

    /// The card of one version, or the latest. The outer None means there is no such version.
    pub(super) async fn imprint_card(&self, id: &str, version: Option<i32>) -> Result<Option<Option<super::metadata::Card>>, String> {
        let version = version.map(|number| number.to_string()).unwrap_or_default();
        self.query(
            SqlAccess::Read,
            "imprints.card",
            "SELECT metadata::text FROM imprint_versions WHERE imprint=$1 AND (NULLIF($2, '') IS NULL OR version=NULLIF($2, '')::integer)
             ORDER BY imprint_versions.version DESC LIMIT 1",
            &[id, &version],
        )
        .await
        .map(|rows| rows.first().map(|row| serde_json::from_str(entry(row, 0)).ok()))
    }

    /// Setting the same line again keeps who set it and when, so reopening an Imprint doesn't look like news.
    pub async fn set_imprint_tile(&self, id: &str, player: &str, text: &str, now: i64) -> Result<(), String> {
        self.query(
            SqlAccess::Write,
            "imprints.set_tile",
            "UPDATE imprints SET tile = CASE WHEN $3::text='' THEN NULL ELSE jsonb_build_object('text', $3::text, 'player', $2::text, 'at', $4::bigint) END
             WHERE id=$1 AND tile->>'text' IS DISTINCT FROM NULLIF($3::text, '')",
            &[id, player, text, &now.to_string()],
        )
        .await
        .map(|_| ())
    }

    /// Gives a server the name its admins picked, in place of any earlier one. False when another server has it.
    pub async fn set_imprint_vanity(&self, guild: &str, name: &str) -> Result<bool, String> {
        self.query(
            SqlAccess::Write,
            "imprints.set_vanity",
            "INSERT INTO imprint_servers (guild, vanity)
             SELECT $1, $2 WHERE NOT EXISTS (SELECT FROM imprint_servers WHERE $2 IN (subdomain, vanity) AND guild<>$1)
             ON CONFLICT (guild) DO UPDATE SET vanity=EXCLUDED.vanity RETURNING guild",
            &[guild, name],
        )
        .await
        .map(|rows| !rows.is_empty())
    }

    pub async fn imprint_address_taken(&self, name: &str) -> Result<bool, String> {
        let sql = "SELECT guild FROM imprint_servers WHERE $1 IN (subdomain, vanity)";
        self.query(SqlAccess::Read, "imprints.address_taken", sql, &[name]).await.map(|rows| !rows.is_empty())
    }

    /// An Imprint's id by its name in a server: the one at an address, or else this one.
    pub async fn imprint_named(&self, address: Option<&str>, guild: &str, slug: &str) -> Result<Option<String>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.named",
            "SELECT i.id FROM imprints i JOIN imprint_servers g ON g.guild=i.guild
             WHERE i.slug=$3 AND CASE WHEN $1='' THEN i.guild=$2 ELSE $1 IN (g.subdomain, g.vanity) END",
            &[address.unwrap_or_default(), guild, slug],
        )
        .await
        .map(|rows| rows.first().map(|row| entry(row, 0).to_owned()))
    }

    /// The server an Imprint is in.
    pub async fn imprint_owner(&self, id: &str) -> Result<Option<String>, String> {
        let sql = "SELECT guild FROM imprints WHERE id=$1";
        self.query(SqlAccess::Read, "imprints.owner", sql, &[id]).await.map(|rows| rows.first().map(|row| entry(row, 0).to_owned()))
    }

    pub async fn imprint_delete(&self, id: &str) -> Result<(), String> {
        self.query(SqlAccess::Write, "imprints.delete", "DELETE FROM imprints WHERE id=$1", &[id]).await.map(drop)
    }

    pub async fn imprint_route(&self, subdomain: &str, slug: &str) -> Result<Option<Imprint>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.resolve",
            select_imprint!(" FROM imprints i JOIN imprint_servers g ON g.guild=i.guild JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL WHERE i.slug=$2 AND $1 IN (g.subdomain, g.vanity)"),
            &[subdomain, slug],
        )
        .await
        .map(|rows| rows.first().map(imprint))
    }

    /// The server at an address, and its current one. Both its id and its name find it.
    pub async fn imprint_server(&self, address: &str) -> Result<Option<(String, String)>, String> {
        let sql =
            "SELECT guild, COALESCE(vanity, subdomain) FROM imprint_servers g JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL
             WHERE $1 IN (subdomain, vanity)";
        self.query(SqlAccess::Read, "imprints.server", sql, &[address])
            .await
            .map(|rows| rows.first().map(|row| (entry(row, 0).to_owned(), entry(row, 1).to_owned())))
    }

    /// A server's current address and its id, which it gets here if it has none yet.
    pub async fn imprint_address(&self, guild: &str) -> Result<(String, String), String> {
        let sql = "INSERT INTO imprint_servers (guild) VALUES ($1) ON CONFLICT (guild) DO UPDATE SET guild=EXCLUDED.guild
             RETURNING COALESCE(vanity, subdomain), subdomain";
        let rows = self.query(SqlAccess::Write, "imprints.address", sql, &[guild]).await?;
        rows.first().map(|row| (entry(row, 0).to_owned(), entry(row, 1).to_owned())).ok_or_else(|| "No address".into())
    }

    /// A revision wasn't asked for in a message, so the last version that was decides who sees the Imprint and when it last changed.
    pub async fn imprint_library(&self, guild: &str) -> Result<Vec<LibraryEntry>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.library",
            select_imprint!(", i.channel, m.channel_id, v.version::text, CAST(GREATEST(m.created_at, (i.tile->>'at')::bigint) AS TEXT) AS updated_ms, v.metadata::text, i.tile->>'text',
                    (SELECT a.player FROM imprint_avatars a WHERE a.imprint=i.id AND a.player=i.tile->>'player')
             FROM imprints i JOIN imprint_servers g ON g.guild=i.guild
             JOIN LATERAL (SELECT version,metadata FROM imprint_versions WHERE imprint=i.id ORDER BY version DESC LIMIT 1) v ON TRUE
             JOIN LATERAL (SELECT request FROM imprint_versions WHERE imprint=i.id AND request NOT LIKE 'revision:%' ORDER BY version DESC LIMIT 1) asked ON TRUE
             JOIN messages m ON m.id=asked.request AND m.guild_id=i.guild
             WHERE i.guild=$1 ORDER BY GREATEST(m.created_at, (i.tile->>'at')::bigint) DESC, i.slug"),
            &[guild],
        )
        .await
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(LibraryEntry {
                        imprint: imprint(row),
                        origin: entry(row, 4).to_owned(),
                        latest: entry(row, 5).to_owned(),
                        version: entry(row, 6).parse().ok()?,
                        updated: entry(row, 7).parse().ok()?,
                        metadata: serde_json::from_str(entry(row, 8)).ok(),
                        tile: row.get(9).cloned().flatten().map(|text| Tile { text, face: row.get(10).cloned().flatten() }),
                    })
                })
                .collect()
        })
    }

    pub async fn imprint_opened(&self, id: &str, player: &str) -> Result<(), String> {
        let sql = "INSERT INTO imprint_opens (imprint, player) SELECT id, $2 FROM imprints WHERE id=$1 ON CONFLICT DO NOTHING";
        self.query(SqlAccess::Write, "imprints.opened", sql, &[id, player]).await.map(drop)
    }

    /// How many people opened each of a server's Imprints: in all, on more than one day, and on each of the last 14 days it was opened.
    pub async fn imprint_openers(&self, guild: &str) -> Result<HashMap<String, Value>, String> {
        let sql = "SELECT i.id, jsonb_build_object(
                'all', (SELECT count(DISTINCT player) FROM imprint_opens WHERE imprint=i.id),
                'came_back', (SELECT count(*) FROM (SELECT 1 FROM imprint_opens WHERE imprint=i.id GROUP BY player HAVING count(*) > 1) AS back),
                'by_day', (SELECT jsonb_object_agg(day, people) FROM (SELECT day, count(*) AS people FROM imprint_opens WHERE imprint=i.id GROUP BY day ORDER BY day DESC LIMIT 14) AS days))::text
             FROM imprints i WHERE i.guild=$1 AND EXISTS (SELECT 1 FROM imprint_opens WHERE imprint=i.id)";
        let rows = self.query(SqlAccess::Read, "imprints.openers", sql, &[guild]).await?;
        Ok(rows.iter().filter_map(|row| Some((entry(row, 0).to_owned(), serde_json::from_str(entry(row, 1)).ok()?))).collect())
    }

    pub async fn published_in(&self, request: &str, guild: &str) -> Result<Option<Imprint>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.published_in",
            select_imprint!(
                " FROM imprints i
                 JOIN imprint_versions v ON v.imprint=i.id JOIN imprint_servers g ON g.guild=i.guild WHERE v.request=$1 AND i.guild=$2"
            ),
            &[request, guild],
        )
        .await
        .map(|rows| rows.first().map(imprint))
    }

    pub async fn imprint_snapshot(&self, guild: &str, slug: &str) -> Result<Option<(i32, String)>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.snapshot",
            "SELECT version::text, files::text FROM imprints i JOIN imprint_versions ON imprint_versions.imprint=i.id
             WHERE i.guild=$1 AND i.slug=$2 ORDER BY imprint_versions.version DESC LIMIT 1",
            &[guild, slug],
        )
        .await
        .map(|rows| rows.first().and_then(|row| Some((entry(row, 0).parse().ok()?, entry(row, 1).to_owned()))))
    }

    pub async fn imprint_file(&self, id: &str, version: Option<i32>, path: &str) -> Result<Option<(i32, String)>, String> {
        let version = version.map(|number| number.to_string()).unwrap_or_default();
        self.query(
            SqlAccess::Read,
            "imprints.file",
            "SELECT version::text, files->>$3::text FROM imprint_versions WHERE imprint=$1 AND (NULLIF($2, '') IS NULL OR version=NULLIF($2, '')::integer)
             ORDER BY imprint_versions.version DESC LIMIT 1",
            &[id, &version, path],
        )
        .await
        .map(|rows| {
            let mut row = rows.into_iter().next()?.into_iter();
            Some((row.next()??.parse().ok()?, row.next()??))
        })
    }

    pub async fn imprint_state_keys(&self, id: &str) -> Result<Vec<String>, String> {
        self.query(SqlAccess::Read, "imprints.state_keys", "SELECT key FROM imprint_state WHERE imprint=$1 ORDER BY key LIMIT 64", &[id])
            .await
            .map(|rows| rows.iter().map(|row| entry(row, 0).to_owned()).collect())
    }

    pub async fn imprint_state(&self, id: &str, key: Option<&str>) -> Result<Value, String> {
        let rows = self
            .query(
                SqlAccess::Read,
                "imprints.state",
                "SELECT key, value::text FROM imprint_state WHERE imprint=$1 AND ($2='' OR key=$2) ORDER BY key",
                &[id, key.unwrap_or_default()],
            )
            .await?;
        let entries: serde_json::Map<String, Value> = rows
            .iter()
            .map(|row| Ok((entry(row, 0).to_owned(), serde_json::from_str(entry(row, 1)).map_err(|e| e.to_string())?)))
            .collect::<Result<_, String>>()?;
        Ok(match key {
            Some(key) => entries.get(key).cloned().unwrap_or(Value::Null),
            None => Value::Object(entries),
        })
    }

    /// Saves one of an Imprint's capped rows, whose Imprint is the first parameter; false when it is gone or full.
    /// The Imprint's lock keeps writes at the same time from passing the cap together.
    async fn set_within_cap(&self, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<bool, String> {
        let lock = SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1754))", params: vec![params[0]] };
        let rows = self.transaction(operation, &[lock, SqlStatement { sql, params: params.to_vec() }]).await?;
        Ok(rows.last().is_some_and(|rows| !rows.is_empty()))
    }

    /// Sets a shared key, or removes it when the value is null, which is what reading a missing key gives.
    pub async fn set_imprint_state(&self, id: &str, key: &str, value: &Value) -> Result<bool, String> {
        if value.is_null() {
            self.query(SqlAccess::Write, "imprints.clear_state", "DELETE FROM imprint_state WHERE imprint=$1 AND key=$2", &[id, key]).await?;
            return Ok(true);
        }
        self.set_within_cap(
            "imprints.set_state",
            "INSERT INTO imprint_state (imprint, key, value)
             SELECT id, $2, $3::jsonb FROM imprints WHERE id=$1
             AND ((SELECT count(*) FROM imprint_state WHERE imprint=$1) < 64 OR EXISTS (SELECT FROM imprint_state WHERE imprint=$1 AND key=$2))
             ON CONFLICT (imprint, key) DO UPDATE SET value=EXCLUDED.value RETURNING key",
            &[id, key, &value.to_string()],
        )
        .await
    }

    pub async fn imprint_avatar(&self, id: &str, player: &str) -> Result<Option<(String, String)>, String> {
        let rows = self
            .query(SqlAccess::Read, "imprints.avatar", "SELECT avatar_hash, image FROM imprint_avatars WHERE imprint=$1 AND player=$2", &[id, player])
            .await?;
        Ok(rows.first().map(|row| (entry(row, 0).to_owned(), entry(row, 1).to_owned())))
    }

    pub async fn set_imprint_avatar(&self, id: &str, player: &str, hash: &str, image: &str) -> Result<bool, String> {
        self.set_within_cap(
            "imprints.set_avatar",
            "INSERT INTO imprint_avatars (imprint, player, avatar_hash, image)
             SELECT id, $2, $3, $4 FROM imprints WHERE id=$1
             AND ((SELECT count(*) FROM imprint_avatars WHERE imprint=$1) < 64
                  OR EXISTS (SELECT FROM imprint_avatars WHERE imprint=$1 AND player=$2))
             ON CONFLICT (imprint, player) DO UPDATE SET avatar_hash=EXCLUDED.avatar_hash, image=EXCLUDED.image RETURNING player",
            &[id, player, hash, image],
        )
        .await
    }

    pub async fn imprint_progress(&self, id: &str, player: &str) -> Result<Value, String> {
        let rows =
            self.query(SqlAccess::Read, "imprints.progress", "SELECT value::text FROM imprint_progress WHERE imprint=$1 AND player=$2", &[id, player]).await?;
        rows.first().map_or(Ok(Value::Null), |row| serde_json::from_str(entry(row, 0)).map_err(|e| e.to_string()))
    }

    pub async fn set_imprint_progress(&self, id: &str, player: &str, value: &Value) -> Result<bool, String> {
        if value.is_null() {
            self.query(SqlAccess::Write, "imprints.clear_progress", "DELETE FROM imprint_progress WHERE imprint=$1 AND player=$2", &[id, player]).await?;
            return Ok(true);
        }
        let serialized = value.to_string();
        self.set_within_cap(
            "imprints.set_progress",
            "INSERT INTO imprint_progress (imprint, player, value)
             SELECT id, $2, $3::jsonb FROM imprints WHERE id=$1
             AND ((SELECT count(*) FROM imprint_progress WHERE imprint=$1) < 64
                  OR EXISTS (SELECT FROM imprint_progress WHERE imprint=$1 AND player=$2))
             ON CONFLICT (imprint, player) DO UPDATE SET value=EXCLUDED.value RETURNING player",
            &[id, player, &serialized],
        )
        .await
    }

    pub async fn report_imprint_error(&self, id: &str, version: i32, error: &str) -> Result<(), String> {
        let version = version.to_string();
        self.query(
            SqlAccess::Write,
            "imprints.report_error",
            "UPDATE imprint_versions SET last_error=$3, error_at=now() WHERE imprint=$1
             AND version=$2::integer
             AND (error_at IS NULL OR error_at < now() - INTERVAL '1 minute')",
            &[id, &version, error],
        )
        .await
        .map(drop)
    }

    pub async fn imprint_errors(&self, guild: &str, slug: &str) -> Result<Vec<Value>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.errors",
            "SELECT version::text, v.last_error FROM imprints i JOIN imprint_versions v ON i.id=v.imprint
             WHERE i.guild=$1 AND i.slug=$2 AND v.last_error IS NOT NULL ORDER BY v.version DESC LIMIT 5",
            &[guild, slug],
        )
        .await
        .map(|rows| rows.iter().map(|row| serde_json::json!({ "version": entry(row, 0), "error": entry(row, 1) })).collect())
    }
}

#[cfg(test)]
pub async fn verify_publishing(db: &Db) {
    let guild = super::random::<12>().unwrap();
    let other = super::random::<12>().unwrap();
    let name = "synthetic-".to_owned() + &super::random::<9>().unwrap();
    fn draft<'a>(guild: &'a str, request: &'a str, bytes: usize) -> Draft<'a> {
        Draft { guild, channel: "test", chain: "chain", slug: "toy", request, files: "{}", bytes, activity: None, metadata: "" }
    }

    db.add_server(&guild).await.unwrap();
    let order = format!("{guild}.first");
    let (first, version) = db.publish_imprint(draft(&guild, &order, 4 * 1024 * 1024), &guild).await.unwrap().unwrap();
    assert_eq!(version, 1);
    let permanent = first.subdomain.clone();
    assert!(permanent.len() == 18 && super::label(&permanent) && !super::free_form(&permanent));
    assert!(db.imprint_route(&permanent, "toy").await.unwrap().is_none(), "a server waiting for approval serves nothing");
    assert!(db.approve_server(&guild).await.unwrap());
    let renamed = format!("{name}-renamed");
    for picked in [&renamed, &name] {
        assert!(!db.imprint_address_taken(picked).await.unwrap() && db.set_imprint_vanity(&guild, picked).await.unwrap());
        for address in [picked, &permanent] {
            let found = db.imprint_route(address, "toy").await.unwrap().unwrap();
            assert_eq!((&found.id, &found.subdomain), (&first.id, picked));
            assert_eq!(db.imprint_server(address).await.unwrap(), Some((guild.clone(), picked.clone())));
        }
    }
    assert!(db.imprint_route(&renamed, "toy").await.unwrap().is_none());
    let (_, others) = db.imprint_address(&other).await.unwrap();
    for taken in [&name, &permanent] {
        assert!(!db.set_imprint_vanity(&other, taken).await.unwrap() && db.imprint_address_taken(taken).await.unwrap());
    }
    assert!(!db.set_imprint_vanity(&guild, &others).await.unwrap());
    assert!(db.set_imprint_vanity(&other, &renamed).await.unwrap(), "a name left behind is free");
    assert_eq!(db.imprint_address(&other).await.unwrap(), (renamed, others));
    assert!(db.publish_imprint(draft(&other, &order, 1), &other).await.unwrap().is_none());
    assert_eq!(db.publish_imprint(draft(&guild, &order, 1), &other).await.unwrap().unwrap().1, 1);
    assert_eq!(db.imprint_named(None, &other, "toy").await.unwrap(), None);
    for address in [None, Some(name.as_str()), Some(permanent.as_str())] {
        assert_eq!(db.imprint_named(address, if address.is_some() { &other } else { &guild }, "toy").await.unwrap().as_ref(), Some(&first.id));
    }
    assert_eq!(db.imprint_owner(&first.id).await.unwrap().as_ref(), Some(&guild));
    db.imprint_delete(&first.id).await.unwrap();
    assert_eq!(db.imprint_owner(&first.id).await.unwrap(), None);

    for index in 1..3 {
        let request = format!("{guild}.{index}");
        let from_another_thread = Draft { channel: "another", chain: "new", ..draft(&guild, &request, 4 * 1024 * 1024) };
        let (imprint, version) = db.publish_imprint(from_another_thread, &other).await.unwrap().unwrap();
        assert_eq!(imprint.id, other);
        assert_eq!(db.published_in(&request, &guild).await.unwrap().unwrap().id, imprint.id);
        assert!(db.published_in(&request, &name).await.unwrap().is_none());
        assert!(db.imprint_snapshot(&name, "toy").await.unwrap().is_none());
        assert_ne!(imprint.id, first.id);
        assert_eq!(version, index);
    }
}

/// Needs message 1 of server g1, saved by the caller, as the one that asked for the Imprint.
#[cfg(test)]
pub async fn verify_revisions(db: &Db) {
    let guild = "g1";
    let files = r#"{"index.html":"b25l","art/a.txt":"b25l"}"#;
    let draft = Draft { guild, channel: "general", chain: "chain", slug: "toy", request: "1", files, bytes: 6, activity: None, metadata: "" };
    let (first, _) = db.publish_imprint(draft, "revised").await.unwrap().unwrap();
    let host = first.subdomain.as_str();
    db.add_server(guild).await.unwrap();
    db.approve_server(guild).await.unwrap();
    for n in 0..64 {
        assert!(db.set_imprint_state(&first.id, &format!("duel{n}"), &n.into()).await.unwrap());
    }
    assert!(!db.set_imprint_state(&first.id, "best", &7.into()).await.unwrap(), "no more than 64 keys");
    assert!(db.set_imprint_state(&first.id, "duel0", &Value::Null).await.unwrap());
    assert!(db.set_imprint_state(&first.id, "best", &7.into()).await.unwrap(), "null gives a key's place back");
    let before = db.imprint_library(guild).await.unwrap().remove(0);

    let revised = super::revise(db, host, "toy", true, r#"{"index.html":"dHdv"}"#).await.unwrap();
    assert_eq!((&revised["version"], &revised["activity"]), (&2.into(), &true.into()));
    let after = db.imprint_library(guild).await.unwrap().remove(0);
    assert_eq!((after.imprint.id.as_str(), after.version, after.imprint.activity), (first.id.as_str(), 2, true));
    assert_eq!((after.origin, after.latest, after.updated), (before.origin, before.latest, before.updated));
    assert_eq!(db.imprint_file(&first.id, None, "index.html").await.unwrap().unwrap(), (2, "dHdv".into()));
    assert_eq!(db.imprint_file(&first.id, None, "art/a.txt").await.unwrap().unwrap(), (2, "b25l".into()));
    assert_eq!(db.imprint_file(&first.id, Some(1), "index.html").await.unwrap().unwrap(), (1, "b25l".into()));
    assert_eq!(db.imprint_state(&first.id, Some("best")).await.unwrap(), Value::from(7));

    assert!(super::revise(db, host, "missing", false, r#"{"index.html":"dHdv"}"#).await.is_err());
    for changes in [r#"{"../x":"dHdv"}"#, r#"{"v/1.txt":"dHdv"}"#, r#"{"index.html":"!"}"#, r#"{"imprint.json":"e30"}"#] {
        assert!(super::revise(db, host, "toy", false, changes).await.is_err(), "{changes}");
    }

    assert!(db.imprint_openers(guild).await.unwrap().is_empty());
    for player in ["one", "one", "two"] {
        db.imprint_opened(&first.id, player).await.unwrap();
    }
    db.query(SqlAccess::Write, "test.opened", "INSERT INTO imprint_opens VALUES ($1, '2026-12-31', 'one')", &[&first.id]).await.unwrap();
    let opened = db.imprint_openers(guild).await.unwrap().remove(&first.id).unwrap();
    assert_eq!((&opened["all"], &opened["came_back"], &opened["by_day"]["2026-12-31"]), (&2.into(), &1.into(), &1.into()));
    assert_eq!(opened["by_day"].as_object().unwrap().values().filter_map(Value::as_i64).sum::<i64>(), 3, "once per person a day");
    db.imprint_delete(&first.id).await.unwrap();
}
