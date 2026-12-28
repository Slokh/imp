#!/usr/bin/env bash
# Runs a shell script on the production host through AWS Systems Manager and prints its output.
#
#   scripts/prod.sh <file>      or      echo '...' | scripts/prod.sh -
#
# The script runs as root on the k3s host with these defined:
#   k ...         kubectl in the imp namespace
#   imp_sql ...   psql against imp's database, read-only by default (reads SQL from stdin or -c)
# Needs the AWS CLI signed in to the production account, jq, and IMP_NAMESPACE (imp's Kubernetes
# namespace). Set IMP_INSTANCE to skip the instance lookup.
set -euo pipefail

source=${1:?usage: scripts/prod.sh <script-file|->}
namespace=${IMP_NAMESPACE:?set IMP_NAMESPACE to the Kubernetes namespace imp runs in}
body=$(cat "$source")

instance=${IMP_INSTANCE:-}
if [ -z "$instance" ]; then
  read -r -a found <<<"$(aws ec2 describe-instances \
    --filters 'Name=tag:Role,Values=k3s' 'Name=tag:Environment,Values=production' 'Name=instance-state-name,Values=running' \
    --query 'Reservations[].Instances[].InstanceId' --output text)"
  if [ "${#found[@]}" -ne 1 ]; then
    echo "expected one running production k3s host, found ${#found[@]}; set IMP_INSTANCE" >&2
    exit 1
  fi
  instance=${found[0]}
fi

prelude=$(cat <<EOF
set -uo pipefail
export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
k() { /usr/local/bin/k3s kubectl -n $namespace "\$@"; }
imp_sql() {
  local pod url
  pod=\$(k get pods --field-selector=status.phase=Running -o name | grep -i postgres | head -1)
  url=\$(k get secret imp-env -o jsonpath='{.data.DATABASE_URL}' | base64 -d)
  k exec -i "\$pod" -- env PGOPTIONS='-c default_transaction_read_only=on -c statement_timeout=20s' \
    psql "\$url" -X -q -v ON_ERROR_STOP=1 -P pager=off "\$@"
}
EOF
)

# SSM returns at most 24,000 characters of output, so the host keeps the full output in a
# file and this fetches it gzipped, in base64 chunks under that limit.
ssm() {
  local parameters id status
  parameters=$(jq -cn --arg c "$1" '{commands: [$c], executionTimeout: ["600"]}')
  id=$(aws ssm send-command --instance-ids "$instance" --document-name AWS-RunShellScript \
    --comment "imp debugging" --timeout-seconds 600 --parameters "$parameters" --query Command.CommandId --output text) || return 1
  status=Pending
  for _ in $(seq 1 200); do
    status=$(aws ssm get-command-invocation --command-id "$id" --instance-id "$instance" --query Status --output text 2>/dev/null || echo Pending)
    case "$status" in Pending | InProgress | Delayed) sleep 2 ;; *) break ;; esac
  done
  [ "$status" = Success ] || { echo "SSM command $id: $status" >&2; return 1; }
  aws ssm get-command-invocation --command-id "$id" --instance-id "$instance" --query StandardOutputContent --output text
}

out=/tmp/imp-debug-$(date +%s)-$RANDOM
meta=$(ssm "cat > $out.sh <<'IMP_DEBUG_EOF'
$prelude
$body
IMP_DEBUG_EOF
bash $out.sh > $out.out 2> $out.err; echo \$? > $out.code
gzip -c $out.out | base64 -w0 > $out.b64
echo size=\$(wc -c < $out.b64) code=\$(cat $out.code)
head -c 4000 $out.err")
size=$(sed -n 's/^size=\([0-9]*\).*/\1/p' <<<"$meta" | head -1)
code=$(sed -n 's/.* code=\([0-9]*\).*/\1/p' <<<"$meta" | head -1)
error=$(sed '1d' <<<"$meta")
chunk=20000
encoded=""
for ((at = 1; at <= ${size:-0}; at += chunk)); do
  encoded+=$(ssm "cut -c $at-$((at + chunk - 1)) $out.b64" | tr -d '\n')
done
ssm "rm -f $out.sh $out.out $out.err $out.code $out.b64" >/dev/null || true
[ -n "$encoded" ] && printf %s "$encoded" | base64 -d | gunzip
if [ -n "$error" ] && [ "$error" != None ]; then echo "$error" >&2; fi
[ "${code:-1}" = 0 ]
