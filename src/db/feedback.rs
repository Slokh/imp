//! Reports people file about imp.

use nanocode::durability::{SqlAccess, SqlStatement};
use serde_json::Value;

use super::{Db, Result, array, cut, number, text};

use crate::discord::cache::Readable;

impl Db {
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
}
