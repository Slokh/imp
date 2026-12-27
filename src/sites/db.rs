use nanocode::durability::{SqlAccess, SqlRow, SqlStatement};
use serde_json::Value;

use crate::db::Db;

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS site_guilds (
        guild TEXT PRIMARY KEY, subdomain TEXT NOT NULL UNIQUE, day DATE, published INTEGER NOT NULL DEFAULT 0
    )",
    "CREATE TABLE IF NOT EXISTS site_aliases (
        subdomain TEXT PRIMARY KEY, guild TEXT NOT NULL REFERENCES site_guilds(guild) ON DELETE CASCADE
    )",
    "CREATE TABLE IF NOT EXISTS sites (
        id TEXT PRIMARY KEY, guild TEXT NOT NULL REFERENCES site_guilds(guild), channel TEXT NOT NULL, chain TEXT NOT NULL, slug TEXT NOT NULL,
        UNIQUE (guild, slug)
    )",
    "ALTER TABLE sites DROP CONSTRAINT IF EXISTS sites_guild_channel_chain_key",
    "ALTER TABLE sites ADD COLUMN IF NOT EXISTS activity BOOLEAN NOT NULL DEFAULT FALSE",
    "ALTER TABLE sites ADD COLUMN IF NOT EXISTS hub_redirect BOOLEAN NOT NULL DEFAULT FALSE",
    "ALTER TABLE sites ADD COLUMN IF NOT EXISTS tile JSONB",
    "CREATE TABLE IF NOT EXISTS site_versions (
        site TEXT NOT NULL REFERENCES sites(id) ON DELETE CASCADE, version INTEGER NOT NULL, request TEXT NOT NULL UNIQUE,
        bytes INTEGER NOT NULL, files JSONB NOT NULL, last_error TEXT, error_at TIMESTAMPTZ,
        PRIMARY KEY (site, version)
    )",
    "ALTER TABLE site_versions ADD COLUMN IF NOT EXISTS metadata JSONB",
    "CREATE TABLE IF NOT EXISTS site_state (
        site TEXT NOT NULL REFERENCES sites(id) ON DELETE CASCADE, key TEXT NOT NULL, value JSONB NOT NULL,
        PRIMARY KEY (site, key)
    )",
    "CREATE TABLE IF NOT EXISTS site_progress (
        site TEXT NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
        player TEXT NOT NULL,
        value JSONB NOT NULL,
        PRIMARY KEY (site, player)
    )",
    "CREATE TABLE IF NOT EXISTS site_avatars (
        site TEXT NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
        player TEXT NOT NULL,
        avatar_hash TEXT NOT NULL,
        image TEXT NOT NULL,
        PRIMARY KEY (site, player)
    )",
];

#[derive(Clone)]

pub struct Site {
    pub id: String,
    pub subdomain: String,
    pub slug: String,
    pub activity: bool,
    pub hub_redirect: bool,
}

pub struct CatalogEntry {
    pub site: Site,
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

fn entry(row: &SqlRow, column: usize) -> &str {
    row.get(column).and_then(Option::as_deref).unwrap_or_default()
}

fn site(row: &SqlRow) -> Site {
    Site {
        id: entry(row, 0).into(),
        subdomain: entry(row, 1).into(),
        slug: entry(row, 2).into(),
        activity: entry(row, 3) == "true",
        hub_redirect: entry(row, 4) == "true",
    }
}

impl Db {
    pub async fn sites_signing_key(&self, candidate: &str) -> Result<String, String> {
        let rows = self
            .query(
                SqlAccess::Write,
                "sites.signing_key",
                "INSERT INTO settings (key, value) VALUES ('site_signing_key', $1)
                 ON CONFLICT (key) DO UPDATE SET key = EXCLUDED.key RETURNING value",
                &[candidate],
            )
            .await?;
        rows.first().map(|row| entry(row, 0).to_owned()).ok_or_else(|| "No site signing key".into())
    }

