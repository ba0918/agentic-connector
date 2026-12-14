import json
import os

from .support import ActivitySandbox, PEER, job, registration


class ArchiveStorage(ActivitySandbox):
    def test_incomplete_archive_does_not_hide_other_records(self):
        result, = self.batch([job("a")])
        key = result["activity_id"]
        orphan = self.store / ("a" * 32)
        orphan.mkdir()
        (orphan / "owner").touch()
        self.assertIn(key, self.run_cli("list"))
        self.assertEqual(self.other("activities", cwd=self.cwd)["items"][0]["id"], key)
        self.assertEqual(json.loads(self.run_cli("prune", "--cwd", self.cwd))["matched"], 1)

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
