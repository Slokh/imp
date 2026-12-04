# imp

A Discord agent: one Rust binary on nanocode. nanocode's sessions and workspaces live in Postgres, as in Pyramid; the Discord archive and turn ledger are SQLite.

## Layout

| File | Owns |
| --- | --- |
| `src/main.rs` | Startup, the gateway event loop, archiving, routing addressed messages |
| `src/agent.rs` | One nanocode session per channel: prompts, steering, the turn loop, delivery, restart recovery |
| `src/tools.rs` | The tools the model calls (search, read, react, poll, attach) |
| `src/app.rs` | Shared state and the per-turn context tools read |
| `src/workspace.rs` | Per-channel virtual workspaces |
| `src/postgres.rs` | nanocode's session store (schema `nanocode`) and workspace store (schema `workspaces`) |
| `src/web.rs` | `web_search` and `read_page`, ported from Pyramid's `tools/web_search.rs` |
| `src/discord/` | Gateway, REST, and the guild cache with permission checks |
| `src/db.rs` | Archived messages with FTS5, channel sessions, turns |
| `src/archive.rs` | History crawl (catch-up on start, full with `--backfill`) |
| `src/text.rs` | Prompt markup, reply splitting, time parsing |
| `src/instructions.md` | The system prompt. Changing it starts new sessions |

## Rules

- nanocode owns the agent: model calls, Code Mode, web search, the workspace, compaction and durability. Add a tool only for something the model cannot do from the workspace or the web.
- Everything runs on nanocode's executor. Do not add tokio or a second TLS stack.
- Search and read return only channels every reader of the current channel can read (`Cache::searchable`). Keep that check in every tool that returns server content.
- The workspace stays virtual: no host file system, programs or network.
- A reply never pings anyone but the person it answers (`allowed_mentions`).
- Keep server names, member names and server content out of tracked files.
- Run `cargo clippy --all-targets` and `cargo test` before a commit. `tests/smoke/run.sh` runs real turns end to end.
