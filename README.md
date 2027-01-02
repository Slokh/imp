# imp

imp is an AI agent that joins a Discord server as a member. Mention it or reply to it and it answers in the thread, with the server's history, the web and a private workspace to hand. It can also act in the server: post polls and events, react, schedule reminders, watch a page for a change, make images and emojis, and change its own profile.

It's for people who run a server and want an assistant that belongs to the group rather than a chatbot in a separate tab: one that has read the same conversations, keeps track of a thread, and never repeats something from a channel to people who can't see that channel.

## Why it's built this way

A member of a group chat has to do a few things a general chatbot doesn't:

- **Know the room.** imp archives every message it can see in Postgres with full-text search, back to the start of each channel, and catches up on what it missed each time it starts. The model reads that archive through tools instead of only seeing what was said to it.
- **Hold a conversation.** Each reply chain is one durable session. A top-level message starts it, with the channel's recent messages as context, and every reply under it, from anyone, continues it. A follow-up from the same person while imp is still working steers the running turn instead of starting a second answer; anyone else's message waits for its own reply.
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
       - a reply in the same chain sent while a turn runs steers it if the same person wrote it, and otherwise waits its turn
  -> nanocode runs the turn: Code Mode, the session's workspace, imp's tools
  -> the reply, with any files, is posted as a reply to the message
