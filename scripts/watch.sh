#!/usr/bin/env bash
# Opens a GitHub issue assigned to the repository's owner when imp is down, and closes it once imp is
# back, so each outage sends one warning. .github/workflows/watch.yml runs it.
set -euo pipefail

title="imp is down"
# `gh issue list --app github-actions` finds nothing, so this asks the REST API.
open=$(gh api "repos/$GITHUB_REPOSITORY/issues?creator=app/github-actions" --jq ".[] | select(.title == \"$title\") | .number")
echo "old lookup: [$(gh issue list --app github-actions --json number,title)] all: [$(gh issue list --json number,title,author)] new: [$open]"
# The retries outlast a deploy, which stops imp for a moment.
if curl -fsS --max-time 20 https://imp.house/health-drill; then
  if [ -n "$open" ]; then gh issue close "$open" --comment "Working again."; fi
elif [ -z "$open" ]; then
  gh issue create --title "$title" --assignee "$GITHUB_REPOSITORY_OWNER" \
    --body "https://imp.house/health is failing: imp isn't running, or has lost Discord or its database."
fi
