"""Exercise the Cloudflare reconciliation without credentials or network calls."""
import importlib.util
from pathlib import Path
from urllib.parse import parse_qs, urlparse
import unittest

source = Path(__file__).resolve().parent.parent / "scripts" / "cloudflare.py"
spec = importlib.util.spec_from_file_location("cloudflare", source)
cloudflare = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cloudflare)


class FakeCloudflare:
    def __init__(self):
        self.tunnels = []
        self.records = {}
        self.config = {}
        self.writes = []

    def call(self, method, url, body=None, *, missing=False):
        path = urlparse(url).path.split("/")
        if method != "GET":
            self.writes.append((method, url, body))

        if path[3] == "cfd_tunnel":
            if len(path) == 4 and method == "GET":
                return self.tunnels
            if len(path) == 4 and method == "POST":
                tunnel = {"id": "sample-tunnel", **body}
                self.tunnels.append(tunnel)
                return tunnel
            if path[-1] == "configurations":
                if method == "PUT":
                    self.config = body
                return self.config
            if path[-1] == "token" and method == "GET":
                return "a" * 150

        if path[3] == "dns_records":
            if method == "GET":
                name = parse_qs(urlparse(url).query)["name.exact"][0]
                return self.records.get(name, [])
            if method in ("POST", "PATCH"):
                self.records[body["name"]] = [{"id": body["name"], **body}]
                return

        raise AssertionError((method, url, body, missing))

    def deploy(self):
        return cloudflare.reconcile(self.call, "account", "zone")


class ReconcileTest(unittest.TestCase):
    def test_first_deploy_and_repeat(self):
        api = FakeCloudflare()
        self.assertEqual(api.deploy(), "a" * 150)
        self.assertEqual(api.config["config"]["ingress"][-1], {"service": "http_status:404"})
        self.assertEqual(set(api.records), {"imp.house", "*.imp.house"})
        self.assertTrue(all(row["proxied"] and row["content"] == "sample-tunnel.cfargotunnel.com" for rows in api.records.values() for row in rows))
        self.assertEqual(len(api.writes), 4)
        api.deploy()
        self.assertEqual(len(api.writes), 4)

        api.records["imp.house"][0]["content"] = "retired-tunnel.cfargotunnel.com"
        api.deploy()
        self.assertEqual(api.writes[-1][:2], ("PATCH", "/zones/zone/dns_records/imp.house"))

    def test_keeps_an_unmanaged_record(self):
        api = FakeCloudflare()
        record = {"type": "CNAME", "content": "another.example", "proxied": True, "ttl": 1}
        api.records["imp.house"] = [record]
        with self.assertRaisesRegex(RuntimeError, "conflicts"):
            api.deploy()
        self.assertEqual(api.records, {"imp.house": [record]})


if __name__ == "__main__":
    unittest.main()