```

- **Discord.** imp talks to the gateway and REST API with nanocode's own HTTP and WebSocket clients on nanocode's executor. [twilight-model](https://crates.io/crates/twilight-model) supplies the Discord types and permission math.
- **Models.** `IMP_MODEL` picks the main model, and each family runs on its own provider: Claude on the Anthropic Messages API, Gemini on Google's API, GPT on OpenAI's API, and any other `vendor/name` id through OpenRouter. A Claude, Gemini or GPT model without its own key also goes through OpenRouter. If the provider refuses a turn, it reruns on `IMP_FALLBACK_MODEL`, a model from another family. The maintainer can switch the main model from Discord with `switch_model`; the choice is saved, imp restarts to load it, and then answers the rest of that message on the new model. A model that doesn't support tools is refused, and a saved one that no longer works gives way to `IMP_MODEL` at startup.
- **Web.** `web_search` and `read_page` ask a model once, with its provider's own web tools, and return a short answer with sources, so whole pages never enter the conversation. Claude uses Anthropic's web search and web fetch, and Gemini uses Google Search grounding and URL context. OpenAI and OpenRouter have no separate fetch tool, so both calls use their web search. On OpenRouter a cheaper model (`WEB_READER` in `src/llm.rs`) reads the results, with the main model as its backup.
- **Long questions over history.** `discord_ask` splits a long stretch of the archive into chunks that readers on the main model go through in parallel, and returns findings with the message IDs they rest on.
- **Paid APIs.** With Mercator connected, the `mercator` tool reaches paid outside APIs (scrapers, transcription, data). Searching and describing are free. A run quotes its price first and pays only within the per-run, per-reply and per-day caps, and what is left of the day's limit.
- **Memory.** Memories people ask imp to keep stay out of the prompt until a message uses one; the turn then gets a note saying what it means. Boundaries people set about themselves always hold.
- **Replies.** A long answer can fold its parts into sections that open when tapped, with Discord's components; a reply with a file that isn't an image goes out plain, so Discord still previews it, and so does one whose components Discord refuses.
- **Buttons, only where they help.** An ordinary answer has none. A reply that just made one event or schedule has Change and Cancel, a one-off reminder for one person has Snooze and Done, and a failed turn has Try again and Delete (src/actions.rs, src/menu.rs).
- **Any message's Apps menu.** Right-click (or hold) a message and pick Ask imp, which can answer so only the asker sees it, or Remind me. imp registers both when it connects.
- **Polls and events finish themselves.** When a poll imp made closes, it says what won, and offers to make the winner of a plan an event. When an event it made starts, it pings whoever marked Interested (src/awaited.rs).
- **One server at a time.** Everything imp keeps belongs to one server: the archive, memories, nicknames, boundaries, time zones, the store, schedules, reports, Imprints and their address. A turn reads and changes only its own server's, even for someone who is in several (src/db).
- **Servers it's on in.** Anyone can invite imp, but it reads, keeps and says nothing in a server until the maintainer approves it from the direct message imp sends them, or from the console. Approving a new server posts one hello there, before anything is kept: what imp does, that it stores the server's full message history, when that is deleted, and what admins can set up. It goes in the channel Discord announces joins in, or else the text channel the most people read; if imp can't post in any, the server stays unapproved. The maintainer can suspend a server there and resume it: meanwhile imp answers nothing, runs no schedules, serves none of its Imprints and archives nothing, since it reads only where it is on. What it already kept stays. Resuming reads the messages that were missed and runs each schedule that came due, once. When imp is removed from a server, its Imprints go offline at once and everything kept for it is deleted from the database after 7 days, or right away if the maintainer says so (src/servers.rs). That includes the log lines that name the server, or a channel, turn, message or schedule in it; the few that name none go when they are 30 days old. Backups made before that can still hold it, so it is all gone within about three weeks of the removal.
- **Costs.** Every paid call is a row of the `spend` table as soon as its answer arrives (`src/spend.rs`): which server, channel, reply chain and turn it was for, what it was for, the model, its tokens and its dollars. The dollars are what the provider said it charged, or else its tokens at list price; a call whose price isn't known says so instead of counting as free. Deleting a server's data keeps only the day, kind, provider and dollars, so totals don't shrink. The console shows them by day, server, channel, model, reply chain, Imprint and schedule, beside what OpenRouter and Mercator say they charged (src/imprints/launcher/console.rs); `scripts/debug.sh costs` adds them up in a terminal. Anyone can ask imp what an answer cost, by replying to it, in a channel whose readers can all see that answer.
- **Daily limits.** Each server may spend $10 a day and all of them together $50, in UTC days; the maintainer changes either from the console. Past a limit, imp answers whoever asks with a fixed line saying when it is back, without a model call. Schedules and watches that could start a turn wait and then run once, while plain reminders still go out. A message trigger that would start a turn is skipped. A turn already running finishes, so a day can end a little over, and a call of unknown price doesn't count.

### Tools

| Area | Tools |
| --- | --- |
| Archive | `discord_search`, `discord_read`, `discord_ask`, `discord_sql` (one read-only SELECT as a restricted Postgres role that sees only filtered views), `discord_attachment`, `discord_avatar` |
| Acting in the server | `discord_react`, `discord_poll`, `discord_event`, `discord_message` (edit or delete its own messages, forward anyone's), `discord_emoji`, `discord_profile` |
| Files and images | `attach_file` (SVG is rendered to PNG, a GLB model becomes an STL to print; files can be spoilers), `crop_image`, `fetch_url`, `generate_image` (Gemini image models, through Gemini's API or OpenRouter) |
| Imprints | `publish` (publish or update a page), `imprint_guide` (how to build one, read only then), `imprint_list` (find links or share the Library button), `imprint_state` (read shared state), `imprint_checkout` (copy published files, or another reply chain's unpublished draft, for editing) and `imprint_errors` (browser errors) |
| Web | `web_search`, `read_page`, `mercator` |
| Time | `schedule`: one-off and recurring turns or plain posts, turns before a poll closes or an event starts, `watch` (checks a public URL on an interval without the model and starts a turn only when a condition holds or the watch expires) and `on_message` (fires on a matching message, such as every one with a print file or a link to a site, or only adds vote reactions to each one, without a turn; imp adds them itself to an entry someone asks it for in words). `time_zone` keeps each person's zone |
| Memory and upkeep | `server_store` (small values kept by key, such as scores and lists), `server_memory` (memories people ask imp to keep, the nicknames people give themselves, and boundaries people set about themselves), `imp_debug` (imp reads its own turn record and transcript to explain what it did, or adds up what an answer cost), `report_issue` (files or follows up on feedback; the maintainer can close a report explicitly), `server_settings` (the server's address and default time zone, who its admins are and deleting an Imprint), `switch_model` |

`generate_image` appears only when an image key is set, and `mercator` only when Mercator is connected.

### Who can change what

The maintainer is `IMP_MAINTAINER` (a Discord user ID), in every server. A server's admins are its owner, anyone whose role has Administrator or Manage Server, and anyone with the role the first two picked by asking imp. Code checks this on every change (`App::admin`), and again when someone presses the button that confirms it. An admin reaches only their own server.

| Who | What |
| --- | --- |
| The owner and people who manage the server | Picking the admin role |
| Server admins | The server's address and default time zone, deleting its Imprints, imp's nickname, other people's boundaries and sensitive memories, and Change and Cancel on anyone's event or schedule (moderators too) |
| Anyone who asks | A new emoji of imp's, which it uses only in that server |
| The maintainer only | imp's picture, banner, About Me and status, which show in every server, the console, approving and suspending servers, daily limits, `switch_model`, deleting another server's Imprints and closing feedback |

## Setup

1. Create a Discord application and bot. Under **Bot**, turn on the **Server Members** and **Message Content** intents.
2. Invite it with the `bot` scope and these permissions: View Channels, Read Message History, Send Messages, Send Messages in Threads, Add Reactions, Attach Files, Embed Links, Create Polls, Create Events and Change Nickname:

   ```text
   https://discord.com/oauth2/authorize?client_id=<APPLICATION_ID>&scope=bot&permissions=580817084599360
   ```

   Once imp has connected, **Add App** on its Discord profile asks for the same.

3. Copy `.env.example` to `.env` and set `DISCORD_TOKEN`, `IMP_MAINTAINER` (your Discord user ID; share a server with imp so it can message you) and `POSTGRES_PASSWORD` (or `DATABASE_URL` outside Docker). Then set a key for the main model: `ANTHROPIC_API_KEY` for the default, Claude, or `GEMINI_API_KEY`, `OPENAI_API_KEY` or `OPENROUTER_API_KEY` with `IMP_MODEL` set to a model it runs. An OpenRouter key alone also runs the default; a Gemini or OpenRouter key also turns on image generation. Outside Docker, imp's database user needs no superuser rights, only to own its database and to create one role (`imp_reader`) on first start: `CREATE ROLE imp LOGIN CREATEROLE PASSWORD '…'; CREATE DATABASE imp OWNER imp;`, as `postgres-init.sh` does for Docker Compose.

## Run

```sh
cargo run --release
```

New messages are archived while imp runs, and each start catches up on messages it missed. The first time it sees a channel or a public thread it reads it back to its start, which takes about a second for every 100 messages; it answers meanwhile, and its prompts name the channels it is still reading, so it doesn't take a gap for an answer. A channel opened to imp later is read then. A read cut short by a restart starts over.

With Docker on any Linux machine:

```sh
git clone https://github.com/Slokh/imp && cd imp
cp .env.example .env   # fill it in
docker compose up -d --build
```

This starts Postgres and imp. CI also publishes an image from `main` (`ghcr.io/slokh/imp`): `docker compose pull && docker compose up -d` (after `docker login ghcr.io` if the package is private) uses it instead of compiling on the machine, which needs a few GB of memory. Postgres's superuser stays inside its container: `postgres-init.sh` makes imp an ordinary role that owns its database. `docker compose --profile backup up -d` adds `pgdump`, which writes a daily dump to the `backups` volume and keeps one per weekday. Copy the dumps off the machine for a backup that survives losing it.

## Imprints

Ask imp in a Discord channel to make a public game, toy or page. It publishes a workspace folder with an `index.html`, and the reply has a button that opens the page. Anyone with the link can open it, so don't publish anything you don't want on the public internet.

Published pages are called Imprints. Each server owns its own: publishing the same name from any conversation in the server makes a new version at the same URL and keeps the page's history and state, and another name makes another Imprint. The latest version lives at `https://<server>.imp.house/i/<imprint>/`, older ones at `/i/<imprint>/v/<number>/`.

