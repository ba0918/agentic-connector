import json
import os
import shutil
import subprocess
import tomllib
from pathlib import Path
from tests.support import Sandbox


class MessagingConfig(Sandbox):
    def test_enable_explains_conflicts_without_printing_settings(self):
        claude = self.root / ".claude.json"
        codex = self.root / ".codex/config.toml"
        dsh = self.root / ".dsh/cordis.patch.yml"
        for product, path, text, reason in [
            ("claude", claude, '{"secret":1,"secret":2}', "duplicate key"),
            ("claude", claude, '{"mcpServers":{"agentic-message":{"command":"secret"}}}', "different agentic-message"),
            ("claude", claude, '{"key":"secret}', "cannot parse JSON"),
            ("claude", claude, '{"secret":1e999}', "cannot parse JSON number"),
            ("codex", codex, 'model = "secret', "cannot parse TOML"),
            ("codex", codex, 'secret = 1\nsecret = 2\n', "duplicate key"),
            ("codex", codex, 'mcp_servers = "secret"\n', "mcp_servers must be a table"),
            ("dsh", dsh, "a: secret\n", "unsupported YAML"),
            ("dsh", dsh, "- [secret\n", "cannot parse YAML"),
            ("dsh", dsh, "- secret: 1\n  secret: 2\n", "duplicate key"),
        ]:
            with self.subTest(product=product, reason=reason):
                path.parent.mkdir(exist_ok=True)
                path.write_text(text)
                result = subprocess.run(self.sandbox + self.cli + ["messaging", "enable", product],
                                        cwd=self.work, env=self.env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stdout, "")
                self.assertIn("conflict", result.stderr)
                self.assertIn(str(path), result.stderr)
                self.assertIn(reason, result.stderr)
                self.assertNotIn("secret", result.stderr)
                self.assertEqual(path.read_bytes(), text.encode())
                self.assertFalse((self.root / ".claude/settings.json").exists())
                self.assertFalse((self.root / ".codex/hooks.json").exists())
                self.assertFalse((self.root / ".config/agentic-connector/messaging").exists())

    def test_only_edits_report_details_when_inspecting_both_opencode_files(self):
        self.run_cli("messaging", "enable", "opencode")
        path = self.root / ".config/opencode/opencode.json"
        other = path.with_suffix(".jsonc")
        other.write_text('{"secret":1,"secret":2}')
        before = path.read_bytes(), other.read_bytes()
        for args in (["status"], ["enable", "opencode"], ["disable", "opencode"]):
            result = subprocess.run(self.sandbox + self.cli + ["messaging"] + args,
                                    cwd=self.work, env=self.env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertEqual(result.stdout, "")
            if args == ["status"]:
                self.assertEqual(result.stderr, "Error: conflict\n")
            else:
                self.assertIn(str(other), result.stderr)
                self.assertIn("duplicate key", result.stderr)
                self.assertNotIn("secret", result.stderr)
            self.assertEqual((path.read_bytes(), other.read_bytes()), before)

    def test_messaging_preserves_json_text(self):
        values = b'"zeta" : 123456789012345678901234567890,\r\n\t"alpha": 1.00e-2'
        server = b'{ "mcpServers" : { "other": { ' + values + b' }  }, "more":true }\r\n'
        hook = b'{"hooks": [ { "command": "local", ' + values + b' } ]}'
        allow = br'"Read(\u002ftmp/*)" ,  "Write"'
        settings = (b'{"hooks": { "SessionStart": [ ' + hook + b'  ], "SessionEnd": [  ] },\n'
                    b' "permissions": {"allow": [' + allow + b']}}\n')
        plugin = b'[ "other", { ' + values + b' } ]'
        cases = [
            ("claude", ".claude.json", b'{\n    ' + values + b'\n}\n', values),
            ("claude", ".claude.json", server, values),
            ("claude", ".claude/settings.json", settings, hook),
            ("agy", ".gemini/config/mcp_config.json", server, values),
            ("agy", ".gemini/antigravity-cli/settings.json", b'{ ' + values + b' }\n', values),
            ("opencode", ".config/opencode/opencode.json", b'{"plugins": [' + plugin + b' ]}', plugin),
            ("opencode", ".config/opencode/opencode.jsonc",
             b'{ // keep\r\n "plugins" : [ ' + plugin + b', ],\r\n}\r\n', plugin),
            ("opencode", ".config/opencode/opencode.jsonc",
             b'{ ' + values + b', // keep\n}\n', values),
        ]
        for product, name, original, preserved in cases:
            with self.subTest(name=name):
                path = self.root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(original)
                self.run_cli("messaging", "enable", product)
                enabled = path.read_bytes()
                self.run_cli("messaging", "enable", product)
                repeated = path.read_bytes()
                self.run_cli("messaging", "disable", product)
                disabled = path.read_bytes()
                path.unlink()
                self.assertIn(preserved, enabled)
                if name == ".claude/settings.json":
                    self.assertIn(allow, enabled)
                self.assertIn(b"agentic-connector/messaging/", enabled)
                self.assertEqual(repeated, enabled)
                self.assertEqual(disabled, original)

    def test_disable_pretty_printed_agy_settings_without_creation_record(self):
        self.run_cli("messaging", "enable", "agy")
        config = self.root / ".gemini/config/mcp_config.json"
        settings = self.root / ".gemini/antigravity-cli/settings.json"
        (self.root / ".config/agentic-connector/messaging/agy/.created").unlink(missing_ok=True)
        other = {"z": 123456789012345678901234567890, "a": "keep"}
        servers = json.loads(config.read_text())["mcpServers"]
        servers["other"] = other
        title = json.loads(settings.read_text())["title"]
        config.write_text(json.dumps({"mcpServers": servers}, indent=2))
        settings.write_text(json.dumps({"first": 0, "title": title, "last": other}, indent=2))
        self.run_cli("messaging", "disable", "agy")
        self.assertEqual(config.read_text(), json.dumps({"mcpServers": {"other": other}}, indent=2))
        self.assertEqual(settings.read_text(), json.dumps({"first": 0, "last": other}, indent=2))

    def test_disable_opencode_preserves_comments_and_rejects_annotated_arrays(self):
        path = self.root / ".config/opencode/opencode.jsonc"
        path.parent.mkdir(parents=True)
        path.write_text('{}')
        self.run_cli("messaging", "enable", "opencode")
        plugin = json.dumps(json.loads(path.read_text())["plugins"][0])
        annotated = '{"plugins": [/* keep */ ' + plugin + ',],}'
        path.write_text(annotated)
        result = subprocess.run(self.sandbox + self.cli + ["messaging", "disable", "opencode"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"conflict: annotated array", result.stderr)
        self.assertEqual(path.read_text(), annotated)
        path.write_text('{"plugins": /* keep */ [' + plugin + ',],}')
        self.run_cli("messaging", "disable", "opencode")
        self.assertEqual(path.read_text(), '{"plugins": /* keep */ [],}')

    def test_disable_removes_only_created_plugins_after_rename(self):
        path = self.root / ".config/opencode/opencode.json"
        path.parent.mkdir(parents=True)
        for original in ('{ "z": 1 }', '{ "plugins" : [  ] }'):
            with self.subTest(original=original):
                path.write_text(original)
                self.run_cli("messaging", "enable", "opencode")
                renamed = path.rename(path.with_suffix(".jsonc"))
                self.run_cli("messaging", "disable", "opencode")
                self.assertEqual(renamed.read_text(), original)
                renamed.unlink()

    def test_agy_keeps_delegation_and_status_line(self):
        self.run_cli("setup", "gemini", "user")
        settings = self.root / ".gemini/antigravity-cli/settings.json"
        settings.parent.mkdir()
        original = {"statusLine": {"command": "my-status"}, "model": "existing"}
        settings.write_text(json.dumps(original))
        for _ in range(2):
            self.run_cli("messaging", "enable", "agy")
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["agy"]["enabled"])
        self.assertEqual(self.run_cli("setup", "gemini", "user"), "unchanged")
        self.run_cli("messaging", "disable", "agy")
        self.assertEqual(json.loads(settings.read_text()), original)
        original["title"] = {"command": "my-title"}
        settings.write_text(json.dumps(original))
        with self.assertRaises(subprocess.CalledProcessError):
            subprocess.check_output(self.sandbox + self.cli + ["messaging", "enable", "agy"],
                                    env=self.env, cwd=self.work, stderr=subprocess.PIPE)
        self.assertEqual(json.loads(settings.read_text()), original)
        self.assertNotIn("agentic-message", (self.root / ".gemini/config/mcp_config.json").read_text())

    def test_split_opencode_settings_preserve_mcp_and_other_plugins(self):
        config = self.root / ".config/opencode/opencode.json"
        config.parent.mkdir(parents=True)
        config.write_text('{"plugins":["guardian"],"permission":{"edit":"ask"}}')
        mcp = config.with_suffix(".jsonc")
        mcp.write_text('{ // managed separately\n "mcp":{"servers":{}} }')
        self.run_cli("setup", "opencode", "user")
        original = mcp.read_bytes()
        self.assertFalse(json.loads(self.run_cli("messaging", "status"))["opencode"]["enabled"])
        for _ in range(2):
            self.run_cli("messaging", "enable", "opencode")
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["opencode"]["enabled"])
        self.assertEqual(len(json.loads(config.read_text())["plugins"]), 2)
        self.assertEqual(self.run_cli("setup", "opencode", "user"), "unchanged")
        self.run_cli("messaging", "disable", "opencode")
        self.assertEqual(json.loads(config.read_text()),
                         {"plugins": ["guardian"], "permission": {"edit": "ask"}})
        self.assertEqual(mcp.read_bytes(), original)

    def test_opencode_keeps_existing_registration_when_second_file_appears(self):
        config = self.root / ".config/opencode/opencode.jsonc"
        config.parent.mkdir(parents=True)
        config.write_text('{"plugins":["other"]}')
        self.run_cli("messaging", "enable", "opencode")
        other = config.with_suffix(".json")
        other.write_text('{"plugins":["guardian"]}')
        before = config.read_bytes(), other.read_bytes()
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["opencode"]["enabled"])
        self.run_cli("messaging", "enable", "opencode")
        self.assertEqual((config.read_bytes(), other.read_bytes()), before)
        self.run_cli("messaging", "disable", "opencode")
        self.assertEqual(json.loads(config.read_text())["plugins"], ["other"])
        self.assertEqual(other.read_bytes(), before[1])

    def test_duplicate_opencode_plugin_is_not_silently_removed(self):
        self.run_cli("messaging", "enable", "opencode")
        config = self.root / ".config/opencode/opencode.json"
        other = config.with_suffix(".jsonc")
        original = config.read_bytes()
        other.write_bytes(original)
        for action in ("enable", "disable"):
            result = subprocess.run(self.sandbox + self.cli + ["messaging", action, "opencode"],
                                    cwd=self.work, env=self.env, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"conflict", result.stderr)
            self.assertIn(bytes(config), result.stderr)
            self.assertIn(bytes(other), result.stderr)
            self.assertEqual((config.read_bytes(), other.read_bytes()), (original, original))
        other.unlink()
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["opencode"]["enabled"])

    def test_status_reads_annotated_settings_without_rewriting(self):
        self.run_cli("messaging", "enable", "opencode")
        self.run_cli("messaging", "enable", "dsh")
        oc = self.root / ".config/opencode/opencode.json"
        web = self.root / ".dsh/cordis.patch.yml"
        oc.write_text(oc.read_text().replace("[", "[ /* plugin */ ", 1))
        web.write_text(web.read_text().replace("name:", "name:  "))
        before = oc.read_bytes(), web.read_bytes()
        status = json.loads(self.run_cli("messaging", "status"))
        self.assertTrue(status["opencode"]["enabled"] and status["dsh"]["enabled"])
        self.assertEqual((oc.read_bytes(), web.read_bytes()), before)

    def test_preserve_claude_permission_globs(self):
        settings = self.root / ".claude/settings.json"
        settings.parent.mkdir()
        settings.write_text('{"permissions":{"allow":["Read(/tmp/*)"]}}')
        for action in ("enable", "disable"):
            self.run_cli("messaging", action, "claude")
            self.assertEqual(json.loads(self.run_cli("messaging", "status"))["claude"]["enabled"],
                             action == "enable")
            self.assertIn("Read(/tmp/*)", json.loads(settings.read_text())["permissions"]["allow"])

    def test_disable_removes_claude_hooks_and_grants_from_all_profiles(self):
        shared = self.root / ".claude"
        other = self.root / "other"
        hook = {"hooks": [{"type": "command", "command": "echo local"}]}
        for directory in (shared, other):
            directory.mkdir()
            (directory / "settings.json").write_text(json.dumps({
                "hooks": {"SessionStart": [hook]}, "permissions": {"allow": ["Read(/tmp/*)"]}}))
        # Default and explicit ~/.claude share settings.json but not .claude.json.
        self.run_cli("messaging", "enable", "claude")
        for directory in (shared, other):
            self.env["CLAUDE_CONFIG_DIR"] = str(directory)
            self.run_cli("messaging", "enable", "claude")
            settings = json.loads((directory / "settings.json").read_text())
            self.assertIn("mcp__agentic-message__*", settings["permissions"]["allow"])
            self.assertTrue(settings["hooks"]["PreToolUse"])
        self.run_cli("messaging", "disable", "claude")
        for directory in (shared, other):
            settings = json.loads((directory / "settings.json").read_text())
            self.assertEqual(settings["permissions"]["allow"], ["Read(/tmp/*)"])
            self.assertEqual({k: v for k, v in settings["hooks"].items() if v},
                             {"SessionStart": [hook]})
        for directory in (self.root, shared, other):
            config = json.loads((directory / ".claude.json").read_text())
            self.assertNotIn("agentic-message", config.get("mcpServers", {}))

    def test_disable_removes_plugins_across_xdg_homes(self):
        configs = []
        for name in ("first", "second"):
            self.env["XDG_CONFIG_HOME"] = str(self.root / name)
            config = self.root / name / "opencode/opencode.json"
            config.parent.mkdir(parents=True)
            config.write_text(json.dumps({"plugins": [name]}))
            self.run_cli("messaging", "enable", "opencode")
            configs.append((name, config))
        self.run_cli("messaging", "disable", "opencode")
        for name, config in configs:
            self.assertEqual(json.loads(config.read_text())["plugins"], [name])

    def test_renamed_opencode_settings_can_be_enabled_and_disabled(self):
        for suffix, other in (("json", "jsonc"), ("jsonc", "json")):
            for reenable in (True, False):
                with self.subTest(suffix=suffix, reenable=reenable):
                    home = self.root / f"{suffix}-{reenable}"
                    self.env["XDG_CONFIG_HOME"] = str(home)
                    path = home / "opencode" / ("opencode." + suffix)
                    path.parent.mkdir(parents=True)
                    path.write_text('{"plugins":["local"]}')
                    self.run_cli("messaging", "enable", "opencode")
                    renamed = path.rename(path.with_suffix("." + other))
                    if reenable:
                        self.run_cli("messaging", "enable", "opencode")
                        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["opencode"]["enabled"])
                        self.assertEqual(len(json.loads(renamed.read_text())["plugins"]), 2)
                    self.run_cli("messaging", "disable", "opencode")
                    self.assertEqual(json.loads(renamed.read_text())["plugins"], ["local"])
                    self.assertFalse(path.exists())

    def test_enable_leaves_unselected_profiles_untouched(self):
        removed = self.root / "removed"
        empty = self.root / "empty"
        for profile in (removed, empty):
            self.env["CLAUDE_CONFIG_DIR"] = str(profile)
            self.run_cli("messaging", "enable", "claude")
            shutil.rmtree(profile)
        empty.mkdir()
        self.env["CLAUDE_CONFIG_DIR"] = str(self.root / "active")
        self.run_cli("messaging", "enable", "claude")
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["claude"]["enabled"])
        with self.subTest(profile="removed"):
            self.assertFalse(removed.exists())
        with self.subTest(profile="empty"):
            self.assertEqual(list(empty.iterdir()), [])

    def test_reset_shared_settings_cannot_register_a_second_plugin(self):
        profile = self.root / "profile"
        self.env["CLAUDE_CONFIG_DIR"] = str(profile)
        self.env["XDG_CONFIG_HOME"] = str(self.root / "first")
        self.run_cli("messaging", "enable", "claude")
        saved = {path: path.read_bytes() for path in (profile / ".claude.json", profile / "settings.json")}
        for path in saved:
            path.write_text("{}")
        self.env["XDG_CONFIG_HOME"] = str(self.root / "second")
        result = subprocess.run(self.sandbox + self.cli + ["messaging", "enable", "claude"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        for path, data in saved.items():
            self.assertEqual(path.read_text(), "{}")
            path.write_bytes(data)
        self.env["XDG_CONFIG_HOME"] = str(self.root / "first")
        self.assertTrue(json.loads(self.run_cli("messaging", "status"))["claude"]["enabled"])
        self.run_cli("messaging", "disable", "claude")

    def test_disable_conflict_keeps_all_settings_and_registrations(self):
        profiles = [self.root / name for name in ("first", "second")]
        for directory in profiles:
            self.env["CLAUDE_CONFIG_DIR"] = str(directory)
            self.run_cli("messaging", "enable", "claude")
        settings = profiles[1] / "settings.json"
        original = settings.read_bytes()
        edited = json.loads(original)
        edited["permissions"]["allow"].remove("mcp__agentic-message__*")
        settings.write_text(json.dumps(edited))
        before = {d / f: (d / f).read_bytes() for d in profiles
                  for f in (".claude.json", "settings.json")}
        self.env["CLAUDE_CONFIG_DIR"] = str(profiles[0])
        result = subprocess.run(self.sandbox + self.cli + ["messaging", "disable", "claude"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        for path, contents in before.items():
            self.assertEqual(path.read_bytes(), contents)
        settings.write_bytes(original)
        for directory in profiles:
            self.env["CLAUDE_CONFIG_DIR"] = str(directory)
            self.assertTrue(json.loads(self.run_cli("messaging", "status"))["claude"]["enabled"])

    def test_plugin_conflict_preserves_settings_and_files(self):
        self.run_cli("messaging", "enable", "opencode")
        config = self.root / ".config/opencode/opencode.json"
        original = config.read_bytes()
        plugin = Path(json.loads(original)["plugins"][0])
        path = plugin / json.loads((plugin / "package.json").read_text())["exports"]["./cli"]
        path.write_text("local plugin")
        result = subprocess.run(self.sandbox + self.cli + ["messaging", "enable", "opencode"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(bytes(path), result.stderr)
        self.assertIn(b"edited plugin file", result.stderr)
        self.assertNotIn(b"local plugin", result.stderr)
        self.assertEqual(path.read_text(), "local plugin")
        self.assertEqual(config.read_bytes(), original)

    def test_conflict_is_not_overwritten(self):
        config = self.root / ".config/opencode/opencode.json"
        config.parent.mkdir(parents=True)
        before = '{"plugins": {"unknown":true}}'
        config.write_text(before)
        result = subprocess.run(self.sandbox + self.cli + ["messaging", "enable", "opencode"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(result.stderr.strip())
        self.assertEqual(config.read_text(), before)

    def test_enable_disable_preserves_delegation(self):
        for product in ("claude", "opencode", "dsh"):
            self.run_cli("setup", product, "user")
            for _ in range(2):
                self.run_cli("messaging", "enable", product)
                status = json.loads(self.run_cli("messaging", "status"))
                self.assertEqual(status[product], {"enabled": True, "participants": 0})
            for _ in range(2):
                self.run_cli("messaging", "disable", product)
            self.assertEqual(self.run_cli("setup", product, "user"), "unchanged")


class CodexMessagingConfig(Sandbox):
    SETTINGS = """# models first
model = "gpt-6.3-astra"  # default

[mcp_servers.zeta] # keep the order
args = [
    "one", # why
]
command = 'zeta'

[projects."/some/dir"]
trust_level = "trusted"
"""
    HOOKS = """{
  "note": "mine",
  "hooks": {
    "Stop": [{"hooks": [{"type": "command", "command": "echo stop"}]}],
    "SessionStart": [
      {"matcher": "startup", "hooks": [{"type": "command", "command": "echo start"}]}
    ]
  }
}
"""

    def setUp(self):
        super().setUp()
        self.home = self.root / "custom"
        self.home.mkdir()
        self.env["CODEX_HOME"] = str(self.home)
        self.config = self.home / "config.toml"
        self.hooks = self.home / "hooks.json"

    def enabled(self):
        return json.loads(self.run_cli("messaging", "status"))["codex"]["enabled"]

    def snapshot(self):
        return {path: path.read_bytes() for path in self.root.rglob("*")
                if path.is_file() and path.suffix != ".lock"}

    def assert_refused(self, action="enable"):
        before = self.snapshot()
        result = subprocess.run(self.sandbox + self.cli + ["messaging", action, "codex"],
                                cwd=self.work, env=self.env, capture_output=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, b"")
        self.assertIn(b"conflict", result.stderr)
        self.assertEqual(self.snapshot(), before)
        return result.stderr.decode()

    def test_enable_adds_one_server_and_three_hooks_and_disable_restores_both_files(self):
        self.config.write_text(self.SETTINGS)
        self.run_cli("setup", "codex", "user")
        self.hooks.write_text(self.HOOKS)
        original = self.config.read_text(), self.hooks.read_text()
        self.assertFalse(self.enabled())
        self.assertEqual(self.run_cli("messaging", "enable", "codex"), "")
        config, hooks = tomllib.loads(self.config.read_text()), json.loads(self.hooks.read_text())
        self.assertTrue(self.config.read_text().startswith(original[0]))
        self.assertNotIn("hooks", config)
        plugin = self.root / ".config/agentic-connector/messaging/codex"
        server = config["mcp_servers"].pop("agentic-message")
        self.assertEqual(server["command"], "node")
        self.assertTrue(any(Path(arg).parent == plugin and Path(arg).is_file() for arg in server["args"]))
        self.assertEqual(config, tomllib.loads(original[0]))
        for event, count in (("SessionStart", 2), ("SessionEnd", 1), ("UserPromptSubmit", 1)):
            self.assertEqual(len(hooks["hooks"][event]), count)
            added = hooks["hooks"][event].pop()["hooks"][0]
            self.assertIn(f"{plugin}/", added["command"])
            if event == "SessionEnd":
                self.assertLessEqual(added["timeout"], 3)
        self.assertEqual({k: v for k, v in hooks["hooks"].items() if v},
                         json.loads(original[1])["hooks"])
        enabled = self.snapshot()
        self.run_cli("messaging", "enable", "codex")
        self.assertEqual(self.snapshot(), enabled)
        self.assertEqual(json.loads(self.run_cli("messaging", "status"))["codex"],
                         {"enabled": True, "participants": 0})
        self.assertEqual(self.run_cli("setup", "codex", "user"), "unchanged")
        for _ in range(2):
            self.assertEqual(self.run_cli("messaging", "disable", "codex"), "")
            self.assertEqual((self.config.read_text(), self.hooks.read_text()), original)
        self.assertFalse(self.enabled())

    def test_disable_restores_every_layout_of_the_original_files(self):
        servers = 'mcp_servers = { zeta = { command = "zeta" } } # inline'
        configs = ["", "# only a comment", self.SETTINGS.rstrip(), self.SETTINGS + "\n\n",
                   self.SETTINGS.replace("\n", "\r\n"), servers + "\n"]
        hook = '{"hooks":[{"type":"command","command":"echo"}]}'
        layouts = ["{}", '{ "hooks" : { "Stop" : [ ] } }\n', '{"a": 1, "hooks": {"SessionEnd": [ %s ]}}' % hook,
                   '{"hooks": {"SessionEnd": [%s,\n%s], "Stop": []}, "z": 2}' % (hook, hook), '{\n  "z": 2\n}\n',
                   '{"hooks": {}}', '{"hooks": {"SessionStart": []}}', None,
                   '{"hooks": { "SessionEnd": [ ], "UserPromptSubmit": [%s] }, "z": 2}' % hook]
        for index in range(max(len(configs), len(layouts))):
            config, hooks = configs[index % len(configs)], layouts[index % len(layouts)]
            with self.subTest(config=config, hooks=hooks):
                self.config.write_bytes(config.encode())
                self.hooks.unlink(missing_ok=True)
                if hooks is not None:
                    self.hooks.write_text(hooks)
                self.run_cli("messaging", "enable", "codex")
                self.assertTrue(self.enabled())
                self.assertIn("agentic-message", tomllib.loads(self.config.read_bytes().decode())["mcp_servers"])
                self.run_cli("messaging", "disable", "codex")
                self.assertEqual(self.config.read_bytes().decode(), config)
                self.assertEqual(self.hooks.read_text() if self.hooks.exists() else None, hooks)

    def test_settings_added_around_the_integration_survive_disable(self):
        self.config.write_text('model = "m"')
        self.run_cli("messaging", "enable", "codex")
        self.config.write_text(self.config.read_text() + "\n[later] # new\nkey = 1\n")
        hooks = json.loads(self.hooks.read_text())
        mine = {"hooks": [{"type": "command", "command": "echo later"}]}
        hooks["hooks"]["SessionStart"].append(mine)
        self.hooks.write_text(json.dumps(hooks, indent=2))
        self.assertTrue(self.enabled())
        self.run_cli("messaging", "disable", "codex")
        self.assertEqual(self.config.read_text(), 'model = "m"\n\n[later] # new\nkey = 1\n')
        self.assertEqual(json.loads(self.hooks.read_text()), {"hooks": {"SessionStart": [mine]}})

    def test_hooks_run_the_integration_only_where_node_and_the_script_are_available(self):
        settings = self.root / "it's my settings"
        self.env["XDG_CONFIG_HOME"] = str(settings)
        self.run_cli("messaging", "enable", "codex")
        script, = settings.rglob("codex/index.js")
        commands = {hook["command"] for groups in json.loads(self.hooks.read_text())["hooks"].values()
                    for group in groups for hook in group["hooks"]}
        available, empty = self.root / "bin", self.root / "empty"
        available.mkdir()
        empty.mkdir()
        node = available / "node"
        node.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n/bin/cat\nexit 3\n')
        node.chmod(0o700)

        def run(path):
            return [subprocess.run(["/bin/sh", "-c", command], env={"PATH": str(path)}, input="event\n",
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
                    for command in commands]

        for result in run(available):
            self.assertEqual((result.returncode, result.stdout), (3, f"{script}\nhook\nevent\n"))
        for result in run(empty):
            self.assertEqual((result.returncode, result.stdout), (0, ""))
        if os.geteuid():
            script.chmod(0)
            for result in run(available):
                self.assertEqual((result.returncode, result.stdout), (0, ""))
        script.unlink()
        for result in run(available):
            self.assertEqual((result.returncode, result.stdout), (0, ""))

    def test_tool_approvals_belong_to_the_registration(self):
        tools = "[mcp_servers.agentic-message.tools"
        peers = f'{tools}.peers]\napproval_mode = "approve"\n'
        reply = f'{tools}.reply]\n\napproval_mode = "approve"\nother = [\n  1,\n]\n'
        later = "[later] # new\nkey = 1\n"
        # What is added after enabling, and what is left of it after disabling.
        additions = [(f"\n{peers}", ""), (peers + reply, ""), (f"\n{peers}\n{reply}\n{later}", f"\n{later}"),
                     (f"\n{later}\n{peers}", f"\n{later}"), (f"\n{later}\n{reply}\n[z]\n", f"\n{later}\n[z]\n"),
                     (f"\n{tools}]\nx = 1\n\n{peers}", ""), ('tools.peers.approval_mode = "approve"\n', ""),
                     (f"\n# why\n{peers}\n# next\n{later}", f"\n# why\n\n# next\n{later}"),
                     (f"\n{tools}.peers] # one\n# two\nx = 1 # three\n", "\n# one\n# two\n# three\n")]
        for original in ("", self.SETTINGS, self.SETTINGS.rstrip(), self.SETTINGS.replace("\n", "\r\n")):
            for added, left in additions:
                with self.subTest(original=original, added=added):
                    self.config.write_bytes(original.encode())
                    self.run_cli("messaging", "enable", "codex")
                    with self.config.open("ab") as config:
                        config.write(added.encode())
                    before = self.snapshot()
                    self.run_cli("messaging", "enable", "codex")
                    self.assertEqual(self.snapshot(), before)
                    self.assertTrue(self.enabled())
                    self.run_cli("messaging", "disable", "codex")
                    # As without approvals, the line break before the integration stays.
                    kept = "\n" if left and original and not original.endswith("\n") else ""
                    self.assertEqual(self.config.read_bytes().decode(), original + kept + left)

    def test_disable_keeps_every_byte_outside_the_registration(self):
        tools = "[mcp_servers.agentic-message.tools"
        peers = f'{tools}.peers]\napproval_mode = "approve"\n'
        marked = peers.replace("]\n", "] # keep\n")
        reply = f'{tools}.reply]\napproval_mode = "approve"\n'
        dotted, sub = f"{tools}]\npeers.a = 1\n", f"{tools}.peers.sub]\nb = 2\n"
        rules = f"[[{tools[1:]}.peers.rules]]\na = 1\n"
        other, last = "[other]\nk = 1\n", "\n[other]\nx = 1"

        def crlf(text):
            return text.replace("\n", "\r\n")
        original = 'model = "m"\n'
        # What becomes of the enabled settings, and what disabling leaves.
        cases = {
            "all CRLF": (lambda text: crlf(text + last), crlf(original + last)),
            "all CRLF with approvals": (lambda text: crlf(f"{text}\n{peers}{last}"), crlf(original + last)),
            "all CRLF with a comment": (lambda text: crlf(f"{text}\n{marked}{last}"),
                                        crlf(f"{original}\n# keep\n{last}")),
            "CRLF approvals": (lambda text: f"{text}\n{crlf(marked)}", f"{original}\n# keep\r\n"),
            "comment at the end": (lambda text: f"{text}\n{crlf(peers).rstrip()} # keep", f"{original}\n# keep"),
            "indented comment": (lambda text: f"{text}\n{peers}  # keep\nx = 1\n", f"{original}\n  # keep\n"),
            "comment in the registration": (lambda text: text.replace('"node"', '"node" # keep'),
                                            f"{original}\n# keep\n"),
            "nested tables": (lambda text: f"{text}\n{dotted}\n{reply}\n{sub}", original),
            "nested tables apart": (lambda text: f"{text}\n{dotted}\n{other}\n{reply}\n{sub}",
                                    f"{original}\n{other}"),
            "approvals first": (lambda text: text.replace("[mcp_servers.agentic", f"{peers}[mcp_servers.agentic"),
                                original),
            "arrays of tables": (lambda text: f"{text}\n{rules}\n{rules}\n{other}", f"{original}\n{other}"),
        }
        for name, (edit, left) in cases.items():
            with self.subTest(name):
                self.config.write_text(original)
                self.run_cli("messaging", "enable", "codex")
                self.config.write_bytes(edit(self.config.read_text()).encode())
                before = self.snapshot()
                self.run_cli("messaging", "enable", "codex")
                self.assertEqual(self.snapshot(), before)
                self.run_cli("messaging", "disable", "codex")
                self.assertEqual(self.config.read_bytes().decode(), left)

    def test_tool_approvals_hide_no_other_change_of_the_registration(self):
        self.run_cli("messaging", "enable", "codex")
        enabled = self.config.read_text()
        approval = '\n[mcp_servers.agentic-message.tools.peers]\napproval_mode = "approve"\n'
        for text in (enabled.replace('"node"', '"other"') + approval, enabled + "enabled = false\n" + approval,
                     enabled + "tools = 1\n"):
            self.assertNotEqual(text, enabled + approval)
            self.config.write_text(text)
            for action in ("enable", "disable"):
                with self.subTest(text=text, action=action):
                    self.assert_refused(action)

    def test_default_home_and_an_aliased_home_are_the_same_installation(self):
        (self.root / ".codex").symlink_to(self.home)
        del self.env["CODEX_HOME"]
        self.run_cli("messaging", "enable", "codex")
        self.env["CODEX_HOME"] = str(self.home)
        self.assertTrue(self.enabled())
        self.run_cli("messaging", "disable", "codex")
        self.assertEqual(self.config.read_text(), "")

    def test_conflicts_change_no_file(self):
        script = "agentic-connector/messaging/codex/script"
        command = {"hooks": [{"type": "command", "command": f"node /old/{script} hook"}]}
        plugin = self.root / ".config/agentic-connector/messaging/codex"
        plain = {"hooks": [{"type": "command", "command": f"node '{plugin}/index.js' hook", "timeout": 10}]}
        cases = {
            "invalid settings": ("model = ", "{}"),
            "different server": ('[mcp_servers.agentic-message]\ncommand = "other"\n', "{}"),
            "hooks in config.toml": (f'[[hooks.Stop]]\nhooks = [{{ command = "{script}" }}]\n', "{}"),
            "invalid hooks": (self.SETTINGS, "{"),
            "empty hooks": (self.SETTINGS, ""),
            "blank hooks": (self.SETTINGS, "\n"),
            "unexpected hooks": (self.SETTINGS, '{"hooks": {"SessionStart": {}}}'),
            "hook without the checks": (self.SETTINGS, json.dumps({"hooks": {"SessionStart": [plain]}})),
            "different hook": (self.SETTINGS, json.dumps({"hooks": {"SessionStart": [command]}})),
            "hook for another event": (self.SETTINGS, json.dumps({"hooks": {"Stop": [command]}})),
        }
        for name, (config, hooks) in cases.items():
            with self.subTest(name):
                self.config.write_text(config)
                self.hooks.write_text(hooks)
                self.assert_refused()
        for path, text in ((self.config, self.SETTINGS), (self.hooks, self.HOOKS)):
            with self.subTest("symbolic link", path=path.name):
                self.config.write_text(self.SETTINGS)
                self.hooks.write_text(self.HOOKS)
                target = self.root / "target"
                target.write_text(text)
                path.unlink()
                path.symlink_to(target)
                error = self.assert_refused()
                self.assertIn(str(path), error)
                self.assertIn("symbolic link", error)
                self.assertTrue(path.is_symlink())
                # Unusable Codex settings do not hide the state of other products.
                self.assertFalse(self.enabled())
                path.unlink()

    def test_status_reports_an_unusable_home_as_not_enabled(self):
        self.home.rmdir()
        self.home.write_text("")
        self.assertFalse(self.enabled())

    def test_edited_integration_is_refused_by_disable(self):
        self.run_cli("messaging", "enable", "codex")
        config, hooks = self.config.read_text(), self.hooks.read_text()
        partial, edited = json.loads(hooks), json.loads(hooks)
        del partial["hooks"]["SessionEnd"]
        edited["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"] = 60
        for path, text, reason in ((self.config, config + "enabled = false\n", "different agentic-message"),
                                   (self.config, config + 'key = "secret"\n', "different agentic-message"),
                                   (self.hooks, json.dumps(partial), "partial hooks"),
                                   (self.hooks, json.dumps(edited), "edited messaging hook")):
            with self.subTest(path=path.name):
                self.config.write_text(config)
                self.hooks.write_text(hooks)
                path.write_text(text)
                error = self.assert_refused("disable")
                self.assertIn(str(path), error)
                self.assertIn(reason, error)
                self.assertNotIn("secret", error)

    def test_disable_refuses_a_linked_integration_directory(self):
        self.run_cli("messaging", "enable", "codex")
        plugin = self.root / ".config/agentic-connector/messaging/codex"
        target = self.root / "target"
        plugin.rename(target)
        plugin.symlink_to(target)
        error = self.assert_refused("disable")
        self.assertIn(str(plugin), error)
        self.assertIn("symbolic link", error)
