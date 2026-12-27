import json
import subprocess
import tomllib
from pathlib import Path

from .support import Sandbox, profile, registration


class Version(Sandbox):
    def test_cli_and_mcp_report_the_package_version(self):
        package = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]
        with self.subTest(interface="MCP"):
            self.assertEqual(self.connect().server_info["version"], package["version"])
        with self.subTest(interface="CLI"):
            self.assertEqual(self.run_cli("--version"), f'{package["name"]} {package["version"]}')


class Registry(Sandbox):
    def test_register_preserves_other_entries_and_comments(self):
        client = self.connect(self.work)
        path = self.root / ".config/agentic-connector/agents.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        seat = """# Team seats
[user.z] # keep this header
scope = 'user'
name = 'z'
model  =  'm'
agent = "example"
[user.z.profiles.read]
command = '/bin/true' # keep this wrapper
args = [ "# literal", ]
history = 'local'
permission = "deny"
idle = 1_000
total = 2000.0
"""
        first = seat.replace("\n", "\r\n").encode()
        last = first.replace(b"user.z", b"user.a").replace(b"'z'", b"'a'").rstrip()
        path.write_bytes(first)
        item = dict(registration("a"), scope="project")
        self.assertEqual(client("register", **item), "added")
        added = path.read_bytes()
        self.assertTrue(added.startswith(first))
        # Follow the project entry with a same-name user entry without a final newline.
        path.write_bytes(added + last)
        for model in ["new", "m"]:
            item["model"] = model
            self.assertEqual(client("register", **item, update=True), "updated")
            self.assertEqual(client("agents")[0], item)
        self.assertEqual(path.read_bytes(), added + last)

    def test_register_keeps_newlines_in_args_with_crlf_registry(self):
        client = self.connect()
        path = self.root / ".config/agentic-connector/agents.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"# Team seats\r\n")
        seats = self.work / "seats.json"
        for status, arg in [("added", "first\nsecond"), ("updated", "new\nvalue")]:
            item = registration("a", arg)
            seats.write_text(json.dumps([item]))
            flags = ["--update"] if status == "updated" else []
            result = self.run_cli("register", "--file", str(seats), *flags)
            self.assertEqual(json.loads(result), {"name": "a", "status": status})
            self.assertEqual(client("agents"), [item])
            self.assertTrue(path.read_bytes().startswith(b"# Team seats\r\n\r\n[user.a]\r\n"))

    def test_register_keeps_inline_registry_entries(self):
        client = self.connect()
        path = self.root / ".config/agentic-connector/agents.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        old = Path("fixtures/python/agents.toml").read_text().splitlines()[0]
        path.write_text(old + " # shared\n")
        item = registration("new.name")
        for status in ["added", "updated"]:
            self.assertEqual(client("register", **item, update=True), status)
            self.assertIn(old.removeprefix('"user" = {').removesuffix("}"), path.read_text())
            self.assertIn(" # shared\n", path.read_text())
            self.assertIn(item, client("agents"))
            item["model"] = "new"

    def test_register_refuses_registry_links_but_agents_reads_them(self):
        client = self.connect()
        self.assertEqual(client("register", **registration()), "added")
        path = self.root / ".config/agentic-connector/agents.toml"
        target = self.work / "managed.toml"
        before = path.read_bytes()
        path.rename(target)
        path.symlink_to(target)
        self.assertEqual(client("agents"), [registration()])
        items = [dict(registration(), model="new"), registration("b")]
        result = subprocess.run(self.sandbox + self.cli + ["register", "--file", "-", "--update"],
                                input=json.dumps(items), env=self.env, cwd=self.work,
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
            {"name": "a", "error": "registry_symlink"},
            {"name": "b", "error": "registry_symlink"},
        ])
        self.assertEqual(path.readlink(), target)
        self.assertEqual(target.read_bytes(), before)
        target.unlink()
        self.assertEqual(client("register", **registration()), {"error": "registry_symlink"})
        self.assertEqual(path.readlink(), target)
        self.assertFalse(target.exists())

    def test_register_through_a_registry_link_fails_only_when_it_must_write(self):
        client = self.connect()
        self.assertEqual(client("register", **registration()), "added")
        path = self.root / ".config/agentic-connector/agents.toml"
        target = self.work / "managed.toml"
        before = path.read_bytes()
        path.rename(target)
        path.symlink_to(target)
        same, changed = registration(), dict(registration(), model="new")
        for item, flags, expected in [
            (same, {}, "unchanged"),
            (same, {"update": True}, "unchanged"),
            (changed, {}, "conflict"),
            (changed, {"update": True}, {"error": "registry_symlink"}),
            (registration("b"), {}, {"error": "registry_symlink"}),
        ]:
            with self.subTest(interface="MCP", name=item["name"], model=item["model"], **flags):
                self.assertEqual(client("register", **item, **flags), expected)
                self.assertEqual(path.readlink(), target)
                self.assertEqual(target.read_bytes(), before)
        for item, status, code in [(same, "unchanged", 0), (changed, "conflict", 1)]:
            with self.subTest(interface="CLI", status=status):
                result = subprocess.run(self.sandbox + self.cli + ["register", "--file", "-"],
                                        input=json.dumps([item]), env=self.env, cwd=self.work,
                                        text=True, capture_output=True)
                self.assertEqual(json.loads(result.stdout), {"name": "a", "status": status})
                self.assertEqual(result.returncode, code)
                self.assertEqual(path.readlink(), target)
                self.assertEqual(target.read_bytes(), before)

    def test_register_file_explains_registry_errors_without_printing_values(self):
        path = self.root / ".config/agentic-connector/agents.toml"
        path.parent.mkdir(parents=True, exist_ok=True)
        seats = [registration("a", "input-secret"), registration("b")]
        for text, reason in [
            ('[user.other]\nargs = ["秘密-secret", ?]\n', "cannot parse TOML at line 2, column 22"),
            ('[user.other]\nname = "other"\nenv = { TOKEN = "env-secret" }\n',
             'Invalid agent registration in scope "user" with name "other"'),
        ]:
            with self.subTest(reason=reason):
                path.write_text(text)
                result = subprocess.run(self.sandbox + self.cli + ["register", "--file", "-"],
                                        input=json.dumps(seats), env=self.env, cwd=self.work,
                                        text=True, capture_output=True)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(path.read_bytes(), text.encode())
                self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
                    {"name": "a", "error": "registry_error"},
                    {"name": "b", "error": "registry_error"},
                ])
                self.assertIn(str(path), result.stderr)
                self.assertIn(reason, result.stderr)
                self.assertNotIn("secret", result.stdout + result.stderr)

    def test_register_file_reports_each_result_and_requires_explicit_update(self):
        client = self.connect()
        client("register", **registration("a"))
        changed = dict(registration("a"), model="new", update=True)
        seats = [changed, {"name": "bad", "private": "not-for-output"}, registration("b")]
        path = self.work / "seats.json"
        path.write_text(json.dumps(seats))
        args = ["register", "--file", str(path)]
        result = subprocess.run(self.sandbox + self.cli + args, cwd=self.work, env=self.env,
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertNotIn("not-for-output", result.stdout + result.stderr)
        self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
            {"name": "a", "status": "conflict"},
            {"name": "bad", "error": "invalid_arguments"},
            {"name": "b", "status": "added"},
        ])
        self.assertEqual(client("agents"), [registration("a"), registration("b")])
        path.write_text(json.dumps([changed, registration("b")]))
        lines = self.run_cli(*args, "--update").splitlines()
        self.assertEqual([json.loads(line)["status"] for line in lines], ["updated", "unchanged"])
        self.assertEqual(client("agents")[0]["model"], "new")

    def test_codex_example_registers_as_written(self):
        path = Path("examples/codex/seats.json").resolve()
        self.assertEqual(json.loads(self.run_cli("register", "--file", str(path))),
                         {"name": "codex", "status": "added"})
        self.assertEqual(self.connect()("agents"), json.loads(path.read_text(encoding="utf-8")))

    def test_register_stdin_scopes_project_seats(self):
        item = dict(registration(), scope="project")
        for flags, expected in [([], {"error": "project_required"}),
                                (["--project", str(self.work)], {"status": "added"})]:
            result = subprocess.run(self.sandbox + self.cli + ["register", "--file", "-", *flags],
                                    input=json.dumps([item]), env=self.env, cwd=self.work,
                                    text=True, capture_output=True)
            self.assertEqual(json.loads(result.stdout), dict(name=item["name"], **expected))
            self.assertEqual(result.returncode, int("error" in expected))
        self.assertEqual(self.connect()("agents"), [])
        self.assertEqual(self.connect(self.work)("agents"), [item])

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
    def test_setup_explains_conflicts_without_printing_settings(self):
        claude = self.root / ".claude.json"
        codex = self.root / ".codex/config.toml"
        dsh = self.root / ".dsh/cordis.patch.yml"
        for product, path, text, reason in [
            ("claude", claude, '{"mcpServers":{"agentic-connector":{"command":"secret"}}}', "--update"),
            ("claude", claude, '{"theme":"secret","theme":"secret2"}', "duplicate key"),
            ("claude", claude, '{"secret":1e999}', "cannot parse JSON"),
            ("codex", codex, 'model = "secret', "cannot parse TOML"),
            ("codex", codex, 'secret = 1\nsecret = 2\n', "duplicate key"),
            ("codex", codex, 'mcp_servers = "secret"\n', "cannot safely edit"),
            ("dsh", dsh, "- [secret\n", "cannot parse YAML"),
            ("dsh", dsh, "- secret: 1\n  secret: 2\n", "duplicate key"),
            ("dsh", dsh, "- id: agentic-connector\n  name: secret\n", "cannot safely edit"),
        ]:
            with self.subTest(product=product, reason=reason):
                path.parent.mkdir(exist_ok=True)
                path.write_text(text)
                error = self.assert_setup_conflict("setup", product, "user")
                self.assertEqual(path.read_bytes(), text.encode())
                self.assertIn(str(path), error)
                self.assertIn(reason, error)
                self.assertNotIn("secret", error)
                if reason != "--update":
                    self.assertNotIn("--update", error)
                    self.assertEqual(self.assert_setup_conflict("setup", product, "user", "--update"), error)
                    self.assertEqual(path.read_bytes(), text.encode())

    def test_setup_names_the_settings_file_with_a_json_syntax_error(self):
        project = ["project", "--project", str(self.work)]
        opencode = self.root / ".config/opencode"
        hidden = self.work / ".opencode"
        cases = [("claude", ["user"], self.root / ".claude.json", [])]
        for args, directories in [(["user"], [opencode]), (project, [self.work, hidden])]:
            paths = [base / name for base in directories for name in ("opencode.json", "opencode.jsonc")]
            cases += [("opencode", args, path, [p for p in paths if p != path]) for path in paths]
        for product, args, path, others in cases:
            for text in ['{"token":"secret" "x":1}', '{"token":"\\ud800"}', ""]:
                for flags in ([], ["--update"]):
                    with self.subTest(product=product, path=path, text=text, flags=flags):
                        for other in others:
                            other.parent.mkdir(parents=True, exist_ok=True)
                            other.write_text("{}")
                        path.write_text(text)
                        error = self.assert_setup_conflict("setup", product, *args, *flags)
                        self.assertIn(str(path), error)
                        rest = error.replace(str(path), "")
                        for content in ("token", "secret", "d800"):
                            self.assertNotIn(content, rest)
                        self.assertEqual(path.read_text(), text)
                        self.assertEqual([other.read_text() for other in others], ["{}"] * len(others))

    def test_setup_names_the_settings_file_that_is_not_utf8_or_not_an_object(self):
        project = ["project", "--project", str(self.work)]
        encoding = b'{"token":"secret\xff"}'
        claude = [encoding, b'["secret"]', b'{"mcpServers":["secret"]}']
        opencode = [encoding, b'["secret"]', b'{"mcp":"secret"}', b'{"mcp":{"servers":["secret"]}}']
        cases = [("claude", ["user"], self.root / ".claude.json", claude),
                 ("claude", project, self.work / ".mcp.json", claude),
                 ("gemini", ["user"], self.root / ".gemini/config/mcp_config.json", claude),
                 ("dsh", ["user"], self.root / ".dsh/cordis.patch.yml", [b'- token: "secret\xff"\n'])]
        for args, base in [(["user"], self.root / ".config/opencode"), (project, self.work),
                           (project, self.work / ".opencode")]:
            cases += [("opencode", args, base / name, opencode) for name in ("opencode.json", "opencode.jsonc")]
        for product, args, path, contents in cases:
            path.parent.mkdir(parents=True, exist_ok=True)
            for content in contents:
                for flags in ([], ["--update"]):
                    with self.subTest(product=product, path=path, content=content, flags=flags):
                        path.write_bytes(content)
                        error = self.assert_setup_conflict("setup", product, *args, *flags)
                        self.assertIn(str(path), error)
                        rest = error.replace(str(path), "")
                        for value in ("token", "secret"):
                            self.assertNotIn(value, rest)
                        self.assertEqual(path.read_bytes(), content)
            path.unlink()

    def test_setup_keeps_project_clean_and_preserves_shared_mode(self):
        path = self.work / ".mcp.json"
        path.write_text("{}")
        path.chmod(0o640)
        self.run_cli("setup", "claude", "project", "--project", str(self.work))
        self.assertEqual(path.stat().st_mode & 0o777, 0o640)
        self.assertEqual(list(self.work.iterdir()), [path])

    def test_setup_does_not_follow_project_lock_link(self):
        other = self.root / "outside"
        (self.work / ".mcp.json.lock").symlink_to(other)
        self.run_cli("setup", "claude", "project", "--project", str(self.work))
        self.assertFalse(other.exists())

    def test_setup_preserves_user_and_internal_project_links(self):
        target = self.work / "managed"
        original = '{"token":"secret"}'
        target.write_text(original)
        for path, args in [(self.root / ".claude.json", ["user"]),
                           (self.work / ".mcp.json", ["project", "--project", str(self.work)])]:
            with self.subTest(path=path):
                path.symlink_to(target)
                error = self.assert_setup_conflict("setup", "claude", *args, "--update")
                self.assertIn(str(path), error)
                self.assertIn("symbolic link", error)
                self.assertNotIn("secret", error)
                self.assertEqual(path.readlink(), target)
                self.assertEqual(target.read_bytes(), original.encode())

    def test_empty_claude_config_dir_uses_home(self):
        self.env["CLAUDE_CONFIG_DIR"] = ""
        self.run_cli("setup", "claude", "user")
        self.assertTrue((self.root / ".claude.json").exists())
        self.assertFalse((self.work / ".claude.json").exists())

    def test_opencode_ignores_non_directory_hidden_file(self):
        (self.work / ".opencode").write_text("keep")
        self.run_cli("setup", "opencode", "project", "--project", str(self.work))
        self.assertTrue((self.work / "opencode.json").exists())
        self.assertEqual((self.work / ".opencode").read_text(), "keep")

    def test_command_keeps_the_launcher_path_across_version_changes(self):
        launcher = self.root / "stable launcher"
        launcher.symlink_to(self.cli[0])
        for product, file in [("claude", ".claude.json"), ("opencode", ".config/opencode/opencode.json"),
                              ("dsh", ".dsh/cordis.patch.yml"), ("gemini", ".gemini/config/mcp_config.json"),
                              ("codex", ".codex/config.toml")]:
            with self.subTest(product=product):
                args = ["setup", product, "user"]
                self.run_cli(*args)
                error = self.assert_setup_conflict(*args, "--command", str(launcher))
                self.assertIn(str(self.root / file), error)
                self.assertIn("--update", error)
                self.assertNotIn(self.cli[0], error)
                self.assertEqual(self.run_cli(*args, "--command", str(launcher), "--update"), "updated")
                text = (self.root / file).read_text()
                self.assertIn(str(launcher), text)
                self.assertNotIn(self.cli[0], text)
        launcher.unlink()
        launcher.symlink_to("/bin/true")
        self.assertEqual(self.run_cli("setup", "claude", "user", "--command", str(launcher)), "unchanged")

    def test_invalid_launcher_does_not_replace_existing_settings(self):
        self.run_cli("setup", "claude", "user")
        settings = self.root / ".claude.json"
        before = settings.read_bytes()
        for path in ["relative", self.work, self.root / "missing", settings]:
            with self.subTest(path=path), self.assertRaises(subprocess.CalledProcessError):
                subprocess.check_output(self.sandbox + self.cli + ["setup", "claude", "user",
                                        "--command", str(path), "--update"], cwd=self.work,
                                        env=self.env, stderr=subprocess.PIPE)
            self.assertEqual(before, settings.read_bytes())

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
        self.assert_setup_conflict(*args)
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
                     installed.replace("args: [serve]", "args: [secret]"),
                     "- id: other\n  config: {serverName: agentic-connector}\n",
                     "- invalid: ["]:
            with self.subTest(text=text):
                path.write_text(text)
                error = self.assert_setup_conflict(*args)
                self.assertNotIn("--update", error)
                self.assertNotIn("secret", error)
                self.assertEqual(path.read_text(), text)
                self.assertEqual(self.assert_setup_conflict(*args, "--update"), error)
                self.assertEqual(path.read_text(), text)
        self.assertFalse((self.root / ".dsh").exists())

    def test_dsh_rejects_project_scope_before_writing(self):
        result = subprocess.run(self.sandbox + self.cli + ["setup", "dsh", "project", "--project", str(self.work)],
                                cwd=self.work, env=self.env, capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("user scope only", result.stderr)
        self.assertFalse((self.root / ".dsh").exists())

    CODEX_SETTINGS = """# models first
