"""Run against the previous Python checkout and the installed Rust executable."""
import json
import os
import signal
import sys
import unittest
from pathlib import Path

from test_config import Sandbox, registration
from test_delegate import PEER, job


@unittest.skipUnless(os.getenv("CONNECTOR") and os.getenv("LEGACY"), "needs both implementations")
class Migration(Sandbox):
    def setUp(self):
        super().setUp()
        self.binary = self.cli
        self.legacy = [sys.executable, "-B", str(Path(os.environ["LEGACY"]).resolve())]

    def test_switch_each_connection(self):
        for product, scope, file in [
            ("claude", "user", ".claude.json"),
            ("claude", "project", "work/.mcp.json"),
            ("opencode", "user", ".config/opencode/opencode.json"),
            ("opencode", "project", "work/opencode.json"),
            ("gemini", "user", ".gemini/config/mcp_config.json"),
        ]:
            with self.subTest(product=product, scope=scope):
                path = self.root / file
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('{"other": 42}')
                flags = ["--project", str(self.work)] if scope == "project" else []
                args = ["setup", product, scope, *flags]
                self.cli = self.legacy
                self.assertEqual(self.run_cli(*args), "added")
                old = path.read_bytes()
                self.cli = self.binary
                self.assertEqual(self.run_cli(*args), "conflict")
                self.assertEqual(old, path.read_bytes())
                self.assertEqual(self.run_cli(*args, "--update"), "updated")
                self.assertEqual(self.run_cli(*args), "unchanged")
                data = json.loads(path.read_bytes())
                self.assertEqual(data["other"], 42)
                if product == "opencode":
                    command = data["mcp"]["servers"]["agentic-connector"]["command"]
                else:
                    item = data["mcpServers"]["agentic-connector"]
                    command = [item["command"], *item["args"]]
                self.assertEqual(command, [*self.binary, "serve", *flags])
                self.assertEqual(self.connect(command=command)("agents"), [])

    def test_resume_without_migration(self):
        self.cli = self.legacy
        user = self.connect()
        project = self.connect(self.root)
        common = registration("共通", PEER, "日本語", "😃")
        common["profiles"]["read"].update(idle=1e-5 * 1e6, total=1e6)
        local = dict(registration("local", PEER, "local", "hold"), scope="project")
        user("register", **common)
        project("register", **local)
        cwd = str(self.work)
        done, = project("delegate", cwd=cwd, subject="test", jobs=[job("共通")])
        os.mkfifo(self.work / "ready")
        signal.alarm(10)
        self.addCleanup(signal.alarm, 0)
        project.start("delegate", cwd=cwd, subject="lost", jobs=[job("local")])
        (self.work / "ready").read_text()
        project.process.kill()
        project.process.wait()

        def snapshot():
            return {p: p.read_bytes() for p in self.root.rglob("*") if p.suffix in (".json", ".toml")}
        before = snapshot()
        self.cli = self.binary
        client = self.connect(self.root)
        self.assertCountEqual(client("agents"), [common, local])
        self.assertEqual(before, snapshot())
        self.assertEqual(client("consultations", cwd=str(self.root)), [])
        rows = {r["name"]: r for r in client("consultations", cwd=cwd)}
        self.assertEqual(rows["local"]["status"], "unknown")
        self.assertEqual((self.work / "local").read_text(), "task-local")
        key = done["id"]
        self.assertEqual(client("history", cwd=cwd, id=key)["messages"][0]["text"], "task-共通")
        row, = client("delegate", cwd=cwd, subject="next", jobs=[dict(id=key, prompt="続き")])
        self.assertEqual(row["answer"], "日本語")
        self.assertEqual(row["session"], done["session"])
        self.assertEqual((self.work / done["session"]).read_text(), "続き")
