# imp

imp is an AI agent that joins a Discord server as a member. Mention it or reply to it and it answers in the thread, with the server's history, the web and a private workspace to hand. It can also act in the server: post polls and events, react, schedule reminders, watch a page for a change, make images and emojis, and change its own profile.

It's for people who run a server and want an assistant that belongs to the group rather than a chatbot in a separate tab: one that has read the same conversations, keeps track of a thread, and never repeats something from a channel to people who can't see that channel.

## Why it's built this way

A member of a group chat has to do a few things a general chatbot doesn't:

- **Know the room.** imp archives every message it can see in Postgres with full-text search, and catches up on what it missed each time it starts. The model reads that archive through tools instead of only seeing what was said to it.
- **Hold a conversation.** Each reply chain is one durable session. A top-level message starts it, with the channel's recent messages as context, and every reply under it, from anyone, continues it. A follow-up sent while imp is still working steers the running turn instead of starting a second answer.
- **Keep private things private.** Every tool that returns server content returns only channels that everyone who can read the current channel can also read, so a reply never carries a private channel's content to a wider audience. Archive SQL enforces the same rule in Postgres.
- **Survive restarts.** Turns are journaled in Postgres. After a crash or deploy, an unfinished turn resumes and its reply is posted exactly once.
- **Stay contained.** The model's workspace is virtual: a file system per session, stored in Postgres, with an in-process shell. It runs no programs, has no network and can't see the host's files or environment. Links it downloads must resolve only to public addresses.

## How it works

