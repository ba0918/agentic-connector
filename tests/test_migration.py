"""Compare the Rust binary with Python outputs captured from 8a0c051."""
import json
import time
import tomllib
from pathlib import Path

from .test_config import Sandbox
from .test_delegate import PEER


class Migration(Sandbox):
    def fixture(self, name):
        text = (Path("fixtures/python") / name).read_text()
        return text.replace("@PROJECT@", json.dumps(str(self.root), ensure_ascii=False)[1:-1])

    def test_switch_each_connection(self):
        settings = json.loads(self.fixture("connections.json"))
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
                path.write_text(json.dumps(settings[file]))
                flags = ["--project", str(self.work)] if scope == "project" else []
                args = ["setup", product, scope, *flags]
                old = path.read_bytes()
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
                self.assertEqual(command, [*self.cli, "serve", *flags])
                self.assertEqual(self.connect(command=command)("agents"), [])

    def test_resume_without_migration(self):
        registry = self.root / ".config/agentic-connector/agents.toml"
        registry.parent.mkdir(parents=True)
        registry.write_text(self.fixture("agents.toml"))
        entries = tomllib.loads(registry.read_text())
        records = self.root / ".local/share/agentic-connector"
        records.mkdir(parents=True)
        (self.work / "peer.py").symlink_to(PEER)
        cwd = str(self.work)
        done = json.loads(self.fixture("answered.json"))
        lost = json.loads(self.fixture("running.json"))
        for record in (done, lost):
            # Rebase the timestamps so the completed record never ages out of the test.
            record["time"] = time.time()
            path = records / (record["id"] + ".json")
            path.write_text(json.dumps(record))
            (self.work / record["session"]).write_text("task-" + record["name"])

        def snapshot():
            return {p: p.read_bytes() for p in self.root.rglob("*") if p.suffix in (".json", ".toml")}
        before = snapshot()
        client = self.connect(self.root)
        self.assertCountEqual(client("agents"), [entries["user"]["共通"], entries[str(self.root)]["local"]])
        self.assertEqual(before, snapshot())
        self.assertEqual(client("consultations", cwd=str(self.root)), [])
        rows = {r["name"]: r for r in client("consultations", cwd=cwd)}
        self.assertEqual(rows["共通"], done)
        self.assertEqual(rows["local"], dict(lost, status="unknown"))
        self.assertFalse((self.work / "local").exists())
        key = done["id"]
        self.assertEqual(client("history", cwd=cwd, id=key)["messages"][0]["text"], "task-共通")
        row, = client("delegate", cwd=cwd, subject="next", jobs=[dict(id=key, prompt="続き")])
        expected = json.loads(self.fixture("follow.json"))
        self.assertTrue(row.pop("activity_id"))
        for result in (row, expected):
            result.pop("batch")
            result.pop("time")
            result["progress"].pop("time")
        self.assertEqual(row, expected)
        self.assertEqual((self.work / done["session"]).read_text(), "続き")
