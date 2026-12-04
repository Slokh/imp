# imp

A small Discord agent for a private server. Mention it or reply to it and it answers, using the server's history, the web, and a scratch workspace where it can read attachments and make files.

It is one Node process and one SQLite file, built on [nanocode-ts](https://github.com/nanocodexyz/nanocode-ts). It runs on a 1 GB VM.

## How it works

```text
Discord message
  -> saved to SQLite (full-text indexed)
  -> if it mentions or replies to the bot: a turn in that channel's nanocode session
       - messages sent since the last turn are included as context
       - a follow-up while a turn runs steers it (👀)
  -> nanocode runs the turn: Code Mode, web search, workspace, host tools
  -> the final message is posted as a reply
```

- **One session per channel or thread.** Everyone in the channel shares the conversation, like a thread with a colleague. Each message carries its sender, and the model trusts only that.
- **Permission scoping.** `discord_search` and `discord_read` only return channels that every reader of the current channel can read, so nothing private is repeated to a wider audience.
- **Durable turns.** nanocode saves each turn as it runs. After a crash or deploy, a turn resumes where it stopped, and a finished reply is posted once.
- **Few tools.** `discord_search`, `discord_read`, `discord_react`, `discord_poll` and `attach_file`. Everything else comes from nanocode: web search from the model provider, a simulated shell and file system for attachments and generated files, and Code Mode to run tool calls together.

## Cost

| Item | Cost |
| --- | --- |
| VM (1 vCPU, 1–2 GB, for example Hetzner CX22) | about $4–6 a month |
| Backups (Litestream to S3 or R2) | cents a month |
| Model (`claude-haiku-5-5`, low thinking) | about $0.001 a turn in tests, more for long searches and web research |

Every turn logs `cost_usd` as JSON on stdout. Change the model with `IMP_MODEL` and `IMP_THINKING`, or use OpenAI models with `IMP_PROVIDER=codex`.

## Setup

1. Create a Discord application and bot. Under **Bot**, enable the **Server Members** and **Message Content** intents.
2. Invite it with the `bot` scope and these permissions: View Channels, Read Message History, Send Messages, Send Messages in Threads, Add Reactions, Attach Files, Embed Links and Create Polls:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot&permissions=563224831446080
   ```

3. Copy `.env.example` to `.env` and set `DISCORD_TOKEN` and `ANTHROPIC_API_KEY`.

## Run locally

Requires Node 24.

```sh
npm install
npm run backfill   # optional: archive past messages once
npm start
```

New messages are archived while the bot runs. On each start it also catches up on messages it missed.

## Deploy

On any Linux VM with Docker:

```sh
git clone https://github.com/Slokh/imp && cd imp
cp .env.example .env   # fill it in
docker compose up -d --build
```

To back up the database continuously, set the `LITESTREAM_*` values in `.env` and start with the backup profile, which restores the database first when the volume is empty:

```sh
docker compose --profile backup run --rm restore
docker compose --profile backup up -d --build
```

## Per-server guidance

Write `data/AGENTS.md` (`/data/AGENTS.md` in Docker) to give the bot a persona or server-specific rules. It is appended to [the instructions](src/instructions.md) when a session opens.

## Development

```sh
npm run check   # typecheck and unit tests
npm run smoke   # real model turns against fake Discord objects (needs ANTHROPIC_API_KEY)
```
