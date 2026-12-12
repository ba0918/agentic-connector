import asyncio
import os
import signal
import unittest
from unittest.mock import patch

from test_config import Sandbox, registration
from test_delegate import job, PEER


class Limits(unittest.TestCase):
    def test_title_update_is_not_a_tool_transition(self):
        from progress import Progress
        state = Progress(0, 5, 20)
        state.update(1, dict(sessionUpdate="tool_call", toolCallId="1", status="in_progress"))
        state.update(5, dict(sessionUpdate="tool_call_update", toolCallId="1", title="new"))
        self.assertEqual(state.limit(), (6, "idle"))

    def test_repeats_do_not_extend_idle_or_total(self):
        from progress import Progress
        state = Progress(10, 5, 12)
        self.assertEqual(state.limit(), (15, "idle"))
        for at, update in [
            (11, dict(sessionUpdate="tool_call", toolCallId="1", status="pending")),
            (13, dict(sessionUpdate="tool_call_update", toolCallId="1", status="completed")),
            (15, dict(sessionUpdate="plan", entries=[dict(content="private", status="pending")])),
        ]:
            self.assertTrue(state.update(at, update))
            self.assertFalse(state.update(at + 1, update))
            self.assertEqual(state.limit(), (at + 5, "idle"))
        self.assertFalse(state.update(17, dict(sessionUpdate="heartbeat")))
        self.assertTrue(state.permission(18, "request"))
        self.assertFalse(state.permission(19, "request"))
        self.assertEqual(state.limit(), (22, "total"))
        self.assertFalse(state.update(22, dict(sessionUpdate="agent_message_chunk",
                                               content=dict(text="late"))))


class Interrupt(Sandbox):
    def test_late_end_confirms_stop_but_not_success(self):
        from acp import Agent
        from delegate import run

        class TimedAgent(Agent):
            async def receive(self):
                result = await super().receive()
                if "stopReason" in result:
                    now[0] = 112
                return result

        async def submit(idle, total):
            asyncio.get_running_loop().time = lambda: now[0]
            item = registration("a", PEER, "a", "empty")
            profile = item["profiles"]["read"]
            profile.update(idle=idle, total=total)
            return await run(TimedAgent(profile), item, job("a"), dict(cwd=str(self.work)),
                             {}, False, lambda row: saved.append(row.copy()))

        for reason, idle, total in [("idle", 11, 20), ("total", 20, 11)]:
            with self.subTest(reason=reason):
                now, saved = [100], []
                row = asyncio.run(submit(idle, total))
                for result in (row, saved[-1]):
                    self.assertEqual(result["status"], "cancelled")
                    self.assertEqual(result["reason"], reason)
                    self.assertTrue(result["stopped"])

    def test_deadline_during_session_save_prevents_delivery(self):
        from delegate import worker
        from records import Records

        class Store(Records):
            def write(self, record):
                super().write(record)
                if record.get("session"):
                    now[0] = 110

        async def submit(name, idle, total):
            asyncio.get_running_loop().time = lambda: now[0]
            item = registration(name, PEER, name)
            item["profiles"]["read"].update(idle=idle, total=total)
            request = dict(cwd=str(self.work), subject="time", batch="batch")
            return await worker(Store(self.root / "records"), {name: item}, request, job(name), False)

        for reason, idle, total in [("idle", 10, 20), ("total", 20, 10)]:
            with self.subTest(reason=reason):
                now = [100]
                row = asyncio.run(submit(reason, idle, total))
                self.assertEqual(row.get("reason"), reason)
                self.assertFalse((self.work / reason).exists())

    def test_repeat_disconnect_during_cancel_saves_unknown_and_closes(self):
        from acp import Agent
        from delegate import run

        async def submit():
            item = registration("a", PEER, "a", "wait", "ignore")
            agent = Agent(item["profiles"]["read"])
            loop = asyncio.get_running_loop()
            saved = []

            def save(row):
                saved.append(row.copy())
                if row.get("progress") and row["status"] == "running":
                    loop.call_soon(task.cancel)
                    loop.call_soon(loop.call_soon, task.cancel)

            task = asyncio.create_task(run(agent, item, job("a"), dict(cwd=str(self.work)),
                                           {}, False, save))
            try:
                await asyncio.gather(task, return_exceptions=True)
                self.assertTrue(agent.process.stdin.is_closing())
                self.assertEqual(saved[-1]["status"], "unknown")
                self.assertFalse(saved[-1]["stopped"])
                self.assertEqual(saved[-1]["reason"], "disconnected")
            finally:
                await agent.close()

        asyncio.run(submit())

    def test_disconnect_requests_all_and_distinguishes_confirmation(self):
        client = self.connect()
        signal.alarm(8)
        self.addCleanup(signal.alarm, 0)
        for name, flag in (("a", "respond"), ("b", "ignore")):
            client("register", **registration(name, PEER, name, "wait", "gate", flag))
            os.mkfifo(self.work / ("ready-" + name))
        client.start("delegate", cwd=str(self.work), jobs=[job("a"), job("b")], subject="x")
        for name in ("a", "b"):
            (self.work / ("ready-" + name)).read_text()
        client.process.stdin.close()
        client.process.wait(5)
        rows = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual({r["name"]: r["status"] for r in rows},
                         {"a": "cancelled", "b": "unknown"})
        for row in rows:
            self.assertEqual(row["reason"], "disconnected")
            self.assertEqual((self.work / ("cancel-" + row["name"])).read_text(), row["session"])

    def test_controlled_clock_expires_only_due_workers(self):
        from delegate import worker
        from records import Records
        entries = {}
        for name, idle, total, flag in [
            ("a", 10, 30, "wait"), ("b", 20, 12, "wait"), ("c", 30, 40, "normal")
        ]:
            entries[name] = registration(name, PEER, name, flag)
            entries[name]["profiles"]["read"].update(idle=idle, total=total)

        class Store(Records):
            reached = set()

            def write(self, record):
                super().write(record)
                if record.get("progress") or record["status"] == "answered":
                    self.reached.add(record["name"])
                    if len(self.reached) == 3:
                        now[0] = max(now[0], 110)
                if record.get("reason") == "idle":
                    now[0] = 112

        now = [100]
        async def batch():
            loop = asyncio.get_running_loop()
            loop.time = lambda: now[0]
            store = Store(self.root / "records")
            request = dict(cwd=str(self.work), subject="time", batch="batch")
            return await asyncio.gather(*(worker(store, entries, request, job(n), False)
                                          for n in entries))
        with patch.dict(os.environ, self.env, clear=True):
            a, b, c = asyncio.run(batch())
        self.assertEqual((a["reason"], b["reason"], c["status"]), ("idle", "total", "answered"))
        self.assertEqual(a["progress"]["kind"], "message")
        self.assertIn("time", b["progress"])
        self.assertFalse((self.work / "cancel-c").exists())
