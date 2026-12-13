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
        self.other("history", cwd=self.cwd, id=rows[0]["id"])
        before = self.other("activity", **args)
        self.assertEqual(before["conclusion"], "pending")
        self.assertCountEqual([(i["round"], i["text"]) for i in before["items"]],
                              [(n, t) for n, p in [(1, "task-"), (2, "peer-")]
                               for x in "ab" for t in (p+x, x)])
        self.assertIn("error", self.main("conclude", cwd=str(self.root), id=key, text="bad"))
        self.assertIn("error", self.main("delegate", cwd=str(self.root), subject="topic",
                                         discussion=key, jobs=[job("b")]))
        self.assertEqual(self.main("conclude", **args, text="final"), {"status": "recorded"})
        self.assertIn("error", self.batch([job("b")], discussion=key))
        self.assertIn("error", self.main("conclude", **args, text="again"))
        self.assertEqual(self.other("activity", **args)["items"][-1]["text"], "final")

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
        while True:
            parts.extend(i["text"] for i in page["items"])
            if page["next_cursor"] is None:
                break
            page = self.other("activity", cwd=self.cwd, id=key, cursor=page["next_cursor"])
        self.assertEqual("".join(parts), text + "a")

    def test_unavailable_archive_does_not_repeat_or_lose_delivery(self):
        self.store.parent.mkdir(exist_ok=True, parents=True)
        self.store.rmdir()
        self.store.touch()
        self.main("register", **registration("count", PEER, "count", "count"))
        row, = self.batch([job("count")], discussion="new")
        self.assertEqual(row["answer"], "count")
        self.assertEqual((self.work / "deliveries").read_text(), "1")
        self.assertEqual(row["activity"], "unavailable")
        self.assertNotIn("activity_id", row)
        self.assertNotIn("round", row)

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
        for state in ("receiving", "interrupted"):
            page = self.other("activity", cwd=self.cwd, id=key)
            self.assertNotIn("partial-private", json.dumps(page))
            self.assertIn(state, [i["status"] for i in page["items"]])
            self.assertIn("fast", [i.get("text") for i in page["items"]])
            if state == "receiving":
                self.main.process.kill()
                self.main.process.wait()
