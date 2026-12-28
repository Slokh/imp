//! What the providers say they charged, beside what imp recorded, where a key imp already has can read it.

use std::time::Duration;

use nanocode::durability::SqlAccess;
use nanocode_http::Client;
use serde_json::{Value, json};

use crate::{app::App, db::Db, spend::exchange};

const TIMEOUT: Duration = Duration::from_secs(20);
/// What imp's own key has been charged.
const OPENROUTER: &str = "https://openrouter.ai/api/v1/key";

/// What was recorded for each provider in all, and with OpenRouter in the days, weeks and months (UTC) it counts in.
const RECORDED: &str = "WITH starts AS (
      SELECT name, (extract(epoch FROM date_trunc(name, now() AT TIME ZONE 'UTC')) * 1000)::bigint AS start FROM (VALUES ('day'), ('week'), ('month')) AS spans (name))
    SELECT jsonb_build_object(
      'providers', (SELECT coalesce(jsonb_agg(one), '[]') FROM (SELECT jsonb_build_object('name', provider, 'usd', coalesce(sum(usd), 0), 'unknown', count(*) - count(usd))
         FROM spend GROUP BY provider ORDER BY provider) AS rows (one)),
      'spans', (SELECT jsonb_object_agg(name, (SELECT jsonb_build_object('usd', coalesce(sum(usd), 0), 'unknown', count(*) - count(usd),
           'whole', start >= (SELECT min(at) FROM spend))
         FROM spend WHERE provider = 'openrouter' AND at >= start)) FROM starts))::text";

/// Mercator's own list of jobs, each beside the run recorded for it.
const JOBS: &str = "SELECT jsonb_build_object('since', min(j.at), 'jobs', count(*), 'charged', coalesce(sum(j.usd), 0),
      'recorded', coalesce(sum(s.usd), 0), 'missing', count(*) FILTER (WHERE s.call IS NULL AND j.usd > 0), 'missingUsd', coalesce(sum(j.usd) FILTER (WHERE s.call IS NULL), 0))::text
    FROM jsonb_to_recordset($1::jsonb) AS j (id TEXT, at BIGINT, usd DOUBLE PRECISION) LEFT JOIN spend s ON s.call = j.id AND s.kind = 'mercator'";

pub(super) async fn view(app: &App) -> Result<Value, String> {
    let recorded = one(app.db(), "imp.console_recorded", RECORDED, &[]).await?;
    Ok(json!({ "recorded": recorded, "openrouter": told(openrouter(app).await), "mercator": told(mercator(app).await) }))
}

/// Null when imp has no key for it.
fn told(answer: Option<Result<Value, String>>) -> Value {
    answer.map_or(Value::Null, |answer| answer.unwrap_or_else(|error| json!({ "error": error })))
}

async fn openrouter(app: &App) -> Option<Result<Value, String>> {
    let key = app.config.openrouter_key.as_ref()?;
    let read = async {
        let client = Client::builder().build().map_err(|error| error.to_string())?;
        let request = client.get(OPENROUTER).header("authorization", format!("Bearer {key}"));
        let (status, text) = exchange(request, TIMEOUT).await.map_err(|failed| failed.message)?;
        let used: Value = serde_json::from_str(&text).unwrap_or_default();
        let used = |span: &str| used["data"][format!("usage_{span}")].as_f64().ok_or(format!("it answered HTTP {status} without the key's usage"));
        Ok(json!({ "day": used("daily")?, "week": used("weekly")?, "month": used("monthly")? }))
    };
    Some(read.await)
}

async fn mercator(app: &App) -> Option<Result<Value, String>> {
    let mercator = app.mercator.get()?;
    let read = async {
        let jobs = nanocode_executor::timeout(TIMEOUT, mercator.jobs(app)).await.map_err(|_| "it took too long to answer")??;
        one(app.db(), "imp.console_jobs", JOBS, &[&Value::from(jobs).to_string()]).await
    };
    Some(read.await)
}

async fn one(db: &Db, operation: &'static str, sql: &'static str, params: &[&str]) -> Result<Value, String> {
    let rows = db.query(SqlAccess::Read, operation, sql, params).await?;
    serde_json::from_str(super::cell(&rows[0], 0)).map_err(|error| error.to_string())
}