    pub async fn publish_site(&self, d: Draft<'_>, id: &str, default: &str) -> Result<Option<(Site, i32)>, String> {
        // Serialize a server's quota checks with its other publishes, before taking the next
        // statement's READ COMMITTED snapshot. Deletion cannot restore its daily quota.
        let bytes = d.bytes.to_string();
        let activity = d.activity.map(|v| if v { "true" } else { "false" }).unwrap_or_default();
        let saved = self
            .transaction(
                "sites.publish",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1753))", params: vec![d.guild] },
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(1754) WHERE NOT EXISTS (SELECT FROM site_guilds WHERE guild=$1)", params: vec![d.guild] },
                    SqlStatement {
                        sql: "INSERT INTO site_guilds (guild, subdomain)
                              SELECT $1, $2 WHERE NOT EXISTS (SELECT FROM site_aliases WHERE subdomain=$2)
                              ON CONFLICT (guild) DO NOTHING",
                        params: vec![d.guild, default],
                    },
                    SqlStatement {
                        sql: "WITH existing AS (
                                  SELECT id,hub_redirect FROM sites WHERE guild=$1 AND slug=$4
                              ), budget AS (
                                  UPDATE site_guilds g SET day = (now() AT TIME ZONE 'UTC')::date,
                                      published = CASE WHEN day = (now() AT TIME ZONE 'UTC')::date THEN published + 1 ELSE 1 END
                                  WHERE g.guild=$1 AND (day IS DISTINCT FROM (now() AT TIME ZONE 'UTC')::date OR published < 45)
                                    AND NOT EXISTS (SELECT FROM site_versions WHERE request=$6)
                                    AND NOT EXISTS (SELECT FROM existing WHERE hub_redirect)
                                    AND ((SELECT count(*) FROM sites WHERE guild=$1) < 36 OR EXISTS (SELECT FROM existing))
                                    AND (SELECT count(*) FROM site_versions v JOIN existing e ON e.id=v.site) < 60
                                    AND $8::integer + (SELECT COALESCE(sum(v.bytes), 0) FROM sites s
                                        JOIN site_versions v ON v.site=s.id WHERE s.guild=$1) <= 201326592
                                  RETURNING g.guild
                              ), created AS (
                                  INSERT INTO sites (id, guild, channel, chain, slug, activity)
                                  SELECT $5, guild, $2, $3, $4, COALESCE(NULLIF($9, '')::boolean, false)
                                  FROM budget WHERE NOT EXISTS (SELECT FROM existing) RETURNING id
                              ), updated AS (
                                  UPDATE sites s SET activity = NULLIF($9, '')::boolean FROM existing e, budget
                                  WHERE s.id=e.id AND $9 <> '' AND s.activity IS DISTINCT FROM NULLIF($9, '')::boolean
                              ), picked AS (
                                  SELECT id FROM created UNION ALL SELECT id FROM existing
                              )
                              INSERT INTO site_versions (site, version, request, files, bytes, metadata)
                              SELECT p.id, COALESCE((SELECT max(v.version) FROM site_versions v WHERE v.site=p.id),0)+1, $6, $7::jsonb, $8::integer, NULLIF($10, '')::jsonb
                              FROM picked p, budget",
                        params: vec![d.guild, d.channel, d.chain, d.slug, id, d.request, d.files, &bytes, activity, d.metadata],
                    },
                    SqlStatement {
                        sql: "SELECT s.id, g.subdomain, s.slug, s.activity::text, s.hub_redirect::text, v.version::text FROM site_versions v
                              JOIN sites s ON s.id=v.site JOIN site_guilds g ON g.guild=s.guild
                              WHERE v.request=$1 AND s.guild=$2 AND s.slug=$3",
                        params: vec![d.request, d.guild, d.slug],
                    },
                ],
            )
            .await?;
        Ok(saved.last().and_then(|rows| rows.first()).and_then(|row| Some((site(row), entry(row, 5).parse().ok()?))))
    }

    pub async fn site_open(&self, guild: &str, id: &str) -> Result<Option<Site>, String> {
        self.query(
            SqlAccess::Read,
            "sites.open",
            "SELECT s.id, g.subdomain, s.slug, s.activity::text, s.hub_redirect::text FROM sites s JOIN site_guilds g ON g.guild=s.guild WHERE s.id=$1 AND s.guild=$2",
            &[id, guild],
        )
        .await
        .map(|rows| rows.first().map(site))
    }

    pub async fn site_hub_redirect(&self, guild: &str, slug: &str, redirect: bool) -> Result<bool, String> {
        let rows = self
            .transaction(
                "sites.hub_redirect",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1753))", params: vec![guild] },
                    SqlStatement {
                        sql: "UPDATE sites SET hub_redirect=$3::boolean WHERE guild=$1 AND slug=$2 RETURNING id",
                        params: vec![guild, slug, if redirect { "true" } else { "false" }],
                    },
                ],
            )
            .await?;
        Ok(rows.last().is_some_and(|rows| !rows.is_empty()))
    }

    pub async fn site_is_hub_redirect(&self, guild: &str, slug: &str) -> Result<bool, String> {
        self.query(SqlAccess::Read, "sites.hub_redirect_status", "SELECT id FROM sites WHERE guild=$1 AND slug=$2 AND hub_redirect", &[guild, slug])
            .await
            .map(|rows| !rows.is_empty())
    }

    /// The card of one version, or the latest. The outer None means there is no such version.
    pub(super) async fn site_card(&self, id: &str, version: Option<i32>) -> Result<Option<Option<super::metadata::Card>>, String> {
        let version = version.map(|number| number.to_string()).unwrap_or_default();
        self.query(
            SqlAccess::Read,
            "sites.card",
            "SELECT metadata::text FROM site_versions WHERE site=$1 AND (NULLIF($2, '') IS NULL OR version=NULLIF($2, '')::integer)
             ORDER BY site_versions.version DESC LIMIT 1",
            &[id, &version],
        )
        .await
        .map(|rows| rows.first().map(|row| serde_json::from_str(entry(row, 0)).ok()))
    }

    /// Setting the same line again keeps who set it and when, so reopening an Imprint doesn't look like news.
    pub async fn set_site_tile(&self, id: &str, player: &str, text: &str, now: i64) -> Result<(), String> {
        self.query(
            SqlAccess::Write,
            "sites.set_tile",
            "UPDATE sites SET tile = CASE WHEN $3::text='' THEN NULL ELSE jsonb_build_object('text', $3::text, 'player', $2::text, 'at', $4::bigint) END
             WHERE id=$1 AND tile->>'text' IS DISTINCT FROM NULLIF($3::text, '')",
            &[id, player, text, &now.to_string()],
        )
        .await
        .map(|_| ())
    }

    pub async fn site_subdomain(&self, guild: &str, subdomain: &str) -> Result<(), String> {
        // Current names and aliases share a namespace. Lock in the same order as a first publish.
        let rows = self
            .transaction(
                "sites.subdomain",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1753))", params: vec![guild] },
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(1754)", params: vec![] },
                    SqlStatement {
                        sql: "WITH previous AS (
                                  SELECT subdomain FROM site_guilds WHERE guild=$1 AND subdomain<>$2
                              ), changed AS (
                                  INSERT INTO site_guilds (guild, subdomain)
                                  SELECT $1, $2 WHERE NOT EXISTS (SELECT FROM site_aliases WHERE subdomain=$2 AND guild<>$1)
                                  ON CONFLICT (guild) DO UPDATE SET subdomain=EXCLUDED.subdomain RETURNING guild
                              ), kept AS (
                                  INSERT INTO site_aliases (subdomain, guild) SELECT previous.subdomain, changed.guild FROM previous, changed
                                  ON CONFLICT (subdomain) DO NOTHING
                              )
                              SELECT guild FROM changed",
                        params: vec![guild, subdomain],
                    },
                ],
            )
            .await?;
        rows.last().and_then(|rows| rows.first()).map(|_| ()).ok_or_else(|| "That subdomain is already in use".into())
    }

    pub async fn site_delete(&self, label: Option<&str>, guild: &str, slug: &str) -> Result<bool, String> {
        self.query(
            SqlAccess::Write,
            "sites.delete",
            "DELETE FROM sites s USING site_guilds g WHERE s.guild=g.guild AND s.slug=$3
             AND CASE WHEN $1='' THEN s.guild=$2 ELSE g.subdomain=$1 END RETURNING s.id",
            &[label.unwrap_or_default(), guild, slug],
        )
        .await
        .map(|rows| !rows.is_empty())
    }

    pub async fn site_route(&self, subdomain: &str, slug: &str) -> Result<Option<Site>, String> {
        self.query(
            SqlAccess::Read,
            "sites.resolve",
            "SELECT s.id, g.subdomain, s.slug, s.activity::text, s.hub_redirect::text FROM sites s JOIN site_guilds g ON g.guild=s.guild
             WHERE s.slug=$2 AND (g.subdomain=$1 OR g.guild=(SELECT guild FROM site_aliases WHERE subdomain=$1))",
            &[subdomain, slug],
        )
        .await
        .map(|rows| rows.first().map(site))
    }

    /// Returns the owning guild and its current URL, including lookups through old aliases.
    pub async fn site_host(&self, subdomain: &str) -> Result<Option<(String, String)>, String> {
        self.query(
            SqlAccess::Read,
            "sites.host",
            "SELECT g.guild, g.subdomain FROM site_guilds g WHERE g.subdomain=$1 OR
             g.guild=(SELECT guild FROM site_aliases WHERE subdomain=$1)",
            &[subdomain],
        )
        .await
        .map(|rows| rows.first().map(|row| (entry(row, 0).to_owned(), entry(row, 1).to_owned())))
    }

    pub async fn site_hostname(&self, guild: &str) -> Result<Option<String>, String> {
        self.query(SqlAccess::Read, "sites.hostname", "SELECT subdomain FROM site_guilds WHERE guild=$1", &[guild])
            .await
            .map(|rows| rows.first().map(|row| entry(row, 0).to_owned()))
    }

    /// A revision wasn't asked for in a message, so the last version that was decides who sees the Imprint and when it last changed.
    pub async fn site_catalog(&self, guild: &str) -> Result<Vec<CatalogEntry>, String> {
        self.query(
            SqlAccess::Read,
            "sites.catalog",
            "SELECT s.id,g.subdomain,s.slug,s.activity::text,s.hub_redirect::text,s.channel,m.channel_id,v.version::text,CAST(GREATEST(m.created_at, (s.tile->>'at')::bigint) AS TEXT) AS updated_ms,v.metadata::text,s.tile->>'text',
                    (SELECT a.player FROM site_avatars a WHERE a.site=s.id AND a.player=s.tile->>'player')
             FROM sites s JOIN site_guilds g ON g.guild=s.guild
             JOIN LATERAL (SELECT version,metadata FROM site_versions WHERE site=s.id ORDER BY version DESC LIMIT 1) v ON TRUE
             JOIN LATERAL (SELECT request FROM site_versions WHERE site=s.id AND request NOT LIKE 'revision:%' ORDER BY version DESC LIMIT 1) asked ON TRUE
             JOIN messages m ON m.id=asked.request AND m.guild_id=s.guild
             WHERE s.guild=$1 AND NOT s.hub_redirect ORDER BY GREATEST(m.created_at, (s.tile->>'at')::bigint) DESC, s.slug",
            &[guild],
        )
        .await
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(CatalogEntry {
                        site: site(row),
                        origin: entry(row, 5).to_owned(),
                        latest: entry(row, 6).to_owned(),
                        version: entry(row, 7).parse().ok()?,
                        updated: entry(row, 8).parse().ok()?,
                        metadata: serde_json::from_str(entry(row, 9)).ok(),
                        tile: row.get(10).cloned().flatten().map(|text| Tile { text, face: row.get(11).cloned().flatten() }),
                    })
                })
                .collect()
        })
    }

    pub async fn published_in(&self, request: &str, guild: &str) -> Result<Option<Site>, String> {
        self.query(
            SqlAccess::Read,
            "sites.published_in",
            "SELECT s.id, g.subdomain, s.slug, s.activity::text, s.hub_redirect::text FROM sites s
             JOIN site_versions v ON v.site=s.id JOIN site_guilds g ON g.guild=s.guild WHERE v.request=$1 AND s.guild=$2",
            &[request, guild],
        )
        .await
        .map(|rows| rows.first().map(site))
    }

    pub async fn site_snapshot(&self, guild: &str, slug: &str) -> Result<Option<(i32, String)>, String> {
        self.query(
            SqlAccess::Read,
            "sites.snapshot",
            "SELECT version::text, files::text FROM sites s JOIN site_versions ON site_versions.site=s.id
             WHERE s.guild=$1 AND s.slug=$2 ORDER BY site_versions.version DESC LIMIT 1",
            &[guild, slug],
        )
        .await
        .map(|rows| rows.first().and_then(|row| Some((entry(row, 0).parse().ok()?, entry(row, 1).to_owned()))))
    }

    pub async fn site_file(&self, id: &str, version: Option<i32>, path: &str) -> Result<Option<(i32, String)>, String> {
        let version = version.map(|number| number.to_string()).unwrap_or_default();
        self.query(
            SqlAccess::Read,
            "sites.file",
            "SELECT version::text, files->>$3::text FROM site_versions WHERE site=$1 AND (NULLIF($2, '') IS NULL OR version=NULLIF($2, '')::integer)
             ORDER BY site_versions.version DESC LIMIT 1",
            &[id, &version, path],
        )
        .await
        .map(|rows| {
            let mut row = rows.into_iter().next()?.into_iter();
            Some((row.next()??.parse().ok()?, row.next()??))
        })
    }

    pub async fn site_state_keys(&self, id: &str) -> Result<Vec<String>, String> {
        self.query(SqlAccess::Read, "sites.state_keys", "SELECT key FROM site_state WHERE site=$1 ORDER BY key LIMIT 64", &[id])
            .await
            .map(|rows| rows.iter().map(|row| entry(row, 0).to_owned()).collect())
    }

    pub async fn site_state(&self, id: &str, key: Option<&str>) -> Result<Value, String> {
        let rows = self
            .query(
                SqlAccess::Read,
                "sites.state",
                "SELECT key, value::text FROM site_state WHERE site=$1 AND ($2='' OR key=$2) ORDER BY key",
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

    pub async fn set_site_state(&self, id: &str, key: &str, value: &str) -> Result<bool, String> {
        let rows = self
            .transaction(
                "sites.set_state",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1754))", params: vec![id] },
                    SqlStatement {
                        sql: "INSERT INTO site_state (site, key, value)
                              SELECT id, $2, $3::jsonb FROM sites WHERE id=$1
                              AND ((SELECT count(*) FROM site_state WHERE site=$1) < 64 OR EXISTS (SELECT FROM site_state WHERE site=$1 AND key=$2))
                              ON CONFLICT (site, key) DO UPDATE SET value=EXCLUDED.value RETURNING key",
                        params: vec![id, key, value],
                    },
                ],
            )
            .await?;
        Ok(rows.last().is_some_and(|rows| !rows.is_empty()))
    }

    pub async fn site_avatar(&self, site: &str, player: &str) -> Result<Option<(String, String)>, String> {
        let rows =
            self.query(SqlAccess::Read, "sites.avatar", "SELECT avatar_hash, image FROM site_avatars WHERE site=$1 AND player=$2", &[site, player]).await?;
        Ok(rows.first().map(|row| (entry(row, 0).to_owned(), entry(row, 1).to_owned())))
    }

    pub async fn set_site_avatar(&self, site: &str, player: &str, hash: &str, image: &str) -> Result<bool, String> {
        let rows = self
            .transaction(
                "sites.set_avatar",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1754))", params: vec![site] },
                    SqlStatement {
                        sql: "INSERT INTO site_avatars (site, player, avatar_hash, image)
                              SELECT id, $2, $3, $4 FROM sites WHERE id=$1
                              AND ((SELECT count(*) FROM site_avatars WHERE site=$1) < 64
                                   OR EXISTS (SELECT FROM site_avatars WHERE site=$1 AND player=$2))
                              ON CONFLICT (site, player) DO UPDATE SET avatar_hash=EXCLUDED.avatar_hash, image=EXCLUDED.image RETURNING player",
                        params: vec![site, player, hash, image],
                    },
                ],
            )
            .await?;
        Ok(rows.last().is_some_and(|rows| !rows.is_empty()))
    }

    pub async fn site_progress(&self, id: &str, player: &str) -> Result<Value, String> {
        let rows = self.query(SqlAccess::Read, "sites.progress", "SELECT value::text FROM site_progress WHERE site=$1 AND player=$2", &[id, player]).await?;
        rows.first().map_or(Ok(Value::Null), |row| serde_json::from_str(entry(row, 0)).map_err(|e| e.to_string()))
    }

    pub async fn set_site_progress(&self, id: &str, player: &str, value: &Value) -> Result<bool, String> {
        if value.is_null() {
            self.query(SqlAccess::Write, "sites.clear_progress", "DELETE FROM site_progress WHERE site=$1 AND player=$2", &[id, player]).await?;
            return Ok(true);
        }
        let serialized = value.to_string();
        let rows = self
            .transaction(
                "sites.set_progress",
                &[
                    SqlStatement { sql: "SELECT pg_advisory_xact_lock(hashtextextended($1, 1754))", params: vec![id] },
                    SqlStatement {
                        sql: "INSERT INTO site_progress (site, player, value)
                              SELECT id, $2, $3::jsonb FROM sites WHERE id=$1
                              AND ((SELECT count(*) FROM site_progress WHERE site=$1) < 64
                                   OR EXISTS (SELECT FROM site_progress WHERE site=$1 AND player=$2))
                              ON CONFLICT (site, player) DO UPDATE SET value=EXCLUDED.value RETURNING player",
                        params: vec![id, player, &serialized],
                    },
                ],
            )
            .await?;
        Ok(rows.last().is_some_and(|rows| !rows.is_empty()))
    }

    pub async fn report_site_error(&self, site: &str, version: i32, error: &str) -> Result<(), String> {
        let version = version.to_string();
        self.query(
            SqlAccess::Write,
            "sites.report_error",
            "UPDATE site_versions SET last_error=$3, error_at=now() WHERE site=$1
             AND version=$2::integer
             AND (error_at IS NULL OR error_at < now() - INTERVAL '1 minute')",
            &[site, &version, error],
        )
        .await
        .map(drop)
    }

    pub async fn site_errors(&self, guild: &str, slug: &str) -> Result<Vec<Value>, String> {
        self.query(
            SqlAccess::Read,
            "sites.errors",
            "SELECT version::text, v.last_error FROM sites s JOIN site_versions v ON s.id=v.site
             WHERE s.guild=$1 AND s.slug=$2 AND v.last_error IS NOT NULL ORDER BY v.version DESC LIMIT 5",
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

    let order = format!("{guild}.first");
    let (first, version) = db.publish_site(draft(&guild, &order, 4 * 1024 * 1024), &guild, &hostname).await.unwrap().unwrap();
    assert_eq!(version, 1);
    let renamed = format!("{hostname}-renamed");
    db.site_subdomain(&guild, &renamed).await.unwrap();
    assert_eq!(db.site_route(&hostname, "toy").await.unwrap().unwrap().subdomain, renamed);
    assert!(db.site_subdomain(&other, &hostname).await.is_err());
    assert!(db.publish_site(draft(&other, &order, 1), &other, &hostname).await.unwrap().is_none());
    db.site_subdomain(&guild, &hostname).await.unwrap();
    assert_eq!(db.site_route(&renamed, "toy").await.unwrap().unwrap().subdomain, hostname);
    assert_eq!(db.publish_site(draft(&guild, &order, 1), &other, &hostname).await.unwrap().unwrap().1, 1);
    assert!(!db.site_delete(None, &other, "toy").await.unwrap());
    assert!(db.site_delete(None, &guild, "toy").await.unwrap());

    for index in 1..45 {
        let request = format!("{guild}.{index}");
        let from_another_thread = Draft { channel: "another", chain: "new", ..draft(&guild, &request, 4 * 1024 * 1024) };
        let (site, version) = db.publish_site(from_another_thread, &other, &hostname).await.unwrap().unwrap();
        assert_eq!(site.id, other);
        assert_eq!(db.published_in(&request, &guild).await.unwrap().unwrap().id, site.id);
        assert!(db.published_in(&request, &hostname).await.unwrap().is_none());
        assert!(db.site_snapshot(&hostname, "toy").await.unwrap().is_none());
        assert_ne!(site.id, first.id);
        assert_eq!(version, index);
    }
    assert!(db.site_delete(None, &guild, "toy").await.unwrap());
    let request = format!("{guild}.over-quota");
    assert!(db.publish_site(draft(&guild, &request, 1), &other, &hostname).await.unwrap().is_none());

    // A separate server can hit the site-count bound before its daily bound.
    let count_guild = super::random::<12>().unwrap();
    let count_host = format!("{hostname}-count");
    for n in 0..36 {
        let slug = format!("page-{n}");
        let id = format!("{count_guild}.{n}");
        let page = Draft { slug: &slug, ..draft(&count_guild, &id, 1) };
        assert!(db.publish_site(page, &id, &count_host).await.unwrap().is_some());
    }
    let count_over = format!("{count_guild}.over");
    assert!(db.publish_site(draft(&count_guild, &count_over, 1), &count_over, &count_host).await.unwrap().is_none());
    let edit = Draft { slug: "page-0", ..draft(&count_guild, &count_over, 1) };
    assert_eq!(db.publish_site(edit, &count_over, &count_host).await.unwrap().unwrap().1, 2);

    // Measure the storage bound without allocating the payload bytes in the test.
    let storage_guild = super::random::<12>().unwrap();
    let storage_host = format!("{hostname}-storage");
    let storage_first = format!("{storage_guild}.first");
    let storage_over = format!("{storage_guild}.over");
    assert!(db.publish_site(draft(&storage_guild, &storage_first, 192 * 1024 * 1024), &storage_first, &storage_host).await.unwrap().is_some());
    assert!(db.publish_site(draft(&storage_guild, &storage_over, 1), &storage_first, &storage_host).await.unwrap().is_none());

    // The version bound survives a day rollover; a rollover only renews the daily allowance.
    let version_guild = super::random::<12>().unwrap();
    let version_host = format!("{hostname}-versions");
    for n in 1..=60 {
        if n == 31 {
            db.query(
                SqlAccess::Write,
                "sites.test_previous_day",
                "UPDATE site_guilds SET day=(now() AT TIME ZONE 'UTC')::date - 1 WHERE guild=$1",
                &[&version_guild],
            )
            .await
            .unwrap();
        }
        let request = format!("{version_guild}.{n}");
        assert_eq!(db.publish_site(draft(&version_guild, &request, 1), &version_guild, &version_host).await.unwrap().unwrap().1, n);
    }
    let version_over = format!("{version_guild}.over");
    assert!(db.publish_site(draft(&version_guild, &version_over, 1), &version_guild, &version_host).await.unwrap().is_none());
}

/// Needs message 1 of server g1, saved by the caller, as the one that asked for the Imprint.
#[cfg(test)]
pub async fn verify_revisions(db: &Db) {
    let guild = "g1";
    let host = format!("revised-{}", super::random::<9>().unwrap().replace(['_', '-'], "0").to_ascii_lowercase());
    let files = r#"{"index.html":"b25l","art/a.txt":"b25l"}"#;
    let draft = Draft { guild, channel: "general", chain: "chain", slug: "toy", request: "1", files, bytes: 6, activity: None, metadata: "" };
    let (first, _) = db.publish_site(draft, "revised", &host).await.unwrap().unwrap();
    db.set_site_state(&first.id, "best", "7").await.unwrap();
    let before = db.site_catalog(guild).await.unwrap().remove(0);

    let revised = super::revise(db, &host, "toy", true, r#"{"index.html":"dHdv"}"#).await.unwrap();
    assert_eq!((&revised["version"], &revised["activity"]), (&2.into(), &true.into()));
    let after = db.site_catalog(guild).await.unwrap().remove(0);
    assert_eq!((after.site.id.as_str(), after.version, after.site.activity), (first.id.as_str(), 2, true));
    assert_eq!((after.origin, after.latest, after.updated), (before.origin, before.latest, before.updated));
    assert_eq!(db.site_file(&first.id, None, "index.html").await.unwrap().unwrap(), (2, "dHdv".into()));
    assert_eq!(db.site_file(&first.id, None, "art/a.txt").await.unwrap().unwrap(), (2, "b25l".into()));
    assert_eq!(db.site_file(&first.id, Some(1), "index.html").await.unwrap().unwrap(), (1, "b25l".into()));
    assert_eq!(db.site_state(&first.id, Some("best")).await.unwrap(), Value::from(7));

    assert!(super::revise(db, &host, "missing", false, r#"{"index.html":"dHdv"}"#).await.is_err());
    for changes in [r#"{"../x":"dHdv"}"#, r#"{"v/1.txt":"dHdv"}"#, r#"{"index.html":"!"}"#, r#"{"imprint.json":"e30"}"#] {
        assert!(super::revise(db, &host, "toy", false, changes).await.is_err(), "{changes}");
    }
    assert!(db.site_delete(None, guild, "toy").await.unwrap());
}
