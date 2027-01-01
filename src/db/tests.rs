use super::{turns::TRACE_TRANSCRIPT, *};

use crate::{
    discord::cache::Readable,
    llm::Usage,
    memory::{Boundary, Kind, Member},
    spend::{Call, Spend},
};

#[test]
fn arrays_quote_each_value() {
    assert_eq!(array(&["1".into(), "a\"b".into()]), "{\"1\",\"ab\"}");
    assert_eq!(array(&[]), "{}");
}

fn message(id: &str, channel: &str, content: &str, at: i64) -> Message {
    Message {
        attachments: Vec::new(),
        author_id: "u1".into(),
        author_name: "sam".into(),
        bot: false,
        channel_id: channel.into(),
        content: content.into(),
        created_at: at,
        guild_id: "g1".into(),
        id: id.into(),
        reply_to: None,
    }
}

async fn test_db() -> Option<Db> {
    let url = std::env::var("IMP_TEST_DATABASE_URL").ok()?;
    let (sql, options) = crate::postgres::sql(&url, "imp_test").await.expect("test database");
    let sql: Arc<dyn Sql> = Arc::new(sql);
    let reset = [SqlStatement { params: Vec::new(), sql: "DROP SCHEMA imp_test CASCADE" }, SqlStatement { params: Vec::new(), sql: "CREATE SCHEMA imp_test" }];
    sql.run(SqlAccess::Schema, "imp.test_reset", &reset).await.expect("reset");
    Some(Db::open(sql, options).await.expect("schema"))
}

/// What each kind of spend adds up to, in dollars to four places, with how it is known.
async fn spent(db: &Db, request: &str) -> Vec<String> {
    let sql = "SELECT concat_ws(' ', kind, coalesce(basis, 'unknown'), round(sum(usd)::numeric, 4), count(*)) FROM spend
               WHERE request_id = $1 GROUP BY kind, basis ORDER BY kind, basis";
    db.query(SqlAccess::Read, "imp.test_spent", sql, &[request]).await.unwrap().iter().map(|row| text(row, 0)).collect()
}

