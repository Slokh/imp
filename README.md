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
- **Memory and initiative.** Memories people ask imp to keep stay out of the prompt until a message uses one; the turn then gets a note saying what it means. In channels the maintainer opts in with `ambient` (by asking: "enable only in #general", "disable everywhere"), imp joins a conversation now and then without being asked (src/hangout.rs). Free rules spot one (five messages from two or more people in ten minutes), a cheap model says once per conversation whether joining is worth it, and then the main model reads the chat and says one line or stays quiet. It stays about ten minutes, answering without an @, then leaves. Code keeps the manners (src/ambient.rs) and checks them before anything is paid for: hours between lines, longer when the last one was ignored, a daily budget, and boundaries people set always hold.
- **Replies.** A long answer can fold its parts into sections that open when tapped, with Discord's components; a reply with a file that isn't an image goes out plain, so Discord still previews it, and so does one whose components Discord refuses.
- **Buttons, only where they help.** An ordinary answer has none. A reply that just made one event or schedule has Change and Cancel, a one-off reminder for one person has Snooze and Done, and a failed turn has Try again and Delete (src/actions.rs, src/menu.rs).
- **Any message's Apps menu.** Right-click (or hold) a message and pick Ask imp, which can answer so only the asker sees it, or Remind me. imp registers both when it connects.
- **Polls and events finish themselves.** When a poll imp made closes, it says what won, and offers to make the winner of a plan an event. When an event it made starts, it pings whoever marked Interested (src/awaited.rs).
- **Costs.** Every turn logs what it cost in dollars, with the tools it called.

### Tools

