#!/usr/bin/env bash
# Asks imp's production model something under the old and the new src/instructions.md, to see what a change to them does.
# More messages carry on the same conversation. Nothing reaches Discord. Answers vary, so compare several runs.
#
#   scripts/ask.sh [-n runs] [-r ref]... <message> [next message]...
#
# Compares origin/main with the working tree, or the refs given (-r . is the working tree).
# The model gets no tools, history or server, so this shows tone and willingness, not lookups.
# Needs jq and GEMINI_API_KEY (for a google/ model) or OPENROUTER_API_KEY. IMP_MODEL and IMP_THINKING override deploy/imp.yaml.
set -euo pipefail
cd "$(dirname "$0")/.."
usage="usage: scripts/ask.sh [-n runs] [-r ref]... <message> [next message]..."
runs=3 refs=()
while getopts n:r: flag; do
  case $flag in
    n) runs=$OPTARG ;;
    r) refs+=("$OPTARG") ;;
    *) echo "$usage" >&2; exit 64 ;;
  esac
done
shift $((OPTIND - 1))
[[ $# -gt 0 && "$runs" =~ ^[1-9][0-9]*$ ]] || { echo "$usage" >&2; exit 64; }
[ ${#refs[@]} -gt 0 ] || refs=(origin/main .)

deployed() { sed -n "/name: $1\$/{n;s/.*value: *//p;}" deploy/imp.yaml; }
model=${IMP_MODEL:-$(deployed IMP_MODEL)} thinking=${IMP_THINKING:-$(deployed IMP_THINKING)}
if [[ "$model" = google/* && -n "${GEMINI_API_KEY:-}" ]]; then
  url=https://generativelanguage.googleapis.com/v1beta/openai/chat/completions key=$GEMINI_API_KEY model=${model#google/}
elif [ -n "${OPENROUTER_API_KEY:-}" ]; then
  url=https://openrouter.ai/api/v1/chat/completions key=$OPENROUTER_API_KEY
else
  echo "set OPENROUTER_API_KEY, or GEMINI_API_KEY for a google/ model" >&2; exit 64
fi

# The last user message in the shape imp sends it (src/agent/prompt.rs), with made-up names and IDs.
prompt() {
  printf '<now utc="%s" zone="UTC" zone_from="default">%s</now>\n' "$(date -u +%FT%TZ)" "$(date -u '+%a %F %H:%M UTC')"
  printf '<place server="Sample" server_id="1" channel="#general" channel_id="2" you="imp" maintainer="sam" maintainer_id="3"/>\n'
  printf '<message from="alex" user_id="4" message_id="5" tz="UTC">\n%s\n</message>' "$1"
}

for ref in "${refs[@]}"; do
  if [ "$ref" = . ]; then system=$(cat src/instructions.md); else system=$(git show "$ref:src/instructions.md"); fi
  for ((run = 1; run <= runs; run++)); do
    printf '\n=== %s, run %s of %s (%s)\n' "${ref/#./working tree}" "$run" "$runs" "$model"
    messages=$(jq -n --arg text "$system" '[{role: "system", content: $text}]')
    for ask in "$@"; do
      messages=$(jq --arg text "$(prompt "$ask")" '. + [{role: "user", content: $text}]' <<<"$messages")
      answer=$(jq --arg model "$model" --arg effort "$thinking" '{model: $model, reasoning_effort: $effort, messages: .}' <<<"$messages" |
        curl -sS --fail-with-body --max-time 120 "$url" -H @<(printf 'Authorization: Bearer %s\n' "$key") -H 'Content-Type: application/json' -d @-) ||
        { echo "the model call failed: $answer" >&2; exit 1; }
      reply=$(jq -r '.choices[0].message.content // "(no text: \(.choices[0].finish_reason))"' <<<"$answer")
      printf '\n> %s\n%s\n' "$ask" "$reply"
      messages=$(jq --arg text "$reply" '. + [{role: "assistant", content: $text}]' <<<"$messages")
    done
  done
done