/// Totals are the sum of the calls through failures, retries, restarts, unknown prices and a deleted server.
async fn verify_spend(db: &Db) {
    use crate::spend::{Cost, Kind, OPENROUTER};
    let turn = |request: &str, guild: &str| PendingTurn {
        request_id: request.into(),
        guild_id: guild.into(),
        channel_id: "c".into(),
        thread_id: "t".into(),
        prompt: String::new(),
        images: Vec::new(),
    };
    let usage = Usage { input: 100, cache_read: 40, output: 10, ..Usage::default() };
    let save = async |spend: &Spend, id: &str, kind, usage, cost| {
        db.save_spend(spend, &Call { id: Some(id).filter(|id| !id.is_empty()), kind, provider: OPENROUTER, model: "m", usage, cost }, 86_400_123)
            .await
            .unwrap();
    };

    // A failed attempt and its retry both count, and an answer reported again after a restart counts once.
    let retried = Spend::new(db, &turn("retried", "g1"));
    save(&retried, "retried/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.10)).await;
    save(&retried, "retried/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.10)).await;
    save(&retried, "retried.g1/0/1/100-10", Kind::Reply, usage, Cost::Listed(0.30)).await;
    save(&retried, "", Kind::WebSearch, usage, Cost::Charged(0.05)).await;
    save(&retried, "", Kind::WebSearch, usage, Cost::Charged(0.05)).await;
    assert_eq!(spent(db, "retried").await, ["reply list 0.4000 2", "web_search charged 0.1000 2"]);

    // The provider's total for the retry replaces its list prices and nothing else, however often it is told.
    for _ in 0..2 {
        db.settle_spend(&retried, "retried.g1", (OPENROUTER, "m"), 0.25, 2).await.unwrap();
    }
    assert_eq!(spent(db, "retried").await, ["reply charged 0.2500 1", "reply list 0.1000 1", "web_search charged 0.1000 2"]);

    // What a run was charged beyond its known calls: the unknown call's, or a call nobody reported.
    let unknown = Spend::new(db, &turn("unknown", "g1"));
    save(&unknown, "unknown/0/1/100-10", Kind::Reply, usage, Cost::Charged(0.10)).await;
    save(&unknown, "unknown/compact1/0-0", Kind::Compaction, Usage::default(), Cost::Unknown).await;
    assert_eq!(spent(db, "unknown").await, ["compaction unknown 1", "reply charged 0.1000 1"]);
    db.settle_spend(&unknown, "unknown", (OPENROUTER, "m"), 0.16, 2).await.unwrap();
    assert_eq!(spent(db, "unknown").await, ["compaction charged 0.0600 1", "reply charged 0.1000 1"]);
    for _ in 0..2 {
        db.settle_spend(&unknown, "unknown", (OPENROUTER, "m"), 0.20, 2).await.unwrap();
    }
    assert_eq!(spent(db, "unknown").await, ["compaction charged 0.0600 1", "reply charged 0.1400 2"]);

    // A Mercator run whose answer was lost, then found, and then paid.
    let run = Spend::new(db, &turn("run", "g1"));
    save(&run, "key", Kind::Mercator, Usage::default(), Cost::Unknown).await;
    save(&run, "job", Kind::Mercator, Usage::default(), Cost::Quoted(0.50)).await;
    db.drop_unknown_spend("g1", "key").await.unwrap();
    db.pay_spend("g2", "job", 9.0).await.unwrap();
    db.pay_spend("g1", "job", 0.40).await.unwrap();
    assert_eq!(spent(db, "run").await, ["mercator charged 0.4000 1"]);
    assert!((db.mercator_spent_since(1).await.unwrap() - 0.40).abs() < 1e-9);

    // What a message cost takes in its second try, but not a private question about it, and only where it was asked.
    for (request, usd) in [("priced", 0.03), ("priced~a7", 0.02), ("priced~p8_9", 0.0)] {
        save(&Spend::new(db, &turn(request, "g3")), "", Kind::Reply, usage, Cost::Charged(usd)).await;
    }
    save(&Spend::new(db, &turn("priced", "g3")), "", Kind::Image, Usage::default(), Cost::Unknown).await;
    let cost = db.turn_cost("g3", "c", "priced").await.unwrap().unwrap();
    let parts = serde_json::json!([
        { "kind": "reply", "model": "m", "calls": 2, "usd": 0.05, "input": 200, "cached": 80, "output": 20 },
        { "kind": "image", "model": "m", "calls": 1, "usd": 0.0 },
    ]);
    assert_eq!(cost, serde_json::json!({ "usd": 0.05, "unknown": 1, "parts": parts }));
    for (guild, channel, request) in [("g1", "c", "priced"), ("g3", "elsewhere", "priced"), ("g3", "c", "free")] {
        assert_eq!(db.turn_cost(guild, channel, request).await.unwrap(), None);
    }
    db.query(SqlAccess::Write, "imp.test_unpriced", "DELETE FROM spend WHERE guild_id = $1", &["g3"]).await.unwrap();

    // Deleting a server keeps its dollars and days, and nothing that says whose they were.
    save(&Spend::new(db, &turn("other", "g2")), "", Kind::Image, Usage::default(), Cost::Unknown).await;
    // A server stops at its own limit, or at the one all share.
    db.add_server("g1").await.unwrap();
    db.add_server("g2").await.unwrap();
    let left = async |now| {
        let left = db.left_today(now).await.unwrap();
        ["g1", "g2"].map(|guild| (left[guild] * 1e4).round() / 1e4)
    };
    let sum = db.query(SqlAccess::Read, "test.sum", "SELECT sum(usd)::text FROM spend WHERE at >= 86400000", &[]).await.unwrap();
    let sum: f64 = text(&sum[0], 0).parse().unwrap();
    db.save_day_limit("g1", sum + 0.5).await.unwrap();
    assert_eq!(left(86_400_500).await, [0.5, 10.0]);
    db.save_day_limit("", sum + 0.25).await.unwrap();
    assert_eq!(left(86_400_500).await, [0.25, 0.25]);
    assert_eq!(left(2 * 86_400_000).await[1], ((sum + 0.25) * 1e4).round() / 1e4, "a new day starts from nothing");
    assert!(!db.save_day_limit("nowhere", 1.0).await.unwrap());

    let total = "SELECT round(sum(usd)::numeric, 4)::text, count(*)::text FROM spend";
    let before = db.query(SqlAccess::Read, "imp.test_total", total, &[]).await.unwrap();
    assert_eq!(before[0], [Some("1.0500".to_owned()), Some("9".to_owned())]);
    db.delete_server("g1").await.unwrap();
    assert_eq!(db.query(SqlAccess::Read, "imp.test_total", total, &[]).await.unwrap(), before);
    let named = "SELECT count(*)::text FROM spend WHERE guild_id IS NULL AND (num_nonnulls(channel_id, thread_id, request_id, model, input, cache_read, cache_write, output) > 0
                 OR at % 86400000 <> 0 OR length(call) <> 36)";
    assert_eq!(text(&db.query(SqlAccess::Read, "imp.test_named", named, &[]).await.unwrap()[0], 0), "0");
    assert_eq!(spent(db, "other").await, ["image unknown 1"]);
}

/// A transcript keeps the order things happened in, whatever ids their records got and whichever session holds them.
async fn verify_transcript(db: &Db) {
    crate::postgres::sessions(&std::env::var("IMP_TEST_DATABASE_URL").unwrap()).await.unwrap();
    let clear =
        "WITH gone AS (DELETE FROM nanocode.states WHERE id = 'test-told') DELETE FROM nanocode.records WHERE key LIKE '%test-told%' OR holder = 'test-told'";
    db.query(SqlAccess::Write, "imp.test", clear, &[]).await.unwrap();
    let save = async |key: &str, holder: &str, value: String| {
        let sql = "INSERT INTO nanocode.records (key, value, holder) VALUES ($1, $2, $3)";
        db.query(SqlAccess::Write, "imp.test", sql, &[key, &value, holder]).await.unwrap();
    };
    let said = |role: &str, text: &str| format!(r#"{{"role":"{role}","content":[{{"type":"text","text":{}}}]}}"#, Value::from(text));
    let prompt = said("user", r#"<message message_id="7"> long"#);
    let (start, end) = prompt.split_at(40);
    let hash = |letter: &str| format!("test-told{letter}{}", "0".repeat(54));
    save("test-told-shared", "test-other", format!("={}", said("assistant", "Done."))).await;
    save("test-told-early", "test-told", format!("={}", said("user", "before"))).await;
    save("test-told-second", "test-told", format!("={}", said("assistant", "Looking."))).await;
    save(&format!("c:{}", hash("a")), "test-told", start.into()).await;
    save(&format!("c:{}", hash("b")), "test-told", end.into()).await;
    save("test-told-prompt", "test-told", format!("%{}{}", hash("a"), hash("b"))).await;
    save("test-told-group", "test-told", r#"={"entries":["test-told-early","test-told-prompt"]}"#.into()).await;
    let head = r#"={"messages":{"tail":{"levels":[["test-told-group"]],"items":["test-told-second","test-told-shared"]}}}"#;
    save("test-told-head", "test-told", head.into()).await;
    save("test-told-unlisted", "test-told", format!("={}", said("user", "still running"))).await;
    let state = r#"{"nanocode_durable_state":{"latest_checkpoint":"test-told-head"}}"#;
    db.query(SqlAccess::Write, "imp.test", "INSERT INTO nanocode.states (id, revision, payload) VALUES ('test-told', '1', $1)", &[state]).await.unwrap();
    let rows = db.query(SqlAccess::Read, "imp.test", TRACE_TRANSCRIPT, &["test-told", "7"]).await.unwrap();
    let told: Vec<String> = rows.iter().map(|row| text(row, 1)).collect();
    assert_eq!(told, [r#"<message message_id="7"> long"#, "Looking.", "Done.", "still running"]);
    db.query(SqlAccess::Write, "imp.test", clear, &[]).await.unwrap();
}

/// Deleting a server leaves no row of its own in any table, and every row of the others.
async fn verify_deletion(db: &Db) {
    let url = std::env::var("IMP_TEST_DATABASE_URL").unwrap();
    crate::postgres::sessions(&url).await.unwrap();
    crate::postgres::workspaces(&url).await.unwrap();
    db.save_message(&Message { guild_id: "g2".into(), ..message("g2-1", "2001", "still here", 1) }).await.unwrap();
    db.save_channel("test-1", "g1", "general", "text", None).await.unwrap();
    db.save_channel("test-2", "g2", "general", "text", None).await.unwrap();
    for sql in [
        "INSERT INTO sessions (session, guild_id, seen_at) VALUES ('test-1-1', 'g1', 1), ('test-2-1', 'g2', 1)",
        "INSERT INTO nanocode.states (id, revision, payload) VALUES ('test-1-1', '1', ''), ('test-1-1:cells', '1', ''), ('test-2-1', '1', '')",
        "INSERT INTO nanocode.owners (id, owner, fence) VALUES ('test-1-1', 'o', 'f'), ('test-2-1', 'o', 'f')",
        "INSERT INTO nanocode.records (key, value, holder) VALUES ('test-own', '', NULL), ('test-held', '', 'test-1-1'), ('test-shared', '', NULL)",
        "INSERT INTO nanocode.state_records (record, state_id)
         SELECT r.id, s.id FROM nanocode.records r JOIN nanocode.states s ON (r.key, s.id) IN (('test-own', 'test-1-1:cells'), ('test-shared', 'test-1-1'), ('test-shared', 'test-2-1'))",
        "INSERT INTO workspaces.nanocode_workspace_heads (workspace, version, token) VALUES ('/imp/test-1/1', 1, 't'), ('/imp/test-2/1', 1, 't')",
        "INSERT INTO workspaces.nanocode_workspace_blobs (digest, data) VALUES ('test-own', ''), ('test-shared', '')",
        "INSERT INTO workspaces.nanocode_workspace_refs (digest, workspace) VALUES ('test-own', '/imp/test-1/1'), ('test-shared', '/imp/test-1/1'), ('test-shared', '/imp/test-2/1')",
    ] {
        db.query(SqlAccess::Write, "imp.test", sql, &[]).await.unwrap();
    }
    // A log line for each way to name a server, and one that names none.
    for guild in ["g1", "g2"] {
        for sql in [
            "INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, created_at) VALUES ('log-m-' || $1, $1, 'c', 'u', 'n', false, '', '[]', 1)",
            "INSERT INTO turns (request_id, guild_id, channel_id, status, created_at, thread_id) VALUES ('log-t-' || $1, $1, 'c', 'delivered', 1, 't')",
            "INSERT INTO schedules (guild_id, channel_id, author_id, author_name, due_at, prompt, created_at) VALUES ($1, 'c', 'u', 'n', 1, 'log', 1)",
            "INSERT INTO events (at, event, line) SELECT 1, 'test.' || $1, line FROM (VALUES (jsonb_build_object('guild', $1)), (jsonb_build_object('channel', replace($1, 'g', 'test-'))),
               (jsonb_build_object('request', 'log-t-' || $1)), (jsonb_build_object('message', 'log-m-' || $1)),
               ((SELECT jsonb_build_object('schedule', max(id)) FROM schedules WHERE guild_id = $1))) lines (line)",
        ] {
            db.query(SqlAccess::Write, "imp.test", sql, &[guild]).await.unwrap();
        }
    }
    db.save_emoji("g1", "<:a:1>").await.unwrap();
    db.save_emoji("g2", "<:b:2>").await.unwrap();
    db.save_event(1, "test.nobody", "{}").await.unwrap();
    // Every table with a server's rows, and how many of them each server has.
    let tables = "SELECT c.table_name, c.column_name,
           (xpath('//n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I WHERE %I = %L', c.table_name, c.column_name, 'g1'), false, true, '')))[1]::text,
           (xpath('//n/text()', query_to_xml(format('SELECT count(*) AS n FROM %I WHERE %I = %L', c.table_name, c.column_name, 'g2'), false, true, '')))[1]::text
         FROM information_schema.columns c JOIN information_schema.tables t USING (table_schema, table_name)
         WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE' AND c.column_name IN ('guild_id', 'guild') ORDER BY 1";
    let count = async || {
        let rows = db.query(SqlAccess::Read, "imp.test", tables, &[]).await.unwrap();
        rows.iter().map(|row| (text(row, 0), text(row, 2), text(row, 3))).collect::<Vec<_>>()
    };
    let before = count().await;
    assert!(before.len() > 15 && before.iter().any(|(table, ours, _)| table == "memories" && ours != "0"), "{before:?}");
    db.delete_server("g1").await.unwrap();
    for ((table, ours, others), (_, _, had)) in count().await.iter().zip(&before) {
        assert_eq!((ours.as_str(), others), ("0", had), "{table}");
    }
    let lines = "SELECT string_agg(event, ' ' ORDER BY event) FROM events WHERE event LIKE 'test.%'";
    let lines = text(&db.query(SqlAccess::Read, "imp.test", lines, &[]).await.unwrap()[0], 0);
    assert_eq!(lines, "test.g2 test.g2 test.g2 test.g2 test.g2 test.nobody");
    let left = "SELECT string_agg(name, ' ' ORDER BY name) FROM (
           SELECT 'state ' || id AS name FROM nanocode.states WHERE id LIKE 'test-%' UNION ALL SELECT 'owner ' || id FROM nanocode.owners WHERE id LIKE 'test-%'
           UNION ALL SELECT 'record ' || key FROM nanocode.records WHERE key LIKE 'test-%' UNION ALL SELECT 'head ' || workspace FROM workspaces.nanocode_workspace_heads WHERE workspace LIKE '/imp/test-%'
           UNION ALL SELECT 'blob ' || digest FROM workspaces.nanocode_workspace_blobs WHERE digest LIKE 'test-%') kept";
    // Records and files wait a day before they go, unless something still uses them.
    db.sweep().await.unwrap();
    assert!(text(&db.query(SqlAccess::Read, "imp.test", left, &[]).await.unwrap()[0], 0).contains("record test-own"));
    for sql in [
        "UPDATE nanocode.records SET orphaned = 1 WHERE orphaned IS NOT NULL",
        "UPDATE workspaces.nanocode_workspace_blobs SET orphaned = 1 WHERE orphaned IS NOT NULL",
    ] {
        db.query(SqlAccess::Write, "imp.test", sql, &[]).await.unwrap();
    }
    db.sweep().await.unwrap();
    let kept = text(&db.query(SqlAccess::Read, "imp.test", left, &[]).await.unwrap()[0], 0);
    assert_eq!(kept, "blob test-shared head /imp/test-2/1 owner test-2-1 record test-shared state test-2-1");
    db.delete_server("g2").await.unwrap();
    assert!(count().await.iter().all(|(_, ours, others)| ours == "0" && others == "0"));
}

#[test]
fn database_round_trip() {
    let runtime = nanocode_executor::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let Some(db) = test_db().await else {
            eprintln!("IMP_TEST_DATABASE_URL is not set; skipping the database test");
            return;
        };
        crate::imprints::db::verify_publishing(&db).await;
        assert!(db.save_message(&message("1", "general", "board game night is on thursday", 1)).await.unwrap());
        crate::imprints::db::verify_revisions(&db).await;
        db.save_message(&message("2", "general", "lunch is at noon", 2)).await.unwrap();
        db.save_message(&message("3", "mods", "game night ban list", 3)).await.unwrap();
        let general = Readable::of(&["general"]);
        let ids = |found: Vec<(Message, String)>| found.into_iter().map(|(m, _)| m.id).collect::<Vec<_>>();

        let filter = |query| SearchFilter { limit: 10, query: Some(query), ..Default::default() };
        assert_eq!(ids(db.search(&general, &filter("game nights")).await.unwrap()), ["1"]);

        assert!(!db.save_message(&message("1", "general", "board game night moved to friday", 1)).await.unwrap());
        // A later part of a reply is linked to the one before it whether Discord's echo of it is saved first or last.
        let part = |reply_to: Option<&str>| Message { reply_to: reply_to.map(Into::into), ..message("2", "general", "lunch is at noon", 2) };
        for saved in [part(Some("1")), part(None)] {
            db.save_message(&saved).await.unwrap();
            assert_eq!(db.message("g1", "2").await.unwrap().unwrap().reply_to.as_deref(), Some("1"));
        }
        assert!(db.search(&general, &filter("friday")).await.unwrap()[0].1.contains("**friday**"));
        assert!(db.search(&general, &filter("thursday")).await.unwrap().is_empty());

        let latest = SearchFilter { limit: 10, ..Default::default() };
        assert_eq!(ids(db.search(&general, &latest).await.unwrap()), ["2", "1"]);
        let by = |authors| SearchFilter { author_ids: Some(authors), limit: 1, ..Default::default() };
        let (sam, both) = (["u1".to_owned()], ["u2".to_owned(), "u1".to_owned()]);
        assert_eq!(ids(db.search(&general, &by(&sam)).await.unwrap()), ["2"], "the newest a person wrote here, not in mods");
        assert_eq!(ids(db.search(&general, &by(&both)).await.unwrap()), ["2"]);
        assert!(db.search(&general, &by(&both[..1])).await.unwrap().is_empty());
        let recent: Vec<_> = db.recent("g1", "general", Some(0), Some(5), 1).await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(recent, ["2"]);

        db.delete_message("g1", "1").await.unwrap();
        assert!(db.search(&general, &filter("friday")).await.unwrap().is_empty());

        let turn = PendingTurn {
            channel_id: "c".into(),
            guild_id: "g1".into(),
            images: vec!["data:x".into()],
            prompt: "hi".into(),
            request_id: "r".into(),
            thread_id: "t".into(),
        };
        assert!(db.start_turn(&turn, 1).await.unwrap());
        assert!(!db.start_turn(&turn, 1).await.unwrap(), "a turn starts once");
        let started = turn.clone();

        let winter = 1_765_216_620_000; // 2025-12-08T17:57:00Z
        assert_eq!(db.local(winter, "America/New_York").await.unwrap(), "Mon 2025-12-08 12:57 UTC-05:00");
        assert_eq!(db.local(winter, "Asia/Kolkata").await.unwrap(), "Mon 2025-12-08 23:27 UTC+05:30");
        assert_eq!(db.tomorrow_at_nine(winter, "America/New_York").await.unwrap(), 1_765_288_800_000); // 14:00Z
        // The clocks go forward overnight, so 9:00 AM comes an hour sooner.
        assert_eq!(db.tomorrow_at_nine(1_772_902_800_000, "America/New_York").await.unwrap(), 1_772_974_800_000);
        assert!(db.set_zone("g1", "u1", "Mars/Olympus", 1).await.is_err());
        assert!(db.set_zone("g1", "u1", "EST", 1).await.is_err());
        db.set_zone("g1", "u1", "America/Chicago", 2).await.unwrap();
        assert_eq!(db.zone("g1", "u1").await.unwrap(), Some(("America/Chicago".into(), true)));
        db.clear_zone("g1", "u1").await.unwrap();
        assert_eq!(db.zone("g1", "u1").await.unwrap(), None);
        db.add_server("g1").await.unwrap();
        assert!(db.set_server_zone("g1", "London", 1).await.is_err());
        db.set_server_zone("g1", "Europe/London", 1).await.unwrap();
        assert_eq!(db.zone("g1", "u1").await.unwrap(), Some(("Europe/London".into(), false)));
        assert_eq!(db.pending_turns("g1").await.unwrap(), [turn]);
        db.finish_turn(&started, TurnStatus::Delivered, 2).await.unwrap();
        assert!(db.pending_turns("g1").await.unwrap().is_empty());
        assert_eq!(db.turn_status("g1", "r").await.unwrap(), Some(TurnStatus::Delivered));
        let refused = PendingTurn { request_id: "refused".into(), ..started.clone() };
        db.start_turn(&refused, 1).await.unwrap();
        db.fail_turn("g1", "refused", "HTTP 500").await.unwrap();
        db.undelivered_turn(&refused, "403 Missing Permissions", 2).await.unwrap();
        let unstarted = PendingTurn { request_id: "unstarted".into(), ..started };
        db.undelivered_turn(&unstarted, "403", 2).await.unwrap();
        assert_eq!(db.turn_thread("g1", "unstarted").await.unwrap().as_deref(), Some("t"));
        assert!(db.pending_turns("g1").await.unwrap().is_empty());
        assert_eq!(db.turn_status("g1", "refused").await.unwrap(), Some(TurnStatus::Undelivered));
        let errors =
            db.query(SqlAccess::Read, "imp.test_refused", "SELECT error FROM turns WHERE status = 'undelivered' ORDER BY request_id", &[]).await.unwrap();
        assert_eq!((errors[0][0].as_deref(), errors[1][0].as_deref()), (Some("HTTP 500; then 403 Missing Permissions"), Some("403")));
        db.note_tools("g1", "r", "exec,discord_ask").await.unwrap();
        db.note_tools("g1", "r", "web_search").await.unwrap();
        let tools = db.query(SqlAccess::Read, "imp.test_tools", "SELECT tools FROM turns WHERE request_id = 'r'", &[]).await.unwrap();
        assert_eq!(tools[0][0].as_deref(), Some("exec,discord_ask,web_search"));

        let mut reply = message("21", "general", "reply", 21);
        reply.reply_to = Some("20".into());
        let mut top = message("20", "general", "top", 20);
        top.reply_to = Some("missing".into());
        db.save_message(&top).await.unwrap();
        db.save_message(&reply).await.unwrap();
        let chain: Vec<_> = db.ancestors("g1", "21").await.unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(chain, ["21", "20"]);

        db.save_seen_at("g1", "c", 7).await.unwrap();
        assert_eq!(db.seen_at("g1", "c").await.unwrap(), Some(7));

        db.save_message(&message("10", "1001", "visible", 10)).await.unwrap();
        db.save_message(&message("11", "1002", "hidden", 11)).await.unwrap();
        db.save_channel("1001", "g1", "general", "text", None).await.unwrap();
        db.save_channel("1002", "g1", "mods", "text", None).await.unwrap();
        let allowed = Readable::of(&["1001"]);
        assert_eq!(db.message_in(&allowed, "10").await.unwrap().map(|m| m.id), Some("10".to_owned()));
        assert_eq!(db.message_in(&allowed, "11").await.unwrap(), None);
        assert_eq!(db.recent_in(&allowed, "1001", None, None, 5).await.unwrap().len(), 1);
        assert!(db.recent_in(&allowed, "1002", None, None, 5).await.unwrap().is_empty());
        let read = db.read_only(&allowed, "SELECT channel_id, count(*) AS n FROM messages GROUP BY 1").await.unwrap();
        assert_eq!(read.rows, [serde_json::json!({ "channel_id": "1001", "n": 1 })]);
        let names = db.read_only(&allowed, "SELECT name FROM channels").await.unwrap();
        assert_eq!(names.rows, [serde_json::json!({ "name": "general" })]);
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.messages").await.is_err());
        assert!(db.read_only(&allowed, "SELECT 1; RESET ROLE").await.is_err());
        let long = db.read_only(&allowed, "SELECT repeat('x', 100000) AS text").await.unwrap();
        assert_eq!(long.rows[0].as_str().map(str::len), Some(ROW_CHARS));
        // These run a query given as text, which could widen what the rest of the query reads.
        let widen = "select to_tsvector(set_config(''imp.channels'', ''1001,1002'', true))";
        for query in [
            format!("WITH w AS MATERIALIZED (SELECT count(*) AS n FROM ts_stat('{widen}')) SELECT m.content FROM w CROSS JOIN LATERAL (SELECT content FROM messages WHERE w.n >= 0) m"),
            "WITH w AS MATERIALIZED (SELECT ts_rewrite('a'::tsquery, 'select ''a''::tsquery, set_config(''imp.channels'', ''1001,1002'', true)::tsquery') AS q) SELECT m.content FROM w CROSS JOIN LATERAL (SELECT content FROM messages WHERE w.q IS NOT NULL) m".to_owned(),
        ] {
            assert!(db.read_only(&allowed, &query).await.is_err_and(|error| error.ends_with("is not allowed")), "{query}");
        }
        db.save_message(&message("12", "1002", "visible elsewhere", 12)).await.unwrap();
        let matched = db.read_only(&allowed, "SELECT message_id FROM matching('VISIB')").await.unwrap();
        assert_eq!(matched.rows, [serde_json::json!({ "message_id": "10" })]);
        let empty = db.read_only(&allowed, "SELECT * FROM messages WHERE false").await.unwrap();
        assert!(empty.rows.is_empty());

        db.save_event(5, "turn.failed", r#"{"event":"turn.failed","error":"402"}"#).await.unwrap();
        db.save_event(6, "turn.failed", &"x".repeat(ROW_CHARS + 10)).await.unwrap();
        let events =
            db.query(SqlAccess::Read, "imp.test_events", "SELECT line->>'error', length(line #>> '{}') FROM events ORDER BY at", &[]).await.unwrap();
        assert_eq!(events[0][0].as_deref(), Some("402"));
        assert_eq!(events[1][1].as_deref(), Some(ROW_CHARS.to_string().as_str()));
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.events").await.is_err());

        let plain = |text| NewMemory { text, aliases: &[], about: &[], join_only: false, sensitive: false, created_by: "u1" };
        let kept = db.remember("g1", "1001", &plain("pizza friday"), 1).await.unwrap();
        db.remember("g1", "1002", &plain("mods only"), 2).await.unwrap();
        let memories = db.memories(&allowed).await.unwrap();
        assert_eq!((memories.len(), memories[0].id.as_str(), memories[0].text.as_str()), (1, kept.as_str(), "pizza friday"));
        let aliases = ["the couch".to_owned(), "<:couch:42>".to_owned()];
        let about = ["7".to_owned()];
        let joke = NewMemory { text: "the couch saga", aliases: &aliases, about: &about, join_only: true, sensitive: true, created_by: "u2" };
        let joke = db.remember("g1", "1001", &joke, 3).await.unwrap();
        let memories = db.memories(&allowed).await.unwrap();
        let saved = &memories[1];
        assert_eq!(
            (saved.aliases.as_slice(), saved.about.as_slice(), saved.join_only, saved.sensitive),
            (aliases.as_slice(), about.as_slice(), true, true)
        );
        assert_eq!((saved.channel_id.as_str(), saved.created_by.as_str(), saved.created_at), ("1001", "u2", 3));
        assert!(db.forget(&joke, &allowed).await.unwrap());
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.memories").await.is_err());
        assert!(!db.forget(&kept, &Readable::of(&["1002"])).await.unwrap());
        assert!(db.forget(&kept, &allowed).await.unwrap());
        assert!(db.memories(&allowed).await.unwrap().is_empty());

        // Nicknames and zones make the roster: whoever named themselves first, then the most active.
        db.set_nicknames("g1", "u9", &["niner".to_owned()], 1).await.unwrap();
        db.set_zone("g1", "u1", "Europe/London", 1).await.unwrap();
        let roster = db.roster("g1", 0, 10).await.unwrap();
        assert_eq!(roster[0], Member { user_id: "u9".into(), name: String::new(), nicknames: vec!["niner".into()], zone: None });
        assert_eq!(roster[1].zone, Some("Europe/London".into()));
        db.set_nicknames("g1", "u9", &[], 2).await.unwrap();
        assert!(db.roster("g1", 0, 10).await.unwrap().iter().all(|member| member.user_id != "u9"));

        // Boundaries: a hold ends on its own, never shortens a lasting one, and lifting removes either.
        let hold = Boundary { user_id: "u1".into(), kind: Kind::NoReact, until: Some(100), created_by: "u1".into(), created_at: 1 };
        assert_eq!(db.set_boundary("g1", &hold).await.unwrap(), Some(100));
        assert_eq!(db.set_boundary("g1", &Boundary { until: Some(50), ..hold.clone() }).await.unwrap(), Some(100));
        assert_eq!(db.boundaries("g1", &["u1".to_owned()], 99).await.unwrap().len(), 1);
        assert!(db.boundaries("g1", &["u1".to_owned()], 100).await.unwrap().is_empty());
        assert_eq!(db.set_boundary("g1", &Boundary { until: None, ..hold.clone() }).await.unwrap(), None);
        assert_eq!(db.set_boundary("g1", &hold).await.unwrap(), None);
        db.set_boundary("g1", &Boundary { user_id: "u2".into(), kind: Kind::ProtectArt, ..hold.clone() }).await.unwrap();
        assert_eq!(db.boundaries("g1", &[], 0).await.unwrap().len(), 2);
        assert!(db.boundaries("g2", &[], 0).await.unwrap().is_empty());
        assert!(db.lift_boundary("g1", "u1", Kind::NoReact).await.unwrap());
        assert!(!db.lift_boundary("g1", "u1", Kind::NoReact).await.unwrap());
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.boundaries").await.is_err());

        let here = Readable::of(&["1001"]);
        let both = Readable::of(&["1001", "1002"]);
        let entry = |key: &str, value: &str, by: &str, at| Stored { key: key.into(), value: value.into(), updated_at: at, updated_by: by.into() };
        assert!(db.store_set("g1", "1001", &entry("bets/game", r#"{"sam":5}"#, "u1", 10), &here).await.unwrap());
        assert!(db.store_set("g1", "1001", &entry("bets/game", r#"{"sam":6}"#, "u2", 11), &here).await.unwrap());
        assert!(db.store_set("g1", "1002", &entry("bets/mods", "1", "u1", 12), &both).await.unwrap());
        assert!(db.store_set("g1", "1001", &entry("queue", "[]", "u1", 13), &here).await.unwrap());
        let got = db.store_get("g1", "bets/game", &here).await.unwrap().unwrap();
        assert_eq!((got.value.as_str(), got.updated_at, got.updated_by.as_str()), (r#"{"sam":6}"#, 11, "u2"));
        assert_eq!(db.store_get("g1", "bets/mods", &here).await.unwrap(), None);
        assert!(!db.store_set("g1", "1001", &entry("bets/mods", "2", "u1", 14), &here).await.unwrap());
        let listed: Vec<String> = db.store_list("g1", "bets/", &here).await.unwrap().into_iter().map(|kept| kept.key).collect();
        assert_eq!(listed, ["bets/game"]);
        assert_eq!(db.store_list("g1", "", &both).await.unwrap().len(), 3);
        assert!(!db.store_delete("g1", "bets/mods", &here).await.unwrap());
        assert!(db.store_delete("g1", "queue", &here).await.unwrap());
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp.store").await.is_err());
        db.save_roster_seen("g1", "s", "a").await.unwrap();
        assert_eq!(db.roster_seen("g1", "s").await.unwrap(), "a");

        let servers = ["g1".to_owned()];
        let new = NewSchedule {
            guild: "g1",
            channel: "1001",
            author_id: "u1",
            author_name: "sam",
            due_at: 100,
            every_ms: Some(50),
            prompt: "standup",
            watch: None,
            expires_at: None,
            pings: "7 8",
            follow_up: false,
            post: false,
            on_message: None,
        };
        let id = db.add_schedule(&new, 1).await.unwrap();
        db.add_schedule(&NewSchedule { channel: "1002", due_at: 300, every_ms: None, ..new }, 1).await.unwrap();
        assert_eq!(db.schedules(&allowed).await.unwrap().len(), 1);
        let due = db.due_schedules(&servers, &[], 150).await.unwrap();
        assert_eq!((due.len(), due[0].every_ms, due[0].prompt.as_str()), (1, Some(50), "standup"));
        assert_eq!(due[0].pings, ["7", "8"]);
        assert!(db.due_schedules(&servers, &servers, 150).await.unwrap().is_empty(), "one that needs the model waits in a server that spent its limit");
        assert!(db.claim_schedule(&due[0], Some(200)).await.unwrap());
        assert!(!db.claim_schedule(&due[0], Some(200)).await.unwrap());
        assert!(db.due_schedules(&servers, &[], 150).await.unwrap().is_empty());
        let later = db.due_schedules(&servers, &[], 400).await.unwrap();
        assert_eq!(later.len(), 2);
        assert!(db.claim_schedule(&later[1], None).await.unwrap());
        assert!(!db.cancel_schedule(&id, &Readable::of(&["1002"])).await.unwrap());
        assert!(db.cancel_schedule(&id, &allowed).await.unwrap());
        assert!(db.due_schedules(&servers, &[], i64::MAX).await.unwrap().is_empty());
        let watch = crate::watch::Watch {
            url: "https://example.com/p".into(),
            path: Some("a.b".into()),
            op: crate::watch::Op::Above,
            value: Some("5".into()),
            template: None,
        };
        let id = db.add_schedule(&NewSchedule { watch: Some(&watch), expires_at: Some(900), ..new }, 1).await.unwrap();
        db.watched("g1", &id, "4").await.unwrap();
        let saved = db.due_schedules(&servers, &[], 150).await.unwrap().remove(0);
        assert_eq!((saved.watch.as_ref(), saved.last_value.as_deref(), saved.expires_at), (Some(&watch), Some("4"), Some(900)));
        assert!(db.end_schedule("g1", &id).await.unwrap());
        assert!(!db.end_schedule("g1", &id).await.unwrap());
        let id = db.add_schedule(&new, 1).await.unwrap();
        let fired = [(50, 100), (50, 149), (50, 150), (0, 150), (0, 149)];
        let mut times = Vec::new();
        for (cooldown, now) in fired {
            times.push(db.fire_trigger("g1", &id, cooldown, now).await.unwrap());
        }
        assert_eq!(times, [Some(100), None, Some(150), Some(151), Some(152)], "without a cooldown every message fires, each at its own time");
        assert!(db.end_schedule("g1", &id).await.unwrap());

        let report = db.save_feedback("g1", "1001", "u1", "r", "search misses threads", 1).await.unwrap();
        let newer = db.save_feedback("g1", "1001", "u1", "s", "second issue", 2).await.unwrap();
        let id = report.parse().unwrap();
        assert_eq!(db.follow_up_feedback(("g1", "1002"), id, "u2", "t", "outside channel", 3).await.unwrap(), None);
        assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "also on mobile", 3).await.unwrap(), Some((report.clone(), true)));
        db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "duplicate request", 4).await.unwrap();
        let ranked = db
            .query(
                SqlAccess::Read,
                "test.feedback_order",
                "SELECT id::text, updated_at::text FROM feedback_activity f WHERE f.resolved IS NULL ORDER BY f.updated_at DESC, f.id DESC",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(ranked, vec![vec![Some(report.clone()), Some("3".into())], vec![Some(newer.clone()), Some("2".into())]]);

        assert_eq!(db.known_feedback(&allowed, 0).await.unwrap().iter().map(|(id, ..)| id.clone()).collect::<Vec<_>>(), [newer.clone(), report.clone()]);
        assert!(db.known_feedback(&Readable::of(&["1002"]), 0).await.unwrap().is_empty());
        let secret = db.save_feedback("g1", "1001", "u1", "r~p5_u1", "asked in private", 2).await.unwrap();
        assert_eq!(db.known_feedback(&allowed, 0).await.unwrap().len(), 2, "one made in private stays there");
        db.query(SqlAccess::Write, "imp.test", "DELETE FROM feedback WHERE id = $1::bigint", &[&secret]).await.unwrap();
        assert!(!db.resolve_feedback("g1", id, "1002", "wrong channel", 5).await.unwrap());
        assert!(db.resolve_feedback("g1", id, "1001", "fixed", 5).await.unwrap());
        assert_eq!(db.known_feedback(&allowed, 4).await.unwrap()[1].2.as_deref(), Some("fixed"));
        assert_eq!(db.known_feedback(&allowed, 5).await.unwrap().len(), 1, "one closed long ago can be reported again");
        assert!(!db.resolve_feedback("g1", id, "1001", "don't change the resolution", 6).await.unwrap());
        assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "t", "retry from before resolution", 6).await.unwrap(), Some((report.clone(), true)));
        assert_eq!(db.follow_up_feedback(("g1", "1002"), id, "u2", "u", "outside channel", 6).await.unwrap(), None);
        let (related, appended) = db.follow_up_feedback(("g1", "1001"), id, "u1", "u", "new problem after the fix", 6).await.unwrap().unwrap();
        assert!(!appended);
        assert_ne!(related, report);
        assert_eq!(db.follow_up_feedback(("g1", "1001"), id, "u1", "u", "duplicate new report", 7).await.unwrap(), Some((related.clone(), false)));

        let notes =
            db.query(SqlAccess::Read, "test.notes", "SELECT text FROM feedback_followups WHERE feedback_id = $1::bigint", &[&report]).await.unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(text(&notes[0], 0), "also on mobile");
        let closed = db
            .query(SqlAccess::Read, "test.resolved", "SELECT resolved, updated_at::text FROM feedback_activity WHERE id=$1::bigint", &[&report])
            .await
            .unwrap();
        assert_eq!(closed, vec![vec![Some("fixed".into()), Some("5".into())]]);
        let successor = db
            .query(
                SqlAccess::Read,
                "test.related",
                "SELECT id::text, text, updated_at::text FROM feedback_activity WHERE related_to=$1::bigint AND resolved IS NULL",
                &[&report],
            )
            .await
            .unwrap();
        assert_eq!(successor, vec![vec![Some(related), Some("new problem after the fix".into()), Some("6".into())]]);
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback").await.is_err());
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback_followups").await.is_err());
        assert!(db.read_only(&allowed, "SELECT count(*) FROM imp_test.feedback_activity").await.is_err());

        let kept = db.remember("g1", "1001", &plain("taco tuesday"), 30).await.unwrap();

        // Every id above belongs to g1, so from g2 none of them finds anything, whatever channels g2 claims to read.
        let elsewhere = Readable::of(&["general", "1001", "1002"]).within("g2");
        assert_eq!(db.message("g2", "10").await.unwrap(), None);
        assert_eq!(db.message_in(&elsewhere, "10").await.unwrap(), None);
        assert_eq!(db.author("g2", "10").await.unwrap(), None);
        assert!(db.ancestors("g2", "21").await.unwrap().is_empty());
        assert!(db.recent("g2", "1001", None, None, 5).await.unwrap().is_empty());
        assert!(db.search(&elsewhere, &latest).await.unwrap().is_empty());
        assert!(db.search(&elsewhere, &filter("visible")).await.unwrap().is_empty());
        for query in ["SELECT * FROM messages", "SELECT * FROM channels", "SELECT * FROM matching('visib')"] {
            assert!(db.read_only(&elsewhere, query).await.unwrap().rows.is_empty(), "{query}");
        }
        db.delete_message("g2", "10").await.unwrap();
        assert!(db.message("g1", "10").await.unwrap().is_some());
        assert_eq!(db.turn_status("g2", "r").await.unwrap(), None);
        assert_eq!(db.turn_thread("g2", "r").await.unwrap(), None);
        assert_eq!((db.seen_at("g2", "c").await.unwrap(), db.roster_seen("g2", "s").await.unwrap()), (None, String::new()));
        assert_eq!(db.zone("g2", "u1").await.unwrap(), None);
        db.clear_zone("g2", "u1").await.unwrap();
        assert!(db.zone("g1", "u1").await.unwrap().is_some());
        assert!(db.memories(&elsewhere).await.unwrap().is_empty());
        assert!(!db.forget(&kept, &elsewhere).await.unwrap());
        assert_eq!(db.store_get("g2", "bets/game", &here.clone().within("g2")).await.unwrap(), None);
        assert_eq!(db.follow_up_feedback(("g2", "1001"), id, "u1", "v", "from elsewhere", 8).await.unwrap(), None);
        let id = db.add_schedule(&new, 1).await.unwrap();
        assert!(db.schedules(&elsewhere).await.unwrap().is_empty());
        assert!(!db.cancel_schedule(&id, &elsewhere).await.unwrap());
        assert!(!db.end_schedule("g2", &id).await.unwrap());
        assert!(db.due_schedules(&["g2".to_owned()], &[], i64::MAX).await.unwrap().is_empty());
        assert_eq!(db.due_schedules(&servers, &[], i64::MAX).await.unwrap().len(), 1);

        // Each server's settings are its own.
        db.add_server("g1").await.unwrap();
        db.add_server("g2").await.unwrap();
        db.save_admin_role("g1", "7").await.unwrap();
        assert_eq!((db.admin_role("g1").await.unwrap().as_str(), db.admin_role("g2").await.unwrap().as_str()), ("7", ""));
        // A server waits for approval, and the last word on whether imp is in it is Discord's.
        assert_eq!((db.server_joined("g2").await.unwrap(), db.server_joined("g3").await.unwrap()), (Some(false), None));
        assert!(db.approve_server("g2").await.unwrap() && !db.approve_server("g3").await.unwrap());
        assert!(!db.expire_server("g1").await.unwrap());
        assert_eq!((db.server_left("g1", 5).await.unwrap(), db.server_left("g1", 6).await.unwrap()), (Some(true), None));
        assert!(!db.approve_server("g1").await.unwrap());
        assert_eq!((db.removed_servers(5).await.unwrap(), db.removed_servers(6).await.unwrap()), (vec![], vec!["g1".to_owned()]));
        assert_eq!(db.server_joined("g1").await.unwrap(), Some(true));
        assert!(db.removed_servers(i64::MAX).await.unwrap().is_empty());
        // One turned off starts nothing it had waiting, and stays known as approved before.
        let waiting = "INSERT INTO turns (request_id, guild_id, channel_id, status, prompt, created_at, thread_id) VALUES ('w1', 'g1', 'c', 'pending', 'p', 9, 't'), ('w2', 'g2', 'c', 'pending', 'p', 9, 't')";
        db.query(SqlAccess::Write, "imp.test_waiting", waiting, &[]).await.unwrap();
        assert!(db.suspend_server("g1").await.unwrap() && !db.suspend_server("g1").await.unwrap() && !db.suspend_server("g3").await.unwrap());
        let left = "SELECT status, prompt FROM turns WHERE request_id IN ('w1', 'w2') ORDER BY request_id";
        let left = db.query(SqlAccess::Read, "imp.test_waiting_left", left, &[]).await.unwrap();
        assert_eq!(left, [[Some("undelivered".to_owned()), None], [Some("pending".to_owned()), Some("p".to_owned())]]);
        assert_eq!((db.server_left("g1", 5).await.unwrap(), db.server_joined("g1").await.unwrap()), (Some(true), Some(false)));
        assert!(db.approve_server("g1").await.unwrap() && db.suspend_server("g1").await.unwrap());

        verify_deletion(&db).await;
        verify_spend(&db).await;
        verify_transcript(&db).await;
    });
}
