//! The maintainer's console: what imp spent and on what, every server it knows and what failed there, and turning one on or
//! off. To anyone else it is a page that doesn't exist. It never shows what anyone said.

mod bills;
mod spend;

use std::{collections::BTreeMap, sync::Arc};

use nanocode::durability::{SqlAccess, SqlRow};
use nanocode_http::{
    Method, StatusCode as Status,
    server::{Reply, Request},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{WEB, failure, json_reply, library, missing, read_json, typed, web};
use crate::{agent::now, app::App, db::Db, imprints::Imprints, servers};

const DAY: i64 = 24 * 3_600_000;
/// How far back failures are kept (events in db.rs).
const FAILURES: i64 = 30 * DAY;

const PROVIDERS: &str = "/api/console/providers";

pub(super) fn owns(path: &str) -> bool {
    matches!(path, "/console" | "/console.css" | "/console.mjs" | "/api/console" | PROVIDERS)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Order {
    server: String,
    action: Action,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Approve,
    Suspend,
}

pub(super) async fn serve(app: &Arc<App>, imprints: &Imprints, request: Request) -> Result<Reply, String> {
    let user = web::player(request.headers.get("cookie").and_then(|h| h.to_str().ok()), imprints, now() / 1000);
    if user != Some(app.config.maintainer) {
        return Ok(missing());
    }
    let path = request.target.split('?').next().unwrap_or_default();
    // A browser always sends its own origin with a POST, so no other page can send one here.
    let own = request.headers.get("origin").and_then(|h| h.to_str().ok()) == Some(WEB);
    match (&request.method, path) {
        (&Method::GET | &Method::HEAD, "/console") => Ok(typed(Status::OK, "text/html; charset=utf-8", include_str!("../launcher-ui/console.html"))),
        (&Method::GET | &Method::HEAD, "/console.css") => Ok(typed(Status::OK, "text/css; charset=utf-8", include_str!("../launcher-ui/console.css"))),
        (&Method::GET | &Method::HEAD, "/console.mjs") => Ok(typed(Status::OK, "text/javascript; charset=utf-8", include_str!("../launcher-ui/console.mjs"))),
        (&Method::GET, "/api/console") => Ok(json_reply(&view(app, &request.target).await?)),
        (&Method::GET, PROVIDERS) => Ok(json_reply(&bills::view(app).await?)),
        (&Method::POST, "/api/console") if own => {
            let order: Order = match read_json(request.body).await {
                Ok(order) => order,
                Err(status) => return Ok(failure(status, "Invalid request")),
            };
            let Ok(guild) = order.server.parse() else { return Ok(failure(Status::BAD_REQUEST, "Invalid request")) };
            let done = match order.action {
                Action::Approve => servers::approve(app, guild).await?,
                Action::Suspend => servers::suspend(app, guild).await?.then_some(()).ok_or("That server has changed. Reload to see it as it is now."),
            };
            Ok(match done {
                Ok(()) => json_reply(&view(app, &request.target).await?),
                Err(why) => failure(Status::CONFLICT, why),
            })
        }
        _ => Ok(missing()),
    }
}

async fn view(app: &App, target: &str) -> Result<Value, String> {
    let now = now();
    let today = now / DAY;
    let db = app.db();
    let mut view = spend::view(db, &spend::Range::of(target), today).await?;
    let failures = db.console_failures(&(now - FAILURES).to_string()).await?;
    let mut failed: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for row in &failures {
        failed.entry(cell(row, 0)).or_default().push(json!({ "event": cell(row, 1), "count": number(row, 2), "last": number(row, 3) }));
    }
    let known = db.console_servers().await?;
    let known = known.iter().map(|row| {
        let id = cell(row, 0);
        let removed = cell(row, 3).parse::<i64>().ok();
        let state = match (removed.is_some(), cell(row, 1), cell(row, 2)) {
            (true, ..) => "removed",
            (_, "true", _) => "approved",
            (_, _, "true") => "suspended",
            _ => "waiting",
        };
        json!({
            "id": id, "state": state, "about": library::identity(app, id.parse().unwrap_or_default()), "address": cell(row, 4),
            "goes": removed.map(|at| at + servers::KEPT), "failures": failed.remove(id).unwrap_or_default(),
        })
    });
    view["known"] = known.collect();
    view["today"] = (today * DAY).into();
    // What no server is known for: imp's own upkeep, and lines that don't say.
    view["failures"] = failed.into_values().flatten().collect();
    Ok(view)
}

fn cell(row: &SqlRow, index: usize) -> &str {
    row.get(index).and_then(Option::as_deref).unwrap_or_default()
}

fn number(row: &SqlRow, index: usize) -> i64 {
    cell(row, index).parse().unwrap_or_default()
}

impl Db {
    /// How often each kind of failure happened in each server. A log line names its server, channel, turn or
    /// schedule; one too long to keep whole is only its start, in a JSON string.
    async fn console_failures(&self, from: &str) -> Result<Vec<SqlRow>, String> {
        let sql = "SELECT coalesce(s.guild_id, ''), f.event, count(*)::text, max(at)::text
             FROM (SELECT e.at, e.event, coalesce(e.line->>'guild', c.guild_id, t.guild_id, p.guild_id) AS guild
                FROM events e
                LEFT JOIN channels c ON c.id = e.line->>'channel'
                LEFT JOIN turns t ON t.request_id = e.line->>'request'
                LEFT JOIN schedules p ON p.id::text = e.line->>'schedule'
                WHERE e.at >= $1::bigint AND (e.line ? 'error' OR (jsonb_typeof(e.line) = 'string' AND e.line #>> '{}' LIKE '%\"error\":%'))) f
             LEFT JOIN servers s ON s.guild_id = f.guild
             GROUP BY s.guild_id, f.event ORDER BY max(f.at) DESC";
        self.query(SqlAccess::Read, "imp.console_failures", sql, &[from]).await
    }

    async fn console_servers(&self) -> Result<Vec<SqlRow>, String> {
        let sql = "SELECT s.guild_id, s.approved::text, s.suspended::text, s.removed_at::text, COALESCE(i.vanity, i.subdomain)
             FROM servers s LEFT JOIN imprint_servers i ON i.guild = s.guild_id";
        self.query(SqlAccess::Read, "imp.console_servers", sql, &[]).await
    }
}