imp is one Rust binary and one Postgres database. The agent itself (model calls, Code Mode, the workspace, compaction and durable sessions) is [nanocode](https://github.com/nanocodexyz/nanocode). imp is the Discord host around it.

```text
Discord gateway event
  -> saved to Postgres (full-text indexed)
  -> mentions or replies to imp: a turn in that reply chain's session
       - messages sent since the session's last turn come along as context
       - a reply in the same chain sent while a turn runs steers it
  -> nanocode runs the turn: Code Mode, the session's workspace, imp's tools
  -> the reply, with any files, is posted as a reply to the message
```

- **Discord.** imp talks to the gateway and REST API with nanocode's own HTTP and WebSocket clients on nanocode's executor. [twilight-model](https://crates.io/crates/twilight-model) supplies the Discord types and permission math.
- **Models.** `IMP_MODEL` picks the main model, and each family runs on its own provider: Claude on the Anthropic Messages API, Gemini on Google's API, GPT on OpenAI's API, and any other `vendor/name` id through OpenRouter. A Gemini or GPT model without its own key also goes through OpenRouter. If the provider refuses a turn, it reruns on `IMP_FALLBACK_MODEL`, a model from another family. The maintainer can switch the main model from Discord with `switch_model`; the choice is saved and imp restarts to load it.
- **Web.** `web_search` and `read_page` ask the main model once, with its provider's own web tools, and return a short answer with sources, so whole pages never enter the conversation. Claude uses Anthropic's web search and web fetch, and Gemini uses Google Search grounding and URL context. OpenAI and OpenRouter have no separate fetch tool, so both calls use their web search.
- **Long questions over history.** `discord_ask` splits a long stretch of the archive into chunks that readers on the main model go through in parallel, and returns findings with the message IDs they rest on.
- **Paid APIs.** With Mercator connected, the `mercator` tool reaches paid outside APIs (scrapers, transcription, data). Searching and describing are free. A run quotes its price first and pays only within the per-run, per-reply and per-day caps.
- **Memory and initiative.** Nothing remembered goes in the prompt by default. When a message uses a phrase, emoji or sticker people asked imp to remember, the turn gets a note saying what it means. Every message is matched against the server's memories: people using one keeps it alive, imp using one makes it less fresh for a few days. In channels the maintainer opts in with `ambient`, a noticer on a cheap model (`IMP_NOTICER_MODEL`, by default `google/gemini-helium`; `off` turns it off) reads each burst of conversation once it settles and notes which memories people are using or the moment echoes, plans worth a follow-up later, how the room feels, and whether imp might react or add a line. A direct reply reads its latest look at no extra cost, and now and then a memory comes to mind there: more likely when the moment echoes it and people use it lately, unlikely right after imp used it, and never for a bit people haven't made their own (used on a few days) or one marked join_only. Each channel's mode is off (the default), shadow (log what imp would do, never act), react (reactions only) or on. Code keeps the manners: a proposal is dropped when people kept talking since, imp never sends a second uninvited line before someone else speaks, reactions and lines have daily ceilings, the same emoji isn't put on the same person twice in a day, and boundaries people set always hold. "again?" or a 👎 on imp's callback makes that memory join_only.
- **Costs.** Every turn logs what it cost in dollars, with the tools it called.

### Tools

| Area | Tools |
| --- | --- |
| Archive | `discord_search`, `discord_read`, `discord_ask`, `discord_sql` (one read-only SELECT as a restricted Postgres role that sees only filtered views), `discord_attachment`, `discord_avatar` |
| Acting in the server | `discord_react`, `discord_poll`, `discord_event`, `discord_message` (edit or delete its own messages), `discord_emoji`, `discord_profile` |
| Files and images | `attach_file` (SVG is rendered to PNG), `crop_image`, `fetch_url`, `generate_image` (Gemini image models, through Gemini's API or OpenRouter) |
| Web | `web_search`, `read_page`, `mercator` |
| Time | `schedule`: one-off and recurring turns or plain posts, turns before a poll closes or an event starts, `watch` (checks a public URL on an interval without the model and starts a turn only when a condition holds or the watch expires) and `on_message` (fires on a matching message). `time_zone` keeps each person's zone |
| Memory and upkeep | `server_memory` (memories people ask imp to keep, the nicknames people give themselves, and boundaries people set about themselves), `ambient` (each channel's mode for imp's own initiative, which only the maintainer sets, and a pause anyone can ask for), `imp_debug` (imp reads its own turn record and transcript to explain what it did), `report_issue` (passes a bug or wish to the maintainer), `switch_model` |

`generate_image` appears only when an image key is set, and `mercator` only when Mercator is connected.

The maintainer is `IMP_MAINTAINER` (a Discord user ID). Without it, it's the maintainer saved in the database, or else the server owner.

## Setup

1. Create a Discord application and bot. Under **Bot**, turn on the **Server Members** and **Message Content** intents.
2. Invite it with the `bot` scope and these permissions: View Channels, Read Message History, Send Messages, Send Messages in Threads, Add Reactions, Attach Files, Embed Links, Create Polls, Create Events and Change Nickname:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot&permissions=580817084599360
   ```

3. Copy `.env.example` to `.env` and set `DISCORD_TOKEN`, `ANTHROPIC_API_KEY` and `POSTGRES_PASSWORD` (or `DATABASE_URL` outside Docker). `ANTHROPIC_API_KEY` is required today even when the main model isn't Claude. Add `GEMINI_API_KEY`, `OPENAI_API_KEY` or `OPENROUTER_API_KEY` for other models; a Gemini or OpenRouter key also turns on image generation. Outside Docker, imp's database user needs no superuser rights, only to own its database and to create one role (`imp_reader`) on first start: `CREATE ROLE imp LOGIN CREATEROLE PASSWORD '…'; CREATE DATABASE imp OWNER imp;`, as `postgres-init.sh` does for Docker Compose.

## Run

```sh
cargo run --release               # start imp
cargo run --release -- --backfill # optional, once: archive past messages, then exit
```

New messages are archived while imp runs, and each start catches up on messages it missed.

With Docker on any Linux machine:

```sh
git clone https://github.com/Slokh/imp && cd imp
cp .env.example .env   # fill it in
docker compose up -d --build
```

This starts Postgres and imp. CI also publishes an image from `main` (`ghcr.io/slokh/imp`): `docker compose pull && docker compose up -d` (after `docker login ghcr.io` if the package is private) uses it instead of compiling on the machine, which needs a few GB of memory. Postgres's superuser stays inside its container: `postgres-init.sh` makes imp an ordinary role that owns its database. `docker compose --profile backup up -d` adds `pgdump`, which writes a daily dump to the `backups` volume and keeps one per weekday. Copy the dumps off the machine for a backup that survives losing it.

## Deploy

On a push to `main`, CI copies the image to ECR and rolls it out on the k3s host through AWS Systems Manager. It reads these repository variables (Settings → Secrets and variables → Actions → Variables) and fails if one is unset:

- `IMP_DEPLOY_ROLE`: the IAM role ARN GitHub's OIDC token assumes
- `IMP_INSTANCE`: the EC2 instance ID of the k3s host
- `IMP_NAMESPACE`: imp's Kubernetes namespace
- `IMP_ECR_REPOSITORY`: the ECR repository the cluster pulls from

`scripts/prod.sh` and `scripts/debug.sh` need `IMP_NAMESPACE` in the environment (`IMP_INSTANCE` is optional; without it they look the host up by tag). `debug.sh replay` also needs `IMP_AWS_ACCOUNT` (the account holding the ECR registry), `IMP_ECR_REPOSITORY` and `IMP_PULL_SECRET` (the cluster's image pull secret for ECR).

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
IMP_TEST_DATABASE_URL=postgres://... cargo test   # the database test skips without it
tests/smoke/run.sh   # real model turns against a fake Discord gateway and API (needs ANTHROPIC_API_KEY, DATABASE_URL and Node)
```

`imp replay` reruns a sample of real turns in dry-run mode, with the current or a candidate `src/instructions.md`, and has a judge model compare each new reply with the one people saw. Each rerun costs about as much as a real turn.
