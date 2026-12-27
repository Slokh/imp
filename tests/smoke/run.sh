#!/usr/bin/env bash
# Runs real model turns through the imp binary against a fake Discord gateway and REST API.
# Needs ANTHROPIC_API_KEY, DATABASE_URL (an empty Postgres database) and Node. Exits non-zero if a reply does not arrive.
# MODE=buttons checks the Apps menu, buttons, polls and events, and MODE=hangout joining a conversation unasked, with canned model
# replies instead, which need no key and cost nothing. MODE=hangout, MODE=activity and MODE=isolation also need psql.
# MODE=imprints checks publishing and serving, MODE=activity launching, sharing and shared state, and MODE=isolation that two servers
# keep their data, Imprints and settings to themselves. These use canned replies too.
set -euo pipefail
mode=${MODE:-}
cd "$(dirname "$0")"
npm ci --silent --no-audit --no-fund
cargo build --locked --manifest-path ../../Cargo.toml
data=$(mktemp -d)
port=${PORT:-7979}
if [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ]; then
  export IMP_WEB_PORT=${IMP_WEB_PORT:-7980}
fi
if [ "$mode" = activity ]; then
  export IMP_ACTIVITY_GUILD=1 IMP_DISCORD_CLIENT_SECRET=activity-fixture
fi
PORT=$port node fake-discord.mjs > "$data/discord.log" &
fake=$!
sleep 1
if [ "$mode" = buttons ] || [ "$mode" = hangout ] || [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ]; then
  export ANTHROPIC_API_KEY=none IMP_ANTHROPIC_URL="http://127.0.0.1:$port/v1/messages"
fi
if [ "$mode" = buttons ] || [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ]; then
  export IMP_NOTICER_MODEL=off
fi
if [ "$mode" = hangout ]; then
  psql "$DATABASE_URL" -qc "CREATE SCHEMA IF NOT EXISTS imp;
    CREATE TABLE IF NOT EXISTS imp.servers (guild_id TEXT PRIMARY KEY, ambient TEXT NOT NULL DEFAULT '', ambient_paused TEXT NOT NULL DEFAULT '');
    INSERT INTO imp.servers (guild_id, ambient) VALUES ('1', '10:on 11:on 12:on')"
fi
DISCORD_TOKEN=test IMP_DISCORD_API="http://127.0.0.1:$port" IMP_DISCORD_GATEWAY="ws://127.0.0.1:$port" \
  "${CARGO_TARGET_DIR:-../../target}/debug/imp" > "$data/imp.log" 2>&1 &
imp=$!
status=0
wait $fake || status=$?
kill $imp 2>/dev/null || true
cat "$data/discord.log"
grep -E 'turn\.|hangout\.|action\.|awaited\.|announced|commands\.|fatal|unreadable' "$data/imp.log" || true
exit $status
