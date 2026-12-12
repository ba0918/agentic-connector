import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class Sandbox(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=Path.cwd())
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.env = {"HOME": temp.name, "PATH": "/usr/bin:/bin"}
        self.cli = [sys.executable, "-B", str(Path("connector.py").resolve())]
        self.work = self.root / "work"
        self.work.mkdir()

    def run_cli(self, *args):
        return subprocess.check_output(self.cli + list(args), env=self.env,
                                       cwd=self.work, text=True).strip()


class Setup(Sandbox):
    def test_merge_only_on_explicit_update(self):
        for product, scope, path, key in [
            ("claude", "user", self.root / ".claude.json", "mcpServers"),
            ("claude", "project", self.work / ".mcp.json", "mcpServers"),
            ("opencode", "user", self.root / ".config/opencode/opencode.json", "mcp"),
            ("opencode", "project", self.work / "opencode.json", "mcp"),
        ]:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps({"other": 1, key: {"existing": {}}}))
            args = ["setup", product, scope]
            if scope == "project":
                args += ["--project", str(self.work / ".." / "work")]
            self.assertEqual(self.run_cli(*args), "added")
            original = path.read_bytes()
            entry = json.loads(original)[key]["agentic-connector"]
            cmd = entry["command"]
            if product == "claude":
                cmd = [cmd, *entry["args"]]
            self.assertEqual(str(self.work) in cmd, scope == "project")
            self.assertEqual(self.run_cli(*args), "unchanged")
            self.assertEqual(original, path.read_bytes())
            data = json.loads(original)
            data[key]["agentic-connector"] = {}
            path.write_text(json.dumps(data))
            self.assertEqual(self.run_cli(*args), "conflict")
            self.assertEqual(json.loads(path.read_bytes()), data)
            self.assertEqual(self.run_cli(*args, "--update"), "updated")
            self.assertEqual(original, path.read_bytes())
            self.assertEqual(data[key]["existing"], {})
            self.assertEqual(data["other"], 1)
