#!/usr/bin/env python3
"""Reconcile the remotely managed tunnel and its two DNS records. Write only its connector token to stdout."""
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

DOMAIN = "imp.house"
NAME = "imp-house"
RECORD_NAMES = (DOMAIN, f"*.{DOMAIN}")
CONFIG = {
    "ingress": [
        *({"hostname": name, "service": "http://127.0.0.1:8080"} for name in RECORD_NAMES),
        {"service": "http_status:404"},
    ]
}
OWNER = "Managed by the imp deploy workflow"


def request(method, path, body=None, *, missing=False):
    req = urllib.request.Request(
        "https://api.cloudflare.com/client/v4" + path,
        method=method,
        headers={
            "Authorization": "Bearer " + os.environ["IMP_CLOUDFLARE_API_TOKEN"],
            "Content-Type": "application/json",
        },
        data=json.dumps(body).encode() if body is not None else None,
    )
    # Do not echo response content: even some control plane responses contain connector tokens.
    endpoint = path.split("?")[0].split("/")[-1]
    try:
        with urllib.request.urlopen(req, timeout=20) as response:
            payload = json.load(response)
    except urllib.error.HTTPError as exc:
        if missing and exc.code == 404:
            return None
        raise RuntimeError(f"Cloudflare {method} {endpoint} returned HTTP {exc.code}") from None
    except (OSError, ValueError):
        raise RuntimeError(f"Could not read Cloudflare {method} {endpoint}") from None
    if not payload.get("success"):
        raise RuntimeError(f"Cloudflare did not accept {method} {endpoint}")
    return payload["result"]


def setting(key):
    value = os.environ.get(key, "")
    if not re.fullmatch(r"[a-fA-F0-9]{32}", value):
        raise RuntimeError(f"Set the repository variable {key} to its Cloudflare ID")
    return value


def reconcile(call, account, zone):
    tunnels = f"/accounts/{account}/cfd_tunnel"
    found = call("GET", tunnels + "?" + urllib.parse.urlencode({"name": NAME, "is_deleted": "false"}))
    if len(found) > 1:
        raise RuntimeError("More than one active tunnel has the configured name")
    if found:
        if found[0].get("config_src") != "cloudflare" and found[0].get("remote_config") is not True:
            raise RuntimeError("The existing tunnel is not remotely managed")
        tunnel = found[0]["id"]
    else:
        tunnel = call("POST", tunnels, {"name": NAME, "config_src": "cloudflare"})["id"]

    path = f"{tunnels}/{tunnel}/configurations"
    config = call("GET", path, missing=True) if found else None
    # Cloudflare can add empty originRequest objects and serialize the same config differently.
    def normalized(config):
        clean = {key: value for key, value in config.items() if value}
        if clean.get("warp-routing") == {"enabled": False}:
            del clean["warp-routing"]
        clean["ingress"] = [
            {key: value for key, value in rule.items() if value}
            for rule in clean.get("ingress", [])
        ]
        return clean

    if not config or normalized(config.get("config", {})) != CONFIG:
        call("PUT", path, {"config": CONFIG})

    records = f"/zones/{zone}/dns_records"
    dest = f"{tunnel}.cfargotunnel.com"
    for name in RECORD_NAMES:
        existing = call("GET", records + "?" + urllib.parse.urlencode({"name.exact": name}))
        matching = [record for record in existing if record["type"] in ("CNAME", "A", "AAAA")]
        if len(matching) > 1 or any(record["type"] != "CNAME" for record in matching):
            raise RuntimeError(f"Existing DNS record conflicts with {name}; leaving it untouched")
        desired = {"name": name, "type": "CNAME", "content": dest, "proxied": True, "ttl": 1, "comment": OWNER}
        if not matching:
            call("POST", records, desired)
            continue
        current = matching[0]
        if all(current[k] == desired[k] for k in ("content", "proxied", "ttl")):
            continue
        if current["content"] != dest and current.get("comment") != OWNER:
            raise RuntimeError(f"Existing DNS record conflicts with {name}; leaving it untouched")
        call("PATCH", f'{records}/{current["id"]}', desired)

    token = call("GET", f"{tunnels}/{tunnel}/token")
    if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9+/=]{100,318}", token):
        raise RuntimeError("Cloudflare did not return a usable connector token")
    return token


if __name__ == "__main__":
    if sys.stdout.isatty():
        sys.exit("Run through the deploy workflow; stdout carries a connector credential")
    try:
        token = reconcile(request, setting("IMP_CLOUDFLARE_ACCOUNT_ID"), setting("IMP_CLOUDFLARE_ZONE_ID"))
        sys.stdout.write(token)
    except (RuntimeError, KeyError) as err:
        sys.exit(str(err))
