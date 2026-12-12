import os
from pathlib import Path

from test_config import Sandbox, registration

PEER = str(Path("peer.py").resolve())


def job(name, **kw):
    return dict(name=name, profile="read", prompt="task-" + name, **kw)


class Delegation(Sandbox):
    def setUp(self):
        super().setUp()
        self.user = self.connect()

    def add(self, name, *flags, trust=False, permission="deny"):
        item = registration(name, PEER, name, *flags)
        item["profiles"]["read"]["permission"] = permission
        self.user("register", **item, allow_unverified=trust)

    def batch(self, *names):
        return self.user("delegate", cwd=str(self.work), subject="example",
                         jobs=[job(n) for n in names])

    def test_reverse_order_and_independent_failures(self):
        os.mkfifo(self.work / "gate")
        for name in ("first", "second"):
            self.add(name, "barrier")
        self.add("none", "empty")
        self.add("lost", "drop")
        item = registration("bad")
        item["profiles"]["read"]["command"] = "/no/such/program"
        self.user("register", **item)
        rows = self.batch("first", "second", "none", "bad", "lost")
        self.assertEqual([r["status"] for r in rows],
                         ["answered", "answered", "no_answer", "launch_failed", "unknown"])
        for row in rows[:2]:
            self.assertEqual(row["answer"], row["name"])
            self.assertEqual((self.work / row["name"]).read_text(), "task-" + row["name"])

    def test_incomplete_reasons_survive_reconnection(self):
        reasons = ["max_tokens", "max_turn_requests", "refusal"]
        for reason in reasons:
            self.add(reason, reason)
        rows = self.batch(*reasons)
        self.assertEqual([r.get("reason") for r in rows], reasons)
        saved = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual({r["name"]: r["reason"] for r in saved}, {r: r for r in reasons})

    def test_unverified_exception_never_overrides_mismatch(self):
        self.add("conflict", "wrong", "contradict", trust=True)
        row, = self.batch("conflict")
        self.assertEqual(row["status"], "model_mismatch")
        self.assertFalse((self.work / "conflict").exists())

        self.add("yes", "missing", trust=True)
        self.add("no", "missing")
        self.add("wrong", "wrong", trust=True)
        self.add("ok")
        rows = self.batch("yes", "no", "wrong", "ok")
        self.assertEqual([r["model_check"] for r in rows],
                         ["unverified", "unverified", "mismatch", "matched"])
        self.assertEqual([r["status"] for r in rows],
                         ["answered", "model_unverified", "model_mismatch", "answered"])
        for n in ("no", "wrong"):
            self.assertFalse((self.work / n).exists())

    def test_invalid_tool_ids_never_authorize(self):
        from acp import permission
        for invalid in (1, ["tool"]):
            request = dict(sessionId="s", toolCall=dict(toolCallId=invalid),
                           options=[dict(optionId="yes", kind="allow_once", name="Allow")])
            with self.subTest(invalid=invalid):
                self.assertEqual(permission(request, "s", "allow"), {"outcome": "cancelled"})

    def test_only_one_time_permissions(self):
        self.add("yes", "ask", permission="allow")
        self.add("no", "ask")
        yes, no = self.batch("yes", "no")
        self.assertEqual(yes["answer"], "allow_once,allow_once,reject_once")
        self.assertEqual(no["answer"], "reject_once,reject_once,reject_once")

    def test_profile_resolution_is_independent_of_workdir(self):
        self.add("target")
        project = self.connect(self.root)
        item = registration("target", PEER, "local")
        item["scope"] = "project"
        project("register", **item)
        self.assertEqual(self.batch("target")[0]["answer"], "target")
        row, = project("delegate", cwd=str(self.work), subject="x", jobs=[job("target")])
        self.assertEqual(row["answer"], "local")
        self.assertTrue((self.work / "local").exists())
