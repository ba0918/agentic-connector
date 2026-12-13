import asyncio
import json
import sys
import unittest

from test_config import Sandbox, registration
from test_delegate import PEER, job


def samples(used, remaining):
    short = dict(usedPercent=30, windowDurationMins=300)
    week = dict(usedPercent=used, windowDurationMins=10080)
    return {
        "codex": {"ordinaryUsageAllowed": True, "rateLimitsByLimitId": {"codex": dict(
            primary=short, secondary=dict(week, resetsAt=3600))}},
        "agy": {"command": {"data": {"groups": [{"buckets": [
            dict(id="other", remaining_fraction=0),
            dict(id="gemini-5h", remaining_fraction=0.7),
            dict(id="gemini-weekly", remaining_fraction=remaining,
                 reset_time="1970-01-01T02:00:00+01:00")]}]}}},
        "go": {"data": {"go": dict(rolling=dict(percent=30, limited=False),
                                   monthly=dict(percent=0, limited=False),
                                   weekly=dict(percent=used, limited=False, resetsAt=3600000))}},
        "claude": [{"account": "private", "usage": dict(
            primary=dict(usedPercent=30, windowMinutes=300),
            secondary=dict(usedPercent=used, windowMinutes=10080, resetsAt="1970-01-01T01:00:00Z"))}],
    }


class Windows(unittest.TestCase):
    def test_least_remaining_across_periods(self):
        from quota import parse
        for used, fraction, status, left in [(100, 0, "exhausted", 0), (90, .1, "low", 10),
                                             (99.999, .00001, "low", .001),
                                             (89.9, .101, "available", 10.1)]:
            for source, data in samples(used, fraction).items():
                with self.subTest(source=source, used=used):
                    result = parse(source, data)
                    self.assertEqual(result["status"], status)
                    self.assertNotIn("private", json.dumps(result))
                    weekly = result["windows"]["weekly"]
                    self.assertAlmostEqual(weekly["remaining_percent"], left)
                    self.assertEqual(weekly["resets_at"], "1970-01-01T01:00:00Z")

    def test_explicit_limit_overrides_positive_balance(self):
        from quota import parse
        data = samples(20, .8)
        data["codex"]["ordinaryUsageAllowed"] = False
        data["go"]["data"]["go"]["monthly"]["limited"] = True
        for source in ("codex", "go"):
            self.assertEqual(parse(source, data[source])["status"], "exhausted")

    def test_weekly_only_codex_plan(self):
        from quota import parse
        data = samples(90, .1)["codex"]
        usage = data["rateLimitsByLimitId"]["codex"]
        usage["primary"], usage["secondary"] = usage["secondary"], None
        result = parse("codex", data)
        self.assertEqual(result["status"], "low")
        self.assertEqual(list(result["windows"]), ["weekly"])

    def test_unusable_data_is_not_available(self):
        from quota import parse
        data = samples(20, .8)
        data["agy"]["command"]["data"]["groups"][0]["buckets"].pop()
        del data["codex"]["rateLimitsByLimitId"]["codex"]["secondary"]
        data["go"]["data"]["go"]["monthly"]["percent"] = False
        data["claude"][0]["usage"]["secondary"]["usedPercent"] = -1
        for source, payload in data.items():
            with self.subTest(source=source):
                result = parse(source, payload)
                self.assertEqual(result["status"], "unknown")
                self.assertTrue(result["reason"])
                self.assertNotIn("windows", result)


class Quota(Sandbox):
    def setUp(self):
        super().setUp()
        self.env["PATH"] = str(self.root)

    def command(self, name, body):
        path = self.root / name
        path.write_text(f"#!{sys.executable}\nimport json, sys\n" + body)
        path.chmod(0o700)

    def test_shared_quota_and_project_override(self):
        self.command("agy", f"""
assert sys.argv[1:] == ['usage', '--json']
with open('queries', 'a') as log:
    print('agy', file=log)
print(json.dumps({samples(100, 0)['agy']!r}))
""")
        user = self.connect()
        project = self.connect(self.root)
        for name in ("a", "b", "c"):
            item = registration(name, PEER, name)
            if name != "c":
                item["profiles"]["read"]["quota"] = "agy"
            user("register", **item)
        local = registration("a")
        local["scope"] = "project"
        project("register", **local)
        report = json.loads(self.run_cli("quota"))
        self.assertEqual(report["agy"]["status"], "exhausted")
        self.assertEqual(report["agy"]["profiles"], [{"name": n, "profile": "read"}
                                                     for n in ("a", "b")])
        self.assertEqual(report["unassigned"]["status"], "unknown")
        self.assertEqual(report["unassigned"]["profiles"], [{"name": "c", "profile": "read"}])
        self.assertEqual((self.work / "queries").read_text(), "agy\n")
        scoped = project("quota")
        self.assertEqual(scoped["agy"]["profiles"], [{"name": "b", "profile": "read"}])
        self.assertEqual(scoped, json.loads(self.run_cli("quota", "--project", str(self.root))))
        self.assertEqual((self.work / "queries").read_text(), "agy\n" * 3)
        result = project("delegate", cwd=str(self.work), subject="direct", jobs=[job("b")])
        self.assertEqual(result[0]["answer"], "b")

    def test_failure_is_local_and_sanitized_without_registrations(self):
        self.command("codex", f"""
init = json.loads(input())
assert init['method'] == 'initialize'
print(json.dumps(dict(id=init['id'], result={{}})), flush=True)
assert json.loads(input())['method'] == 'initialized'
read = json.loads(input())
assert read['method'] == 'account/rateLimits/read'
print(json.dumps(dict(id=read['id'], result={samples(90, .1)['codex']!r})), flush=True)
input()
""")
        self.command("agy", "print('private')")
        self.command("opencode", "sys.exit('private')")
        report = self.connect()("quota")
        self.assertEqual(report["codex"]["status"], "low")
        for source in ("claude", "agy", "go"):
            self.assertEqual(report[source]["status"], "unknown")
            self.assertTrue(report[source]["reason"])
            self.assertEqual(report[source]["profiles"], [])
            self.assertNotIn("windows", report[source])
        self.assertNotIn("private", json.dumps(report))

    def test_expired_query(self):
        from quota import query
        self.command("hung", "import signal\nsignal.pause()")
        result = asyncio.run(query("agy", [str(self.root / "hung")], timeout=0))
        self.assertEqual(result["status"], "unknown")
        self.assertTrue(result["reason"])
        self.assertNotIn("windows", result)
