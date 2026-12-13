import json
import sys

from .support import PEER, Sandbox, job, registration


def claude_report(text):
    return dict(type="result", subtype="success", is_error=False, local_command="usage",
                num_turns=0, modelUsage={}, result=text)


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
        "claude": claude_report(f"Current session: 30% used\nCurrent week (all models): {used}% used"),
    }


class Windows(Sandbox):
    def parse(self, source, data):
        self.env["PATH"] = str(self.root)
        path = self.root / ("opencode" if source == "go" else source)
        body = f"print(json.dumps({data!r}))"
        if source == "codex":
            body = f"""input()
print(json.dumps(dict(id=1,result={{}})),flush=True)
input()
input()
print(json.dumps(dict(id=2,result={data!r})),flush=True)"""
        path.write_text(f"#!{sys.executable}\nimport json\n" + body)
        path.chmod(0o700)
        try:
            value = json.loads(self.run_cli("quota"))[source]
            value.pop("profiles")
            return value
        finally:
            path.unlink()

    def test_least_remaining_across_periods(self):
        parse = self.parse
        for used, fraction, status, left in [(100, 0, "exhausted", 0), (90, .1, "low", 10),
                                             (99.999, .00001, "low", .001),
                                             (64.000030517578125, .3599996948242188,
                                              "available", 35.99996948242188),
                                             (99.99999999999999, 1e-16, "low", 1e-14),
                                             (89.9, .101, "available", 10.1)]:
            for source, data in samples(used, fraction).items():
                with self.subTest(source=source, used=used):
                    result = parse(source, data)
                    self.assertEqual(result["status"], status)
                    self.assertNotIn("private", json.dumps(result))
                    weekly = result["windows"]["weekly"]
                    self.assertEqual(weekly["remaining_percent"], left)
                    if source != "claude":
                        self.assertEqual(weekly["resets_at"], "1970-01-01T01:00:00Z")

    def test_fraction_tie_and_exponent_percent_match_legacy_quota(self):
        data = samples(1e-7, 0.062503814697265625)
        for source, expected in [("agy", 6.250381469726562), ("codex", 99.9999999)]:
            weekly = self.parse(source, data[source])["windows"]["weekly"]
            self.assertEqual(weekly["remaining_percent"], expected)

    def test_ultra_only_counts_the_shared_week_across_new_year(self):
        parse = self.parse
        data = claude_report(
            "Current week (all models): 21% used · day 1 of 7 · resets Jan 2, 5pm (Asia/Tokyo)\n"
            "Current week (Fable): 100% used · resets Jan 2, 5pm (Asia/Tokyo)\n"
            "What's contributing to your usage?\n  99%  Review sessions")
        result = parse("claude", data)
        self.assertEqual(result["status"], "available")
        self.assertEqual(result["windows"]["weekly"]["remaining_percent"], 79)
        self.assertEqual(list(result["windows"]), ["weekly"])

    def test_claude_session_can_be_exhausted_before_weekly_reset(self):
        parse = self.parse
        data = claude_report("Current session: 100% used · resets 12:30am (Asia/Tokyo)\n"
                             "Current week (all models): 10% used")
        result = parse("claude", data)
        self.assertEqual(result["status"], "exhausted")
        self.assertEqual(result["windows"]["5h"]["remaining_percent"], 0)

    def test_only_unambiguous_local_usage_is_accepted(self):
        parse = self.parse
        week = "Current week (all models): 20% used"
        for text in ("Current week (Fable): 10% used", week + "\n" + week,
                     "Current session: unavailable\n" + week, week.replace("used", "left")):
            self.assertEqual(parse("claude", claude_report(text))["status"], "unknown")
        for override in (dict(is_error=True), dict(num_turns=1), dict(local_command="other")):
            self.assertEqual(parse("claude", claude_report(week) | override)["status"], "unknown")

    def test_explicit_limit_overrides_positive_balance(self):
        parse = self.parse
        data = samples(20, .8)
        data["codex"]["ordinaryUsageAllowed"] = False
        data["go"]["data"]["go"]["monthly"]["limited"] = True
        for source in ("codex", "go"):
            self.assertEqual(parse(source, data[source])["status"], "exhausted")

    def test_weekly_only_codex_plan(self):
        parse = self.parse
        data = samples(90, .1)["codex"]
        usage = data["rateLimitsByLimitId"]["codex"]
        usage["primary"], usage["secondary"] = usage["secondary"], None
        result = parse("codex", data)
        self.assertEqual(result["status"], "low")
        self.assertEqual(list(result["windows"]), ["weekly"])

    def test_absent_reset_is_optional_but_malformed_reset_invalidates_usage(self):
        data = samples(20, .8)["go"]
        weekly = data["data"]["go"]["weekly"]
        weekly.pop("resetsAt")
        report = self.parse("go", data)
        self.assertNotIn("resets_at", report["windows"]["weekly"])
        weekly["resetsAt"] = "not a date"
        report = self.parse("go", data)
        self.assertEqual(report["status"], "unknown")
        self.assertNotIn("windows", report)

    def test_unusable_data_is_not_available(self):
        parse = self.parse
        data = samples(20, .8)
        data["agy"]["command"]["data"]["groups"][0]["buckets"].pop()
        del data["codex"]["rateLimitsByLimitId"]["codex"]["secondary"]
        data["go"]["data"]["go"]["monthly"]["percent"] = False
        data["claude"] = claude_report("Current week (all models): 101% used")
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

    def test_claude_code_without_codexbar(self):
        self.command("claude", f"""
assert '/usage' in sys.argv and '--no-session-persistence' in sys.argv and '--print' in sys.argv
assert sys.argv[sys.argv.index('--output-format') + 1] == 'json'
assert '--strict-mcp-config' in sys.argv
assert json.loads(sys.argv[sys.argv.index('--settings') + 1])['disableAllHooks']
print(json.dumps({claude_report('Current week (all models): 90% used')!r}))
""")
        self.assertEqual(self.connect()("quota")["claude"]["status"], "low")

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
