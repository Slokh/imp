# Sourced by ask.sh and choices.sh: the production model, and chat, which sends it a request body from stdin. Each call is paid for.
# Uses GEMINI_API_KEY (for a google/ model) or OPENROUTER_API_KEY. IMP_MODEL and IMP_THINKING override deploy/imp.yaml.
deployed() { sed -n "/name: $1\$/{n;s/.*value: *//p;}" deploy/imp.yaml; }
model=${IMP_MODEL:-$(deployed IMP_MODEL)} thinking=${IMP_THINKING:-$(deployed IMP_THINKING)}
if [[ "$model" = google/* && -n "${GEMINI_API_KEY:-}" ]]; then
  url=https://generativelanguage.googleapis.com/v1beta/openai/chat/completions key=$GEMINI_API_KEY model=${model#google/}
elif [ -n "${OPENROUTER_API_KEY:-}" ]; then
  url=https://openrouter.ai/api/v1/chat/completions key=$OPENROUTER_API_KEY
else
  echo "set OPENROUTER_API_KEY, or GEMINI_API_KEY for a google/ model" >&2; exit 64
fi

chat() {
  local answer
  answer=$(jq --arg model "$model" --arg effort "$thinking" '{model: $model, reasoning_effort: $effort} + .' |
    curl -sS --fail-with-body --max-time 120 "$url" -H @<(printf 'Authorization: Bearer %s\n' "$key") -H 'Content-Type: application/json' -d @-) ||
    { echo "the model call failed: $answer" >&2; return 1; }
  printf '%s' "$answer"
}