| Area | Tools |
| --- | --- |
| Archive | `discord_search`, `discord_read`, `discord_ask`, `discord_sql` (one read-only SELECT as a restricted Postgres role that sees only filtered views), `discord_attachment`, `discord_avatar` |
| Acting in the server | `discord_react`, `discord_poll`, `discord_event`, `discord_message` (edit or delete its own messages, forward anyone's), `discord_emoji`, `discord_profile` |
| Files and images | `attach_file` (SVG is rendered to PNG; files can be spoilers), `crop_image`, `fetch_url`, `generate_image` (Gemini image models, through Gemini's API or OpenRouter) |
| Sites | `publish` (publish or update a server's site), `site_list` (find canonical Imprint links or share the Games hub), `site_state` (read shared Imprint data), `site_checkout` (copy published files for editing), and `site_errors` (browser diagnostics) |
| Web | `web_search`, `read_page`, `mercator` |
| Time | `schedule`: one-off and recurring turns or plain posts, turns before a poll closes or an event starts, `watch` (checks a public URL on an interval without the model and starts a turn only when a condition holds or the watch expires) and `on_message` (fires on a matching message). `time_zone` keeps each person's zone |
| Memory and upkeep | `server_store` (small values kept by key, such as scores and lists), `server_memory` (memories people ask imp to keep, the nicknames people give themselves, and boundaries people set about themselves), `ambient` (where imp acts on its own initiative, by channel or for the whole server, which only the maintainer sets, and a pause anyone can ask for), `imp_debug` (imp reads its own turn record and transcript to explain what it did), `report_issue` (files or follows up on feedback; the maintainer can close a report explicitly), `switch_model` |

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

## Sites

Ask imp in a Discord channel to make a public game, toy or page. It publishes a dedicated workspace folder with an `index.html`. The Discord reply has one **Open** button that goes straight to the public page. Published pages don't use cookies. Don't publish anything you don't want on the public internet.

Each server owns its Imprints. Publishing the same URL name from any conversation in that server updates the existing Imprint, keeping its URL, history, and state. Another name creates a separate Imprint. The latest lives at `https://<server>.imp.house/i/<site>/`; old versions live at `/i/<site>/v/<number>/`. Admins can choose their server's slug with `/sites subdomain`; otherwise it is random. Older URLs still work, and a rename keeps the previous subdomain pointing to the same Imprints. No republishing is required. `/sites delete` removes a site, its versions and state. `/sites delete-global` is available only to the explicitly configured imp maintainer.

`scripts/revise.sh <server> <imprint> <folder> [--activity]` publishes a new version from a local folder without a Discord message or a model turn. Files missing from the folder keep their latest published contents. It only updates existing Imprints, and the usual limits apply. The new version doesn't change who can see the Imprint or where it sits in the library. `--activity` makes a browser-only Imprint open as an Activity.

Open the server's subdomain directly to browse its Imprints. The catalog requires Discord sign-in, current server membership, and access to both the original and latest publishing channels. Private threads and unknown sources aren't listed. This protects the catalog, not previously published public content or links. In Discord, imp uses the same URLs with the reply channel's normal visibility rules.

HTML runs in a sandbox with scripts, canvas, media, relative assets and CDN libraries, but no cookies, browser storage or service workers. `/imp.js` is loaded automatically on HTML pages. The [Imprint SDK declarations](https://imp.house/imp.d.ts) are also served as plain text.

- `imp.me` is a site-specific **string** (not `imp.me.id`), or `null` without a player grant. Grants expire after 12 hours; reopening the Imprint renews it if you’re signed in.
- `imp.profile` starts at `null` and becomes available for signed-in Activity players after launch. When present it is `{ displayName, username, avatarUrl }`; `avatarUrl` is a short site-local PNG URL or `null`. Save the URL, not the image bytes, in records such as leaderboard entries. Read it on load and on the window's `imp:profile` event. Use names as text, and don't save or share someone's profile without asking.
- `await imp.get(key)` returns the JSON value or `null`, `await imp.set(key, value)` returns `true`, and `await imp.list()` returns a plain object. Keys are 1–64 ASCII letters, digits, dots, underscores or hyphens, with no leading dot. Each site gets 64 keys and 4096 UTF-8 JSON bytes per value. Calls reject with `Error` on failure. State is collaborative, not for secrets or authoritative scores.
- `await imp.loadProgress()` resumes the current signed-in player's saved run, or returns `null`. `await imp.saveProgress(value)` replaces the snapshot and returns `true`; `saveProgress(null)` clears it. Save up to 4096 JSON bytes at meaningful checkpoints, not on every frame or only at close. Use a small versioned snapshot and keep best scores in separate shared state. Each site has up to 64 player saves; they don't use its 64 shared keys and aren't returned by `imp.list()`.
- `await imp.tile('Mika leads by 4')` puts one line of up to 48 characters on this Imprint's tile in the library, with the face of the signed-in player who set it. Call it when something changes that a friend would want to know, not on every load. `imp.tile(null)` returns the tile to its title.
- In Discord, use `imp.canShare` to show a **Share** button and call `await imp.share({ headline, detail, image, action })` directly from a click or tap. Every field is optional; a string still works as detail. Use a clear HTML title and optional artwork from the published folder (PNG, JPEG, or WebP up to 512 KiB, passed as `{ path, alt }`). The player previews and confirms the card in the current channel. It gets **Play** (or **Open** if `action: "open"`) and **Browser** buttons. Returns whether the card was posted; not available in the standalone browser view.
- Handle errors where you can. The helper saves uncaught JS errors and unhandled rejections for `site_errors`, not errors your code catches. This doesn't start a model turn.
- For mobile, include `<meta name="viewport" content="width=device-width, initial-scale=1">`, size the game to its frame, and support touch as well as keyboard. The same page opens in a 320-pixel phone, a landscape phone, a Discord panel and a full desktop window, and can be resized while open. Rearrange for the space instead of scaling or centering one phone layout. Use relative asset URLs so older versions still work.

For an Activity with multiple sections, use SDK tabs instead of adding a header or a second nav. Pass two to four tabs with short labels. The launcher puts them under a tall frame and beside a wide one, never over it. When the player came from the library, the server's icon sits with them and goes back there. Single-screen apps need no registration. This works inside Discord and in the browser Activity launcher, not on an ordinary public page; check `imp.canNavigate` before hiding any in-page fallback controls.

```js
const tabs = [{ id: 'play', label: 'Play' }, { id: 'scores', label: 'Scores' }];
function show(id = 'play') {
  document.querySelector('#play').hidden = id !== 'play';
  document.querySelector('#scores').hidden = id !== 'scores';
  imp.navigation({ tabs, active: id, onSelect: show });
}
show();
```

Call `imp.navigation(null)` to hide app tabs during a single-screen flow. The way back to the library remains.

A version is at most 20 MiB and 128 files and directories. A server gets 36 active sites, 60 versions per site, 45 publishes per UTC day, and 192 MiB total across version payloads. Site state holds up to 64 keys of at most 4096 bytes of JSON each. Builds use the usual requested Discord turns; serving, state and diagnostics make no model calls.

Add an `imprint.json` beside `index.html` to give the library a title, summary, type, look and optional artwork:

```json
{ "title": "Paper Planes", "summary": "Fold a design and see how far it flies.", "kind": "game", "cover": "art/cover.webp",
  "look": { "paper": "#f4e9cf", "ink": "#33241a", "pop": "#c8452f", "voice": "book" } }
```

Use a title of up to 60 characters, a one-line summary of up to 140, and `game`, `tool`, `guide`, or `site` for `kind`. Covers are optional published PNG, JPEG or WebP files up to 512 KiB. Without one, imp draws an illustration in the Imprint's colors, without republishing or model calls.

`look` is how the Imprint appears around its own page: `paper` is the background, `ink` the text (at least 4.5:1 against paper), `pop` one accent, and `voice` its display face: `block`, `round`, `book` or `pixel` (`Imp Block`, `Imp Round`, `Imp Book` and `Imp Pixel` in `/imp.css`). It colors the tile, the opening screen and the bar around the frame, so use the same values in the page. Without a look, the tile gets a palette picked from the site's name.

### Imprints in Discord

Ask imp to publish as a Discord Activity in the pilot server. Activities have **Play** (inside Discord) and **Browser** (the public page). Both open the same published files and use the same shared state. On the web, Activities open at `open.imp.house` after Discord sign-in; regular sites stay public. To add these controls to an existing game, ask imp to republish it as a Discord Activity. The web and embedded launchers give signed-in players access to shared state. Games don't receive Discord account IDs or credentials. Published Activities receive the signed-in player's Discord display name, username and avatar from the SDK. The launcher shows the Imprint's name in its own look while it loads and reserves space above the frame for Discord's floating controls on touch screens. Size games to the available frame; don't add Discord-specific top padding yourself. Navigation, when needed, sits below a tall frame or beside a wide one. Published pages never receive the browser session cookie or Discord tokens, and playing does not call a model.

The Activity sandbox and Discord's proxy may block external CDNs or browser features that work on the normal site. Use relative assets and keep dependencies in the published folder for the most reliable results. Use **Play** to open an Imprint in Discord. Shared results use the same Play button, with **Browser** as a second option. Use **Games** to open the server library in Discord. **Play** starts an Activity; **Open** opens a browser-only site. The server subdomain’s root opens the same library on the web. If an old published site duplicates the library, a server admin can run `/sites hub-alias site:<slug>` to send its existing links to the built-in library without deleting it. Use `/sites hub-restore site:<slug>` to restore the original. Ask imp for the games to get a standalone button you can share or pin like any other message. The hub reuses the server catalog and checks access to its publishing channels for each player. Imp can also look up shared scores and results when asked; it never reads personal saves.

To enable it, in the [Discord Developer Portal](https://discord.com/developers/applications) for the bot's application:

1. Enable Activities, select Web, iOS, and Android under Supported Platforms, and set the Activity URL mapping for `/` to `arcade.imp.house` (no separate service or DNS record).
2. Under OAuth2, register `https://open.imp.house/oauth/callback` and keep `https://arcade.imp.house/oauth/callback` for existing browser links.
3. Set the repository variable `IMP_ARCADE_GUILD` to the pilot server's ID, and store the OAuth2 client secret as the Actions secret `IMP_DISCORD_CLIENT_SECRET` (not the bot token). Set both before a deploy to enable it; remove both and redeploy to turn it off. Keep the app unlisted for the pilot.

The SDK bundle is pinned and checked in so Cargo and the running bot don't need Node or a CDN. Regenerate it from `src/sites/arcade-ui` with `npm ci --ignore-scripts && npm run --silent bundle > discord-sdk.mjs`, and retain the bundled package's license.

## Hex design system

Open [Hex](https://imp.house/hex/) for foundations, interactive components, utility, guide, and game patterns, and an exportable SVG chart. Published sites opt in with `<link rel="stylesheet" href="/imp.css">` and an `imp-ui` wrapper. The same semantic tokens are served as `/imp-tokens.json` for standalone charts and artifacts. Existing sites are unchanged unless they opt in.

The Rust bot stays at the repo root. Frontend workspaces live in `packages/` (reusable packages, starting with [`@imp/ui`](packages/ui)) and `apps/` (complete apps, including the [homepage](apps/home) and the [Hex viewer](apps/stylebook)). Use Node and npm to run `npm run preview`, `npm run build`, or `npm test`. The binary serves the checked-in assets, so production does not need Node or another service.

Hex uses Threadlight as its default direction: warm neutral surfaces, lilac actions, and local Inter. The viewer’s comparison is scoped to the stylebook; choosing an alternative does not restyle published sites. The kit bundles [Inter 5.2.8](https://www.npmjs.com/package/@fontsource-variable/inter/v/5.2.8) under the [SIL Open Font License](packages/ui/INTER-LICENSE.txt). The viewer-only comparison faces are [Barlow Condensed 5.2.8](https://www.npmjs.com/package/@fontsource/barlow-condensed/v/5.2.8) and [Space Grotesk 5.3.1](https://www.npmjs.com/package/@fontsource-variable/space-grotesk/v/5.3.1), with their licenses in [the stylebook package](apps/stylebook).

## Deploy

This is how the maintainer's own instance ships; a fork can skip it and run with Docker Compose as above. Without the variables below the deploy job fails and nothing else is affected.

On a push to `main`, CI copies the image to ECR and rolls it out on the k3s host through AWS Systems Manager. It reads these repository variables (Settings → Secrets and variables → Actions → Variables) and fails if one is unset:

- `IMP_DEPLOY_ROLE`: the IAM role ARN GitHub's OIDC token assumes
- `IMP_INSTANCE`: the EC2 instance ID of the k3s host
- `IMP_NAMESPACE`: imp's Kubernetes namespace
- `IMP_ECR_REPOSITORY`: the ECR repository the cluster pulls from
- `IMP_CLOUDFLARE_ACCOUNT_ID` and `IMP_CLOUDFLARE_ZONE_ID`: Cloudflare IDs for the account and the `imp.house` zone

Set the Actions secret `IMP_CLOUDFLARE_API_TOKEN` once before deploying. Use a Cloudflare custom token with **Cloudflare Tunnel: Edit** for just the hosting account and **DNS: Edit** for just the `imp.house` zone. Tunnel permission is account-scoped; it does not go into the pod. In a signed-in shell, enter the token at a hidden prompt and pipe it straight to GitHub:

```bash
read -rs -p 'Cloudflare token: ' cf_token; printf '\n'
printf %s "$cf_token" | gh secret set IMP_CLOUDFLARE_API_TOKEN --repo Slokh/imp
unset cf_token
```

CI reconciles the Cloudflare tunnel, ingress rules and proxied apex/wildcard CNAMEs. It passes the separate connector credential to k3s encrypted in transit through the SSM command and installs it as a Kubernetes Secret. The same rollout renders the ECR image into the checked-in k3s Deployment and applies it with the cloudflared sidecar. The pod only listens on loopback for the sidecar; it needs no Kubernetes Service, load balancer or open inbound ports.

`scripts/prod.sh`, `scripts/debug.sh` and `scripts/revise.sh` need `IMP_NAMESPACE` in the environment (`IMP_INSTANCE` is optional; without it they look the host up by tag). `debug.sh replay` also needs `IMP_AWS_ACCOUNT` (the account holding the ECR registry), `IMP_ECR_REPOSITORY` and `IMP_PULL_SECRET` (the cluster's image pull secret for ECR).

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
IMP_TEST_DATABASE_URL=postgres://... cargo test   # the database test skips without it
tests/smoke/run.sh   # real model turns against a fake Discord gateway and API (needs ANTHROPIC_API_KEY, DATABASE_URL and Node)
MODE=buttons tests/smoke/run.sh   # the Apps menu, buttons, polls and events, with canned model replies (needs only DATABASE_URL and Node)
MODE=hangout tests/smoke/run.sh   # joining a conversation unasked, the same way (needs psql too)
MODE=sites tests/smoke/run.sh     # publish, open, serve, update, share state and moderate with canned replies
```

`imp replay --max-usd USD` reruns a sample of real turns in dry-run mode and has a judge model compare each new reply with the one people saw. Each rerun costs about as much as a real turn.

## License

MIT; see [LICENSE](LICENSE). The bundled DejaVu fonts keep their own license in `assets/fonts/LICENSE`.
