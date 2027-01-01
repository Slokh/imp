#!/usr/bin/env bash
# Render the SSM commands and exercise the rollout with a fake Kubernetes API.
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
  [[ "$1" == scripts/cloudflare.py ]]
  echo fixture-token
}
kubectl_fixture() {
  case "$1" in
    create)
      cat >/dev/null
      printf '%s\n' "$4"
      ;;
    apply)
      if [[ "$*" == *'-f -'* ]]; then
        local secret
        secret=$(cat)
        if [[ "$secret" == imp-activity || "$secret" == imp-reports ]]; then
          [[ "$*" == *"-o jsonpath={.metadata.resourceVersion}"* ]] || return 1
          printf '%s' "$REVISION"
        fi
      elif [[ "$*" != *'--dry-run=server'* ]]; then
        cp "$ROLLOUT/work/deployment.yaml" "$ROLLOUT/applied.yaml"
      fi
      ;;
    delete|rollout) ;;
    *) return 1 ;;
  esac
}
export -f aws openssl python3 kubectl_fixture
export IMP_NAMESPACE=sample IMP_INSTANCE=fixture DST=registry.example/imp:fixture IMP_MAINTAINER=456
unset work
for activities in disabled enabled; do
  secret=fixture-secret
  [[ $activities == enabled ]] || secret=
  export IMP_DISCORD_CLIENT_SECRET=$secret IMP_REPORTS_HOOK=$secret COMMANDS="$temp/commands-$activities"
  bash scripts/deploy.sh >/dev/null
  bash -n "$COMMANDS"
  grep -Fq 'work=/run/imp-deploy/fixture-key' "$COMMANDS"
  test "$(grep -Fc -- '-decrypt -inkey "$work/key"' "$COMMANDS")" = 2
done

apply_fixture() {
  export ROLLOUT="$temp/rollout" REVISION="$2"
  mkdir -p "$ROLLOUT/work"
  rm -f "$ROLLOUT/applied.yaml"
  # Run the generated rollout command, replacing only its host-specific paths.
  awk '/^set -euo pipefail$/ { rollout=1 } rollout' "$temp/commands-$1" |
    sed -e 's|^work=/run/.*|work="$ROLLOUT/work"|' \
        -e 's|^k() .*|k() { kubectl_fixture "$@"; }|' |
    bash
}

apply_fixture disabled ''
grep -Fqx '        imp.house/activity-config: "disabled"' "$ROLLOUT/applied.yaml"
grep -Fqx '        imp.house/reports-config: "disabled"' "$ROLLOUT/applied.yaml"
grep -Fqx '              value: "456"' "$ROLLOUT/applied.yaml"
apply_fixture enabled 42
grep -Fqx '        imp.house/activity-config: "42"' "$ROLLOUT/applied.yaml"
apply_fixture enabled 43
grep -Fqx '        imp.house/activity-config: "43"' "$ROLLOUT/applied.yaml"
grep -Fqx '        imp.house/reports-config: "43"' "$ROLLOUT/applied.yaml"
if apply_fixture enabled '' 2>/dev/null; then
  echo 'Applied an Activity rollout with no configuration version' >&2
  exit 1
fi
test ! -e "$ROLLOUT/applied.yaml"

# Closing reports: only whole lines count, the note falls back to the first line, and a failure doesn't stop the rest.
mkdir "$temp/scripts"
cp scripts/close-reports.sh "$temp/scripts/"
cat > "$temp/scripts/debug.sh" <<'EOF'
#!/usr/bin/env bash
printf '%s|' "$@" >> "$CLOSED"
echo >> "$CLOSED"
[ "$2" != 7 ]
EOF
chmod +x "$temp/scripts/debug.sh"
export CLOSED="$temp/closed"
jq -cn '"Fix it (#1)\n\nCloses report 7\nCloses report 8: Now $(it) \"works\".\r\nThis never Closes report 9\nCloses report 10x", "Other (#2)"' |
  "$temp/scripts/close-reports.sh" >"$temp/said"
diff "$CLOSED" - <<'EOF'
resolve|7|Fix it (#1)|
resolve|8|Now $(it) "works".|
EOF
grep -q '^::warning::Could not close report 7' "$temp/said"
grep -Fqx 'Closed report 8.' "$temp/said"
