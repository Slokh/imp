# imp

A small Discord agent for a private server. Mention it or reply to it and it answers, using the server's history, the web, and a scratch workspace where it reads attachments and makes files.

It is one Rust binary on [nanocode](https://github.com/nanocodexyz/nanocode), with SQLite for everything it stores. It uses about 40 MB of memory and runs on the smallest VM.

## How it works

```text
Discord gateway event
  -> saved to SQLite (full-text indexed)
  -> if it mentions or replies to the bot: a turn in that channel's nanocode session
       - messages sent since the last turn are included as context
       - a follow-up while a turn runs steers it (👀)
  -> nanocode runs the turn: Code Mode, web search, a virtual workspace, imp's tools
  -> the final message is posted as a reply
```

- **One process, one executor.** imp talks to Discord (gateway and REST) with nanocode's own HTTP and WebSocket clients on nanocode's executor. [twilight-model](https://crates.io/crates/twilight-model) supplies the Discord types and permission math.
- **One session per channel or thread.** Everyone in the channel shares the conversation, like a thread with a colleague. Each message carries its sender, and the model trusts only that.
- **Permission scoping.** `discord_search` and `discord_read` only return channels that every reader of the current channel can read, so nothing private is repeated to a wider audience.
- **Durable turns.** nanocode journals each turn in SQLite. After a crash or deploy, an unfinished turn resumes and its reply is posted once.
- **A virtual workspace.** Each channel gets its own file system stored in SQLite, with nanocode's in-process shell. It runs no programs, has no network access, and cannot see the host's files or environment.
- **Few tools.** `discord_search`, `discord_read`, `discord_react`, `discord_poll` and `attach_file`. Web search comes from the model provider.

## Cost

| Item | Cost |
| --- | --- |
| VM (1 vCPU, 512 MB–1 GB) | about $4–5 a month |
| Backups (Litestream to S3 or R2) | cents a month |
| Model (`claude-haiku-5-5`, low thinking) | about $0.0005–0.002 a turn in tests, more for long research |

Every turn logs its `cost` in dollars as JSON on stdout. Change the model with `IMP_MODEL` and `IMP_THINKING`.

## Setup

1. Create a Discord application and bot. Under **Bot**, enable the **Server Members** and **Message Content** intents.
2. Invite it with the `bot` scope and these permissions: View Channels, Read Message History, Send Messages, Send Messages in Threads, Add Reactions, Attach Files, Embed Links and Create Polls:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot&permissions=563224831446080
   ```

3. Copy `.env.example` to `.env` and set `DISCORD_TOKEN` and `ANTHROPIC_API_KEY`.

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
docker compose up -d --build
```

To back up continuously, set the `LITESTREAM_*` values in `.env` and start with the backup profile, which first restores any database missing from the volume:

```sh
docker compose --profile backup run --rm restore
docker compose --profile backup up -d --build
```

## Development

```sh
cargo test
cargo clippy --all-targets
tests/smoke/run.sh   # real model turns through a fake Discord gateway and API (needs ANTHROPIC_API_KEY and Node)
```
