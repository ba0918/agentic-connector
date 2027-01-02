import json
import os
from pathlib import Path
import shutil
import socketserver
import subprocess
import sys
from threading import Thread
from time import sleep
import unittest

from tests.messaging_support import MessagingCase


class OldRelay(socketserver.StreamRequestHandler):
    """A relay of a release without Codex: it does not take the connection's
    product and leaves everything but an admin request unanswered."""
    def handle(self):
        self.wfile.write(b"\x01")
        for line in self.rfile:
            request = json.loads(line)
            if "admin" in request:
                self.wfile.write(json.dumps({"tag": request.get("tag")}).encode() + b"\n")


@unittest.skipUnless(shutil.which("node"), "Codex messaging requires node")
class Codex(MessagingCase):
    def setUp(self):
        super().setUp()
        self.sender = self.screen("local")
        self.env["CODEX_HOME"] = str(self.root / "codex-home")
        self.env["XDG_CONFIG_HOME"] = str(self.root / "settings")
        self.run_cli("messaging", "enable", "codex")
        # Python runs its first argument as a script, so these names give the
        # stand-ins the command lines of the real processes.
        for name in ("app-server", "exec"):
            shutil.copy(Path(__file__).with_name("codex_daemon.py"), self.work / name)
        # Reading blocks until the fake `codex queue` has been called.
        self.queued = self.work / "queued"
        os.mkfifo(self.queued)
        fake = self.root / "bin/codex"
        fake.parent.mkdir()
        fake.write_text(f"""#!{sys.executable}
import json, os, sys
with open({str(self.queued)!r}, "w") as out:
    json.dump([sys.argv[1:], os.environ["CODEX_HOME"], os.getppid()], out)
""")
        fake.chmod(0o700)
        node = str(Path(shutil.which("node")).parent)
        # Only hooks get these two variables, see codex_daemon.py. Both name
        # directories that would do for sockets.
        self.named = {name: self.root / name for name in ("XDG_RUNTIME_DIR", "TMPDIR")}
        for path in self.named.values():
            path.mkdir(0o700)
        self.codex_env = dict(self.env, PATH=f"{fake.parent}:{node}:{self.env['PATH']}",
                              **{name: str(path) for name, path in self.named.items()})
        # One /tmp for all stand-ins, so that only their identities keep them apart.
        self.tmp = self.root / "tmp"
        self.tmp.mkdir(0o700)
        self.view = self.with_tmp("--bind", str(self.tmp))

    def with_tmp(self, *mount, home="--bind"):
        """Mount /tmp, but keep a checkout and a connector that are below it."""
        kept = [str(path) for path in (Path.cwd(), Path(self.cli[0]).parent)]
        return [*mount, "/tmp", *(arg for path in kept for arg in ("--ro-bind", path, path)),
                home, str(self.root), str(self.root)]

    stderr = None

    def codex(self, *args):
        # Each stand-in gets the same PID, as isolated daemons do.
        isolated = self.sandbox[:-1] + self.view + ["--unshare-pid", "--"]
        proc = subprocess.Popen(isolated + ["bash", "-c", 'exec -a codex "$0" "$@"', sys.executable, *args],
                                env=self.codex_env, cwd=self.work, stdin=-1, stdout=-1, text=True,
                                stderr=self.stderr)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(self.wait_for_exit, proc)
        self.addCleanup(proc.stdin.close)
        self.assertEqual(json.loads(proc.stdout.readline()), ["codex", *args])

        def ask(**request):
            print(json.dumps(request), file=proc.stdin, flush=True)
            return json.loads(proc.stdout.readline())
        ask.process = proc
        return ask

    def interactive(self):
        return self.codex("app-server", "--listen", f"unix://{self.root}/codex.sock")

    def event(self, name, session="main", **data):
        return dict(hook_event_name=name, session_id=session, cwd=str(self.work), **data)

    def peer(self, codex):
        # The caller waits for its own join, which makes it visible to others.
        self.assertEqual([p["id"] for p in codex(call=["peers", {}, {"threadId": "main"}])["items"]],
                         [self.sender.id])
        peer, = self.sender.call("peers")["items"]
        return peer

    def participants(self):
        return json.loads(self.run_cli("messaging", "status"))["codex"]["participants"]

    def test_proposal_and_reply_between_open_mains(self):
        codex = self.interactive()
        self.assertEqual(self.participants(), 0)
        codex(hook=self.event("SessionStart", source="startup"))
        peer = self.peer(codex)
        self.assertEqual((peer["product"], peer["title"], peer["cwd"]), ("codex", "main", str(self.work)))
        self.assertEqual(self.participants(), 1)
        sent = self.sender.call("send_message", to=peer["id"], subject="s", text="proposal")
        args, home, _ = json.loads(self.queued.read_text())
        self.assertEqual((args[:4], home), (["queue", "--thread", "main", "--message"], self.env["CODEX_HOME"]))
        self.assertEqual(self.sender.call("thread_status", thread=sent["thread"])["delivery"], "pending")
        codex(hook=self.event("UserPromptSubmit", prompt=args[4]))
        reply = dict(thread=sent["thread"], to_message=sent["message"], kind="answer", text="reply")
        self.assertEqual(codex(call=["reply", reply, {}]), {"error": "unknown_caller"})
        self.assertEqual(codex(call=["reply", reply, {"threadId": "main"}])["status"], "accepted")
        self.assertEqual(self.accept(self.sender)["text"], "reply")
        codex(hook=self.event("SessionEnd", reason="other"))
        self.assertEqual(self.sender.read()["reason"], "left")
        self.assertEqual(self.participants(), 0)

    def test_session_end_after_queueing_leaves_delivery_unknown(self):
        codex = self.interactive()
        codex(hook=self.event("SessionStart"))
        sent = self.sender.call("send_message", to=self.peer(codex)["id"], subject="s", text="proposal")
        self.queued.read_text()
        codex(hook=self.event("SessionEnd", reason="other"))
        notice = self.sender.read()
        self.assertEqual((notice["thread"], notice["delivery"], notice["state"]),
                         (sent["thread"], "unknown", "closed"))

    def test_queued_input_outlives_the_server_that_queued_it(self):
        codex = self.interactive()
        codex(hook=self.event("SessionStart"))
        peer = self.peer(codex)

        def join(index):
            # A new screen learns the open sessions from the other server.
            while codex(call=["peers", {}, {"threadId": "main"}, index]) == {"error": "unknown_caller"}:
                sleep(0.02)

        codex(screen=True)
        join(1)
        sent = self.sender.call("send_message", to=peer["id"], subject="s", text="proposal")
        args, _, owner = json.loads(self.queued.read_text())
        codex(close_owner=owner)
        # The last one starts after the input was queued.
        codex(screen=True)
        join(1)
        codex(close=0)
        self.assertEqual(self.sender.call("thread_status", thread=sent["thread"])["delivery"], "pending")
        codex(hook=self.event("UserPromptSubmit", prompt=args[4]))
        status = self.sender.call("thread_status", thread=sent["thread"])
        self.assertEqual((status["delivery"], status["state"]), ("delivered", "open"))

    def test_daemons_in_separate_pid_namespaces_and_exec_stay_apart(self):
        first, second = self.interactive(), self.interactive()
        first(hook=self.event("SessionStart"))
        self.peer(first)
        self.assertEqual(second(call=["peers", {}, {"threadId": "main"}]), {"error": "unknown_caller"})
        batch = self.codex("exec")
        batch(hook=self.event("SessionStart", "batch"))
        self.assertEqual(batch(call=["peers", {}, {"threadId": "batch"}]), {"error": "unknown_caller"})
        self.assertEqual(self.participants(), 1)
        first.process.stdin.close()
        self.wait_for_exit(first.process)
        self.assertEqual(self.sender.call("peers")["items"], [])

    def test_hooks_and_servers_meet_whatever_their_environments_name(self):
        codex = self.interactive()
        codex(hook=self.event("SessionStart"))
        self.peer(codex)
        self.assertEqual([list(path.iterdir()) for path in self.named.values()], [[], []])

    def test_sandboxes_with_a_read_only_home_and_a_private_tmp_join_and_stay_apart(self):
        self.view = self.with_tmp("--tmpfs", home="--ro-bind")
        opened = {}
        for name in ("first", "second"):
            codex = opened[name] = self.interactive()
            codex(hook=self.event("SessionStart", name))
            self.assertIn("items", codex(call=["peers", {}, {"threadId": name}]))
        self.assertEqual(opened["first"](call=["peers", {}, {"threadId": "second"}]), {"error": "unknown_caller"})
        self.assertEqual({peer["title"] for peer in self.sender.call("peers")["items"]}, set(opened))

    def test_unusable_directories_keep_codex_out_without_an_error(self):
        first = self.interactive().process
        first.stdin.close()
        self.wait_for_exit(first)
        own, = self.tmp.glob("agentic-connector-codex-*")
        log = self.root / "stderr"
        with log.open("w") as self.stderr:
            for mode, mount in ((0o300, "--bind"), (0o500, "--bind"), (0o700, "--ro-bind"), (None, "--ro-bind")):
                with self.subTest(mode=mode, mount=mount):
                    if mode is None:
                        own.rmdir()
                    else:
                        own.chmod(mode)
                    self.view = self.with_tmp(mount, str(self.tmp))
                    codex = self.interactive()
                    for _ in range(2):
                        # The stand-in reads one JSON line, so a hook must print nothing.
                        codex(hook=self.event("UserPromptSubmit"))
                        self.assertEqual(codex(call=["peers", {}, {"threadId": "main"}]),
                                         {"error": "unknown_caller"})
                    codex.process.stdin.close()
                    self.wait_for_exit(codex.process)
                    self.assertEqual(log.read_text(), "")
                    if mode is not None:
                        own.chmod(0o700)
                        self.assertEqual(list(own.iterdir()), [])

    def replace_relay(self):
        """Put a relay of the previous release where the current one was."""
        path, = [path for path in self.root.rglob("*") if path.is_socket()]
        self.sender.proc.stdin.close()
        while path.exists():
            sleep(0.02)
        # Socket paths are short, so name the directory by a descriptor.
        directory = os.open(path.parent, os.O_PATH)
        self.addCleanup(os.close, directory)
        relay = socketserver.ThreadingUnixStreamServer(f"/proc/self/fd/{directory}/{path.name}", OldRelay)
        relay.daemon_threads = True
        self.addCleanup(relay.server_close)
        Thread(target=relay.serve_forever, daemon=True).start()

        def end():
            relay.shutdown()
            relay.server_close()
            path.unlink()
        return end

    def test_restart_refuses_an_imitation_relay(self):
        end = self.replace_relay()
        try:
            result = subprocess.run(self.sandbox + self.cli + ["messaging", "restart", "--yes"],
                                    env=self.env, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Unexpected relay process", result.stderr)
        finally:
            end()

    def test_a_relay_of_an_earlier_release_is_reported_until_it_ends(self):
        end = self.replace_relay()
        codex = self.interactive()
        codex(hook=self.event("SessionStart"))
        peers = ["peers", {}, {"threadId": "main"}]
        refused = codex(call=peers)
        self.assertIn("error", refused)
        self.assertNotEqual(refused, {"error": "unknown_caller"})
        end()
        while codex(call=peers) == refused:
            sleep(0.05)
        self.assertEqual(codex(call=peers), {"self": {"product": "codex"}, "items": []})
