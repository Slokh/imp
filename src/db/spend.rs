//! What model calls and paid APIs cost, and the daily limits.

use std::collections::HashMap;

use nanocode::durability::SqlAccess;
use serde_json::Value;

use super::{Db, Result, text};

use crate::{
    llm::Usage,
    spend::{Call, DAY, Spend},
};

impl Db {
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

    /// What answering a message cost and what that is made of, for imp_debug, with any second try and the turn after a model switch. None when
    /// nothing was paid for it. What was asked about it from the Apps menu isn't counted: that can be private.
    pub async fn turn_cost(&self, guild: &str, channel: &str, request: &str) -> Result<Option<Value>> {
        const SQL: &str = "SELECT jsonb_build_object('usd', round(sum(usd)::numeric, 4), 'unknown', sum(unknown), 'parts', jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
               'kind', kind, 'model', model, 'calls', calls, 'usd', round(usd::numeric, 4), 'input', input, 'cached', cached, 'output', output)) ORDER BY usd DESC, kind, model))::text
             FROM (SELECT kind, model, count(*) AS calls, coalesce(sum(usd), 0) AS usd, count(*) - count(usd) AS unknown,
                     nullif(sum(input), 0) AS input, nullif(sum(cache_read), 0) AS cached, nullif(sum(output), 0) AS output FROM spend
                   WHERE guild_id = $1 AND channel_id = $2 AND (request_id = $3 OR request_id LIKE $3 || '~a%' OR request_id LIKE $3 || '~m%')
                   GROUP BY kind, model) AS parts HAVING count(*) > 0";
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
}
