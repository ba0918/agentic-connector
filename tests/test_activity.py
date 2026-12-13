import json
import os
import signal

from .test_config import Sandbox, registration
from .test_delegate import PEER, job


class Activity(Sandbox):
    def setUp(self):
        super().setUp()
        self.main = self.connect()
        self.other = self.connect(self.root)
        self.cwd = str(self.work)
        self.store = self.root / ".local/share/agentic-connector/activity"
        for name in ("a", "b"):
            self.main("register", **registration(name, PEER, name))

    def batch(self, jobs, **kw):
        return self.main("delegate", cwd=self.cwd, subject="topic", jobs=jobs, **kw)

    def pages(self, tool, page, **args):
        seen = set()
        while True:
            yield page["items"]
            cursor = page["next_cursor"]
            if cursor is None:
                return
            self.assertNotIn(cursor, seen, "MCP pagination repeated a cursor")
            seen.add(cursor)
            page = self.other(tool, **args, cursor=cursor)

    def test_paged_conclusion_preserves_unicode_and_first_appearance_order(self):
        rows = self.batch([job("b"), job("a")], discussion="new")
        key = rows[0]["activity_id"]
        self.batch([dict(id=rows[0]["id"], prompt="again")], discussion=key)
        summary, = self.other("activities", cwd=self.cwd)["items"]
        self.assertEqual(summary["participants"], ["b", "a"])
        args = dict(cwd=self.cwd, id=key)
        text = '🐈"猫\n' * 12000
        self.main("conclude", **args, text=text)
        page = self.other("activity", **args)
        self.assertTrue(page["next_cursor"])
        parts = []
        for items in self.pages("activity", page, **args):
            parts.extend(i["text"] for i in items if i["kind"] == "conclusion")
        self.assertEqual("".join(parts), text)

    def test_progress_failure_and_cancellation_keep_scoped_fragments_terminal_only(self):
        self.env["XDG_DATA_HOME"] = self.cwd
        client = self.connect()
        client("register", **registration("late", PEER, "late", "progress-fault"))
        row, = client("delegate", cwd=self.cwd, subject="progress", jobs=[job("late")])
        self.assertEqual(row["status"], "cancelled")
        self.assertNotIn("answer", row)
        key = row["activity_id"]
        self.assertIn("before-cancel-during-cancel", self.run_cli("show", key))
        self.assertNotIn("text", client("activity", cwd=self.cwd, id=key)["items"][-1])

    def test_temporarily_permissive_store_stays_in_user_wide_usage(self):
        text = "x" * 100000
        first, = self.batch([dict(job("a"), prompt=text)])
        self.store.chmod(0o755)
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        client = self.connect()
        args = dict(cwd=self.cwd, subject="other", jobs=[job("b")])
        self.assertEqual(client("delegate", **args)[0]["answer"], "b")
        saved = self.other("activity", cwd=self.cwd, id=first["activity_id"])
        self.assertTrue(saved["items"][0]["text"])
        self.assertEqual(self.store.stat().st_mode & 0o077, 0)
        self.assertIn("activity_id", client("delegate", **args)[0])
        self.assertGreaterEqual(json.loads(self.run_cli("storage"))["used"], len(text))

    def test_offline_and_replaced_store_reserve_bytes_until_restoration_and_prune(self):
        text = "x" * 200000
        first, = self.batch([dict(job("a"), prompt=text)])
        offline = self.root / "offline"
        self.store.rename(offline)
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        client = self.connect()
        args = dict(cwd=self.cwd, subject="other", jobs=[job("b")])
        self.assertIn("activity_id", client("delegate", **args)[0])
        self.assertGreaterEqual(json.loads(self.run_cli("storage"))["used"], len(text))
        self.store.mkdir(mode=0o755)
        self.store.chmod(0o755)
        self.assertIn("activity_id", client("delegate", **args)[0])
        self.assertGreaterEqual(json.loads(self.run_cli("storage"))["used"], len(text))
        self.assertEqual(self.store.stat().st_mode & 0o777, 0o755)
        self.store.rmdir()
        offline.rename(self.store)
        used = json.loads(self.run_cli("storage"))["used"]
        self.assertTrue(len(text) <= used < 2 * len(text))
        del self.env["XDG_DATA_HOME"]
        self.run_cli("prune", "--id", first["activity_id"], "--apply")
        self.store.rename(offline)
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        self.assertLess(json.loads(self.run_cli("storage"))["used"], len(text))

    def test_redirect_during_delivery_cannot_move_recovery_into_quota_directory(self):
        self.env["XDG_DATA_HOME"] = self.cwd
        client = self.connect()
        client("register", **registration("move", PEER, "move", "storage-outage", "redirect", "ignore"))
        row, = client("delegate", cwd=self.cwd, subject="move", jobs=[job("move")])
        self.assertEqual(row["status"], "unknown")
        self.assertEqual(row["reason"], "storage_error")
        saved, = client("consultations", cwd=self.cwd)
        self.assertEqual(saved["id"], row["id"])
        self.assertEqual(saved["status"], "unknown")
        self.assertEqual(json.loads(self.run_cli("storage"))["count"], 1)

    def test_hidden_quota_link_protects_actual_ancestors_and_allows_independent_recovery(self):
        state = self.root / "account/.local/state"
        external = self.root / "external/agentic-connector"
        external.parent.mkdir()
        (state / "agentic-connector").rename(external)
        (state / "agentic-connector").symlink_to(external)
        hub = external / "activity-quota"
        alias = self.root / "alias"
        alias.symlink_to(hub)
        first, = self.batch([job("a")])
        self.assertIn("activity_id", first)
        self.addCleanup(state.chmod, 0o700)
        state.chmod(0)

        existing = hub / "existing/agentic-connector"
        existing.mkdir(parents=True)
        for data in (alias, hub / "nested", existing.parent, existing / "missing"):
            with self.subTest(data=data):
                before = list(hub.rglob("*"))
                self.env["XDG_DATA_HOME"] = str(data)
                client = self.connect()
                client.start("delegate", cwd=self.cwd, subject="overlap", jobs=[job("b")])
                self.assertIn("error", json.loads(client.process.stdout.readline()))
                self.assertCountEqual(list(hub.rglob("*")), before)

        self.env["XDG_DATA_HOME"] = str(self.root / "independent")
        client = self.connect()
        row, = client("delegate", cwd=self.cwd, subject="new", jobs=[job("b")])
        self.assertEqual(row["answer"], "b")
        self.assertEqual(row["activity"], "unavailable")
        saved, = self.connect()("consultations", cwd=self.cwd)
        self.assertEqual(saved["id"], row["id"])
        existing.rmdir()
        existing.parent.rmdir()
        state.chmod(0o700)
        del self.env["XDG_DATA_HOME"]
        self.assertEqual(json.loads(self.run_cli("storage"))["count"], 1)
        self.assertIn("activity_id", self.batch([job("a")])[0])

    def test_inaccessible_quota_directory_preserves_independent_recovery(self):
        data = self.root / "independent"
        data.mkdir()
        self.env["XDG_DATA_HOME"] = str(data)
        first, = self.connect()("delegate", cwd=self.cwd, subject="first", jobs=[job("a")])
        state = self.root / "account/.local/state"
        self.addCleanup(state.chmod, 0o700)
        state.chmod(0)

        client = self.connect()
        new, = client("delegate", cwd=self.cwd, subject="new", jobs=[job("b")])
        self.assertEqual(new["answer"], "b")
        self.assertEqual(new["activity"], "unavailable")
        saved = client("consultations", cwd=self.cwd)
        self.assertCountEqual([row["id"] for row in saved], [first["id"], new["id"]])
        resumed, = client("delegate", cwd=self.cwd, subject="resume",
                          jobs=[dict(id=first["id"], prompt="again")])
        self.assertEqual(resumed["status"], "answered")
        self.assertEqual(resumed["session"], first["session"])
        self.assertEqual(resumed["activity"], "unavailable")
        self.assertEqual(self.run_cli("delete", new["id"]), "deleted")

    def test_unrelated_quota_suffix_allows_recovery_and_archive(self):
        first, = self.batch([job("a")])
        data = self.root / "other/agentic-connector/activity-quota"
        (data / "agentic-connector").mkdir(parents=True)
        record = self.store.parent / (first["id"] + ".json")
        record.rename(data / "agentic-connector" / record.name)
        self.env["XDG_DATA_HOME"] = str(data)
        client = self.connect()
        saved, = client("consultations", cwd=self.cwd)
        self.assertEqual(saved["id"], first["id"])
        row, = client("delegate", cwd=self.cwd, subject="resume",
                      jobs=[dict(id=first["id"], prompt="again")])
        self.assertEqual(row["status"], "answered")
        self.assertEqual(row["session"], first["session"])
        self.assertIn("activity_id", row)
        self.assertEqual(self.run_cli("delete", first["id"]), "deleted")

    def test_alias_into_quota_directory_cannot_break_other_stores(self):
        self.batch([job("a")])
        before = json.loads(self.run_cli("storage"))
        alias = self.root / "alias"
        alias.symlink_to(self.root / "account/.local/state/agentic-connector/activity-quota")
        self.env["XDG_DATA_HOME"] = str(alias / "nested")
        client = self.connect()
        self.assertFalse((alias / "nested").exists())
        client.start("delegate", cwd=self.cwd, subject="other", jobs=[job("b")])
        self.assertIn("error", json.loads(client.process.stdout.readline()))
        self.assertFalse((alias / "nested").exists())
        del self.env["XDG_DATA_HOME"]
        self.assertEqual(json.loads(self.run_cli("storage")), before)
        self.assertIn("activity_id", self.batch([job("a")])[0])

    def test_alias_cannot_replace_an_offline_store_reservation(self):
        first, = self.batch([dict(job("a"), prompt="x" * 200000)])
        used = json.loads(self.run_cli("storage"))["used"]
        alias = self.root / "alias"
        alias.symlink_to(self.store.parent.parent)
        offline = self.root / "offline"
        self.store.rename(offline)
        self.env["XDG_DATA_HOME"] = str(alias)
        client = self.connect()
        self.assertFalse(self.store.exists())
        row, = client("delegate", cwd=self.cwd, subject="offline", jobs=[job("b")])
        self.assertEqual(row["answer"], "b")
        self.assertFalse(self.store.exists())
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        self.assertEqual(json.loads(self.run_cli("storage"))["used"], used)
        self.store.mkdir()
        self.store.chmod(0o755)
        client("delegate", cwd=self.cwd, subject="replacement", jobs=[job("b")])
        self.assertEqual(self.store.stat().st_mode & 0o777, 0o755)
        self.store.rmdir()
        self.assertEqual(json.loads(self.run_cli("storage"))["used"], used)
        offline.rename(self.store)
        self.env["XDG_DATA_HOME"] = str(alias)
        self.assertEqual(json.loads(self.run_cli("storage"))["used"], used)
        self.assertEqual(client("activities", cwd=self.cwd)["items"][0]["id"], first["activity_id"])

    def test_moving_account_default_preserves_quota_for_other_stores(self):
        self.env.update(HOME=str(self.root / "account"), XDG_CONFIG_HOME=str(self.root / ".config"))
        default = self.root / "account/.local/share/agentic-connector/activity"
        offline = self.root / "offline"
        text = "x" * 200000
        self.connect()("delegate", cwd=self.cwd, subject="default", jobs=[dict(job("a"), prompt=text)])
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        client = self.connect()
        args = dict(cwd=self.cwd, subject="other", jobs=[job("b")])
        client("delegate", **args)
        used = json.loads(self.run_cli("storage"))["used"]
        self.assertGreaterEqual(used, len(text))
        default.rename(offline)
        self.assertEqual(json.loads(self.run_cli("storage"))["used"], used)
        self.assertFalse(default.exists())
        self.assertIn("activity_id", client("delegate", **args)[0])
        reserved = json.loads(self.run_cli("storage"))["used"]
        offline.rename(default)
        self.assertEqual(json.loads(self.run_cli("storage"))["used"], reserved)

    def test_replaced_store_is_not_pruned_from_another_connection(self):
        self.batch([job("a")])
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        self.connect()("delegate", cwd=self.cwd, subject="other", jobs=[job("b")])
        other = self.root / "other/agentic-connector/activity"
        self.store.rename(self.root / "retired")
        other.rename(self.store)
        for path in self.store.rglob("*"):
            os.utime(path, (1, 1))
        before = list(self.store.rglob("*"))
        self.env["XDG_DATA_HOME"] = str(self.root / "third")
        self.run_cli("storage")
        self.assertCountEqual(list(self.store.rglob("*")), before)

    def test_unreadable_replacement_does_not_disable_another_store(self):
        self.batch([job("a")])
        self.store.rename(self.root / "retired")
        self.store.mkdir(mode=0)
        self.addCleanup(self.store.chmod, 0o700)
        self.env["XDG_DATA_HOME"] = str(self.root / "other")
        client = self.connect()
        row, = client("delegate", cwd=self.cwd, subject="other", jobs=[job("b")])
        self.assertIn("activity_id", row)
        self.assertEqual(self.store.stat().st_mode & 0o777, 0)
        self.assertEqual(client("activities", cwd=self.cwd)["items"][0]["id"], row["activity_id"])

    def test_rounds_and_conclusion_are_explicit(self):
        ordinary, = self.batch([job("a")])
        rows = self.batch([job("a"), job("b")], discussion="new")
        key = rows[0]["activity_id"]
        self.assertNotEqual(ordinary["activity_id"], key)
        self.assertNotIn("round", ordinary)
        self.assertEqual([(r["activity_id"], r["round"]) for r in rows], [(key, 1)] * 2)
        follow = [dict(id=r["id"], prompt="peer-" + r["name"]) for r in rows]
        self.assertEqual([r["round"] for r in self.batch(follow, discussion=key)], [2, 2])
        args = dict(cwd=self.cwd, id=key)
        listing = self.run_cli("list")
        self.assertIn(key, listing)
        self.assertNotIn("peer-a", listing)
        self.assertNotIn("final", self.run_cli("show", key))
        self.other("history", cwd=self.cwd, id=rows[0]["id"])
        before = self.other("activity", **args)
        self.assertCountEqual([(i["round"], i["text"]) for i in before["items"]],
                              [(n, t) for n, p in [(1, "task-"), (2, "peer-")]
                               for x in "ab" for t in (p+x, x)])
        self.assertIn("error", self.main("conclude", cwd=str(self.root), id=key, text="bad"))
        self.assertIn("error", self.main("delegate", cwd=str(self.root), subject="topic",
                                         discussion=key, jobs=[job("b")]))
        self.assertEqual(self.main("conclude", **args, text="final"), {"status": "recorded"})
        self.assertIn("error", self.batch([job("b")], discussion=key))
        self.assertIn("error", self.main("conclude", **args, text="again"))
        after = self.other("activity", **args)
        self.assertNotEqual(before["conclusion"], after["conclusion"])
        self.assertEqual(after["items"][-1]["text"], "final")
        shown = self.run_cli("show", key)
        self.assertLess(shown.index("task-a"), shown.index("peer-a"))
        self.assertLess(shown.index("peer-b"), shown.index("final"))

    def test_location_survives_removal_and_text_pages_join_exactly(self):
        text = "猫🐈" * 25000
        row, = self.batch([dict(job("a"), prompt=text)])
        key = row["activity_id"]
        self.main("delegate", cwd=str(self.root), subject="topic", jobs=[job("b")])
        self.assertIn("error", self.other("activity", cwd=str(self.root), id=key))
        self.work.rename(self.root / "old")
        self.assertCountEqual(self.other("activities")["locations"], [self.cwd, str(self.root)])
        self.work.mkdir()
        self.assertEqual(self.other("activities", cwd=self.cwd)["items"][0]["id"], key)
        page = self.other("activity", cwd=self.cwd, id=key)
        self.assertTrue(page["next_cursor"])
        parts = []
        for items in self.pages("activity", page, cwd=self.cwd, id=key):
            parts.extend(i["text"] for i in items)
        self.assertEqual("".join(parts), text + "a")

    def test_concluding_a_discussion_does_not_move_it_past_a_list_cursor(self):
        keys = set()
        for name in ("a", "b", "a"):
            row, = self.main("delegate", cwd=self.cwd, subject=name * 40000,
                             jobs=[job(name)], discussion="new")
            keys.add(row["activity_id"])
        page = self.other("activities", cwd=self.cwd)
        self.assertIsNotNone(page["next_cursor"])
        pages = self.pages("activities", page, cwd=self.cwd)
        seen = [r["id"] for r in next(pages)]
        for key in keys.difference(seen):
            self.main("conclude", cwd=self.cwd, id=key, text="done")
        for items in pages:
            seen.extend(r["id"] for r in items)
        self.assertCountEqual(seen, keys)

    def test_message_cursor_stays_with_long_prompt_when_other_peer_starts(self):
        signal.alarm(10)
        self.addCleanup(signal.alarm, 0)
        for gate in ("prepared", "deliver"):
            os.mkfifo(self.work / gate)
        self.main("register", **registration("slow", PEER, "slow", "before-prompt"))
        text = "長い依頼" * 8000
        self.main.start("delegate", cwd=self.cwd, subject="topic",
                        jobs=[job("slow"), dict(job("b"), prompt=text)])
        (self.work / "prepared").read_text()
        key = self.other("activities", cwd=self.cwd)["items"][0]["id"]
        args = dict(cwd=self.cwd, id=key)
        while True:
            page = self.other("activity", **args)
            if page["next_cursor"]:
                break
        (self.work / "deliver").write_text("go")
        self.main.process.stdout.readline()
        parts = []
        for items in self.pages("activity", page, **args):
            parts.extend(i["text"] for i in items if i["to"] == "b" and "text" in i)
        self.assertEqual("".join(parts), text)

    def test_unavailable_archive_does_not_repeat_or_lose_delivery(self):
        self.store.parent.mkdir(exist_ok=True, parents=True)
        self.store.rmdir()
        self.store.touch()
        self.main("register", **registration("count", PEER, "count", "count"))
        row, = self.batch([job("count")], discussion="new")
        self.assertEqual(row["answer"], "count")
        self.assertEqual((self.work / "deliveries").read_text(), "1")
        self.assertTrue(row["activity"])
        self.assertNotIn("activity_id", row)
        self.assertNotIn("round", row)

    def finish_with_archive_offline(self, gate):
        backup = self.root / "unmounted"
        self.store.rename(backup)
        self.store.touch()
        try:
            (self.work / gate).write_text("go")
            result = json.loads(self.main.process.stdout.readline())["result"]
            row, = json.loads(result["content"][0]["text"])
            return row
        finally:
            self.store.unlink()
            backup.rename(self.store)

    def test_failed_archive_after_delivery_marks_both_messages_uncertain(self):
        signal.alarm(10)
        self.addCleanup(signal.alarm, 0)
        for gate in ("prepared", "deliver"):
            os.mkfifo(self.work / gate)
        self.main("register", **registration("count", PEER, "count", "count", "before-prompt"))
        self.main.start("delegate", cwd=self.cwd, subject="topic", jobs=[job("count")])
        (self.work / "prepared").read_text()
        row = self.finish_with_archive_offline("deliver")
        self.assertEqual(row["answer"], "count")
        self.assertEqual((self.work / "deliveries").read_text(), "1")
        page = self.other("activity", cwd=self.cwd, id=row["activity_id"])
        self.assertEqual(len(page["items"]), 2)
        for item in page["items"]:
            self.assertTrue(item["status"])
            self.assertNotIn("text", item)
        unsent, = self.batch([job("unregistered")])
        skipped = self.other("activity", cwd=self.cwd, id=unsent["activity_id"])
        self.assertEqual(len(skipped["items"]), 1)
        self.assertNotEqual(page["items"][0]["status"], skipped["items"][0]["status"])

    def test_archive_gap_after_prefix_is_distinct_from_peer_interruption(self):
        signal.alarm(10)
        self.addCleanup(signal.alarm, 0)
        self.main("register", **registration("short", PEER, "short", "max_tokens"))
        short, = self.batch([job("short")])
        interrupted = self.other("activity", cwd=self.cwd, id=short["activity_id"])["items"][-1]
        os.mkfifo(self.work / "finish")
        self.main("register", **registration("tail", PEER, "tail", "pause-answer"))
        self.main.start("delegate", cwd=self.cwd, subject="stream", jobs=[job("tail")])
        while True:
            rows = self.other("activities", cwd=self.cwd)["items"]
            key = next((r["id"] for r in rows if r["subject"] == "stream"), None)
            if key and "prefix-" in self.run_cli("show", key):
                break
        row = self.finish_with_archive_offline("finish")
        self.assertEqual(row["answer"], "prefix-tail")
        answer = self.other("activity", cwd=self.cwd, id=key)["items"][-1]
        self.assertNotIn("text", answer)
        self.assertNotEqual(answer["status"], interrupted["status"])
        shown = self.run_cli("show", key)
        self.assertIn("prefix-", shown)
        self.assertIn(answer["status"], shown)

    def test_live_and_crashed_fragments_are_terminal_only(self):
        signal.alarm(10)
        self.addCleanup(signal.alarm, 0)
        for name, flag in [("fast", "signal"), ("slow", "hold")]:
            self.main("register", **registration(name, PEER, name, flag))
        for gate in ("ready", "done"):
            os.mkfifo(self.work / gate)
        self.main.start("delegate", cwd=self.cwd, jobs=[job("fast"), job("slow")], subject="topic")
        for gate in ("ready", "done"):
            (self.work / gate).read_text()
        key = self.other("activities", cwd=self.cwd)["items"][0]["id"]
        # Peer FIFOs confirm only ACP delivery. Wait for both archive views
        # before killing the server; the alarm above guards the entire exchange.
        while True:
            saved = self.other("activity", cwd=self.cwd, id=key)["items"]
            if (any(i.get("text") == "fast" for i in saved)
                    and "partial-private" in self.run_cli("show", key)):
                break
        states = []
        for running in (True, False):
            preview = json.loads(self.run_cli("prune", "--id", key))
            self.assertEqual(preview["running"], int(running))
            page = self.other("activity", cwd=self.cwd, id=key)
            self.assertNotIn("partial-private", json.dumps(page))
            states.append([i["status"] for i in page["items"] if "text" not in i])
            self.assertIn("fast", [i.get("text") for i in page["items"]])
            self.assertIn("partial-private", self.run_cli("show", key))
            if running:
                self.main.process.kill()
                self.main.process.wait()
        self.assertNotEqual(*states)
        slow = next(r for r in self.other("consultations", cwd=self.cwd) if r["name"] == "slow")
        self.assertEqual(json.loads(self.run_cli("prune", "--id", key, "--apply"))["deleted"], 1)
        self.assertIn(slow, self.other("consultations", cwd=self.cwd))
        self.assertEqual(slow["status"], "unknown")

    def test_archive_permissions_retention_and_independent_prune(self):
        first, = self.batch([job("a")], discussion="new")
        second, = self.batch([job("b")])
        self.assertEqual(self.run_cli("delete", second["id"]), "deleted")
        self.assertEqual(len(self.other("activities", cwd=self.cwd)["items"]), 2)
        for path in [self.store, *self.store.rglob("*")]:
            self.assertEqual(path.stat().st_mode & 0o077, 0)
        usage = json.loads(self.run_cli("storage"))
        self.assertEqual(usage["count"], 2)
        self.assertEqual((usage["limit"], usage["temporary_limit"], usage["days"]),
                         (256 << 20, 64 << 20, 30))
        self.assertGreater(usage["used"], 0)
        self.assertEqual(usage["temporary"], 0)
        preview = json.loads(self.run_cli("prune", "--cwd", self.cwd))
        self.assertEqual((preview["matched"], preview["deleted"]), (2, 0))
        self.assertEqual(json.loads(self.run_cli("prune", "--id", second["activity_id"], "--apply"))["deleted"], 1)
        for path in self.store.rglob("*"):
            os.utime(path, (1, 1))
        self.assertFalse(self.other("activities", cwd=self.cwd)["items"])
        self.batch([job("b")])
        self.assertEqual(json.loads(self.run_cli("prune", "--cwd", self.cwd, "--apply"))["deleted"], 1)
        self.assertFalse(self.other("activities")["locations"])
        self.assertEqual(self.batch([dict(id=first["id"], prompt="next")])[0]["answer"], "a")
