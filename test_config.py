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

    def connect(self, project=None):
        cmd = self.cli + ["serve"]
        if project:
            cmd += ["--project", str(project)]
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                cwd=self.work, env=self.env, text=True)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait, 5)
        self.addCleanup(proc.stdin.close)
        def rpc(method, **params):
            print(json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)),
                  file=proc.stdin, flush=True)
            line = proc.stdout.readline()
            self.assertTrue(line, "missing MCP response")
            return json.loads(line)["result"]
        self.assertIn("tools", rpc("initialize", protocolVersion="2025-06-18")["capabilities"])
        self.assertIn("register", [t["name"] for t in rpc("tools/list")["tools"]])

        def call(tool, **args):
            result = rpc("tools/call", name=tool, arguments=args)
            return json.loads(result["content"][0]["text"])
        def start(tool, **args):
            print(json.dumps(dict(jsonrpc="2.0", id=2, method="tools/call",
                                  params=dict(name=tool, arguments=args))),
                  file=proc.stdin, flush=True)
        call.start = start
        call.process = proc
        return call


def profile(*args):
    return dict(command=sys.executable, args=list(args), permission="deny",
                history="local", idle=10, total=20)


def registration(name="a", *args):
    return dict(name=name, agent="example", model="m", scope="user",
                profiles={"read": profile(*args)})


class Registry(Sandbox):
    def test_reload_and_shadow_whole_registration(self):
        user = self.connect()
        project = self.connect(self.root)
        item = registration("a", 'a"b', "日本語")
        item["profiles"]["edit"] = profile()
        self.assertEqual(user("register", **item), "added")
        self.assertEqual(project("register", **item), "unchanged")
        self.assertEqual(project("agents"), [item])
        local = registration()
        local["scope"] = "project"
        self.assertEqual(project("register", **local), "added")
        local["model"] = "new"
        self.assertEqual(project("register", **local), "conflict")
        self.assertEqual(project("agents")[0]["model"], "m")
        self.assertEqual(project("register", update=True, **local), "updated")
        self.assertEqual(self.connect(self.work / "..")("agents"), [local])
        self.assertEqual(user("agents"), [item])
        self.assertEqual(user("register", **local)["error"], "project_required")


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
