# imp

A Discord agent: one Rust binary on nanocode with one Postgres database, as in Pyramid.

## Layout

| File | Owns |
| --- | --- |
| `src/main.rs` | Startup, the gateway event loop, archiving, routing addressed messages |
| `src/agent.rs` | One nanocode session per reply chain (a top-level message starts one): prompts, steering, the turn loop, delivery, restart recovery. A transient failure retries once; a refusal or a session that won't resume moves the chain to a fresh session (`generations`), and a refused turn reruns on `IMP_FALLBACK_MODEL`. Due schedules, post schedules and message triggers run here too |
| `src/tools.rs` | The tools the model calls (search, read, discord_ask, react, poll, attach, server memory, schedules and watches, fetch, report_issue, imp_debug) |
| `src/app.rs` | Shared state and the per-turn context tools read |
| `src/workspace.rs` | Per-session virtual workspaces |
| `src/postgres.rs` | nanocode's session store (schema `nanocode`) and workspace store (schema `workspaces`) |
| `src/web.rs` | `web_search` and `read_page`, ported from Pyramid's `tools/web_search.rs` |
| `src/sql_guard.rs` | The read-only SQL lexer for `discord_sql`, ported from Pyramid's `log_query` guard |
| `src/image.rs` | `generate_image` on Gemini |
| `src/render.rs` | SVG to PNG for `attach_file` (resvg, fonts in `assets/fonts/`) |
| `src/reader.rs` | `discord_ask`: a cheap reader model answers a question over long stretches of history, in parallel chunks |
| `src/replay.rs` | `imp replay`: reruns sampled real turns with the current or a candidate `instructions.md`, with changing tools dry, and a judge compares each reply with the one people saw (`scripts/debug.sh replay`). Archive reads and notes in a rerun see only what existed when the original message was sent |
| `src/watch.rs` | Watches: schedules that check a public URL without the model and run a turn only when the condition holds or they expire |
| `src/mercator.rs` | `mercator`: paid outside APIs through Mercator (hosted OAuth wallet), with per-run, per-reply and per-day caps; read-only plans only |
| `src/fetch.rs` | `fetch_url`: public-IP-only downloads into the workspace |
| `src/discord/` | Gateway, REST, and the guild cache with permission checks |
| `src/db.rs` | Schema `imp`: archived messages with Postgres full-text search, channel read marks, turns, kept log lines (`events`), server notes (`notes`), `schedules`, reported issues (`feedback`) |
| `src/archive.rs` | History crawl (catch-up on start, full with `--backfill`) |
| `src/text.rs` | Prompt markup, reply splitting, time parsing |
| `src/instructions.md` | The system prompt. Changing it starts new sessions |
| `scripts/debug.sh`, `scripts/prod.sh` | Read-only production debugging over Systems Manager (see `.agents/skills/imp-production-debug`) |

## Rules

- nanocode owns the agent: model calls, Code Mode, web search, the workspace, compaction and durability. Add a tool only for something the model cannot do from the workspace or the web.
- Everything runs on nanocode's executor. Do not add tokio or a second TLS stack.
- Search, read, SQL and attachments return only channels every reader of the current channel can read (`Cache::searchable`). Keep that check in every tool that returns server content. `discord_sql` enforces it in Postgres too: the `imp_reader` role reads only the filtered `discord` views. Those views are security barriers, so a regex on their rows can't use an index; `discord.matching(pattern)` is the one way in that does (security definer, same channel filter, trigram index).
- The workspace stays virtual: no host file system, programs or network.
- A reply never pings anyone but the person it answers (`allowed_mentions`).
- Keep server names, member names and server content out of tracked files.
- Run `cargo clippy --all-targets` and `cargo test` before a commit. `tests/smoke/run.sh` runs real turns end to end.
- Replays spend real model money (about a real turn each) on the same account as production. Run one only for an `instructions.md` change, with a small sample, and ask the maintainer first. Before shipping such a change, replay it (`scripts/debug.sh replay --image <tag> --instructions <file>`) and ship only what doesn't lose to the replies people saw.
