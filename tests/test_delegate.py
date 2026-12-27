import json
import os

from .support import PEER, Sandbox, job, registration


class Delegation(Sandbox):
    def test_wrapper_and_agent_receive_shutdown_together(self):
        wrapper = self.work / "wrapper.py"
        wrapper.write_text("""import os, signal, sys
from pathlib import Path
pid = os.fork()
if pid == 0:
    os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
signal.signal(signal.SIGTERM, lambda *_: None)
os.waitpid(pid, 0)
Path("wrapper-finished").touch()
""")
        self.user("register", **registration("wrapped", str(wrapper), PEER, "wrapped", "signal"))
        self.assertEqual(self.batch("wrapped")[0]["status"], "answered")
        self.assertTrue((self.work / "wrapper-finished").exists())
        self.assertTrue((self.work / "done").exists())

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

    def test_relative_delegate_directory_is_rejected(self):
        self.add("a")
        row, = self.user("delegate", cwd=".", subject="topic", jobs=[job("a")])
        self.assertEqual(row["status"], "invalid_workdir")
        self.assertFalse((self.work / "session-a").exists())

    def test_non_utf8_symlink_target_does_not_terminate_connection(self):
        target = os.fsencode(self.root) + b"/\xff"
        os.mkdir(target)
        link = self.root / "alias"
        os.symlink(target, link)
        self.add("a")
        row, = self.user("delegate", cwd=str(link), subject="x", jobs=[job("a")])
        self.assertEqual(row["status"], "invalid_workdir")
        self.assertEqual(self.batch("a")[0]["answer"], "a")

    def test_oversized_agent_line_is_local_to_one_job(self):
        self.add("a", "oversize")
        self.add("b")
        a, b = self.batch("a", "b")
        self.assertEqual(a["status"], "unknown")
        self.assertEqual(b["answer"], "b")

    def test_cumulative_message_limit_is_local_and_never_returns_partial_text(self):
        self.add("long", "large-answer")
        self.add("normal", "large-history")
        long, normal = self.batch("long", "normal")
        self.assertFalse("answer" in long)
        self.assertEqual(long["reason"], "message_limit")
        self.assertEqual(normal["answer"], "normal")
        history = self.user("history", cwd=str(self.work), id=normal["id"])
        self.assertFalse("messages" in history)
        self.assertEqual(history["reason"], "message_limit")

    def test_oversized_client_line_is_discarded_before_next_call(self):
        process = self.user.process
        print(json.dumps(dict(jsonrpc="2.0", id=3, method="ping", params="x" * (16 * 1024 * 1024))),
              file=process.stdin, flush=True)
        self.assertEqual(self.user("agents"), [])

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

    def test_excessive_batch_is_rejected_before_launch(self):
        self.add("a")
        for count, subject in [(17, "topic"), (5, "x" * (1 << 20))]:
            result = self.user("delegate", cwd=str(self.work), subject=subject,
                               jobs=[job("a")] * count)
            self.assertEqual(result["error"], "invalid_arguments")
            self.assertFalse((self.work / "session-a").exists())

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

    def test_new_session_selects_advertised_carbon_and_checks_the_level(self):
        target = "gemini-4-carbon-medium"

        def options(model, level):
            return [dict(id="model", category="model", currentValue=model,
                         options=[dict(value="gemini-4-neon"), dict(value="gemini-4-carbon")]),
                    dict(id="thought_level", currentValue=level)]

        initial = dict(configOptions=options("gemini-4-neon", "high"),
                       models=dict(currentModelId="gemini-4-neon-high",
                                   availableModels=[dict(modelId=target)]))
        for name, reply, expected in [
            ("selected", dict(configOptions=options("gemini-4-carbon", "medium")), "answered"),
            ("disagree", dict(configOptions=options("gemini-4-carbon", "medium")), "model_mismatch"),
            ("level", dict(configOptions=options("gemini-4-carbon", "high")), "model_mismatch"),
            ("conflict", dict(configOptions=options("gemini-4-carbon", "medium"),
                              models=dict(currentModelId="gemini-4-neon-high")), "model_mismatch"),
            ("silent", {}, "model_unverified"),
            ("fixed", {}, "model_switch_failed"),
        ]:
            with self.subTest(name=name):
                flags = ["fixed"] if name == "fixed" else []
                if name in ("selected", "disagree"):
                    level = "medium" if name == "selected" else "high"
                    flags += ["notify", json.dumps(options("gemini-4-carbon", level))]
                item = registration(name, PEER, name, *flags, "model-report", json.dumps(initial),
                                    "select", "model", target, json.dumps(reply))
                self.user("register", **dict(item, model=target, allow_unverified=True))
                row, = self.batch(name)
                self.assertEqual(row["status"], expected)
                self.assertEqual((self.work / name).exists(), expected == "answered")
                if expected == "answered":
                    self.assertEqual(row["model_check"], "matched")

    def test_new_session_supports_legacy_and_grouped_model_choices(self):
        legacy = dict(models=dict(currentModelId="default", availableModels=[dict(modelId="m")]))
        grouped = dict(configOptions=[dict(id="provider", category="model", currentValue="default",
                                           options=[dict(group="group", options=[dict(value="m")])])])
        selected = dict(configOptions=[dict(id="provider", category="model", currentValue="m")])
        self.add("legacy", "model-report", json.dumps(legacy))
        self.add("grouped", "missing", "model-report", json.dumps(grouped),
                 "select", "provider", "m", json.dumps(selected))
        for row in self.batch("legacy", "grouped"):
            self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))

    def test_split_model_and_level_must_identify_an_advertised_variant(self):
        for name, variants, expected in [
            ("listed", [dict(modelId="custom-medium")], "answered"),
            ("unlisted", [dict(modelId="custom-high")], "model_mismatch"),
        ]:
            report = dict(models=dict(currentModelId="custom-medium", availableModels=variants),
                          configOptions=[dict(id="model", currentValue="custom"),
                                         dict(id="thought_level", currentValue="medium")])
            item = registration(name, PEER, name, "model-report", json.dumps(report))
            self.user("register", **dict(item, model="custom-medium"))
            row, = self.batch(name)
            self.assertEqual(row["status"], expected)
            self.assertEqual((self.work / name).exists(), expected == "answered")

    def test_antigravity_split_and_combined_model_reports(self):
        base, combined = "gemini-4-neon", "gemini-4-neon-high"
        model = dict(id="model", category="model", currentValue=base)
        high = dict(id="thought_level", currentValue="high")
        cases = {
            "split": (base, [model, high], combined),
            "combined": (combined, [high, model], combined),
            "missing": (base, [model], combined),
            "low": (base, [model, dict(high, currentValue="low")], combined),
            "suffix": (base, [model, high], base + "-other"),
            "alias": ("neon", [model, high], combined),
            "other": ("other", [dict(model, currentValue="other"), high], "other-high"),
            "conflict": (base, [model, high, dict(model, id="second", currentValue="x")], combined),
            "levels": (base, [model, dict(high, currentValue="low"), high], combined),
        }
        for name, (registered, options, current) in cases.items():
            report = dict(configOptions=options, models=dict(currentModelId=current, availableModels=[]))
            item = registration(name, PEER, name, "model-report", json.dumps(report))
            item.update(agent="antigravity", model=registered, allow_unverified=True)
            self.user("register", **item)
        for row in self.batch(*cases):
            name = row["name"]
            with self.subTest(name=name):
                if name in ("split", "combined"):
                    self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
                    self.assertEqual((self.work / name).read_text(), "task-" + name)
                else:
                    self.assertEqual(row["status"], "model_mismatch")
                    self.assertFalse((self.work / name).exists())

    def add_codex(self, name, model, *flags):
        self.user("register", **dict(registration(name, PEER, name, "codex", *flags), model=model))

    def test_codex_model_matches_with_or_without_its_level_on_new_and_resumed_sessions(self):
        for name, model in [("combined", "gpt-6.2-astra[low]"), ("base", "gpt-6.2-astra")]:
            with self.subTest(model=model):
                self.add_codex(name, model)
                row, = self.batch(name)
                self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
                follow = dict(id=row["id"], prompt="follow-up")
                row, = self.user("delegate", cwd=str(self.work), subject="example", jobs=[follow])
                self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
                self.assertEqual((self.work / name).read_text(), "follow-up")

    def switches(self, name):
        return [json.loads(line) for line in (self.work / f"switches-{name}").read_text().splitlines()]

    def test_codex_switches_the_combined_model_once_before_sending(self):
        target = "gpt-6.2-astra[high]"
        for name, flags, expected in [
            ("selected", [], ("answered", "matched")),
            ("rejected", ["fixed"], ("model_switch_failed", None)),
            ("still-low", ["unchanged"], ("model_mismatch", "mismatch")),
            ("silent", ["silent"], ("model_unverified", "unverified")),
        ]:
            with self.subTest(name=name):
                self.add_codex(name, target, *flags)
                row, = self.batch(name)
                self.assertEqual((row["status"], row.get("model_check")), expected)
                self.assertEqual(self.switches(name), [
                    ["session/set_model", {"sessionId": "session-" + name, "modelId": target}]])
                self.assertEqual((self.work / name).exists(), expected[0] == "answered")

    def test_codex_base_model_switch_leaves_the_level_alone(self):
        self.add_codex("base", "gpt-6.3-astra")
        row, = self.batch("base")
        self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
        self.assertEqual(self.switches("base"), [["session/set_config_option", {
            "sessionId": "session-base", "configId": "model", "value": "gpt-6.3-astra"}]])

    def test_codex_model_that_is_not_offered_is_never_requested(self):
        self.add_codex("absent", "gpt-6.2-astra[ultra]")
        row, = self.batch("absent")
        self.assertEqual(row["status"], "model_mismatch")
        self.assertFalse((self.work / "switches-absent").exists())
        self.assertFalse((self.work / "absent").exists())

    def test_codex_resume_changes_to_the_requested_combined_model(self):
        self.add_codex("resumed", "gpt-6.2-astra")
        row, = self.batch("resumed")
        target = "gpt-6.2-astra[high]"
        self.user("register", update=True, **dict(
            registration("resumed", PEER, "resumed", "codex"), model=target))
        row, = self.user("delegate", cwd=str(self.work), subject="example",
                         jobs=[dict(id=row["id"], prompt="follow-up", model=target)])
        self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
        self.assertEqual([method for method, _ in self.switches("resumed")], ["session/set_model"])

    def follow_up_claude(self, name, *flags):
        """Return the follow-up's result and the switches and prompts the peer received for it."""
        self.user("register", **dict(registration(name, PEER, name, "claude", *flags), model="opus"))
        row, = self.batch(name)
        self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
        log = self.work / f"requests-{name}"
        self.assertEqual([json.loads(line)[0] for line in log.read_text().splitlines()], ["session/prompt"])
        log.write_text("")
        row, = self.user("delegate", cwd=str(self.work), subject="example",
                         jobs=[dict(id=row["id"], prompt="follow-up")])
        return row, [json.loads(line) for line in log.read_text().splitlines()]

    def claude_switch(self, name):
        return ["session/set_config_option",
                {"sessionId": "session-" + name, "configId": "model", "value": "opus"}]

    def claude_prompt(self, name):
        return ["session/prompt",
                {"sessionId": "session-" + name, "prompt": [{"type": "text", "text": "follow-up"}]}]

    def test_resume_restores_the_registered_model_once_before_sending(self):
        row, requests = self.follow_up_claude("reset")
        self.assertEqual((row["status"], row.get("model_check")), ("answered", "matched"))
        self.assertEqual(requests, [self.claude_switch("reset"), self.claude_prompt("reset")])

    def test_resume_never_sends_when_the_registered_model_is_not_restored(self):
        for name, flag, expected in [
            ("rejected", "fixed", "model_switch_failed"),
            ("still-default", "unchanged", "model_mismatch"),
            ("silent", "silent", "model_unverified"),
        ]:
            with self.subTest(name=name):
                row, requests = self.follow_up_claude(name, flag)
                self.assertEqual(row["status"], expected)
                self.assertEqual(requests, [self.claude_switch(name)])

    def test_resume_never_requests_a_model_that_is_not_offered(self):
        row, requests = self.follow_up_claude("absent", "unoffered")
        self.assertEqual((row["status"], row["model_check"]), ("model_mismatch", "mismatch"))
        self.assertEqual(requests, [])

    def test_resume_with_the_registered_model_requests_no_switch(self):
        row, requests = self.follow_up_claude("kept", "kept")
        self.assertEqual((row["status"], row["model_check"]), ("answered", "matched"))
        self.assertEqual(requests, [self.claude_prompt("kept")])

    def test_duplicate_permission_fields_cannot_authorize(self):
        for field in ("kind", "sessionId"):
            self.add(field, "duplicate-permission", field, permission="allow")
        for row in self.batch("kind", "sessionId"):
            self.assertEqual(row["status"], "unknown")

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
