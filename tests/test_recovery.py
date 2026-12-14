import json
import fcntl
import os

from .support import PEER, Sandbox, job, registration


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

    def test_truncated_record_does_not_block_another_job(self):
        self.add("a")
        directory = self.root / ".local/share/agentic-connector"
        directory.mkdir(parents=True, exist_ok=True)
        damaged = directory / ("a" * 32 + ".json")
        damaged.write_bytes(b'{"id":')
        self.assertEqual(self.submit(job("a"))[0]["answer"], "a")
        self.assertEqual(damaged.read_bytes(), b'{"id":')

    def test_unreadable_record_is_skipped_but_cannot_be_resumed(self):
        self.add("a")
        key = self.submit(job("a"))[0]["id"]
        path = self.root / ".local/share/agentic-connector" / f"{key}.json"
        before = path.read_bytes()
        path.chmod(0)
        try:
            self.assertEqual(self.user("consultations", cwd=self.cwd), [])
            self.assertEqual(self.resume(key)["status"], "storage_error")
            self.assertEqual(self.submit(job("a"))[0]["answer"], "a")
        finally:
            path.chmod(0o600)
        self.assertEqual(path.read_bytes(), before)

    def test_absent_and_deleted_ids_do_not_accumulate_files(self):
        self.add("a")
        directory = self.root / ".local/share/agentic-connector"
        for i in range(3):
            self.assertEqual(self.resume(f"{i:032x}")["status"], "not_found")
            row, = self.submit(job("a"))
            key = row["id"]
            with (directory / f"{key}.json.lock").open("a") as legacy:
                fcntl.flock(legacy, fcntl.LOCK_EX)
                self.assertEqual(self.run_cli("delete", key), "busy")
                self.assertEqual(self.resume(key)["status"], "busy")
            self.assertEqual(self.run_cli("delete", key), "deleted")
            if i == 0:
                baseline = len(list(directory.iterdir()))
            self.assertEqual(len(list(directory.iterdir())), baseline)

    def test_quota_only_update_keeps_session(self):
        item = self.add("a")
        key = self.submit(job("a"))[0]["id"]
        item["profiles"]["read"]["quota"] = "codex"
        self.assertEqual(self.user("register", update=True, **item), "updated")
        self.assertEqual(self.resume(key)["answer"], "a")

    def test_unrecognized_stop_blocks_resume_and_expiry(self):
        self.add("a", "unrecognized")
        row, = self.submit(job("a"))
        self.assertEqual(row["status"], "unknown")
        aged = self.age(row["id"], 100)
        retry = self.resume(row["id"])
        self.assertEqual(retry["status"], "unknown")
        self.assertEqual(retry["progress"], aged["progress"])
        self.assertEqual((self.work / "session-a").read_text(), "task-a")

    def test_legacy_unconfirmed_stops_survive_expiry_without_rewriting(self):
        self.add("a")
        key = self.submit(job("a"))[0]["id"]
        row = self.age(key, 120)
        row.update(status="incomplete", reason="unknown")
        path = self.root / ".local/share/agentic-connector" / f"{key}.json"
        before = json.dumps(row).encode()
        path.write_bytes(before)
        retry = self.resume(key)
        self.assertEqual(retry["status"], "unknown")
        self.assertEqual(retry["progress"], row["progress"])
        self.assertEqual(path.read_bytes(), before)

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

    def test_permission_during_load_survives_prompt(self):
        self.add("a", "ask-load", "empty")
        key = self.submit(job("a"))[0]["id"]
        row = self.resume(key)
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

    def test_nonobject_load_cannot_restore_history_or_deliver_prompt(self):
        for name, value in [("null", "null"), ("scalar", "42")]:
            self.add(name, "invalid-load", value)
            key = self.submit(job(name))[0]["id"]
            self.assertEqual(self.user("history", cwd=self.cwd, id=key)["status"], "load_failed")
            self.assertEqual(self.resume(key)["status"], "load_failed")
            self.assertEqual((self.work / ("session-" + name)).read_text(), "task-" + name)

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

    def test_empty_model_option_id_uses_legacy_switch_on_resume(self):
        report = {"configOptions": [{"id": "", "category": "model", "currentValue": "m"}]}
        item = self.add("agent", "invalid-load", json.dumps(report))
        key = self.submit(job("agent"))[0]["id"]
        item["model"] = "next"
        self.user("register", update=True, **item)
        self.assertEqual(self.resume(key, model="next")["status"], "answered")
        self.assertEqual((self.work / "model").read_text(), "next")

    def test_crash_preserves_only_metadata_outside_activity_and_never_resends(self):
        self.add("fast", "signal")
        self.add("slow", "hold")
        self.add("pending", "initializing")
        for gate in ("done", "ready", "initializing"):
            os.mkfifo(self.work / gate)
        main = self.connect()
        main.start("delegate", cwd=self.cwd, jobs=[job("fast"), job("slow"), job("pending")],
                   subject="mixed")
        for gate in ("done", "ready", "initializing"):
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
            if path.is_file() and "activity" not in path.relative_to(self.root).parts:
                for text in (b"partial-private", b"task-slow", b"task-fast"):
                    self.assertNotIn(text, path.read_bytes())
        self.assertEqual(self.resume(slow, continue_unknown=True)["answer"], "slow")
        self.assertEqual(self.run_cli("delete", slow), "deleted")
        self.assertNotIn("slow", rows())
        self.assertEqual((self.work / "session-slow").read_text(), "follow")
        self.assertEqual((self.work / "slow").read_text(), "follow")

    def test_history_interruption_never_cancels_unknown_work(self):
        self.add("a", "drop", "stall-load")
        row, = self.submit(job("a"))
        self.assertEqual(row["status"], "unknown")
        os.mkfifo(self.work / "loading")
        main = self.connect()
        main.start("history", cwd=self.cwd, id=row["id"])
        (self.work / "loading").read_text()
        main.process.stdin.close()
        main.process.wait(5)
        self.assertFalse((self.work / "cancel-a").exists())
        self.assertEqual(self.user("consultations", cwd=self.cwd)[0]["status"], "unknown")

    def age(self, key, days, *, attempt=False):
        path = self.root / ".local/share/agentic-connector" / f"{key}.json"
        saved = json.loads(path.read_bytes())
        work = saved["attempt"] if attempt else saved
        work["time"] -= days * 86400
        if "progress" in work:
            work["progress"]["time"] -= days * 86400
        path.write_text(json.dumps(saved))
        return saved

    def aged_consultation(self, *flags):
        self.add("a", *flags)
        original, = self.submit(job("a"))
        return self.age(original["id"], 89)

    def pause_resume(self, key):
        os.mkfifo(self.work / "loading")
        main = self.connect()
        main.start("delegate", cwd=self.cwd, jobs=[dict(id=key, prompt="follow")], subject="retry")
        (self.work / "loading").read_text()
        return main.process

    def test_interrupted_resume_attempt(self):
        original = self.aged_consultation("ask-load", "pause-load")
        key = original["id"]
        process = self.pause_resume(key)
        active, = self.user("consultations", cwd=self.cwd)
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
        self.user("register", update=True, **registration("a", PEER, "a"))
        (self.work / "session-a").unlink()
        self.assertEqual(self.resume(key, profile="read", continue_unknown=True)["status"], "load_failed")
        retry = self.resume(key, profile="read")
        self.assertEqual(retry["status"], "unknown")
        self.assertEqual(retry["progress"], recovered["attempt"]["progress"])
        aged = self.age(key, 200, attempt=True)
        self.assertEqual(self.user("consultations", cwd=self.cwd), [aged])

    def test_disconnected_resume_attempt_before_progress(self):
        original = self.aged_consultation("pause-load")
        process = self.pause_resume(original["id"])
        active, = self.user("consultations", cwd=self.cwd)
        process.stdin.close()
        process.wait(5)
        saved, = self.user("consultations", cwd=self.cwd)
        self.assertFalse(saved["attempt"]["stopped"])
        self.assertEqual(saved["attempt"]["status"], "unknown")
        aged = self.age(original["id"], 200, attempt=True)
        self.assertEqual(self.user("consultations", cwd=self.cwd), [aged])
        self.assertEqual(active["attempt"]["status"], "starting")

    def test_history_reports_unresolved_attempt(self):
        self.add("a")
        key = self.submit(job("a"))[0]["id"]
        path = self.root / ".local/share/agentic-connector" / f"{key}.json"
        row = json.loads(path.read_bytes())
        row["attempt"] = dict(row, status="unknown")
        path.write_text(json.dumps(row))
        history = self.user("history", cwd=self.cwd, id=key)
        self.assertEqual(history["work_status"], "unknown")
        self.assertEqual(history["messages"][0]["text"], "task-a")

    def test_failed_resume_attempt_extends_retention(self):
        original = self.aged_consultation()
        (self.work / "session-a").unlink()
        failed = self.resume(original["id"])
        self.assertEqual(failed["status"], "load_failed")
        self.age(original["id"], 91)
        aged = self.age(original["id"], 89, attempt=True)
        self.assertEqual(self.user("consultations", cwd=self.cwd), [aged])
        self.age(original["id"], 2, attempt=True)
        self.assertEqual(self.user("consultations", cwd=self.cwd), [])

    def test_only_confirmed_records_expire(self):
        self.add("ok")
        self.add("lost", "drop")
        rows = self.submit(job("ok"), job("lost"))
        for row in rows:
            self.age(row["id"], 89)
        self.assertEqual(len(self.user("consultations", cwd=self.cwd)), 2)
        for row in rows:
            self.age(row["id"], 2)
        self.assertEqual([r["name"] for r in self.user("consultations", cwd=self.cwd)], ["lost"])
        self.assertTrue((self.work / "session-ok").exists())
        self.assertTrue((self.work / "ok").exists())
