# imp

A small Discord agent for a private server. Mention it or reply to it and it answers, using the server's history, the web, and a scratch workspace where it reads attachments and makes files.

It is one Rust binary on [nanocode](https://github.com/nanocodexyz/nanocode) with one Postgres database, as in Pyramid: the message archive, turn records, nanocode's sessions and the workspaces all live there. The binary uses about 40 MB of memory and runs on a small VM beside Postgres.

## How it works

```text
Discord gateway event
  -> saved to Postgres (full-text indexed)
  -> if it mentions or replies to the bot: a turn in that reply chain's nanocode session
       - messages sent since the last turn are included as context
       - a follow-up while a turn runs steers it (👀)
  -> nanocode runs the turn: Code Mode, a virtual workspace, imp's tools
  -> the final message is posted as a reply
```

- **One process, one executor.** imp talks to Discord (gateway and REST) with nanocode's own HTTP and WebSocket clients on nanocode's executor. [twilight-model](https://crates.io/crates/twilight-model) supplies the Discord types and permission math.
- **One session per reply chain.** A top-level message starts a session whose first prompt carries the channel's recent messages and the server's name; every reply under it, from anyone, continues that session. Each message carries its sender, and the model trusts only that.
- **Permission scoping.** `discord_search` and `discord_read` only return channels that every reader of the current channel can read, so nothing private is repeated to a wider audience.
- **Durable turns.** nanocode journals each turn in Postgres (schema `nanocode`). After a crash or deploy, an unfinished turn resumes and its reply is posted once.
- **A virtual workspace.** Each session gets its own file system in Postgres (schema `workspaces`), with nanocode's in-process shell. It runs no programs, has no network access, and cannot see the host's files or environment.
- **Few tools.**
  - `discord_search` and `discord_read`: full-text search and ordered reading of the archive.
  - `discord_sql`: one read-only SELECT over the archive for counts, rankings and activity, like Pyramid's `log_query`. It runs on its own connection in a read-only transaction as the `imp_reader` role, which can only read two views (`discord.messages`, `discord.channels`) filtered to the channels search may see; a lexer ported from Pyramid rejects anything that could change the session first.
  - `discord_attachment`: saves an earlier message's files, custom emojis and stickers into the workspace, fetching fresh links from Discord.
  - `discord_avatar`: saves a member's profile picture into the workspace.
  - `discord_react` (by message ID or link), `discord_poll` and `attach_file`.
  - `generate_image`: Gemini image generation and editing, through Gemini's API when `GEMINI_API_KEY` is set or through OpenRouter when `OPENROUTER_API_KEY` is.
  - Pyramid's `web_search` and `read_page`: each asks a separate search model (`IMP_SEARCH_MODEL`, default `claude-sonnet-5-5`) that uses Anthropic's web search or fetch and returns a short answer with sources, so pages never enter the conversation.

## Cost

| Item | Cost |
| --- | --- |
| VM (1 vCPU, 1–2 GB, with Postgres) | about $4–6 a month |
| Model (`claude-haiku-5-5`, low thinking) | about $0.0005–0.002 a turn in tests |
| Web search (`claude-sonnet-5-5` plus Anthropic's search fee) | per search, only when the model searches |

Every turn logs its `cost` in dollars and the tools it called as JSON on stdout; each search logs its own token usage (`web.call`). Change the models with `IMP_MODEL`, `IMP_THINKING` and `IMP_SEARCH_MODEL`. People without a zone of their own (set with the `time_zone` tool, or guessed from when they post) get `IMP_TIME_ZONE`, America/New_York by default.

## Setup

1. Create a Discord application and bot. Under **Bot**, enable the **Server Members** and **Message Content** intents.
2. Invite it with the `bot` scope and these permissions: View Channels, Read Message History, Send Messages, Send Messages in Threads, Add Reactions, Attach Files, Embed Links and Create Polls:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot&permissions=563224831446080
   ```

3. Copy `.env.example` to `.env` and set `DISCORD_TOKEN`, `ANTHROPIC_API_KEY` and `POSTGRES_PASSWORD` (or `DATABASE_URL` outside Docker). Set `GEMINI_API_KEY` or `OPENROUTER_API_KEY` to turn on image generation. Outside Docker, imp's database user needs no superuser rights, only to own its database and create one role on first start (`imp_reader`): `CREATE ROLE imp LOGIN CREATEROLE PASSWORD '…'; CREATE DATABASE imp OWNER imp;` (as `postgres-init.sh` does for Docker Compose).

## Run locally

```sh
cargo run --release               # start the bot
cargo run --release -- --backfill # optional, once: archive past messages, then exit
```

New messages are archived while the bot runs. On each start it also catches up on messages it missed.

## Deploy

On any Linux VM with Docker:

```sh
git clone https://github.com/Slokh/imp && cd imp
cp .env.example .env   # fill it in
docker login ghcr.io   # a GitHub token with read:packages, since the image is private
docker compose pull && docker compose up -d
```

This starts Postgres and imp from the image CI builds on every push to `main` (`ghcr.io/slokh/imp`), so the VM never compiles Rust; `docker compose up -d --build` builds it on the VM instead, which needs a few GB of memory. Postgres's superuser stays inside its container: `postgres-init.sh` makes imp an ordinary role that owns its database, on the volume's first start. `docker compose --profile backup up -d` adds `pgdump`, which writes a daily dump into the `backups` volume and keeps one per weekday. The dumps stay on the VM: copy them off it, or use the provider's volume snapshots, for a backup that survives losing the VM.

## Development

```sh
IMP_TEST_DATABASE_URL=postgres://... cargo test   # the database test skips without it
cargo clippy --all-targets
tests/smoke/run.sh   # real model turns through a fake Discord gateway and API (needs ANTHROPIC_API_KEY, DATABASE_URL and Node)
```