model = "gpt-6.3-astra"  # default

[mcp_servers.zeta] # keep the order
command = 'zeta'
args = [
    "one", # why
]

[projects."/some/dir"]
trust_level = "trusted"

[mcp_servers.alpha.env]
KEY = "value"
# trailing note
"""

    def codex_block(self, *args, command=None):
        listed = ", ".join(json.dumps(arg) for arg in ("serve", *args))
        return (f'[mcp_servers.agentic-connector]\ncommand = "{command or self.cli[0]}"\n'
                f"args = [{listed}]\n")

    def codex_scopes(self):
        self.env["CODEX_HOME"] = str(self.root / "custom")
        return [(self.root / "custom/config.toml", ["user"], []),
                (self.work / ".codex/config.toml", ["project", "--project", str(self.work)],
                 ["--project", str(self.work)])]

    def test_codex_setup_adds_once_and_keeps_every_existing_line(self):
        for path, scope, served in self.codex_scopes():
            with self.subTest(scope=scope[0]):
                path.parent.mkdir()
                path.write_text(self.CODEX_SETTINGS)
                args = ["setup", "codex", *scope]
                self.assertEqual(self.run_cli(*args), "added")
                installed = path.read_text()
                self.assertEqual(installed, self.CODEX_SETTINGS + "\n" + self.codex_block(*served))
                inode = path.stat().st_ino
                self.assertEqual(self.run_cli(*args), "unchanged")
                self.assertEqual((path.read_text(), path.stat().st_ino), (installed, inode))
        self.assertFalse((self.root / ".codex").exists())

    def test_codex_setup_creates_missing_settings_in_the_default_home(self):
        self.env["CODEX_HOME"] = ""
        self.assertEqual(self.run_cli("setup", "codex", "user"), "added")
        self.assertEqual((self.root / ".codex/config.toml").read_text(), self.codex_block())
        self.assertEqual([p.name for p in (self.root / ".codex").iterdir()], ["config.toml"])

    def test_codex_setup_replaces_a_different_entry_only_with_update(self):
        for path, scope, served in self.codex_scopes():
            with self.subTest(scope=scope[0]):
                path.parent.mkdir()
                before, after = self.CODEX_SETTINGS.split("[projects", 1)
                original = before + self.codex_block(command="/old/bin") + "\n[projects" + after
                path.write_text(original)
                args = ["setup", "codex", *scope]
                self.assert_setup_conflict(*args)
                self.assertEqual(path.read_text(), original)
                self.assertEqual(self.run_cli(*args, "--update"), "updated")
                self.assertEqual(path.read_text(),
                                 before + self.codex_block(*served) + "\n[projects" + after)
                self.assertEqual(self.run_cli(*args), "unchanged")

    def test_codex_update_drops_other_keys_of_the_entry_but_no_comment(self):
        path = self.root / ".codex/config.toml"
        path.parent.mkdir()
        path.write_text("""[mcp_servers.agentic-connector] # header
