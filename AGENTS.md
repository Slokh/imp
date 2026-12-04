# imp

A Discord agent: one Node process, one SQLite file, nanocode-ts for the agent.

## Layout

| File | Owns |
| --- | --- |
| `src/main.ts` | Discord client, intents, message archive events, startup |
| `src/agent.ts` | One nanocode session per channel or thread: prompts, steering, the drive loop, delivery, restart recovery |
| `src/tools.ts` | Host tools the model calls (search, read, react, poll, attach) |
| `src/discord.ts` | Message conversion, visibility rules, prompt markup, reply splitting |
| `src/db.ts` | App tables: archived messages with FTS5, sessions, turns |
| `src/archive.ts` | History crawl (catch-up on start, full with `--backfill`) |
| `src/instructions.md` | The system prompt. `data/AGENTS.md` adds per-server guidance |

## Rules

- nanocode owns the agent: model calls, Code Mode, web search, the workspace, compaction and durability. Add a host tool only for something the model cannot do from the workspace or the web.
- Search and read return only channels every reader of the current channel can read (`Discord.searchable`). Keep that check in every tool that returns server content.
- A reply never pings anyone but the person it answers (`allowedMentions`).
- Keep server names, member names and server content out of tracked files.
- Run `npm run check` before a commit. `npm run smoke` runs real turns against fake Discord objects and needs a model key.
