#!/usr/bin/env bash
# Closes the reports a deployed commit says it deals with. Reads commit messages on stdin, one JSON string a line.
# A line "Closes report 12" closes report 12 with the commit's first line as the note;
# "Closes report 12: what changed" gives the note. Needs what scripts/debug.sh needs.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
pattern='^Closes report ([0-9]+)(: *(.*[^[:space:]]))?[[:space:]]*$'
while IFS= read -r encoded; do
  message=$(jq -r . <<<"$encoded")
  while IFS= read -r line; do
    [[ "$line" =~ $pattern ]] || continue
    id=${BASH_REMATCH[1]} note=${BASH_REMATCH[3]:-${message%%$'\n'*}}
    # The deploy is done by now, so a report that can't be closed only warns.
    if "$here/debug.sh" resolve "$id" "$note" </dev/null >/dev/null; then
      echo "Closed report $id."
    else
      echo "::warning::Could not close report $id; it may be closed already."
    fi
  done <<<"$message"
done
