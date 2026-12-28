use nanocode::durability::{SqlAccess, SqlRow, SqlStatement};
use serde_json::Value;

use crate::db::Db;

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS imprint_servers (
        guild TEXT PRIMARY KEY, subdomain TEXT NOT NULL UNIQUE, day DATE, published INTEGER NOT NULL DEFAULT 0
    )",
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
        concat!("SELECT i.id, g.subdomain, i.slug, i.activity::text", $rest)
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

    pub async fn publish_imprint(&self, d: Draft<'_>, id: &str, default: &str) -> Result<Option<(Imprint, i32)>, String> {
        // Serialize a server's quota checks with its other publishes, before taking the next
        // statement's READ COMMITTED snapshot. Deletion cannot restore its daily quota.
        let bytes = d.bytes.to_string();
        let activity = d.activity.map(|v| if v { "true" } else { "false" }).unwrap_or_default();
        let saved = self
            .transaction(
                "imprints.publish",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1753))", params: vec![d.guild] },
                    SqlStatement {
                        sql: "INSERT INTO imprint_servers (guild, subdomain) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                        params: vec![d.guild, default],
                    },
                    SqlStatement {
                        sql: "WITH existing AS (
                                  SELECT id FROM imprints WHERE guild=$1 AND slug=$4
                              ), budget AS (
                                  UPDATE imprint_servers g SET day = (now() AT TIME ZONE 'UTC')::date,
                                      published = CASE WHEN day = (now() AT TIME ZONE 'UTC')::date THEN published + 1 ELSE 1 END
                                  WHERE g.guild=$1 AND (day IS DISTINCT FROM (now() AT TIME ZONE 'UTC')::date OR published < 45)
                                    AND NOT EXISTS (SELECT FROM imprint_versions WHERE request=$6)
                                    AND ((SELECT count(*) FROM imprints WHERE guild=$1) < 36 OR EXISTS (SELECT FROM existing))
                                    AND (SELECT count(*) FROM imprint_versions v JOIN existing e ON e.id=v.imprint) < 60
                                    AND $8::integer + (SELECT COALESCE(sum(v.bytes), 0) FROM imprints i
                                        JOIN imprint_versions v ON v.imprint=i.id WHERE i.guild=$1) <= 201326592
                                  RETURNING g.guild
                              ), created AS (
                                  INSERT INTO imprints (id, guild, channel, chain, slug, activity)
                                  SELECT $5, guild, $2, $3, $4, COALESCE(NULLIF($9, '')::boolean, false)
                                  FROM budget WHERE NOT EXISTS (SELECT FROM existing) RETURNING id
                              ), updated AS (
                                  UPDATE imprints i SET activity = NULLIF($9, '')::boolean FROM existing e, budget
                                  WHERE i.id=e.id AND $9 <> '' AND i.activity IS DISTINCT FROM NULLIF($9, '')::boolean
                              ), picked AS (
                                  SELECT id FROM created UNION ALL SELECT id FROM existing
                              )
                              INSERT INTO imprint_versions (imprint, version, request, files, bytes, metadata)
                              SELECT p.id, COALESCE((SELECT max(v.version) FROM imprint_versions v WHERE v.imprint=p.id),0)+1, $6, $7::jsonb, $8::integer, NULLIF($10, '')::jsonb
                              FROM picked p, budget",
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

    /// An Imprint in a server imp is on in; the lookups by address answer the same way.
    pub async fn imprint_open(&self, guild: &str, id: &str) -> Result<Option<Imprint>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.open",
            select_imprint!(" FROM imprints i JOIN imprint_servers g ON g.guild=i.guild JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL WHERE i.id=$1 AND i.guild=$2"),
            &[id, guild],
        )
        .await
        .map(|rows| rows.first().map(imprint))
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

    pub async fn set_imprint_address(&self, guild: &str, subdomain: &str) -> Result<(), String> {
        let rows = self
            .query(
                SqlAccess::Write,
                "imprints.set_address",
                "INSERT INTO imprint_servers (guild, subdomain)
                 SELECT $1, $2 WHERE NOT EXISTS (SELECT FROM imprint_servers WHERE subdomain=$2 AND guild<>$1)
                 ON CONFLICT (guild) DO UPDATE SET subdomain=EXCLUDED.subdomain RETURNING guild",
                &[guild, subdomain],
            )
            .await?;
        rows.first().map(|_| ()).ok_or_else(|| "That subdomain is already in use".into())
    }

    /// Starts a server's daily publish count over. Its other limits stay.
    pub async fn reset_published(&self, guild: &str) -> Result<(), String> {
        self.query(SqlAccess::Write, "imprints.reset_published", "UPDATE imprint_servers SET published = 0 WHERE guild=$1", &[guild]).await.map(drop)
    }

    pub async fn imprint_delete(&self, label: Option<&str>, guild: &str, slug: &str) -> Result<bool, String> {
        self.query(
            SqlAccess::Write,
            "imprints.delete",
            "DELETE FROM imprints i USING imprint_servers g WHERE i.guild=g.guild AND i.slug=$3
             AND CASE WHEN $1='' THEN i.guild=$2 ELSE g.subdomain=$1 END RETURNING i.id",
            &[label.unwrap_or_default(), guild, slug],
        )
        .await
        .map(|rows| !rows.is_empty())
    }

    pub async fn imprint_route(&self, subdomain: &str, slug: &str) -> Result<Option<Imprint>, String> {
        self.query(
            SqlAccess::Read,
            "imprints.resolve",
            select_imprint!(" FROM imprints i JOIN imprint_servers g ON g.guild=i.guild JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL WHERE i.slug=$2 AND g.subdomain=$1"),
            &[subdomain, slug],
        )
        .await
        .map(|rows| rows.first().map(imprint))
    }

    pub async fn imprint_server(&self, subdomain: &str) -> Result<Option<String>, String> {
        let sql = "SELECT guild FROM imprint_servers g JOIN servers s ON s.guild_id=g.guild AND s.approved AND s.removed_at IS NULL WHERE subdomain=$1";
        self.query(SqlAccess::Read, "imprints.server", sql, &[subdomain]).await.map(|rows| rows.first().map(|row| entry(row, 0).to_owned()))
    }

    pub async fn imprint_address(&self, guild: &str) -> Result<Option<String>, String> {
        self.query(SqlAccess::Read, "imprints.address", "SELECT subdomain FROM imprint_servers WHERE guild=$1", &[guild])
            .await
            .map(|rows| rows.first().map(|row| entry(row, 0).to_owned()))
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

    pub async fn set_imprint_state(&self, id: &str, key: &str, value: &str) -> Result<bool, String> {
        self.set_within_cap(
            "imprints.set_state",
            "INSERT INTO imprint_state (imprint, key, value)
             SELECT id, $2, $3::jsonb FROM imprints WHERE id=$1
             AND ((SELECT count(*) FROM imprint_state WHERE imprint=$1) < 64 OR EXISTS (SELECT FROM imprint_state WHERE imprint=$1 AND key=$2))
             ON CONFLICT (imprint, key) DO UPDATE SET value=EXCLUDED.value RETURNING key",
            &[id, key, value],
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
pub async fn verify_quota(db: &Db) {
    let guild = super::random::<12>().unwrap();
    let other = super::random::<12>().unwrap();
    let hostname = "synthetic-".to_owned() + &super::random::<9>().unwrap();
    fn draft<'a>(guild: &'a str, request: &'a str, bytes: usize) -> Draft<'a> {
        Draft { guild, channel: "test", chain: "chain", slug: "toy", request, files: "{}", bytes, activity: None, metadata: "" }
    }

    db.add_server(&guild).await.unwrap();
    let order = format!("{guild}.first");
    let (first, version) = db.publish_imprint(draft(&guild, &order, 4 * 1024 * 1024), &guild, &hostname).await.unwrap().unwrap();
    assert_eq!(version, 1);
    let renamed = format!("{hostname}-renamed");
    db.set_imprint_address(&guild, &renamed).await.unwrap();
    assert!(db.imprint_route(&renamed, "toy").await.unwrap().is_none(), "a server waiting for approval serves nothing");
    assert!(db.approve_server(&guild).await.unwrap());
    assert!(db.imprint_route(&hostname, "toy").await.unwrap().is_none());
    assert_eq!(db.imprint_route(&renamed, "toy").await.unwrap().unwrap().id, first.id);
    db.set_imprint_address(&guild, &hostname).await.unwrap();
    assert!(db.set_imprint_address(&other, &hostname).await.is_err());
    assert!(db.publish_imprint(draft(&other, &order, 1), &other, &hostname).await.unwrap().is_none());
    assert_eq!(db.publish_imprint(draft(&guild, &order, 1), &other, &hostname).await.unwrap().unwrap().1, 1);
    assert!(!db.imprint_delete(None, &other, "toy").await.unwrap());
    assert!(db.imprint_delete(None, &guild, "toy").await.unwrap());

    for index in 1..45 {
        let request = format!("{guild}.{index}");
        let from_another_thread = Draft { channel: "another", chain: "new", ..draft(&guild, &request, 4 * 1024 * 1024) };
        let (imprint, version) = db.publish_imprint(from_another_thread, &other, &hostname).await.unwrap().unwrap();
        assert_eq!(imprint.id, other);
        assert_eq!(db.published_in(&request, &guild).await.unwrap().unwrap().id, imprint.id);
        assert!(db.published_in(&request, &hostname).await.unwrap().is_none());
        assert!(db.imprint_snapshot(&hostname, "toy").await.unwrap().is_none());
        assert_ne!(imprint.id, first.id);
        assert_eq!(version, index);
    }
    assert!(db.imprint_delete(None, &guild, "toy").await.unwrap());
    let request = format!("{guild}.over-quota");
    assert!(db.publish_imprint(draft(&guild, &request, 1), &other, &hostname).await.unwrap().is_none());

    db.reset_published(&other).await.unwrap();
    assert!(db.publish_imprint(draft(&guild, &request, 1), &other, &hostname).await.unwrap().is_none());
    db.reset_published(&guild).await.unwrap();
    assert!(db.publish_imprint(draft(&guild, &request, 1), &other, &hostname).await.unwrap().is_some());

    // A separate server can hit the Imprint-count bound before its daily bound.
    let count_guild = super::random::<12>().unwrap();
    let count_host = format!("{hostname}-count");
    for n in 0..36 {
        let slug = format!("page-{n}");
        let id = format!("{count_guild}.{n}");
        let page = Draft { slug: &slug, ..draft(&count_guild, &id, 1) };
        assert!(db.publish_imprint(page, &id, &count_host).await.unwrap().is_some());
    }
    let count_over = format!("{count_guild}.over");
    assert!(db.publish_imprint(draft(&count_guild, &count_over, 1), &count_over, &count_host).await.unwrap().is_none());
    let edit = Draft { slug: "page-0", ..draft(&count_guild, &count_over, 1) };
    assert_eq!(db.publish_imprint(edit, &count_over, &count_host).await.unwrap().unwrap().1, 2);

    // Measure the storage bound without allocating the payload bytes in the test.
    let storage_guild = super::random::<12>().unwrap();
    let storage_host = format!("{hostname}-storage");
    let storage_first = format!("{storage_guild}.first");
    let storage_over = format!("{storage_guild}.over");
    assert!(db.publish_imprint(draft(&storage_guild, &storage_first, 192 * 1024 * 1024), &storage_first, &storage_host).await.unwrap().is_some());
    assert!(db.publish_imprint(draft(&storage_guild, &storage_over, 1), &storage_first, &storage_host).await.unwrap().is_none());

    // The version bound survives a day rollover; a rollover only renews the daily allowance.
    let version_guild = super::random::<12>().unwrap();
    let version_host = format!("{hostname}-versions");
    for n in 1..=60 {
        if n == 31 {
            db.query(
                SqlAccess::Write,
                "imprints.test_previous_day",
                "UPDATE imprint_servers SET day=(now() AT TIME ZONE 'UTC')::date - 1 WHERE guild=$1",
                &[&version_guild],
            )
            .await
            .unwrap();
        }
        let request = format!("{version_guild}.{n}");
        assert_eq!(db.publish_imprint(draft(&version_guild, &request, 1), &version_guild, &version_host).await.unwrap().unwrap().1, n);
    }
    let version_over = format!("{version_guild}.over");
    assert!(db.publish_imprint(draft(&version_guild, &version_over, 1), &version_guild, &version_host).await.unwrap().is_none());
}

/// Needs message 1 of server g1, saved by the caller, as the one that asked for the Imprint.
#[cfg(test)]
pub async fn verify_revisions(db: &Db) {
    let guild = "g1";
    let host = format!("revised-{}", super::random::<9>().unwrap().replace(['_', '-'], "0").to_ascii_lowercase());
    let files = r#"{"index.html":"b25l","art/a.txt":"b25l"}"#;
    let draft = Draft { guild, channel: "general", chain: "chain", slug: "toy", request: "1", files, bytes: 6, activity: None, metadata: "" };
    let (first, _) = db.publish_imprint(draft, "revised", &host).await.unwrap().unwrap();
    db.add_server(guild).await.unwrap();
    db.approve_server(guild).await.unwrap();
    db.set_imprint_state(&first.id, "best", "7").await.unwrap();
    let before = db.imprint_library(guild).await.unwrap().remove(0);

    let revised = super::revise(db, &host, "toy", true, r#"{"index.html":"dHdv"}"#).await.unwrap();
    assert_eq!((&revised["version"], &revised["activity"]), (&2.into(), &true.into()));
    let after = db.imprint_library(guild).await.unwrap().remove(0);
    assert_eq!((after.imprint.id.as_str(), after.version, after.imprint.activity), (first.id.as_str(), 2, true));
    assert_eq!((after.origin, after.latest, after.updated), (before.origin, before.latest, before.updated));
    assert_eq!(db.imprint_file(&first.id, None, "index.html").await.unwrap().unwrap(), (2, "dHdv".into()));
    assert_eq!(db.imprint_file(&first.id, None, "art/a.txt").await.unwrap().unwrap(), (2, "b25l".into()));
    assert_eq!(db.imprint_file(&first.id, Some(1), "index.html").await.unwrap().unwrap(), (1, "b25l".into()));
    assert_eq!(db.imprint_state(&first.id, Some("best")).await.unwrap(), Value::from(7));

    assert!(super::revise(db, &host, "missing", false, r#"{"index.html":"dHdv"}"#).await.is_err());
    for changes in [r#"{"../x":"dHdv"}"#, r#"{"v/1.txt":"dHdv"}"#, r#"{"index.html":"!"}"#, r#"{"imprint.json":"e30"}"#] {
        assert!(super::revise(db, &host, "toy", false, changes).await.is_err(), "{changes}");
    }
    assert!(db.imprint_delete(None, guild, "toy").await.unwrap());
}
