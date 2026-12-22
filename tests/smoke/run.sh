#!/usr/bin/env bash
# Runs real model turns through the imp binary against a fake Discord gateway and REST API.
# Needs ANTHROPIC_API_KEY, DATABASE_URL (an empty Postgres database) and Node. Exits non-zero if a reply does not arrive.
# MODE=menu checks the reply menu with canned model replies instead, which needs no key and costs nothing.
set -euo pipefail
cd "$(dirname "$0")"
npm install --silent --no-audit --no-fund
cargo build --manifest-path ../../Cargo.toml
data=$(mktemp -d)
port=${PORT:-7979}
PORT=$port node fake-discord.mjs > "$data/discord.log" &
fake=$!
sleep 1
if [ "${MODE:-}" = menu ]; then
  export ANTHROPIC_API_KEY=none IMP_ANTHROPIC_URL="http://127.0.0.1:$port/v1/messages" IMP_NOTICER_MODEL=off
fi
DISCORD_TOKEN=test IMP_DISCORD_API="http://127.0.0.1:$port" IMP_DISCORD_GATEWAY="ws://127.0.0.1:$port" \
  ../../target/debug/imp > "$data/imp.log" 2>&1 &
imp=$!
status=0
wait $fake || status=$?
kill $imp 2>/dev/null || true
cat "$data/discord.log"
grep -E 'turn\.|fatal|unreadable' "$data/imp.log" || true
exit $status
