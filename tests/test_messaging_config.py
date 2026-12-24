import json
import shutil
import subprocess
from pathlib import Path
from tests.support import Sandbox


class MessagingConfig(Sandbox):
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

    def test_status_ignores_unusable_settings_of_products_not_enabled(self):
        self.run_cli("messaging", "enable", "opencode")
        settings = self.root / ".claude/settings.json"
        settings.parent.mkdir()
        settings.write_text("{")
        status = json.loads(self.run_cli("messaging", "status"))
        self.assertEqual((status["claude"]["enabled"], status["opencode"]["enabled"]), (False, True))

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
