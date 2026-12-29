#!/usr/bin/env bash
# Keep the connector credential out of the SSM command history by sending only ciphertext.
# The destination makes the ephemeral key and keeps the private part on the host.
set -euo pipefail

: "${IMP_NAMESPACE:?}" "${IMP_INSTANCE:?}" "${DST:?}" "${IMP_MAINTAINER:?}"
[[ "$IMP_NAMESPACE" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]]
[[ "$DST" =~ ^[a-zA-Z0-9./:_-]+$ ]]
[[ "$IMP_MAINTAINER" =~ ^[1-9][0-9]*$ ]]

temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT
umask 077
key_id=$(openssl rand -hex 16)

ssm() {
  local id status=Pending attempt
  jq -Rs '{commands: [.], executionTimeout: ["540"]}' >"$temp/params"
  id=$(aws ssm send-command --instance-ids "$IMP_INSTANCE" --document-name AWS-RunShellScript \
    --timeout-seconds 600 --parameters "file://$temp/params" --query Command.CommandId --output text)
  for attempt in $(seq 1 120); do
    status=$(aws ssm get-command-invocation --command-id "$id" --instance-id "$IMP_INSTANCE" \
      --query Status --output text 2>/dev/null || echo Pending)
    case "$status" in Pending|InProgress|Delayed) sleep 5 ;; *) break ;; esac
  done
  if [ "$status" != Success ]; then
    echo "Rollout step failed ($status, SSM command $id)." >&2
    aws ssm get-command-invocation --command-id "$id" --instance-id "$IMP_INSTANCE" \
      --query '[StandardOutputContent,StandardErrorContent]' --output text >&2
    return 1
  fi
  aws ssm get-command-invocation --command-id "$id" --instance-id "$IMP_INSTANCE" \
    --query StandardOutputContent --output text
}

ssm >"$temp/host.pem" <<EOF_KEY
set -eu
umask 077
base=/run/imp-deploy
mkdir -p "\$base"
find "\$base" -mindepth 1 -maxdepth 1 -type d -mmin +60 -exec rm -rf -- {} +
work=\$base/$key_id
mkdir "\$work"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:3072 -out "\$work/key" 2>/dev/null
openssl pkey -in "\$work/key" -pubout
EOF_KEY

encrypt() {
  openssl pkeyutl -encrypt -pubin -inkey "$temp/host.pem" \
    -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 | base64 -w0
}
encrypted=$(python3 scripts/cloudflare.py | encrypt)
activity_encrypted= reports_encrypted=
[ -z "${IMP_DISCORD_CLIENT_SECRET:-}" ] || activity_encrypted=$(printf '%s' "$IMP_DISCORD_CLIENT_SECRET" | encrypt)
[ -z "${IMP_REPORTS_HOOK:-}" ] || reports_encrypted=$(printf '%s' "$IMP_REPORTS_HOOK" | encrypt)
# The Deployment is checked in; the image comes from this run's ECR copy.
deployment=$(sed -e "s|__IMP_DEPLOY_IMAGE__|$DST|" -e "s|__IMP_MAINTAINER__|$IMP_MAINTAINER|" deploy/imp.yaml | base64 -w0)

ssm <<EOF_DEPLOY
set -euo pipefail
umask 077
export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
work=/run/imp-deploy/$key_id
trap 'rm -rf "\$work"' EXIT
k() { /usr/local/bin/k3s kubectl -n '$IMP_NAMESPACE' "\$@"; }
printf '%s' '$deployment' | base64 -d >"\$work/deployment.yaml"
apply() { k apply --server-side --force-conflicts --field-manager=imp-deploy -f "\$work/deployment.yaml" "\$@"; }
apply --dry-run=server >/dev/null
if ! (
  printf '%s' '$encrypted' | base64 -d |
    openssl pkeyutl -decrypt -inkey "\$work/key" -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 |
    k create secret generic imp-tunnel --from-file=token=/dev/stdin --dry-run=client -o yaml |
    k apply --server-side --field-manager=imp-deploy -f -
) >/dev/null 2>&1; then
  echo "Could not install the tunnel connector credential." >&2
  exit 1
fi
# Secret-backed environment variables are read only when a pod starts. Use each
# reconciled Secret's version so rerunning the same image also loads changes.
optional_secret() { # <secret> <variable> <ciphertext> <placeholder>; removes the Secret when there is no ciphertext
  local revision=disabled
  if [[ -n "\$3" ]]; then
    if ! revision=\$(
      printf '%s' "\$3" | base64 -d |
        openssl pkeyutl -decrypt -inkey "\$work/key" -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 |
        k create secret generic "\$1" --from-file="\$2=/dev/stdin" --dry-run=client -o yaml |
        k apply --server-side --field-manager=imp-deploy -f - -o jsonpath='{.metadata.resourceVersion}'
    ) 2>/dev/null; then
      echo "Could not install \$1." >&2
      exit 1
    fi
    if [[ ! "\$revision" =~ ^[a-zA-Z0-9._-]+$ ]]; then
      echo "Could not read the version of \$1." >&2
      exit 1
    fi
  else
    k delete secret "\$1" --ignore-not-found >/dev/null
  fi
  sed -i "s|\$4|\$revision|" "\$work/deployment.yaml"
}
optional_secret imp-activity IMP_DISCORD_CLIENT_SECRET '$activity_encrypted' __IMP_ACTIVITY_REVISION__
optional_secret imp-reports IMP_REPORTS_HOOK '$reports_encrypted' __IMP_REPORTS_REVISION__
apply
if ! k rollout status deployment/imp --timeout=300s; then
  k rollout undo deployment/imp
  exit 1
fi
EOF_DEPLOY
