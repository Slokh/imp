#!/usr/bin/env bash
# Keep the connector credential out of the SSM command history by sending only ciphertext.
# The destination makes the ephemeral key and keeps the private part on the host.
set -euo pipefail

: "${IMP_NAMESPACE:?}" "${IMP_INSTANCE:?}" "${DST:?}" "${IMP_MAINTAINER:?}"
[[ "$IMP_NAMESPACE" =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]]
[[ "$DST" =~ ^[a-zA-Z0-9./:_-]+$ ]]
[[ "$IMP_MAINTAINER" =~ ^[1-9][0-9]*$ ]]
activity_guild=${IMP_ACTIVITY_GUILD:-}
if [[ -n "$activity_guild" || -n "${IMP_DISCORD_CLIENT_SECRET:-}" ]]; then
  [[ "$activity_guild" =~ ^[1-9][0-9]{0,19}$ && -n "${IMP_DISCORD_CLIENT_SECRET:-}" ]] || {
    echo "Set both IMP_ACTIVITY_GUILD and IMP_DISCORD_CLIENT_SECRET to enable Activities." >&2
    exit 1
  }
fi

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

encrypted=$(python3 scripts/cloudflare.py | openssl pkeyutl -encrypt -pubin -inkey "$temp/host.pem" \
  -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 | base64 -w0)
activity_encrypted=
if [[ -n "$activity_guild" ]]; then
  activity_encrypted=$(printf '%s' "$IMP_DISCORD_CLIENT_SECRET" | openssl pkeyutl -encrypt -pubin -inkey "$temp/host.pem" \
    -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 | base64 -w0)
fi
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
# Secret-backed environment variables are read only when a pod starts. Use the
# reconciled Secret's version so rerunning the same image also loads changes.
activity_revision=disabled
if [[ -n '$activity_guild' ]]; then
  if ! activity_revision=\$(
    printf '%s' '$activity_encrypted' | base64 -d |
      openssl pkeyutl -decrypt -inkey "\$work/key" -pkeyopt rsa_padding_mode:oaep -pkeyopt rsa_oaep_md:sha256 -pkeyopt rsa_mgf1_md:sha256 |
      k create secret generic imp-activity --from-literal=IMP_ACTIVITY_GUILD='$activity_guild' \
        --from-file=IMP_DISCORD_CLIENT_SECRET=/dev/stdin --dry-run=client -o yaml |
      k apply --server-side --field-manager=imp-deploy -f - -o jsonpath='{.metadata.resourceVersion}'
  ) 2>/dev/null; then
    echo "Could not install the Activity credentials." >&2
    exit 1
  fi
  if [[ ! "\$activity_revision" =~ ^[a-zA-Z0-9._-]+$ ]]; then
    echo "Could not read the Activity configuration version." >&2
    exit 1
  fi
else
  k delete secret imp-activity --ignore-not-found >/dev/null
fi
sed -i "s|__IMP_ACTIVITY_REVISION__|\$activity_revision|" "\$work/deployment.yaml"
apply
if ! k rollout status deployment/imp --timeout=300s; then
  k rollout undo deployment/imp
  exit 1
fi
EOF_DEPLOY
