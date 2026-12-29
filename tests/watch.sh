#!/usr/bin/env bash
# One issue per outage: opened once, left alone while it lasts, closed when it's over.
set -euo pipefail
cd "$(dirname "$0")/.."
export FIXTURE=$(mktemp -d) GITHUB_REPOSITORY=sample/imp GITHUB_REPOSITORY_OWNER=sample
trap 'rm -rf "$FIXTURE"' EXIT
touch "$FIXTURE/issues"

curl() { [ "$HEALTH" = up ]; }
gh() {
  case "$1 $2" in
    'api repos/sample/imp/issues?creator=app/github-actions') jq -Rn '[inputs | {number: input_line_number, title: .}]' <"$FIXTURE/issues" | jq -r "${*: -1}" ;;
    'issue create') echo "$4" >>"$FIXTURE/issues" ;;
    'issue close') sed "$3d" "$FIXTURE/issues" >"$FIXTURE/left" && mv "$FIXTURE/left" "$FIXTURE/issues" ;;
    *) return 1 ;;
  esac
}
export -f curl gh
expect() { # health, open issues
  HEALTH=$1 scripts/watch.sh
  diff <(printf %s "$2") "$FIXTURE/issues"
}
expect up ''
expect down $'imp is down\n'
expect down $'imp is down\n'
expect up ''
expect up ''
