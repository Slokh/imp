#!/usr/bin/env bash
# Runs a shell script on the production host through AWS Systems Manager and prints its output.
#
#   scripts/prod.sh <file>      or      echo '...' | scripts/prod.sh -
#
# The script runs as root on the k3s host with these defined:
#   k ...         kubectl in the imp namespace
#   imp_sql ...   psql against imp's database, read-only (reads SQL from stdin or -c)
# Needs the AWS CLI signed in to the production account, and jq. Set IMP_INSTANCE to skip the instance lookup.
set -euo pipefail

source=${1:?usage: scripts/prod.sh <script-file|->}
body=$(cat "$source")
namespace=${IMP_NAMESPACE:-mindcool}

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

parameters=$(jq -cn --arg c "$prelude"$'\n'"$body" '{commands: [$c], executionTimeout: ["600"]}')
id=$(aws ssm send-command --instance-ids "$instance" --document-name AWS-RunShellScript \
  --comment "imp debugging" --timeout-seconds 600 --parameters "$parameters" --query Command.CommandId --output text)

status=Pending
for _ in $(seq 1 200); do
  status=$(aws ssm get-command-invocation --command-id "$id" --instance-id "$instance" --query Status --output text 2>/dev/null || echo Pending)
  case "$status" in Pending | InProgress | Delayed) sleep 3 ;; *) break ;; esac
done
aws ssm get-command-invocation --command-id "$id" --instance-id "$instance" --query StandardOutputContent --output text
error=$(aws ssm get-command-invocation --command-id "$id" --instance-id "$instance" --query StandardErrorContent --output text)
if [ -n "$error" ] && [ "$error" != None ]; then echo "$error" >&2; fi
[ "$status" = Success ]
