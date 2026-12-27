#!/usr/bin/env bash
# Publishes a folder as the next version of an existing Imprint, without a Discord message.
# Files that aren't in the folder keep their latest published contents.
#
#   scripts/revise.sh <server> <imprint> <folder> [--activity]
#
# Needs what scripts/prod.sh needs, plus python3.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
usage="usage: scripts/revise.sh <server> <imprint> <folder> [--activity]"
server=${1:?$usage} slug=${2:?$usage} folder=${3:?$usage} flag=${4:-}
[[ "$server$slug" =~ ^[a-z0-9-]+$ && ( -z "$flag" || "$flag" = --activity ) ]] || { echo "$usage" >&2; exit 64; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
python3 - "$folder" >"$work/files" <<'EOF'
import base64, gzip, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
files = {p.relative_to(root).as_posix(): base64.urlsafe_b64encode(p.read_bytes()).decode().rstrip("=")
         for p in sorted(root.rglob("*")) if p.is_file() and not p.name.startswith(".")}
if not files:
    sys.exit("no files in " + sys.argv[1])
print(base64.b64encode(gzip.compress(json.dumps(files).encode(), mtime=0)).decode(), end="")
EOF

# One SSM command carries about 64 KB, so longer payloads go up in parts.
remote=/tmp/imp-revise-$(date +%s)-$RANDOM
split -b 48000 "$work/files" "$work/part-"
for part in "$work"/part-*; do
  { printf 'cat >> %s <<"EOF"\n' "$remote"; cat "$part"; printf '\nEOF\n'; } | "$here/prod.sh" -
done
"$here/prod.sh" - <<EOF
tr -d '\n' < $remote | base64 -d | gunzip | k exec -i deploy/imp -c imp -- imp revise $server $slug $flag
status=\$?
rm -f $remote
exit \$status
EOF