Every server has an address like `s-0123456789abcdef.imp.house` that never changes, and its admins can add a name, like `paper-club.imp.house`. imp's links use the name when there is one, and the first address redirects to it. Changing the name frees the old one, whose links stop working.

The server's address opens its library. It asks for Discord sign-in and lists the Imprints whose original and latest publishing channels the member can see. That keeps the list private, not the pages.

imp counts how many people open each Imprint a day, and how many came back another day. It counts people who sign in, which every Activity needs, and keeps an ID that means nothing outside that Imprint. Ask imp how many people play something, or run `scripts/debug.sh imprints`.

A page that was never published can be picked up from another reply chain: ask imp to go on with it, and it copies the files into the new conversation. That works only where everyone who sees the reply can also read the channel it was built in.

There are no slash commands. People set up their server by asking imp:

- "@imp make our address paper-club" gives the server a name. Replacing one waits for a button.
- "@imp set this server's time zone to London" sets the zone of everyone who hasn't given their own.
- "@imp delete the pocket-putt Imprint" deletes it with its versions and state, once an admin presses the button. imp's maintainer can name another server's address.
- "@imp let the mods role change your settings" picks the admin role, once someone who manages the server presses the button.

`scripts/revise.sh <server> <imprint> <folder> [--activity]` publishes a new version of an existing Imprint from a local folder, without a Discord message or a model turn. Files missing from the folder keep their latest published contents.

