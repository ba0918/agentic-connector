"""MCP cancellation and disconnect. Controlled clock cases live in the Rust tests."""
import json
import fcntl
import os
import select
from contextlib import suppress

from .support import PEER, Sandbox, job, registration


class Interrupt(Sandbox):
    def test_allow_profile_rejects_new_actions_after_cancel(self):
        client = self.connect()
        entry = registration("a", PEER, "a", "wait", "gate", "ask-on-stop")
        entry["profiles"]["read"]["permission"] = "allow"
        client("register", **entry)
        os.mkfifo(self.work / "ready-a")
        client.start("delegate", cwd=str(self.work), jobs=[job("a")], subject="x")
        (self.work / "ready-a").read_text()
        client.process.stdin.close()
        client.process.wait(5)
        self.assertEqual((self.work / "stop-choices").read_text(), ",".join(["reject_once"] * 3))

    def test_duplicate_id_does_not_cancel_pending_request(self):
        process = self.waiting({"a": "respond"})
        print(json.dumps(dict(jsonrpc="2.0", id=2, method="ping")), file=process.stdin, flush=True)
        reply = json.loads(process.stdout.readline())
        self.assertEqual(reply["error"]["code"], -32600)
        self.assertFalse((self.work / "cancel-a").exists())
        process.stdin.close()
        process.wait(5)
        self.assertTrue((self.work / "cancel-a").exists())

    def test_stdin_eof_flushes_pipelined_registration_replies(self):
        process = self.connect().process
        requests = [dict(jsonrpc="2.0", id=i, method="tools/call",
                         params=dict(name="register", arguments=registration(f"seat-{i}")))
                    for i in range(3, 19)]
        output, _ = process.communicate("".join(json.dumps(r) + "\n" for r in requests), timeout=5)
        replies = [json.loads(line) for line in output.splitlines()]
        self.assertCountEqual([r["id"] for r in replies], [r["id"] for r in requests])
        for reply in replies:
            self.assertEqual(json.loads(reply["result"]["content"][0]["text"]), "added")
        self.assertEqual(len(self.connect()("agents")), len(requests))

    def test_registry_lock_wait_does_not_block_disconnect(self):
        process = self.waiting({"a": "respond"})
        lock = self.root / ".config/agentic-connector/agents.toml.lock"
        with lock.open("a") as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            request = dict(jsonrpc="2.0", id=3, method="tools/call",
                           params=dict(name="register", arguments=registration("b")))
            print(json.dumps(request), json.dumps(dict(jsonrpc="2.0", id=4, method="ping")),
                  sep="\n", file=process.stdin, flush=True)
            self.assertTrue(select.select([process.stdout], [], [], 3)[0])
            self.assertEqual(json.loads(process.stdout.readline())["id"], 4)
            process.stdin.close()
            process.wait(3)
        self.assertEqual([a["name"] for a in self.connect()("agents")], ["a"])
        self.assertTrue((self.work / "cancel-a").exists())

    def test_progress_storage_failure_requests_stop(self):
        self.env["XDG_DATA_HOME"] = str(self.work)
        client = self.connect()
        for flag, expected in [("ignore", "unknown"), ("respond", "cancelled")]:
            client("register", **registration(flag, PEER, flag, "storage-outage", flag))
            row, = client("delegate", cwd=str(self.work), jobs=[job(flag)], subject="x")
            self.assertEqual(row["status"], expected)
            self.assertEqual((self.work / ("cancel-" + flag)).read_text(), row["session"])
            saved = client("consultations", cwd=str(self.work))
            self.assertEqual(next(r for r in saved if r["id"] == row["id"])["status"], expected)

    def test_blocked_stdout_does_not_prevent_disconnect(self):
        process = self.waiting({"a": "respond"})
        ping = dict(jsonrpc="2.0", method="ping", id="x" * (256 * 1024))
        print(json.dumps(ping), file=process.stdin, flush=True)
        self.assertTrue(select.select([process.stdout], [], [], 5)[0])
        process.stdin.close()
        try:
            process.wait(5)
        finally:
            process.stdout.close()
        row, = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual(row["status"], "cancelled")

    def test_pipelined_pings_survive_temporary_backpressure(self):
        process = self.connect().process
        ids = ["x" * (256 * 1024), *range(100)]
        for key in ids:
            print(json.dumps(dict(jsonrpc="2.0", method="ping", id=key)),
                  file=process.stdin, flush=True)
        self.assertTrue(select.select([process.stdout], [], [], 5)[0])
        print(json.dumps(dict(jsonrpc="2.0", method="ping", id=100, params=ids[0])),
              file=process.stdin, flush=True)
        self.assertCountEqual([json.loads(process.stdout.readline())["id"] for _ in range(102)],
                              [*ids, 100])

    def test_sustained_unread_replies_disconnect_and_cancel_active_work(self):
        process = self.waiting({"a": "respond"})
        try:
            for seq in range(200):
                ping = dict(jsonrpc="2.0", method="ping", id=str(seq) + "x" * 65536)
                try:
                    print(json.dumps(ping), file=process.stdin, flush=True)
                except BrokenPipeError:
                    break
            process.wait(5)
        finally:
            # close() can retry the buffered write that hit the expected disconnect.
            with suppress(BrokenPipeError):
                process.stdin.close()
            process.stdout.close()
        row, = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual(row["status"], "cancelled")
        self.assertEqual((self.work / "cancel-a").read_text(), row["session"])

    def waiting(self, agents):
        client = self.connect()
        for name, flag in agents.items():
            client("register", **registration(name, PEER, name, "wait", "gate", flag))
            os.mkfifo(self.work / ("ready-" + name))
        client.start("delegate", cwd=str(self.work), jobs=[job(n) for n in agents], subject="x")
        for name in agents:
            (self.work / ("ready-" + name)).read_text()
        return client.process

    def test_repeat_disconnect_during_cancel_saves_unknown_and_closes(self):
        process = self.waiting({"a": "ignore"})
        cancel = dict(jsonrpc="2.0", method="notifications/cancelled", params=dict(requestId=2))
        print(json.dumps(cancel), json.dumps(cancel), sep="\n", file=process.stdin, flush=True)
        process.stdin.close()
        process.wait(5)
        row, = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual(row["status"], "unknown")
        self.assertFalse(row["stopped"])
        self.assertEqual(row["reason"], "disconnected")
        self.assertEqual((self.work / "cancel-a").read_text(), row["session"])

    def test_contradictory_stop_cannot_authorize_an_ordinary_resume(self):
        process = self.waiting({"a": "contradictory-stop"})
        process.stdin.close()
        process.wait(5)
        client = self.connect()
        row, = client("consultations", cwd=str(self.work))
        self.assertEqual(row["status"], "unknown")
        self.assertFalse(row["stopped"])
        resumed, = client("delegate", cwd=str(self.work), subject="resume",
                          jobs=[dict(id=row["id"], prompt="follow")])
        self.assertEqual(resumed["status"], "unknown")
        self.assertEqual((self.work / "a").read_text(), "task-a")

    def test_disconnect_requests_all_and_distinguishes_confirmation(self):
        process = self.waiting({"a": "respond", "b": "ignore"})
        process.stdin.close()
        process.wait(5)
        rows = self.connect()("consultations", cwd=str(self.work))
        self.assertEqual({r["name"]: r["status"] for r in rows},
                         {"a": "cancelled", "b": "unknown"})
        for row in rows:
            self.assertEqual(row["reason"], "disconnected")
            self.assertEqual((self.work / ("cancel-" + row["name"])).read_text(), row["session"])