# launcher
command = "/old/bin" # moved
# slow machine
startup_timeout_sec = 60 # seconds
args = [
    "serve", # as is
]

# secrets
[mcp_servers.agentic-connector.env]
KEY = "#value"

[mcp_servers.other]
command = "other"
""")
        self.assert_setup_conflict("setup", "codex", "user")
        self.assertEqual(self.run_cli("setup", "codex", "user", "--update"), "updated")
        text = path.read_text()
        for comment in ["header", "launcher", "moved", "slow machine", "seconds", "as is", "secrets"]:
            self.assertEqual(text.count("# " + comment), 1, text)
        self.assertIn('[mcp_servers.agentic-connector] # header\n# launcher\n'
                      f'command = "{self.cli[0]}" # moved\n', text)
        self.assertIn('args = [\n    "serve", # as is\n]\n', text)
        self.assertEqual(tomllib.loads(text), {"mcp_servers": {
            "agentic-connector": {"command": self.cli[0], "args": ["serve"]},
            "other": {"command": "other"}}})
        self.assertEqual(self.run_cli("setup", "codex", "user"), "unchanged")

    def test_codex_setup_edits_inline_and_dotted_server_tables(self):
        path = self.root / ".codex/config.toml"
        path.parent.mkdir()
        entry = {"command": self.cli[0], "args": ["serve"]}
        for text, added in [
            ('mcp_servers = { other = { command = "x" } } # note\n', True),
            ('mcp_servers.other.command = "x" # note\nmodel = "m"\n', True),
            ('mcp_servers = { other = { command = "x" }, agentic-connector = { command = "old" } } # note\n', False),
            ('[mcp_servers]\nother.command = "x" # note\nagentic-connector.command = "old"\n', False),
            ('[mcp_servers]\nother.command = "x"\nagentic-connector.env.KEY = "1" # note\n', False),
            ('[mcp_servers]\nother.command = "x" # note\nagentic-connector = "old"\n', False),
        ]:
            with self.subTest(text=text):
                path.write_text(text)
                if not added:
                    self.assert_setup_conflict("setup", "codex", "user")
                self.assertEqual(self.run_cli("setup", "codex", "user", *([] if added else ["--update"])),
                                 "added" if added else "updated")
                expected = tomllib.loads(text)
                expected["mcp_servers"]["agentic-connector"] = entry
                self.assertEqual(tomllib.loads(path.read_text()), expected)
                self.assertIn("# note", path.read_text())

    def test_codex_setup_never_reorders_settings_outside_the_entry(self):
        path = self.root / ".codex/config.toml"
        path.parent.mkdir()
        mixed = "a.x = 1 # ax\nb.x = 2 # bx\na.y = 3 # ay\n"
        after = "\n# about other\n[mcp_servers.other]\n" + mixed
        for before in (mixed, "[t]\n" + mixed):
            with self.subTest(before=before):
                path.write_text(before + self.codex_block(command="old") + after)
                self.assertEqual(self.run_cli("setup", "codex", "user", "--update"), "updated")
                self.assertEqual(path.read_text(), before + self.codex_block() + after)
        for text, flags in [
            (mixed + '[mcp_servers]\nagentic-connector.command = "old"\n', []),
            (mixed + '[mcp_servers]\nagentic-connector.command = "old"\n', ["--update"]),
            (mixed + 'mcp_servers = { other = { command = "x" } }\n', []),
        ]:
            with self.subTest(text=text):
                path.write_text(text)
                error = self.assert_setup_conflict("setup", "codex", "user", *flags)
                self.assertIn("cannot safely edit", error)
                self.assertNotIn("--update", error)
                self.assertEqual(path.read_text(), text)

    def test_codex_setup_refuses_settings_it_cannot_parse_or_that_are_links(self):
        for path, scope, _ in self.codex_scopes():
            path.parent.mkdir()
            args = ["setup", "codex", *scope, "--update"]
            for content in [b"[mcp_servers", b"model = 1\nmodel = 2\n", b"mcp_servers = 1\n", b'model = "\xff"\n']:
                with self.subTest(scope=scope[0], content=content):
                    path.write_bytes(content)
                    self.assert_setup_conflict(*args)
                    self.assertEqual(path.read_bytes(), content)
            with self.subTest(scope=scope[0], link=True):
                target = path.with_name("managed.toml")
                target.write_text(self.codex_block(command="/old/bin"))
                path.unlink()
                path.symlink_to(target)
                self.assert_setup_conflict(*args)
                self.assertTrue(path.is_symlink())
                self.assertEqual(target.read_text(), self.codex_block(command="/old/bin"))

    def test_codex_project_setup_refuses_external_config_directory(self):
        outside = self.root / ".codex"
        outside.mkdir()
        (self.work / ".codex").symlink_to(outside)
        error = self.assert_setup_conflict("setup", "codex", "project", "--project", str(self.work), "--update")
        self.assertIn(str(self.work / ".codex/config.toml"), error)
        self.assertIn("outside the project", error)
        self.assertEqual(list(outside.iterdir()), [])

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
        self.assert_setup_conflict(*args)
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
                    self.assert_setup_conflict("setup", "claude", *args, *flags)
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
                error = self.assert_setup_conflict(*args, *flags)
                self.assertIn(str(self.work / ".opencode"), error)
                self.assertIn("outside the project", error)
                self.assertEqual(path.read_text(), original)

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
                    self.assert_setup_conflict("setup", product, "project", "--project", str(self.work), *flags)
                    self.assertTrue(path.is_symlink())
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
        self.assert_setup_conflict("setup", "opencode", "project", "--project", str(self.work),
                                   "--update")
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
        self.assert_setup_conflict(*args)
        self.assertEqual(path.read_text(), original)
        self.assertEqual(self.run_cli(*args, "--update"), "updated")
        self.assertEqual(self.run_cli(*args), "unchanged")
        self.assertIn("https://example.org/*", path.read_text())

    def test_opencode_update_preserves_comments_in_both_server_layouts(self):
        path = self.root / ".config/opencode/opencode.jsonc"
        path.parent.mkdir(parents=True)
        args = ["setup", "opencode", "user"]
        servers = '''{
            "other": {"url": "https://example.org/*"},
            "agentic-connector": {
                // pinned for the team
                "type": "local",
                "command": ["/old/agentic-connector", /* subcommand */ "serve"] // see the wiki
            },
        }'''
        for mcp in [servers, '{"servers": ' + servers + '}']:
            with self.subTest(mcp=mcp):
                original = '{ // outside\n  "mcp": ' + mcp + ', "other": 9007199254740993\n}\n'
                path.write_text(original)
                self.assert_setup_conflict(*args)
                self.assertEqual(path.read_text(), original)
                self.assertEqual(self.run_cli(*args, "--update"), "updated")
                expected = original.replace('"/old/agentic-connector"', json.dumps(self.cli[0], ensure_ascii=False))
                self.assertEqual(path.read_text(), expected)
                self.assertEqual(self.run_cli(*args, "--update"), "unchanged")
                self.assertEqual(path.read_text(), expected)

    def test_opencode_update_keeps_comments_from_removed_settings(self):
        path = self.root / ".config/opencode/opencode.json"
        path.parent.mkdir(parents=True)
        path.write_text('''{"mcp":{"agentic-connector":{
            "extra": {"url": "https://example.org/*", /* keep */ "enabled": true},
            "command": ["old", // old command
                        "argument" /* keep */]
        }}}''')
        args = ["setup", "opencode", "user", "--update"]
        self.assertEqual(self.run_cli(*args), "updated")
        text = path.read_text()
        self.assertEqual(text.count("/* keep */"), 2)
        self.assertIn("// old command", text)
        settings = json.loads(text.replace("/* keep */", "").replace("// old command", ""))
        self.assertEqual(settings["mcp"]["agentic-connector"], {"command": [self.cli[0], "serve"], "type": "local"})
        self.assertEqual(self.run_cli(*args), "unchanged")

    def test_new_server_is_inserted_only_in_the_last_existing_config(self):
        direct = self.work / "opencode.json"
        hidden = self.work / ".opencode/opencode.jsonc"
        hidden.parent.mkdir()
        direct.write_text('{"other": 1}\n')
        hidden.write_text('{"other": 2}')
        args = ["setup", "opencode", "project", "--project", str(self.work)]
        self.assertEqual(self.run_cli(*args), "added")
        self.assertEqual(direct.read_text(), '{"other": 1}\n')
        updated = json.loads(hidden.read_text())
        self.assertEqual(updated["other"], 2)
        self.assertIn("agentic-connector", updated["mcp"]["servers"])

    def test_project_hidden_config_conflict_with_direct_file(self):
        direct = self.work / "opencode.json"
        direct.write_text("{}")
        hidden = self.work / ".opencode/opencode.jsonc"
        hidden.parent.mkdir()
        hidden.write_text('{"mcp":{"agentic-connector":{"type":"local","command":["old"]}}}')
        args = ["setup", "opencode", "project", "--project", str(self.work)]
        error = self.assert_setup_conflict(*args)
        self.assertIn(str(hidden), error)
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
            self.assert_setup_conflict(*args)
            self.assertEqual(json.loads(path.read_bytes()), data)
            self.assertEqual(self.run_cli(*args, "--update"), "updated")
            self.assertEqual(original, path.read_bytes())
            updated = json.loads(path.read_bytes())
            self.assertEqual(entries(updated)["existing"], {})
            self.assertEqual(updated["other"], 1)
