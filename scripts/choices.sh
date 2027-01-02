#!/usr/bin/env bash
# Checks that the production model still picks the right tool for everyday requests under the working tree's
# instructions and tool descriptions. Run it by hand after changing either: every run pays for about 50 model calls,
# so CI doesn't. Nothing reaches Discord; tools get canned answers. Answers vary, so run a failure again before believing it.
#
#   scripts/choices.sh [word in the request]
#
# Needs cargo, jq and a key (see scripts/model.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/model.sh

# Request | tool | what its arguments must contain, as a regex with spaces and backslashes taken out.
requests=$(grep -F -- "${1:-}" <<'END'
remind me at 9pm to take the laundry out|schedule|T21:00
post a trivia question in here every weekday at noon|schedule|every_minutes
ping me when bitcoin passes 100k|schedule|"above"
keep a live score of tonight's game in here, the feed is https://example.com/game.json|schedule|"live"
whenever someone posts an stl file or a printables link in #prints, put a thumbs up and a thumbs down on it so we can vote|schedule|"react"
the poll is https://discord.com/channels/1/2/77, at 8pm tonight ping whoever hasn't voted. it's me, <@11> and <@12>|schedule|"ping".*77
make a poll for which movie friday: Dune, Heat or Alien|discord_poll|Dune
who voted for what in https://discord.com/channels/1/2/77 ?|discord_poll|results
set up game night saturday 8pm in the lounge voice channel and let people rsvp|discord_event|create
sam bets me 5 bucks the jets lose sunday, keep track of our bets|server_store|"set"
add 3 points to my wordle total|server_store|"set"
remember that Taylor is allergic to peanuts|server_memory|remember
call me Lex from now on|server_memory|Lex
please stop reacting to my messages. seriously, it bothers me|server_memory|no_react
give yourself a new profile picture, a tiny robot in a top hat|discord_profile|avatar
delete what you just said in https://discord.com/channels/1/2/88|discord_message|delete
END
) || { echo "no request has \"$1\"" >&2; exit 64; }

# Every tool as imp sends it, and the whole schema toolSchema returns. Production calls them from Code Mode; here they are plain functions.
described=$(cargo test --locked --quiet print_tools -- --ignored --nocapture | grep '^\[{')
tools=$(jq '[.[] | {name, description}] + [{name: "web_search", description: "Search the web."}, {name: "read_page", description: "Read a web page."}]
  | map(.parameters = {type: "object", properties: {input: {type: "string", description: "The arguments, as a JSON object."}}})
  + [{name: "toolSchema", description: "How a tool works and its arguments.", parameters: {type: "object", properties: {name: {type: "string"}}, required: ["name"]}}]
  | map({type: "function", function: .})' <<<"$described")

check() {
  local request=$1 tool=$2 needle=$3 messages answer called="" round
  messages=$(jq -n --rawfile system src/instructions.md --arg request "$request" '[{role: "system", content: $system}, {role: "user", content:
    "<now utc=\"2027-01-01T19:40:00Z\" zone=\"America/New_York\" zone_from=\"default\">Fri 2027-01-01 14:40 EST</now>\n<place server=\"Sample\" server_id=\"1\" channel=\"#general\" channel_id=\"2\" you=\"imp\" maintainer=\"alex\" maintainer_id=\"4\"/>\n<message from=\"alex\" user_id=\"4\" message_id=\"5\" tz=\"America/New_York\">\n\($request)\n</message>"}]')
  for round in 1 2 3 4 5 6; do
    answer=$(jq --argjson tools "$tools" '{messages: ., tools: $tools}' <<<"$messages" | chat) || return 1
    called+=$(jq -r '.choices[0].message.tool_calls[]?.function | select(.name != "toolSchema") | "\(.name) \(.arguments | gsub("[\\\\\\s]"; ""))"' <<<"$answer")$'\n'
    if grep -qE "^$tool .*$needle" <<<"$called"; then echo "ok    $request"; return; fi
    jq -e '.choices[0].message.tool_calls' <<<"$answer" >/dev/null || break
    messages=$(jq --argjson answer "$answer" --argjson described "$described" '. + [$answer.choices[0].message] + [$answer.choices[0].message.tool_calls[] |
      .function.name as $name | {role: "tool", tool_call_id: .id, content: (
        if $name == "toolSchema" then (.function.arguments | fromjson.name) as $asked | ($described[] | select(.name == $asked) | .parameters | tojson) // "no such tool"
        elif $name == "fetch_url" or $name == "read_page" then {path: "downloads/data.json", text: "{\"bitcoin\":{\"usd\":91000},\"home\":{\"name\":\"Lakers\",\"score\":51},\"away\":{\"name\":\"Jazz\",\"score\":48},\"clock\":\"Q3 4:10\"}"} | tojson
        elif $name == "generate_image" then {path: "image.png", attached: "image.png"} | tojson
        else {ok: true, note: "canned test answer: nothing more to find, go on"} | tojson end)}]' <<<"$messages")
  done
  printf 'WRONG %s\n      wanted %s with %s, got:\n%s\n' "$request" "$tool" "$needle" "$(sed '/^$/d; s/^/      /' <<<"$called")"
  return 1
}

jobs=()
while IFS='|' read -r request tool needle; do
  check "$request" "$tool" "$needle" & jobs+=($!)
done <<<"$requests"
failed=0
for job in "${jobs[@]}"; do wait "$job" || failed=$((failed + 1)); done
echo "$((${#jobs[@]} - failed)) of ${#jobs[@]} right ($model)"
[ "$failed" = 0 ]
