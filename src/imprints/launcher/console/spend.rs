//! What imp spent, for the console. One statement reads the whole view, so every part adds up to the same total.

use nanocode::durability::SqlAccess;
use serde_json::{Value, json};

use super::DAY;
use crate::{
    db::Db,
    llm::{Usage, list_price},
};

macro_rules! sums {
    () => {
        "'usd', coalesce(sum(usd), 0), 'calls', count(*), 'unknown', count(*) - count(usd)"
    };
}

macro_rules! tokens {
    () => {
        "'input', coalesce(sum(input), 0), 'cached', coalesce(sum(cache_read), 0), 'written', coalesce(sum(cache_write), 0), 'output', coalesce(sum(output), 0)"
    };
}

/// Rows made from a subquery's one column, in its order.
macro_rules! list {
    ($($rows:expr),+) => {
        concat!("(SELECT coalesce(jsonb_agg(one), '[]') FROM (", $($rows),+, ") AS rows (one))")
    };
}

/// The name of whoever a request answers: a schedule's or a form's id says who, any other is a message.
macro_rules! who {
    ($request:literal) => {
        concat!(
            "(SELECT author_name FROM messages WHERE author_id = CASE
                WHEN ",
            $request,
            " LIKE 's%' THEN split_part(split_part(",
            $request,
            ", '.', 3), '_', 1)
                WHEN ",
            $request,
            " ~ '~[qpc]' THEN split_part(split_part(",
            $request,
            ", '~', 2), '_', 2)
                ELSE (SELECT author_id FROM messages WHERE id = split_part(",
            $request,
            ", '~', 1)) END
              ORDER BY created_at DESC LIMIT 1)"
        )
    };
}

/// The message to open, when a request or a reply chain is named for one.
macro_rules! message {
    ($id:literal) => {
        concat!("substring(split_part(", $id, ", '~', 1) FROM '^[1-9][0-9]*$')")
    };
}

/// The reply chains, or the turns, that cost most.
macro_rules! costliest {
    ($key:literal) => {
        list!(
            "SELECT top.sums || jsonb_build_object('server', top.guild_id, 'message', ",
            message!("top.key"),
            ", 'channelId', top.channel_id, 'channel', (SELECT name FROM channels WHERE id = top.channel_id), 'who', ",
            who!("top.first"),
            ", 'schedule', top.first LIKE 's%', 'kinds', kinds.kinds)
             FROM (SELECT ",
            $key,
            " AS key, max(guild_id) AS guild_id, max(channel_id) AS channel_id, (array_agg(request_id ORDER BY at))[1] AS first, sum(usd) AS usd,
                     jsonb_build_object('at', min(at), 'turns', count(DISTINCT request_id), 'tools', string_agg(DISTINCT tools, ','),
                       'models', jsonb_agg(DISTINCT model) FILTER (WHERE kind <> 'mercator' AND model IS NOT NULL), ",
            sums!(),
            ", ",
            tokens!(),
            ") AS sums
                   FROM paid WHERE ",
            $key,
            " IS NOT NULL GROUP BY 1 ORDER BY sum(usd) DESC NULLS LAST LIMIT 20) AS top
             JOIN (SELECT key, jsonb_object_agg(kind, usd) AS kinds FROM (SELECT ",
            $key,
            " AS key, kind, sum(usd) AS usd FROM paid GROUP BY 1, 2) AS each GROUP BY key) AS kinds ON kinds.key = top.key
             ORDER BY top.usd DESC NULLS LAST"
        )
    };
}

/// Paid calls from $1 on, in the server $2 or in all of them. A turn that published an Imprint counts toward it whole.
const SPENT: &str = concat!(
    "WITH paid AS MATERIALIZED (
       SELECT p.*, t.tools, t.error, substring(p.request_id FROM '^s([0-9]+)[.]') AS schedule, v.imprint, v.version,
         CASE WHEN v.imprint IS NOT NULL THEN 'imprint' WHEN p.request_id IS NULL THEN 'none' WHEN p.request_id LIKE 's%' THEN 'schedule'
              ELSE CASE substring(p.request_id FROM '~([a-z])') WHEN 'q' THEN 'ask' WHEN 'p' THEN 'ask' WHEN 'c' THEN 'change' WHEN 'a' THEN 'again' ELSE 'message' END
         END AS activity
       FROM spend p LEFT JOIN turns t ON t.request_id = p.request_id
       LEFT JOIN imprint_versions v ON v.request = split_part(p.request_id, '~', 1) AND 'publish' = ANY(string_to_array(t.tools, ','))
       WHERE p.at >= $1::bigint AND ($2 = '' OR p.guild_id = $2))
     SELECT jsonb_build_object(
       'since', (SELECT min(at) FROM spend),
       'total', (SELECT jsonb_build_object('turns', count(DISTINCT request_id), 'turnsUsd', coalesce(sum(usd) FILTER (WHERE request_id IS NOT NULL), 0),
           'failedUsd', coalesce(sum(usd) FILTER (WHERE error IS NOT NULL), 0), 'failed', count(DISTINCT request_id) FILTER (WHERE error IS NOT NULL), ",
    sums!(),
    ", ",
    tokens!(),
    ") FROM paid),
       'days', ",
    list!("SELECT jsonb_build_object('day', at / 86400000 * 86400000, ", sums!(), ") FROM paid GROUP BY at / 86400000 ORDER BY at / 86400000"),
    ", 'servers', ",
    list!("SELECT jsonb_build_object('server', guild_id, ", sums!(), ") FROM paid GROUP BY guild_id ORDER BY sum(usd) DESC NULLS LAST"),
    ", 'activities', ",
    list!("SELECT jsonb_build_object('name', activity, 'turns', count(DISTINCT request_id), ", sums!(), ") FROM paid GROUP BY activity ORDER BY sum(usd) DESC NULLS LAST"),
    ", 'kinds', ",
    list!("SELECT jsonb_build_object('name', kind, ", sums!(), ") FROM paid GROUP BY kind ORDER BY sum(usd) DESC NULLS LAST"),
    ", 'models', ",
    list!(
        "SELECT jsonb_build_object('provider', provider, 'model', CASE WHEN kind <> 'mercator' THEN model END,
           'replies', count(DISTINCT request_id) FILTER (WHERE kind = 'reply' AND usd IS NOT NULL), 'repliesUsd', coalesce(sum(usd) FILTER (WHERE kind = 'reply'), 0), ",
        sums!(),
        ", ",
        tokens!(),
        ") FROM paid GROUP BY provider, CASE WHEN kind <> 'mercator' THEN model END ORDER BY sum(usd) DESC NULLS LAST"
    ),
    ", 'bases', ",
    list!("SELECT jsonb_build_object('name', coalesce(basis, 'unknown'), ", sums!(), ") FROM paid GROUP BY basis ORDER BY sum(usd) DESC NULLS LAST"),
    ", 'channels', ",
    list!(
        "SELECT jsonb_build_object('server', p.guild_id, 'channelId', p.channel_id, 'channel', max(c.name), ",
        sums!(),
        ") FROM paid p LEFT JOIN channels c ON c.id = p.channel_id GROUP BY p.guild_id, p.channel_id ORDER BY sum(usd) DESC NULLS LAST"
    ),
    ", 'chains', ",
    costliest!("thread_id"),
    ", 'turns', ",
    costliest!("request_id"),
    ", 'imprints', ",
    list!(
        "SELECT jsonb_build_object('server', i.guild, 'name', i.slug, 'activity', i.activity, 'versions', count(DISTINCT version),
           'built', sum(usd) FILTER (WHERE version = 1), 'updated', sum(usd) FILTER (WHERE version > 1), 'last', max(at), ",
        sums!(),
        ") FROM paid JOIN imprints i ON i.id = paid.imprint GROUP BY i.id ORDER BY sum(usd) DESC NULLS LAST"
    ),
    ", 'schedules', ",
    list!(
        "SELECT top.sums || jsonb_build_object('server', top.guild_id, 'channelId', top.channel_id, 'channel', (SELECT name FROM channels WHERE id = top.channel_id), 'who', ",
        who!("top.first"),
        ", 'live', s.id IS NOT NULL, 'every', s.every_ms, 'watch', s.watch IS NOT NULL, 'trigger', s.on_message IS NOT NULL)
         FROM (SELECT schedule, guild_id, channel_id, min(request_id) AS first, sum(usd) AS usd,
                 jsonb_build_object('turns', count(DISTINCT request_id), 'at', min(at), 'last', max(at), ",
        sums!(),
        ") AS sums FROM paid WHERE schedule IS NOT NULL GROUP BY 1, 2, 3) AS top
         LEFT JOIN schedules s ON s.id::text = top.schedule AND s.guild_id = top.guild_id ORDER BY top.usd DESC NULLS LAST"
    ),
    ", 'endpoints', ",
    list!("SELECT jsonb_build_object('name', model, ", sums!(), ") FROM paid WHERE kind = 'mercator' GROUP BY model ORDER BY sum(usd) DESC NULLS LAST"),
    ", 'runs', ",
    list!(
        "SELECT jsonb_build_object('at', at, 'name', model, 'usd', usd, 'basis', basis, 'server', guild_id, 'channelId', channel_id,
           'channel', (SELECT name FROM channels WHERE id = channel_id), 'message', ",
        message!("request_id"),
        ", 'chain', ",
        message!("thread_id"),
        ") FROM paid WHERE kind = 'mercator' ORDER BY at DESC LIMIT 100"
    ),
    ")::text"
);

/// How many days a view covers, today in UTC included, and of which server. All time and every server when it doesn't say.
pub(super) struct Range {
    days: Option<i64>,
    server: String,
}

impl Range {
    pub(super) fn of(target: &str) -> Self {
        let query = target.split_once('?').map_or("", |(_, query)| query);
        let of = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')).unwrap_or_default();
        Self { days: of("days").parse().ok().filter(|days| *days > 0), server: of("server").to_owned() }
    }

    fn from(&self, today: i64) -> i64 {
        self.days.map_or(0, |days| (today - days + 1) * DAY)
    }
}

pub(super) async fn view(db: &Db, range: &Range, today: i64) -> Result<Value, String> {
    let from = range.from(today).to_string();
    let rows = db.query(SqlAccess::Read, "imp.console_spend", SPENT, &[&from, &range.server]).await?;
    let mut spent: Value = serde_json::from_str(super::cell(&rows[0], 0)).map_err(|error| error.to_string())?;
    for model in spent["models"].as_array_mut().into_iter().flatten() {
        model["parts"] = parts(model);
    }
    Ok(spent)
}

/// What a model's new input, cached input and output come to at list price: which of them to cut.
fn parts(model: &Value) -> Value {
    let count = |name: &str| model[name].as_u64().unwrap_or_default();
    let (cached, written) = (count("cached"), count("written"));
    let price = |usage| model["model"].as_str().and_then(|model| list_price(model, usage));
    json!({
        "input": price(Usage { input: count("input").saturating_sub(cached), cache_write: written, ..Usage::default() }),
        "cached": price(Usage { input: cached, cache_read: cached, ..Usage::default() }),
        "output": price(Usage { output: count("output"), ..Usage::default() }),
    })
}