### Pages

Pages run in a sandbox with scripts, canvas, media, relative assets and CDN libraries, but no cookies, browser storage or service workers. imp adds `window.imp` to every HTML page: who is playing, shared state, saved progress, the library tile, sharing to Discord and tabs. These need Discord sign-in, so they work only in Imprints published as Activities. The [SDK declarations](https://imp.house/imp.d.ts) document each call and its limits. Shared state is open to every player, so don't keep secrets or authoritative scores in it. Uncaught errors are saved for `imprint_errors`.

An `imprint.json` beside `index.html` gives the library a title, summary and optional cover and look:

```json
{ "title": "Paper Planes", "summary": "Fold a design and see how far it flies.", "cover": "art/cover.webp",
  "look": { "paper": "#f4e9cf", "ink": "#33241a", "pop": "#c8452f", "voice": "book" } }
```

The look colors the tile, the opening screen, the bar around the page and the share card (the Imprint's cover or a picture of its canvas, with the result in its typeface), and light paper makes `/imp.css` light. Without a cover, imp draws one.

A version is at most 20 MiB and 128 files and folders. A server can publish as many as it likes. Serving pages makes no model calls.

### Discord Activities

An Imprint can also be published as a Discord Activity: ask imp for one, or ask it to republish an existing game as one. **Play** opens it inside Discord and **Browser** opens it on the web, with the same files and shared state. **Library** opens the library in Discord. Both launchers sign the player in with Discord and tell the page their display name, username and avatar, never their account ID, credentials or session cookie. Discord's proxy can block external CDNs, so keep an Activity's dependencies in its folder.

They work in every server imp is on in. An Activity opens only the Imprints of the server it runs in, and only for that server's members. To turn them on, in the [Discord Developer Portal](https://discord.com/developers/applications) for the bot's application:

1. Enable Activities, select Web, iOS and Android under Supported Platforms, and map the Activity URL `/` to `open.imp.house` (no separate service or DNS record).
2. Under OAuth2, register `https://open.imp.house/oauth/callback`.
3. Store the OAuth2 client secret as the Actions secret `IMP_DISCORD_CLIENT_SECRET` (not the bot token), then deploy. Remove it and redeploy to turn Activities off.

Until Discord verifies the application, it [launches Activities only in servers with fewer than 25 members](https://support-dev.discord.com/hc/en-us/articles/26576097154199). In a larger one, **Browser** still works.

The Discord SDK bundle is pinned and checked in, so Cargo and the running bot don't need Node or a CDN. Regenerate it from `src/imprints/launcher-ui` with `npm ci --ignore-scripts && npm run --silent bundle > discord-sdk.mjs`, and keep the bundled package's license.

### Console

`https://open.imp.house/console` shows the maintainer what imp spends, for one server or all of them: by day, server, channel, model and kind of work, the costliest reply chains and single replies, each Imprint, schedule and Mercator run, and how the records compare with what OpenRouter and Mercator say they charged. It also lists every server's state and errors, approves, suspends and resumes them, and sets the daily limits.

To anyone else it's a page that doesn't exist. Sign in at `https://open.imp.house/login`, which then opens it; a browser stays signed in for 30 days. It runs on the launcher, so it needs the settings above. It shows amounts, times and names, never messages or error text, and opening it makes no model calls.

### Reports

People report problems and wishes by telling imp, and imp files a report itself when it can't do what someone wants. `scripts/debug.sh feedback` lists them. A commit with a line `Closes report 12`, or `Closes report 12: what changed`, closes that report once it is deployed; the note is what imp tells people about it. imp can also pass each one to Claude Code the moment it is saved (`src/reports.rs`): it starts a [scheduled task](https://code.claude.com/docs/en/routines#add-an-api-trigger) through the task's API trigger, with the report, the conversation around it, the server's other reports and what imp did for the request behind it, and makes no model call itself. If that fails, imp sends the maintainer a direct message, and the report is still in the list.

Anyone in a server can write a report, so the task's prompt should treat it as data, and the task should have no connectors. To turn it on, set `IMP_REPORTS_HOOK` to the trigger's Fire URL, a space and its token; for the deployed instance that is an Actions secret, read at the next deploy. Remove it and redeploy to turn it off.

## Design system

[Hex](https://imp.house/hex/) shows the tokens, components and patterns that Imprints can share. A page opts in with `<link rel="stylesheet" href="/imp.css">` and an `imp-ui` wrapper; charts and other artifacts can use the same tokens from `/imp-tokens.json`.

[`packages/ui`](packages/ui) holds the tokens and components. `apps/` holds the [homepage](apps/home) and the [Hex viewer](apps/hex). `npm run build` regenerates the checked-in assets the binary serves, `npm test` checks them, and `npm run preview` opens the viewer; production doesn't need Node. Font licenses sit beside the fonts.

## Deploy

This is how the maintainer's own instance ships; a fork can skip it and run with Docker Compose as above. Without the variables below the deploy job fails and nothing else is affected.

On a push to `main`, CI copies the image to ECR and rolls it out on the k3s host through AWS Systems Manager. It reads these repository variables (Settings → Secrets and variables → Actions → Variables) and fails if one is unset. Its logs hide their values:

- `IMP_DEPLOY_ROLE`: the IAM role ARN GitHub's OIDC token assumes
- `IMP_INSTANCE`: the EC2 instance ID of the k3s host
- `IMP_NAMESPACE`: imp's Kubernetes namespace
- `IMP_ECR_REPOSITORY`: the ECR repository the cluster pulls from
- `IMP_CLOUDFLARE_ACCOUNT_ID` and `IMP_CLOUDFLARE_ZONE_ID`: Cloudflare IDs for the account and the `imp.house` zone
- `IMP_MAINTAINER`: the Discord user ID of whoever runs imp

Set the Actions secret `IMP_CLOUDFLARE_API_TOKEN` once before deploying. Use a Cloudflare custom token with **Cloudflare Tunnel: Edit** for just the hosting account and **DNS: Edit** for just the `imp.house` zone. Tunnel permission is account-scoped; it does not go into the pod. In a signed-in shell, enter the token at a hidden prompt and pipe it straight to GitHub:

```bash
read -rs -p 'Cloudflare token: ' cf_token; printf '\n'
printf %s "$cf_token" | gh secret set IMP_CLOUDFLARE_API_TOKEN --repo Slokh/imp
unset cf_token
```

CI reconciles the Cloudflare tunnel, ingress rules and proxied apex/wildcard CNAMEs. It passes the separate connector credential to k3s encrypted in transit through the SSM command and installs it as a Kubernetes Secret. The same rollout renders the ECR image into the checked-in k3s Deployment and applies it with the cloudflared sidecar. The pod only listens on loopback for the sidecar; it needs no Kubernetes Service, load balancer or open inbound ports.

The Watch workflow checks [/health](https://imp.house/health) from outside the host, about every 15 minutes. It fails when imp is down or has lost Discord or its database. The workflow then opens an issue assigned to the repository's owner and closes it once imp is back, so each outage sends one GitHub notification.

`scripts/ask.sh <message>` asks the production model something under `main`'s instructions and the working tree's, a few times each, to see what a change to `src/instructions.md` does. It needs `GEMINI_API_KEY` or `OPENROUTER_API_KEY`, and gives the model no tools or server. `scripts/choices.sh` checks that the model still picks the right tool for everyday requests; run it after changing the instructions or a tool's description. Both pay for real model calls.

`scripts/prod.sh`, `scripts/debug.sh` and `scripts/revise.sh` need `IMP_NAMESPACE` in the environment (`IMP_INSTANCE` is optional; without it they look the host up by tag).

### Restore the database

AWS Backup snapshots the Postgres disk daily at 07:00 UTC and keeps each snapshot for 14 days, so a restore can lose about a day. On December 29, 2026 a nightly snapshot was restored onto a temporary machine with these steps: Postgres answered in just over two minutes, every table could be read, and its messages and turns matched production's up to the snapshot. On January 1, 2027 imp itself was started on a restored copy, against a stand-in for Discord: it came up without errors, found every message and turn, and answered a new message. The same day a restored disk was [swapped into production](#put-a-restored-disk-into-production) and back.

Never boot from a snapshot, or start imp on the copy with its real token or a way to the internet: it would answer Discord as a second imp, and post whatever schedules have come due since the snapshot. Attach the snapshot as a second disk on a clean machine that accepts no connections, and start only Postgres.

```bash
# The newest snapshot of the Postgres disk
aws ec2 describe-snapshots --owner-ids self --filters Name=volume-id,Values=<postgres-volume> Name=status,Values=completed \
  --query 'sort_by(Snapshots,&StartTime)[-1].[SnapshotId,StartTime]' --output text
# A security group with no way in, and only HTTPS out
aws ec2 create-security-group --group-name imp-restore-test --description "imp restore test, temporary" --vpc-id <vpc>
aws ec2 authorize-security-group-egress --group-id <group> --ip-permissions 'IpProtocol=tcp,FromPort=443,ToPort=443,IpRanges=[{CidrIp=0.0.0.0/0}]'
aws ec2 revoke-security-group-egress --group-id <group> --ip-permissions 'IpProtocol=-1,IpRanges=[{CidrIp=0.0.0.0/0}]'
# A clean Amazon Linux 2023 x86_64 machine; terminating it deletes both disks
aws ec2 run-instances --image-id <al2023-ami> --instance-type t3a.medium --subnet-id <subnet> --security-group-ids <group> \
  --instance-initiated-shutdown-behavior terminate --metadata-options HttpTokens=required,HttpEndpoint=enabled \
  --block-device-mappings '[{"DeviceName":"/dev/xvda","Ebs":{"VolumeType":"gp3","Encrypted":true,"DeleteOnTermination":true}},{"DeviceName":"/dev/sdf","Ebs":{"SnapshotId":"<snapshot>","VolumeType":"gp3","Encrypted":true,"DeleteOnTermination":true}}]' \
  --user-data file://userdata.sh
```

`userdata.sh` runs as root and prints to the serial console. Print only counts and times there:

```bash
#!/bin/bash
exec >/dev/console 2>&1
shutdown -h +90   # removes the machine even if you forget
mkdir -p /restore && mount -t ext4 -o nosuid,nodev,noexec /dev/disk/by-uuid/<filesystem-uuid> /restore
dnf install -y -q docker && systemctl start docker
docker run -d --name pg --network none -e PGDATA=/var/lib/postgresql/data/pgdata -v /restore/imp:/var/lib/postgresql/data postgres:17-alpine
until docker exec pg pg_isready -q -U postgres; do sleep 1; done
docker exec pg psql -U postgres -d imp -c 'select count(*), max(created_at) from imp.messages'
docker exec pg sh -c 'pg_dump -U postgres -d imp > /dev/null' && echo dump ok
docker exec pg pg_amcheck -U postgres -d imp --install-missing --heapallindexed && echo amcheck ok
docker stop -t 60 pg
```

To start imp on the copy too, put it, Postgres and a stand-in for Discord and the model on a Docker network made with `--internal`, which has no way out. Build the images before mounting the disk; building imp also needs port 80 out, and about four minutes on a `c7a.2xlarge`. `--network none` above becomes `--network restore`.

```bash
docker network create --internal restore
docker exec pg psql -U postgres -d imp -c "ALTER ROLE imp PASSWORD 'restore'"   # on the copy only
docker run -d --name imp --network restore -e DATABASE_URL=postgres://imp:restore@pg:5432/imp -e DISCORD_TOKEN=test \
  -e IMP_DISCORD_API=http://fake:7979 -e IMP_DISCORD_GATEWAY=ws://fake:7979 \
  -e ANTHROPIC_API_KEY=none -e IMP_ANTHROPIC_URL=http://fake:7979/v1/messages -e IMP_MAINTAINER=999 imp
```

The stand-in, `fake` here, works like `tests/smoke/fake-discord.mjs` but offers the restored server's own ID and channels, since imp only answers in a server it has approved. imp logs `model.unusable` and falls back to the default model, because the saved one has no key here.

Read the results, then remove the machine and, once it has terminated, its security group:

```bash
aws ec2 get-console-output --instance-id <instance> --latest --query Output --output text
aws ec2 terminate-instances --instance-ids <instance>
aws ec2 wait instance-terminated --instance-ids <instance>
aws ec2 delete-security-group --group-id <group>
```

### Put a restored disk into production

On January 1, 2027 production ran on a disk restored from the last nightly snapshot, with imp off, and went back to its own with nothing lost. imp was off for 87 seconds: 60 for it to stop, 8 to swap the disk in and 4 to go back. Keeping the restored disk hasn't been tried. In a rehearsal on a temporary machine with no way out, the cluster also came up from a restored copy of its own disk. The first full read of a new disk is slow, because AWS fetches it from the snapshot as it is read.

What was written after the snapshot is missing: turns, memories, settings, schedules, Imprints and spend. imp reads missed messages back from Discord when it starts, but doesn't answer them. It posts reminders that came due since the snapshot again, and has back any message deleted since.

Merge nothing meanwhile, since a deploy starts imp. Creating and attaching the disk needs more access than `scripts/prod.sh` does:

```bash
aws ec2 create-volume --snapshot-id <snapshot> --availability-zone <zone> --volume-type gp3 --encrypted
aws ec2 wait volume-available --volume-ids <new-volume>
aws ec2 attach-volume --volume-id <new-volume> --instance-id <host> --device /dev/sdh
```

Run this with `scripts/prod.sh`. The old disk stays attached and unchanged, so going back is the same script with the old volume's ID. Find the disk by its ID, as here: both have the same filesystem UUID.

```bash
set -e
volume=<new-volume> mount=<postgres-mount>
disk=$(lsblk -ndo NAME,SERIAL | awk -v id="${volume//-/}" '$2 == id { print "/dev/" $1 }')
[ -b "$disk" ]
k scale deployment/imp --replicas=0
k wait --for=delete pod -l app=imp --timeout=90s
k scale statefulset/imp-postgres --replicas=0
k wait --for=delete pod/imp-postgres-0 --timeout=90s
umount "$mount"
mount "$disk" "$mount"
[ -s "$mount/imp/pgdata/PG_VERSION" ]   # without its data, Postgres would quietly start an empty database
k scale statefulset/imp-postgres --replicas=1
k rollout status statefulset/imp-postgres --timeout=300s
until imp_sql -c 'select 1' >/dev/null 2>&1; do sleep 1; done   # the cluster takes a moment to route to it
imp_sql -c 'select count(*), to_timestamp(max(created_at) / 1000) from imp.messages'
```

If the counts look right, start imp with `k scale deployment/imp --replicas=1` and check [/health](https://imp.house/health).

To keep the new disk, its ID must replace the old one in two places. Until then the nightly backup still copies the old disk, and a restarted or replaced host uses the old disk or can't start:

- `POSTGRES_VOLUME_ID` in the host's `runtime.env`, which a restart reads.
- `postgres_volume_id` in the Terraform variables for the host, kept in `Slokh/discord-ai-agent`. It sets the backup, the host's permission to attach the disk, and what a replacement host mounts.

Keep the old disk until the new one has been backed up.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
IMP_TEST_DATABASE_URL=postgres://... cargo test   # the database test skips without it
tests/smoke/run.sh   # real model turns against a fake Discord gateway and API (needs ANTHROPIC_API_KEY, DATABASE_URL, Node and psql)
MODE=buttons tests/smoke/run.sh   # the Apps menu, buttons, polls and events, with canned model replies (needs only DATABASE_URL, Node and psql)
MODE=imprints tests/smoke/run.sh  # publish, open, serve, update and moderate
MODE=activity tests/smoke/run.sh  # publishing, launching, shared Activity state and the console
MODE=isolation tests/smoke/run.sh # two servers side by side, each keeping to its own
MODE=gate tests/smoke/run.sh      # a new server waiting for approval, imp's hello there, and one imp is removed from
MODE=turns tests/smoke/run.sh     # two people in one reply chain, blank web searches, and models without tools
```

## License

MIT; see [LICENSE](LICENSE). The bundled DejaVu fonts keep their own license in `assets/fonts/LICENSE`.
