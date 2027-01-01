import json
import os
import shutil
import subprocess
import sys
import tempfile
import signal
import unittest
from pathlib import Path


class Sandbox(unittest.TestCase):
    def setUp(self):
        # A blocked FIFO or missing reply must fail this case, not terminate
        # the runner with SIGALRM or leave it waiting indefinitely.
        def timeout(*_):
            self.fail("Timed out waiting for the local connector or peer")

        previous = signal.signal(signal.SIGALRM, timeout)
        self.addCleanup(signal.signal, signal.SIGALRM, previous)
        self.addCleanup(signal.alarm, 0)
        signal.alarm(30)
        temp = tempfile.TemporaryDirectory(dir=Path.cwd())
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.env = {"HOME": temp.name, "PATH": "/usr/bin:/bin"}
        self.cli = [str(Path(os.getenv("CONNECTOR", "target/debug/agentic-connector")).resolve())]
        self.work = self.root / "work"
        self.work.mkdir()
        # HOME does not isolate the account-wide archive index. No fallback
        # to running the connector on the host if namespace setup fails.
        passwd = self.root / "passwd"
        passwd.write_text(f"test:x:{os.geteuid()}:{os.getegid()}::{self.root}/account:/bin/sh\n")
        nss = self.root / "nsswitch.conf"
        nss.write_text("passwd: files\n")
        self.sandbox = [shutil.which("bwrap") or "bwrap", "--die-with-parent",
                        "--ro-bind", "/", "/", "--bind", temp.name, temp.name,
                        "--ro-bind", str(passwd), "/etc/passwd",
                        "--ro-bind", str(nss), "/etc/nsswitch.conf",
                        "--tmpfs", "/run", "--dev", "/dev", "--proc", "/proc", "--"]

    def run_cli(self, *args):
        return subprocess.check_output(self.sandbox + self.cli + list(args), env=self.env,
                                       cwd=self.work, text=True).strip()

    def assert_setup_conflict(self, *args):
        result = subprocess.run(self.sandbox + self.cli + list(args), env=self.env,
                                cwd=self.work, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "conflict\n")
        return result.stderr

    def connect(self, project=None, command=None):
        cmd = command or self.cli + ["serve"]
        if project:
            cmd += ["--project", str(project)]
        # Popen tracks bwrap. Killing the wrapper need not stop the connector
        # or release its locks before another client checks recovery.
        info = tempfile.TemporaryFile()
        self.addCleanup(info.close)
        sandbox = self.sandbox[:-1] + ["--info-fd", str(info.fileno()), "--"]
        proc = subprocess.Popen(sandbox + cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                cwd=self.work, env=self.env, text=True, pass_fds=(info.fileno(),))
        self.addCleanup(proc.stdout.close)
        self.addCleanup(self.wait_for_exit, proc)
        self.addCleanup(proc.stdin.close)
        def rpc(method, **params):
            print(json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)),
                  file=proc.stdin, flush=True)
            line = proc.stdout.readline()
            self.assertTrue(line, "missing MCP response")
            return json.loads(line)["result"]
        initialized = rpc("initialize", protocolVersion="2025-06-18")
        info.seek(0)
        child = json.load(info)["child-pid"]
        info.close()
        self.assertIn("tools", initialized["capabilities"])
        self.assertIn("register", [t["name"] for t in rpc("tools/list")["tools"]])

        def call(tool, **args):
            result = rpc("tools/call", name=tool, arguments=args)
            return json.loads(result["content"][0]["text"])
        def start(tool, **args):
            print(json.dumps(dict(jsonrpc="2.0", id=2, method="tools/call",
                                  params=dict(name=tool, arguments=args))),
                  file=proc.stdin, flush=True)
        def crash():
            pidfd = os.pidfd_open(child)
            try:
                self.assertIsNone(proc.poll())
                signal.pidfd_send_signal(pidfd, signal.SIGKILL)
            finally:
                os.close(pidfd)
            self.assertNotEqual(proc.wait(5), 0)

        call.crash = crash
        call.start = start
        call.process = proc
        call.server_info = initialized["serverInfo"]
        return call

    def wait_for_exit(self, proc):
        try:
            proc.wait(5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(5)
            self.fail("Connector did not exit after stdin closed")


def profile(*args):
    return dict(command=sys.executable, args=list(args), permission="deny",
                history="local", idle=10, total=20)


def registration(name="a", *args):
    return dict(name=name, agent="example", model="m", scope="user",
                profiles={"read": profile(*args)})


PEER = str(Path(__file__).resolve().with_name("peer.py"))


def job(name, **kw):
    return dict(name=name, profile="read", prompt="task-" + name, **kw)


class ActivitySandbox(Sandbox):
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
