#!/usr/bin/env bash
# Runs real model turns through the imp binary against a fake Discord gateway and REST API.
# Needs ANTHROPIC_API_KEY, DATABASE_URL (an empty Postgres database), Node and psql. Exits non-zero if a reply does not arrive.
# MODE=buttons checks the Apps menu, buttons, polls and events, and MODE=hangout joining a conversation unasked, with canned model
# replies instead, which need no key and cost nothing.
# MODE=imprints checks publishing and serving, MODE=activity launching, sharing and shared state, and MODE=isolation that two servers
# keep their data, Imprints and settings to themselves. MODE=gate approves a server, restarts imp while it reads it, and leaves it. These use canned replies too.
set -euo pipefail
mode=${MODE:-}
cd "$(dirname "$0")"
npm ci --silent --no-audit --no-fund
cargo build --locked --manifest-path ../../Cargo.toml
data=$(mktemp -d)
port=${PORT:-7979}
if [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ] || [ "$mode" = gate ]; then
  export IMP_WEB_PORT=${IMP_WEB_PORT:-7980}
fi
if [ "$mode" = activity ]; then
  export IMP_ACTIVITY_GUILD=1 IMP_DISCORD_CLIENT_SECRET=activity-fixture
fi
export IMP_PID=$data/imp.pid
PORT=$port node fake-discord.mjs > "$data/discord.log" &
fake=$!
sleep 1
if [ "$mode" = buttons ] || [ "$mode" = hangout ] || [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ] || [ "$mode" = gate ]; then
  export ANTHROPIC_API_KEY=none IMP_ANTHROPIC_URL="http://127.0.0.1:$port/v1/messages"
fi
if [ "$mode" = buttons ] || [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ] || [ "$mode" = gate ]; then
  export IMP_NOTICER_MODEL=off
fi
export IMP_MAINTAINER=999
# The fake servers are approved already, except the one MODE=gate adds.
ambient=
[ "$mode" != hangout ] || ambient='10:on 11:on 12:on'
psql "$DATABASE_URL" -qc "CREATE SCHEMA IF NOT EXISTS imp;
  CREATE TABLE IF NOT EXISTS imp.servers (guild_id TEXT PRIMARY KEY, ambient TEXT NOT NULL DEFAULT '', ambient_paused TEXT NOT NULL DEFAULT '', approved BOOLEAN NOT NULL DEFAULT false);
  INSERT INTO imp.servers (guild_id, ambient, approved) VALUES ('1', '$ambient', true) ON CONFLICT DO NOTHING"
if [ "$mode" = isolation ]; then
  psql "$DATABASE_URL" -qc "INSERT INTO imp.servers (guild_id, approved) VALUES ('2', true)"
fi
# As in production, imp starts again when it stops.
export DISCORD_TOKEN=test IMP_DISCORD_API="http://127.0.0.1:$port" IMP_DISCORD_GATEWAY="ws://127.0.0.1:$port"
while kill -0 $fake 2>/dev/null; do
  "${CARGO_TARGET_DIR:-../../target}/debug/imp" >> "$data/imp.log" 2>&1 &
  echo $! > "$IMP_PID"
  wait $! || sleep 1
done &
status=0
wait $fake || status=$?
kill "$(cat "$IMP_PID")" 2>/dev/null || true
cat "$data/discord.log"
grep -E 'turn\.|server\.|hangout\.|action\.|awaited\.|announced|commands\.|fatal|unreadable' "$data/imp.log" || true
exit $status
