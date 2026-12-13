import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path


class Sandbox(unittest.TestCase):
    def setUp(self):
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

    def connect(self, project=None, command=None):
        cmd = command or self.cli + ["serve"]
        if project:
            cmd += ["--project", str(project)]
        proc = subprocess.Popen(self.sandbox + cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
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
        initialized = rpc("initialize", protocolVersion="2025-06-18")
        self.assertIn("tools", initialized["capabilities"])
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
        call.server_info = initialized["serverInfo"]
        return call


def profile(*args):
    return dict(command=sys.executable, args=list(args), permission="deny",
                history="local", idle=10, total=20)


def registration(name="a", *args):
    return dict(name=name, agent="example", model="m", scope="user",
                profiles={"read": profile(*args)})


class Version(Sandbox):
    def test_cli_and_mcp_report_the_package_version(self):
        package = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]
        with self.subTest(interface="MCP"):
            self.assertEqual(self.connect().server_info["version"], package["version"])
        with self.subTest(interface="CLI"):
            self.assertEqual(self.run_cli("--version"), f'{package["name"]} {package["version"]}')


class Registry(Sandbox):
    def test_equivalent_timeouts_preserve_registration(self):
        client = self.connect()
        item = registration()
        client("register", **item)
        registry = self.root / ".config/agentic-connector/agents.toml"
        before = registry.read_bytes()
        item["profiles"]["read"].update(idle=10.0, total=20.0)
        self.assertEqual(client("register", update=True, **item), "unchanged")
        self.assertEqual(registry.read_bytes(), before)

    def test_invalid_xdg_paths_use_home_defaults(self):
        for value in ("", "relative"):
            with self.subTest(value=value):
                self.env.update(XDG_CONFIG_HOME=value, XDG_DATA_HOME=value)
                self.connect()("register", **registration())
                self.assertTrue((self.root / ".config/agentic-connector/agents.toml").exists())
                self.assertEqual(self.run_cli("delete", "0" * 32), "not_found")
                self.assertTrue((self.root / ".local/share/agentic-connector").exists())
                self.run_cli("setup", "opencode", "user")
                self.assertTrue((self.root / ".config/opencode/opencode.json").exists())
                self.assertEqual(list(self.work.iterdir()), [])

    def test_reload_and_shadow_whole_registration(self):
        user = self.connect()
        project = self.connect(self.root)
        item = registration("a", 'a"b', "日本語")
        item["profiles"]["read"]["quota"] = "agy"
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
    def test_dsh_installs_once_and_updates_only_its_own_command(self):
        path = self.root / ".dsh/cordis.patch.yml"
        path.parent.mkdir()
        original = "# 日本語\n- id: other\n  config:\n    cwd: !!js process.cwd() # keep\n"
        path.write_text(original)
        args = ["setup", "dsh", "user"]
        self.assertEqual(self.run_cli(*args), "added")
        installed = path.read_text()
        self.assertTrue(installed.startswith(original))
        self.assertIn("@deepseek-ai/dsh-mcp-client", installed)
        self.assertIn(self.cli[0], installed)
        self.assertEqual(self.run_cli(*args), "unchanged")
        stale = installed.replace(self.cli[0], "/old/bin")
        path.write_text(stale)
        self.assertEqual(self.run_cli(*args), "conflict")
        self.assertEqual(path.read_text(), stale)
        self.assertEqual(self.run_cli(*args, "--update"), "updated")
        self.assertEqual(path.read_text(), installed)

    def test_dsh_respects_home_and_refuses_ambiguous_edits(self):
        self.env["DSH_HOME"] = str(self.root / "custom")
        path = self.root / "custom/cordis.patch.yml"
        args = ["setup", "dsh", "user"]
        self.assertEqual(self.run_cli(*args), "added")
        installed = path.read_text()
        for text in [installed * 2, "- id: agentic-connector\n  name: other\n",
                     "- id: other\n  config: {serverName: agentic-connector}\n",
                     "- invalid: ["]:
            with self.subTest(text=text):
                path.write_text(text)
                self.assertEqual(self.run_cli(*args, "--update"), "conflict")
                self.assertEqual(path.read_text(), text)
        self.assertFalse((self.root / ".dsh").exists())

    def test_dsh_rejects_project_scope_before_writing(self):
        result = subprocess.run(self.sandbox + self.cli + ["setup", "dsh", "project", "--project", str(self.work)],
                                cwd=self.work, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("user scope only", result.stderr)
        self.assertFalse((self.root / ".dsh").exists())

    def test_large_integer_survives_setup(self):
        path = self.root / ".claude.json"
        path.write_text('{"other":18446744073709551617}')
        self.run_cli("setup", "claude", "user")
        self.assertEqual(json.loads(path.read_bytes())["other"], 18446744073709551617)

    def test_gemini_user_setup_preserves_other_antigravity_servers(self):
        path = self.root / ".gemini/config/mcp_config.json"
        path.parent.mkdir(parents=True)
        other = {"command": "other"}
        path.write_text(json.dumps({"mcpServers": {"existing": other}}))
        args = ["setup", "gemini", "user"]
        self.assertEqual(self.run_cli(*args), "added")
        servers = json.loads(path.read_text())["mcpServers"]
        self.assertEqual(servers["existing"], other)
        self.assertEqual(servers["agentic-connector"], {
            "command": self.cli[0], "args": ["serve"], "disabled": False})
        self.assertEqual(self.run_cli(*args), "unchanged")
        servers["agentic-connector"]["disabled"] = True
        path.write_text(json.dumps({"mcpServers": servers}))
        self.assertEqual(self.run_cli(*args), "conflict")
        self.assertEqual(json.loads(path.read_text())["mcpServers"], servers)
        self.assertEqual(self.run_cli(*args, "--update"), "updated")
        self.assertFalse(json.loads(path.read_text())["mcpServers"]["agentic-connector"]["disabled"])

    def test_gemini_project_setup_does_not_write_user_config(self):
        result = subprocess.run(self.sandbox + self.cli + ["setup", "gemini", "project", "--project", str(self.work)],
                                cwd=self.work, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("user scope only", result.stderr)
        self.assertFalse((self.root / ".gemini").exists())

    def test_claude_duplicate_keys_preserve_both_scopes(self):
        original = '{"mcpServers":{"existing":{}},"mcpServers":{}}'
        for path, args in [(self.root / ".claude.json", ["user"]),
                           (self.work / ".mcp.json", ["project", "--project", str(self.work)])]:
            for flags in ([], ["--update"]):
                with self.subTest(args=args, flags=flags):
                    path.write_text(original)
                    self.assertEqual(self.run_cli("setup", "claude", *args, *flags), "conflict")
                    self.assertEqual(path.read_text(), original)

    def test_project_setup_refuses_external_config_directory(self):
        path = self.root / ".config/opencode/opencode.json"
        path.parent.mkdir(parents=True)
        (self.work / ".opencode").symlink_to(path.parent)
        args = ["setup", "opencode", "project", "--project", str(self.work)]
        existing = '{"mcp":{"servers":{"agentic-connector":{}}}}'
        for original, flags in [("{}", []), (existing, ["--update"])]:
            with self.subTest(flags=flags):
                path.write_text(original)
                status = self.run_cli(*args, *flags)
                self.assertEqual(path.read_text(), original)
                self.assertEqual(status, "conflict")

    def test_external_project_config_links_are_preserved(self):
        target = self.root / "external.json"
        for product, filename, key in [("claude", ".mcp.json", "mcpServers"),
                                       ("opencode", "opencode.json", "mcp"),
                                       ("opencode", ".opencode/opencode.jsonc", "mcp")]:
            path = self.work / filename
            path.parent.mkdir(exist_ok=True)
            for flags in ([], ["--update"]):
                with self.subTest(filename=filename, flags=flags):
                    servers = {"agentic-connector": {}} if flags else {}
                    original = json.dumps({"private": True, key: servers})
                    target.write_text(original)
                    path.unlink(missing_ok=True)
                    path.symlink_to(target)
                    status = self.run_cli("setup", product, "project", "--project", str(self.work), *flags)
                    self.assertTrue(path.is_symlink())
                    self.assertEqual(status, "conflict")
                    self.assertEqual(path.readlink(), target)
                    self.assertEqual(target.read_text(), original)
                    path.unlink()

    def test_duplicate_jsonc_keys_block_update(self):
        path = self.work / "opencode.jsonc"
        original = '''{"mcp":{"servers":{
            "agentic-connector":{}, // shadowed
            "agentic-connector":{"command":["other"]}
        }}}'''
        path.write_text(original)
        status = self.run_cli("setup", "opencode", "project", "--project", str(self.work),
                              "--update")
        self.assertEqual(status, "conflict")
        self.assertEqual(path.read_text(), original)

    def test_add_to_user_jsonc_preserves_other_servers(self):
        path = self.root / ".config/opencode/opencode.jsonc"
        path.parent.mkdir(parents=True)
        path.write_text('{"mcp":{"servers":{"existing":{"command":["x,}"]}}}}')
        args = ["setup", "opencode", "user"]
        self.assertEqual(self.run_cli(*args), "added")
        self.assertEqual(self.run_cli(*args), "unchanged")
        servers = json.loads(path.read_text())["mcp"]["servers"]
        self.assertEqual(servers["existing"]["command"], ["x,}"])
        self.assertIn("agentic-connector", servers)

    def test_opencode_jsonc_conflict(self):
        path = self.work / "opencode.jsonc"
        original = '''{ // retain
          "mcp": {"servers": {"agentic-connector": {"type":"local","command":["other"]},}},
          "instructions": ["https://example.org/*"], /* keep */
        }'''
        path.write_text(original)
        args = ["setup", "opencode", "project", "--project", str(self.work)]
        self.assertEqual(self.run_cli(*args), "conflict")
        self.assertEqual(path.read_text(), original)
        self.assertEqual(self.run_cli(*args, "--update"), "updated")
        self.assertEqual(self.run_cli(*args), "unchanged")
        self.assertIn("https://example.org/*", path.read_text())

    def test_project_hidden_config_conflict_with_direct_file(self):
        direct = self.work / "opencode.json"
        direct.write_text("{}")
        hidden = self.work / ".opencode/opencode.jsonc"
        hidden.parent.mkdir()
        hidden.write_text('{"mcp":{"agentic-connector":{"type":"local","command":["old"]}}}')
        args = ["setup", "opencode", "project", "--project", str(self.work)]
        self.assertEqual(self.run_cli(*args), "conflict")
        self.assertEqual(direct.read_text(), "{}")
        self.assertEqual(self.run_cli(*args, "--update"), "updated")
        self.assertEqual(self.run_cli(*args), "unchanged")

    def test_merge_only_on_explicit_update(self):
        for product, scope, path, key in [
            ("claude", "user", self.root / ".claude.json", "mcpServers"),
            ("claude", "project", self.work / ".mcp.json", "mcpServers"),
            ("opencode", "user", self.root / ".config/opencode/opencode.json", "mcp"),
            ("opencode", "project", self.work / "opencode.json", "mcp"),
        ]:
            path.parent.mkdir(parents=True, exist_ok=True)
            servers = {"existing": {}}
            path.write_text(json.dumps({"other": 1, key: (
                {"servers": servers} if product == "opencode" else servers)}))
            def entries(data):
                return data[key]["servers"] if product == "opencode" else data[key]
            args = ["setup", product, scope]
            if scope == "project":
                args += ["--project", str(self.work / ".." / "work")]
            self.assertEqual(self.run_cli(*args), "added")
            original = path.read_bytes()
            entry = entries(json.loads(original))["agentic-connector"]
            cmd = entry["command"]
            if product == "claude":
                cmd = [cmd, *entry["args"]]
            self.assertEqual(str(self.work) in cmd, scope == "project")
            self.assertEqual(self.run_cli(*args), "unchanged")
            self.assertEqual(original, path.read_bytes())
            data = json.loads(original)
            entries(data)["agentic-connector"] = {}
            path.write_text(json.dumps(data))
            self.assertEqual(self.run_cli(*args), "conflict")
            self.assertEqual(json.loads(path.read_bytes()), data)
            self.assertEqual(self.run_cli(*args, "--update"), "updated")
            self.assertEqual(original, path.read_bytes())
            self.assertEqual(entries(data)["existing"], {})
            self.assertEqual(data["other"], 1)
