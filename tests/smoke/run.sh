#!/usr/bin/env bash
# Runs real model turns through the imp binary against a fake Discord gateway and REST API.
# Needs ANTHROPIC_API_KEY, DATABASE_URL (an empty Postgres database), Node and psql. Exits non-zero if a reply does not arrive.
# MODE=buttons checks the Apps menu, buttons, polls and events with canned model replies
# instead, which need no key and cost nothing.
# MODE=imprints checks publishing, serving and a server's settings, MODE=activity launching, sharing, shared state and the maintainer's console, and MODE=isolation that two servers
# keep their data, Imprints and settings to themselves. MODE=gate approves a server, restarts imp while it says hello and while it reads it, and leaves it.
# MODE=turns has two people talk at once, searches come back blank, a model without tools chosen and the model switched. These use canned replies too.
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
if [ "$mode" = activity ] || [ "$mode" = isolation ]; then
  export IMP_DISCORD_CLIENT_SECRET=activity-fixture
fi
export IMP_PID=$data/imp.pid
PORT=$port node fake-discord.mjs > "$data/discord.log" &
fake=$!
sleep 1
if [ "$mode" = buttons ] || [ "$mode" = imprints ] || [ "$mode" = activity ] || [ "$mode" = isolation ] || [ "$mode" = gate ] || [ "$mode" = turns ]; then
  export ANTHROPIC_API_KEY=none IMP_ANTHROPIC_URL="http://127.0.0.1:$port/v1/messages"
fi
if [ "$mode" = isolation ]; then
  export IMP_REPORTS_HOOK="http://127.0.0.1:$port/reports fixture"
fi
if [ "$mode" = turns ]; then
  export OPENROUTER_API_KEY=none IMP_OPENROUTER_MODELS_URL="http://127.0.0.1:$port/openrouter/models"
fi
export IMP_MAINTAINER=999
# The fake servers are approved already, except the one MODE=gate adds.
psql "$DATABASE_URL" -qc "CREATE SCHEMA IF NOT EXISTS imp;
  CREATE TABLE IF NOT EXISTS imp.servers (guild_id TEXT PRIMARY KEY, approved BOOLEAN NOT NULL DEFAULT false);
  INSERT INTO imp.servers (guild_id, approved) VALUES ('1', true) ON CONFLICT DO NOTHING"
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
grep -E 'turn\.|server\.|action\.|awaited\.|announced|commands\.|fatal|unreadable' "$data/imp.log" || true
exit $status
