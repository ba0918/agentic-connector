import asyncio
import os
import signal
from unittest.mock import patch

from test_config import Sandbox, registration
from test_delegate import job, PEER


class Recovery(Sandbox):
    def setUp(self):
        super().setUp()
        self.user = self.connect()
        self.cwd = str(self.work)

    def add(self, name, *flags):
        item = registration(name, PEER, name, *flags)
        self.user("register", **item)
        return item

    def submit(self, *jobs):
        return self.user("delegate", cwd=self.cwd, jobs=jobs, subject="topic")

    def resume(self, key, **kw):
        return self.submit(dict(id=key, prompt="follow", **kw))[0]

    def test_quota_only_update_keeps_session(self):
        item = self.add("a")
        key = self.submit(job("a"))[0]["id"]
        item["profiles"]["read"]["quota"] = "codex"
        self.assertEqual(self.user("register", update=True, **item), "updated")
        self.assertEqual(self.resume(key)["answer"], "a")

    def test_scope_history_and_explicit_changes(self):
        item = self.add("a")
        key = self.submit(job("a"))[0]["id"]
        self.user = self.connect(self.root)
        self.assertEqual(self.user("consultations", cwd=str(self.root)), [])
        self.assertEqual(self.user("consultations", cwd=self.cwd)[0]["subject"], "topic")
        self.assertEqual(self.user("history", cwd=self.cwd, id=key)["messages"][0]["text"], "task-a")
        self.assertEqual(self.user("delegate", cwd=str(self.root), jobs=[dict(id=key, prompt="x")],
                                   subject="x")[0]["status"], "wrong_workdir")
        for field in ("agent", "history"):
            target = item if field == "agent" else item["profiles"]["read"]
            original = target[field]
            target[field] = "changed"
            self.user("register", update=True, **item)
            self.assertEqual(self.resume(key, profile="read")["status"], field + "_changed")
            target[field] = original
        item["profiles"]["read"]["permission"] = "allow"
        self.user("register", update=True, **item)
        self.assertEqual(self.resume(key)["status"], "profile_changed")
        self.assertEqual(self.resume(key, profile="read")["answer"], "a")
        item["model"] = "next"
        self.user("register", update=True, **item)
        self.assertEqual(self.resume(key)["status"], "model_changed")
        item["profiles"]["read"]["permission"] = "deny"
        self.user("register", update=True, **item)
        self.assertEqual(self.resume(key, model="next")["status"], "profile_changed")
        self.assertEqual(self.resume(key, profile="read")["status"], "model_changed")
        self.assertEqual(self.resume(key, profile="read", model="next")["answer"], "a")
        self.assertEqual((self.work / "model").read_text(), "next")
        self.assertEqual((self.work / "session-a").read_text(), "follow")

    def test_unscoped_initialization_events_do_not_change_progress_or_history(self):
        self.add("a", "unscoped")
        row, = self.submit(job("a"))
        history = self.user("history", cwd=self.cwd, id=row["id"])
        saved, = self.user("consultations", cwd=self.cwd)
        self.assertEqual(saved["progress"], row["progress"])
        self.assertEqual([m["text"] for m in history["messages"]], ["task-a", "a"])

    def test_permission_during_load_extends_idle_through_prompt(self):
        from delegate import worker
        from records import Records

        item = self.add("a", "ask-load", "empty")
        key = self.submit(job("a"))[0]["id"]
        loading = self.work / "loading"

        class Store(Records):
            def write(self, record):
                super().write(record)
                if record["status"] == "running":
                    now[0] = 111

        now = [100]

        def clock():
            return max(now[0], 105) if loading.exists() else now[0]

        async def resume():
            asyncio.get_running_loop().time = clock
            request = dict(cwd=self.cwd, batch="resume", subject="topic")
            return await worker(Store(), {"a": item}, request, dict(id=key, prompt="follow"), False)

        with patch.dict(os.environ, self.env, clear=True):
            row = asyncio.run(resume())
        self.assertEqual(row["status"], "no_answer")
        self.assertEqual(row["progress"]["kind"], "permission")
        self.assertEqual((self.work / "session-a").read_text(), "follow")

    def test_replay_is_not_progress_on_a_new_turn(self):
        self.add("a", "empty")
        key = self.submit(job("a"))[0]["id"]
        row = self.resume(key)
        self.assertEqual(row["status"], "no_answer")
        self.assertNotIn("progress", row)

    def test_load_errors_do_not_create_new_sessions(self):
        item = self.add("a", "fixed")
        self.add("b", "unsupported")
        a, b = self.submit(job("a"), job("b"))
        item["model"] = "new"
        self.user("register", update=True, **item)
        self.assertEqual(self.resume(a["id"], model="new")["status"], "model_switch_failed")
        self.assertEqual(self.resume(b["id"])["status"], "load_unsupported")
        self.assertEqual((self.work / "session-a").read_text(), "task-a")
        (self.work / "session-a").unlink()
        self.assertEqual(self.resume(a["id"], model="new")["status"], "load_failed")
        self.assertFalse((self.work / "session-a").exists())

    def test_resume_failure_is_distinct_from_original_work(self):
        item = self.add("a", "fixed")
        self.add("b", "unsupported")
        a, b = self.submit(job("a"), job("b"))
        item["model"] = "new"
        self.user("register", update=True, **item)
        attempts = self.submit(dict(id=a["id"], prompt="follow", model="new"),
                               dict(id=b["id"], prompt="follow"))
        rows = self.connect()("consultations", cwd=self.cwd)
        saved = {r["id"]: r for r in rows}
        for original, attempt in zip((a, b), attempts):
            row = saved[original["id"]]
            for field in ("batch", "session", "status", "model", "progress"):
                self.assertEqual(row[field], original[field])
            for field in ("batch", "name", "status"):
                self.assertEqual(row["attempt"][field], attempt[field])
        self.assertEqual(self.resume(a["id"])["status"], "model_changed")

    def test_mode_only_load_result_preserves_model_mismatch(self):
        item = registration("a", PEER, "a", "mode-only")
        self.user("register", **item, allow_unverified=True)
        key = self.submit(job("a"))[0]["id"]
        self.assertEqual(self.resume(key)["status"], "model_mismatch")
        self.assertEqual((self.work / "a").read_text(), "task-a")

    def test_switch_acknowledgement_is_not_a_model_report(self):
        item = registration("trusted", PEER, "trusted", "silent")
        self.user("register", **item, allow_unverified=True)
        key = self.submit(job("trusted"))[0]["id"]
        item["model"] = "next"
        self.user("register", update=True, **item, allow_unverified=True)
        self.assertEqual(self.resume(key, model="next")["status"], "model_unverified")
        self.assertEqual((self.work / "trusted").read_text(), "task-trusted")

        for flag, expected in (("silent", "model_unverified"), ("unchanged", "model_mismatch")):
            item = self.add(flag, flag)
            key = self.submit(job(flag))[0]["id"]
            item["model"] = "next"
            self.user("register", update=True, **item)
            self.assertEqual(self.resume(key, model="next")["status"], expected)
            self.assertEqual((self.work / flag).read_text(), "task-" + flag)

    def test_crash_preserves_only_metadata_and_never_resends(self):
        self.add("fast", "signal")
        self.add("slow", "hold")
        self.add("pending", "initializing")
        for gate in ("ready", "done", "initializing"):
            os.mkfifo(self.work / gate)
        main = self.connect()
        main.start("delegate", cwd=self.cwd, jobs=[job("fast"), job("slow"), job("pending")],
                   subject="mixed")
        signal.alarm(8)
        self.addCleanup(signal.alarm, 0)
        for gate in ("ready", "done", "initializing"):
            (self.work / gate).read_text()
        def rows():
            return {r["name"]: r for r in self.user("consultations", cwd=self.cwd)}
        slow = rows()["slow"]["id"]
        self.assertEqual(self.resume(slow, continue_unknown=True)["status"], "busy")
        main.process.kill()
        main.process.wait()
        self.user = self.connect()
        records = rows()
        self.assertEqual(records["fast"]["status"], "answered")
        self.assertEqual(records["slow"]["status"], "unknown")
        self.assertEqual(records["slow"]["batch"], records["fast"]["batch"])
        self.assertEqual(records["pending"]["status"], "unknown")
        self.assertEqual(records["pending"]["batch"], records["fast"]["batch"])
        self.assertEqual(self.resume(slow)["status"], "unknown")
        self.assertEqual(self.user("history", cwd=self.cwd, id=slow)["messages"][0]["text"], "task-slow")
        for path in (self.root / ".local").rglob("*"):
            if path.is_file():
                for text in (b"partial-private", b"task-slow", b"task-fast"):
                    self.assertNotIn(text, path.read_bytes())
        self.assertEqual(self.resume(slow, continue_unknown=True)["answer"], "slow")
        self.assertEqual(self.run_cli("delete", slow), "deleted")
        self.assertNotIn("slow", rows())
        self.assertEqual((self.work / "session-slow").read_text(), "follow")
        self.assertEqual((self.work / "slow").read_text(), "follow")

    def test_history_timeout_never_cancels_unknown_work(self):
        from delegate import worker
        from records import Records
        item = self.add("a", "drop", "stall-load")
        row, = self.submit(job("a"))
        self.assertEqual(row["status"], "unknown")
        os.mkfifo(self.work / "loading")
        fd = os.open(self.work / "loading", os.O_RDWR | os.O_NONBLOCK)
        self.addCleanup(os.close, fd)

        async def load():
            loop = asyncio.get_running_loop()
            now = [100]
            loop.time = lambda: now[0]
            def expire():
                loop.remove_reader(fd)
                now[0] = 110
            loop.add_reader(fd, expire)
            request = dict(cwd=self.cwd, batch="history", subject="")
            return await worker(Records(), {"a": item}, request, dict(id=row["id"]), True)

        with patch.dict(os.environ, self.env, clear=True):
            result = asyncio.run(load())
        self.assertEqual(result.get("reason"), "idle")
        self.assertFalse((self.work / "cancel-a").exists())
        self.assertEqual(self.user("consultations", cwd=self.cwd)[0]["status"], "unknown")

    def aged_consultation(self, *flags):
        from records import Records
        self.add("a", *flags)
        original, = self.submit(job("a"))
        with patch.dict(os.environ, self.env, clear=True):
            store = Records()
        saved = store.read(original["id"])
        saved["time"] -= 89 * 86400
        saved["progress"]["time"] -= 89 * 86400
        store.write(saved)
        return store, saved

    def pause_resume(self, key):
        os.mkfifo(self.work / "loading")
        main = self.connect()
        signal.alarm(8)
        self.addCleanup(signal.alarm, 0)
        main.start("delegate", cwd=self.cwd, jobs=[dict(id=key, prompt="follow")], subject="retry")
        (self.work / "loading").read_text()
        return main.process

    def test_interrupted_resume_attempt(self):
        store, original = self.aged_consultation("ask-load", "pause-load")
        key = original["id"]
        process = self.pause_resume(key)
        active, = store.list(self.cwd, original["time"] + 91 * 86400)
        process.kill()
        process.wait()
        self.assertEqual(active["attempt"]["status"], "starting")
        recovered, = self.connect()("consultations", cwd=self.cwd)
        self.assertEqual(recovered["attempt"]["status"], "unknown")
        self.assertEqual(recovered["status"], "answered")
        self.assertEqual(recovered["session"], original["session"])
        (self.work / "loading").unlink()
        retry = self.resume(key)
        self.assertEqual(retry["status"], "unknown")
        self.assertEqual(retry["progress"], recovered["attempt"]["progress"])
        self.assertEqual(store.list(self.cwd, original["time"] + 200 * 86400), [recovered])

    def test_disconnected_resume_attempt_before_progress(self):
        store, original = self.aged_consultation("pause-load")
        process = self.pause_resume(original["id"])
        active, = self.user("consultations", cwd=self.cwd)
        process.stdin.close()
        process.wait(5)
        saved, = self.user("consultations", cwd=self.cwd)
        self.assertFalse(saved["attempt"]["stopped"])
        self.assertEqual(saved["attempt"]["status"], "unknown")
        self.assertEqual(store.list(self.cwd, original["time"] + 200 * 86400), [saved])
        self.assertEqual(active["attempt"]["status"], "starting")

    def test_failed_resume_attempt_extends_retention(self):
        store, original = self.aged_consultation()
        (self.work / "session-a").unlink()
        failed = self.resume(original["id"])
        self.assertEqual(failed["status"], "load_failed")
        end = failed["time"] + 90 * 86400
        self.assertEqual(len(store.list(self.cwd, original["time"] + 91 * 86400)), 1)
        self.assertEqual(len(store.list(self.cwd, end - 1)), 1)
        self.assertEqual(store.list(self.cwd, end), [])

    def test_only_confirmed_records_expire(self):
        self.add("ok")
        self.add("lost", "drop")
        self.submit(job("ok"), job("lost"))
        from records import Records
        with patch.dict(os.environ, self.env, clear=True):
            store = Records()
        end = max(r["time"] for r in self.user("consultations", cwd=self.cwd)) + 90 * 86400
        self.assertEqual(len(store.list(self.cwd, end - 60)), 2)
        self.assertEqual([r["name"] for r in store.list(self.cwd, end)], ["lost"])
        self.assertTrue((self.work / "session-ok").exists())
        self.assertTrue((self.work / "ok").exists())
