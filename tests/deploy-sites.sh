#!/usr/bin/env bash
# Render both SSM commands without borrowing any credentials or making network calls.
set -euo pipefail
cd "$(dirname "$0")/.."
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT

aws() {
  while (( $# )); do
    case "$1" in
      --parameters)
        jq -er '.commands[0]' "${2#file://}" >> "$COMMANDS"
        echo sample-command
        return
        ;;
      --query)
        case "$2" in
          Status) echo Success ;;
          StandardOutputContent) echo sample-output ;;
          *) return 1 ;;
        esac
        return
        ;;
    esac
    shift
  done
  return 1
}
openssl() {
  case "$1" in
    rand) echo fixture-key ;;
    pkeyutl) cat >/dev/null; echo fixture-ciphertext ;;
    *) return 1 ;;
  esac
}
python3() {
  [[ "$1" == scripts/cloudflare-sites.py ]]
  echo fixture-token
}
export -f aws openssl python3
export IMP_NAMESPACE=sample IMP_INSTANCE=fixture DST=registry.example/imp:fixture
unset work
for guild in '' 123; do
  export IMP_ARCADE_GUILD=$guild IMP_DISCORD_CLIENT_SECRET=${guild:+fixture-secret}
  export COMMANDS="$temp/commands-${guild:-disabled}"
  bash scripts/deploy-sites.sh >/dev/null
  bash -n "$COMMANDS"
  grep -Fq 'work=/run/imp-sites-deploy/fixture-key' "$COMMANDS"
  test "$(grep -Fc -- '-decrypt -inkey "$work/key"' "$COMMANDS")" = 2
done
