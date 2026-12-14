import hmac
import json
import shutil
import subprocess
from pathlib import Path
from tests.support import Sandbox


class Screen:
    def __init__(self, proc):
        self.proc = proc

    def write(self, **data):
        print(json.dumps(data), file=self.proc.stdin, flush=True)

    def read(self):
        while True:
            item = json.loads(self.proc.stdout.readline())
            if item.get("event") != "tracking":
                return item

    def call(self, method, **params):
        self.write(method=method, params=params)
        return self.read()

    def resume(self, thread, recipient, available=True):
        self.write(method="thread_control", params={"thread": thread, "action": "resume"})
        check = recipient.read()
        recipient.write(method="verified", params={"challenge": check["challenge"],
                                                   "active": available})
        if available:
            recipient.notification = recipient.read()
            recipient.write(method="continued", params={"thread": thread,
                            "control": recipient.notification["control"], "status": "delivered"})
        return self.read()


class Messaging(Sandbox):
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
        self.assertEqual(path.read_text(), "local plugin")
        self.assertEqual(config.read_bytes(), original)

    def test_relay_restart_does_not_restore_an_old_thread(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="start")
        self.accept(b)
        for s in (a, b):
            s.proc.stdin.close()
            s.proc.wait(5)
        back = self.screen("a", proof=a.proof)
        self.assertNotEqual(back.id, a.id)
        self.assertIn("error", back.call("thread_status", thread=result["thread"]))
        self.assertIn("error", back.call("send_message", to=b.id, subject="s", text="x"))

    def channel(self, product="opencode"):
        self.run_cli("messaging", "enable", product)
        proc = subprocess.Popen(self.sandbox + self.cli + ["messaging", "connect", product],
                                cwd=self.work, env=self.env, text=True, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE)
        self.addCleanup(proc.stdout.close)
        self.addCleanup(self.wait_for_exit, proc)
        self.addCleanup(proc.stdin.close)
        return Screen(proc)

    def plugin_dir(self, product):
        if product == "claude":
            config = Path(self.env.get("CLAUDE_CONFIG_DIR", self.root)) / ".claude.json"
            server = json.loads(config.read_text())["mcpServers"]["agentic-message"]
            return Path(server["args"][0]).parent
        config = Path(self.env.get("XDG_CONFIG_HOME", self.root / ".config"))
        if product == "dsh":
            # Let status parse the Cordis patch. Mask each candidate only in its
            # own namespace: only hiding the registered plugin disables DSH.
            self.assertTrue(json.loads(self.run_cli("messaging", "status"))["dsh"]["enabled"])
            for package in config.rglob("package.json"):
                manifest = json.loads(package.read_text())
                if manifest.get("name") != "agentic-message" or "dsh" not in manifest:
                    continue
                masked = self.sandbox[:-1] + ["--tmpfs", str(package.parent), "--"]
                status = subprocess.check_output(masked + self.cli + ["messaging", "status"],
                                                 cwd=self.work, env=self.env)
                if not json.loads(status)["dsh"]["enabled"]:
                    return package.parent
            self.fail("No DSH plugin matched the active settings")
        plugins = json.loads((config / "opencode/opencode.json").read_text())["plugins"]
        for plugin in plugins:
            package = Path(plugin) / "package.json"
            if package.is_absolute() and package.is_file():
                if json.loads(package.read_text()).get("name") == "agentic-message":
                    return package.parent
        self.fail("Messaging plugin not registered")

    def signed(self, name, path=None, proof=None, product="opencode"):
        key = (self.plugin_dir(product) / ".binding").read_bytes()
        cwd = str(path or self.work)
        data = [product, "test", name, cwd, proof, proof is None]
        payload = json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode()
        return dict(service="test", session=name, cwd=cwd, title="same", proof=proof,
                    caller=proof is None, binding=hmac.digest(key, payload, "sha256").hex())

    def screen(self, name, path=None, proof=None):
        s = self.channel()
        s.proof = proof or f"screen-{s.proc.pid}"
        s.id = s.call("join", **self.signed(name, path, s.proof))["id"]
        return s

    def test_dsh_leave_after_stream_disconnect(self):
        a = self.screen("a")
        b = self.channel("dsh")
        view = self.signed("web", proof="tab", product="dsh")
        peer = b.call("join", **view)["id"]
        a.call("send_message", to=peer, subject="s", text="start")
        self.accept(b)
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        self.channel("dsh").call("withdraw", **view)
        notice = a.read()
        self.assertEqual((notice["state"], notice["reason"]), ("closed", "left"))

    def test_public_identifiers_do_not_authorize_view_or_tool(self):
        a = self.screen("a")
        for caller in (True, False):
            other = self.channel()
            public = dict(service="test", session="a", cwd=str(self.work), title="same")
            result = other.call("join", **public, caller=caller, proof="new", binding=a.id)
            self.assertIn("error", result)
            self.assertIn("error", other.call("peers"))

    def test_first_view_requires_product_signature(self):
        for binding in ("", "a" * 64):
            with self.subTest(unsigned=not binding):
                s = self.channel()
                self.assertIn("error", s.call("join", service="test", session="fake",
                                             cwd=str(self.work), proof="new", binding=binding))
                self.assertIn("error", s.call("peers"))

    def test_product_settings_can_differ_from_relay_environment(self):
        starter = self.screen("starter")
        for product in ("dsh", "claude", "opencode"):
            with self.subTest(product=product):
                config = self.root / product / "xdg"
                self.env.update(XDG_CONFIG_HOME=str(config), DSH_HOME=str(self.root / "web"),
                                CLAUDE_CONFIG_DIR=str(self.root / "cli"))
                chan = self.channel(product)
                view = self.signed(product, proof="tab", product=product)
                forged = self.root / "unregistered" / product
                forged.mkdir(parents=True)
                key = b"12345678-1234-4234-8234-123456789abc\n"
                (forged / ".binding").write_bytes(key)
                payload = json.dumps([product, "test", product, str(self.work), "tab", False],
                                     separators=(",", ":")).encode()
                fake = dict(view, binding=hmac.digest(key, payload, "sha256").hex(),
                            root=str(forged), config=str(forged))
                self.assertIn("error", chan.call("join", **fake))
                peer = chan.call("join", **view)
                self.assertIn("id", peer)
                self.assertIn(peer["id"], [p["id"] for p in starter.call("peers")["items"]])
                self.run_cli("messaging", "disable", product)
                self.assertEqual(chan.read()["event"], "disabled")
                self.assertIn("error", chan.call("join", **view))
                status = json.loads(self.run_cli("messaging", "status"))
                self.assertEqual(status[product], {"enabled": False, "participants": 0})

    def test_server_tool_requires_live_ui_confirmation(self):
        a = self.screen("a")
        caller = self.channel()
        caller.write(method="join", params=self.signed("a"))
        from select import select
        readable, _, _ = select([a.proc.stdout, caller.proc.stdout], [], [], 3)
        self.assertEqual(readable, [a.proc.stdout])
        check = a.read()
        a.write(method="verified", params={"challenge": check["challenge"], "active": False})
        self.assertIn("error", caller.read())
        self.assertIn("error", caller.call("peers"))

    def test_rejoining_after_replacement_cannot_restore_old_thread(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="x")["thread"]
        self.accept(b)
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        replacement = self.screen("b")
        returned = self.screen("b", proof=b.proof)
        self.assertEqual(returned.id, replacement.id)
        self.assertNotEqual(returned.id, b.id)
        self.assertIn("error", returned.call("thread_status", thread=thread))

    def test_pre_handoff_view_exit_uses_remaining_view(self):
        a, b = self.screen("a"), self.screen("b")
        a.call("send_message", to=b.id, subject="s", text="x")
        b.read()
        other = self.screen("b")
        b.call("leave")
        self.assertEqual(self.accept(other)["text"], "x")

    def test_closing_last_connected_view_preserves_temporarily_lost_view(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="x")["thread"]
        self.accept(b)
        other = self.screen("b")
        b.proc.stdin.close()
        b.proc.wait(5)
        other.call("leave")
        self.assertEqual(a.read()["state"], "disconnected")
        back = self.screen("b", proof=b.proof)
        self.assertEqual(back.id, b.id)
        self.assertEqual(back.resume(thread, back)["state"], "open")

    def test_first_of_two_lost_views_can_resume(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="x")["thread"]
        self.accept(b)
        other = self.screen("b")
        b.proc.stdin.close()
        b.proc.wait(5)
        other.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        back = self.screen("b", proof=b.proof)
        self.assertEqual(back.id, b.id)
        self.assertEqual(back.resume(thread, back)["state"], "open")

    def test_selected_peer_enters_undo_before_new_send(self):
        a, b = self.screen("a"), self.screen("b")
        target = a.call("peers")["items"][0]["id"]
        b.call("availability", undo=True)
        result = a.call("send_message", to=target, subject="s", text="x")
        self.assertEqual(result["status"], "accepted")
        notice = a.read()
        self.assertEqual((notice["delivery"], notice["reason"]), ("undelivered", "undo"))
        self.assertEqual(notice["state"], "closed")

    def test_reconnection_requires_original_view_and_human_resume(self):
        a, b = self.screen("a"), self.screen("b")
        initial = a.call("send_message", to=b.id, subject="topic", text="hello")
        thread = initial["thread"]
        message = self.accept(b)["message"]
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        self.assertEqual(a.call("peers")["items"], [])
        self.assertIn("error", a.call("thread_control", thread=thread, action="resume"))
        back = self.screen("b", proof=b.proof)
        self.assertEqual(back.id, b.id)
        back.call("availability", undo=True)
        self.assertIn("error", a.call("thread_control", thread=thread, action="resume"))
        back.call("availability", undo=False)
        args = dict(thread=thread, to_message=message, text="next", kind="answer")
        self.assertIn("error", back.call("reply", **args))
        self.assertIn("error", a.resume(thread, back, available=False))
        self.assertEqual(a.call("thread_status", thread=thread)["state"], "disconnected")
        self.assertEqual(a.resume(thread, back)["state"], "open")
        self.assertEqual(back.notification["to"], b.id)
        self.assertEqual(back.call("reply", **args)["status"], "accepted")
        self.assertEqual(self.accept(a)["text"], "next")

    def test_cannot_claim_another_sender(self):
        a, b = self.screen("a"), self.screen("b")
        self.assertIn("error", a.call("send_message", to=b.id, subject="s", text="x", sender=b.id))
        self.assertIn("error", a.call("join", service="test", session="b", proof=b.proof))

    def test_disable_revokes_disconnected_views(self):
        a, b = self.screen("a"), self.screen("b")
        b.proc.stdin.close()
        b.proc.wait(5)
        self.run_cli("messaging", "disable", "opencode")
        self.assertEqual(a.read()["event"], "disabled")
        self.assertNotEqual(self.screen("b", proof=b.proof).id, b.id)

    def test_reopened_history_is_not_a_reconnect(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        self.accept(b)
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        reopened = self.screen("b")
        self.assertNotEqual(reopened.id, b.id)
        self.assertIn("error", reopened.call("thread_control", thread=result["thread"], action="resume"))

    def test_overlapping_replies_only_one_wins(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        msg = self.accept(b)
        args = dict(thread=result["thread"], to_message=msg["message"], kind="answer", text="first")
        b.write(method="reply", params=args)
        b.write(method="reply", params={**args, "text": "second"})
        self.assertEqual(b.read()["status"], "accepted")
        self.assertIn("error", b.read())
        self.assertEqual(self.accept(a)["text"], "first")

    def test_concurrent_deliveries_require_the_right_screen_and_message(self):
        a, b, c = self.screen("a"), self.screen("b"), self.screen("c")
        first = a.call("send_message", to=b.id, subject="s", text="first")
        second = a.call("send_message", to=c.id, subject="s", text="second")
        self.assertEqual(c.read()["message"], second["message"])
        self.assertIn("error", c.call("ready", message=first["message"]))
        self.assertEqual(c.call("ready", message=second["message"])["text"], "second")
        self.assertEqual(c.call("delivered", message=second["message"])["delivery"], "delivered")
        self.assertIn("error", c.call("delivered", message=second["message"]))
        self.assertEqual(self.accept(b)["text"], "first")

    def test_pre_handoff_close_cancels_offer(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        offer = b.read()
        self.assertNotIn("text", offer)
        a.write(method="thread_control", params={"thread": result["thread"], "action": "close"})
        self.assertEqual(b.read()["delivery"], "undelivered")
        self.assertIn("error", b.call("ready", message=offer["message"]))

    def test_undo_race_after_handoff(self):
        a, b = self.screen("a"), self.screen("b")
        for action, delivery in [("delivered", "delivered"), ("unknown", "unknown")]:
            result = a.call("send_message", to=b.id, subject="s", text="x")
            offer = b.read()
            b.write(method="ready", params={"message": offer["message"]})
            self.assertEqual(b.read()["text"], "x")
            b.call("availability", undo=True)
            self.assertEqual(a.call("peers")["items"], [])
            b.write(method=action, params={"message": offer["message"]})
            self.assertEqual(b.read()["delivery"], delivery)
            if action == "unknown":
                self.assertEqual(a.read()["state"], "closed")
            self.assertEqual(a.call("thread_status", thread=result["thread"])["delivery"], delivery)
            b.call("availability", undo=False)

    def test_waiting_survives_disconnect(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        msg = self.accept(b)
        args = dict(thread=result["thread"], to_message=msg["message"], kind="waiting", text="wait")
        b.call("reply", **args)
        self.accept(a)
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        back = self.screen("b", proof=b.proof)
        resumed = a.resume(result["thread"], back)
        self.assertEqual(resumed["state"], "waiting")
        self.assertTrue(back.notification["waiting"])
        self.assertIn("error", back.call("reply", **args))

    def test_original_view_required_on_the_other_side_too(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        self.accept(b)
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        new_a = self.screen("a")
        self.assertEqual(new_a.id, a.id)
        a.call("leave")
        back = self.screen("b", proof=b.proof)
        self.assertEqual(new_a.read()["state"], "closed")
        self.assertIn("error", new_a.call("thread_control", thread=result["thread"], action="resume"))
        self.assertEqual(back.call("thread_status", thread=result["thread"])["state"], "closed")

    def test_lost_ack_and_close_before_reply(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="x")
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        b.proc.stdin.close()
        notice = a.read()
        self.assertEqual((notice["state"], notice["delivery"]), ("closed", "unknown"))
        self.assertEqual(a.call("thread_status", thread=result["thread"])["delivery"], "unknown")

    def test_multiple_views_and_same_title(self):
        a, b, other = self.screen("a"), self.screen("b"), self.screen("b")
        self.assertEqual(b.id, other.id)
        c = self.screen("b", self.root)
        self.assertNotEqual(b.id, c.id)
        b.call("leave")
        self.assertEqual({x["id"] for x in a.call("peers")["items"]}, {other.id, c.id})
        other.call("leave")
        self.assertEqual([x["id"] for x in a.call("peers")["items"]], [c.id])
        self.assertNotEqual(self.screen("b").id, b.id)

    def test_shared_thread_archive_and_delivery(self):
        a, b = self.screen("a"), self.screen("b", self.root)
        result = a.call("send_message", to=b.id, subject="topic", text="proposal")
        self.assertEqual(result["status"], "accepted")
        thread = result["thread"]
        offer = b.read()
        self.assertEqual(offer["message"], result["message"])
        b.write(method="ready", params={"message": offer["message"]})
        self.assertEqual(b.read()["text"], "proposal")
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertEqual(b.read()["delivery"], "delivered")
        state = a.call("thread_status", thread=thread)
        self.assertEqual(state["next"], b.id)
        activity = state["activity_id"]
        client = self.connect()
        for path in [self.root, self.work]:
            page = client("activity", cwd=str(path), id=activity)
            self.assertEqual(page["items"][0]["text"], "proposal")
        self.assertEqual(self.run_cli("list").count(activity), 1)
        self.assertIn("proposal", self.run_cli("show", activity))
        preview = self.run_cli("prune", "--cwd", str(self.root))
        self.assertIn(str(self.work), preview)
        self.run_cli("prune", "--cwd", str(self.root), "--apply")
        reply = b.call("reply", thread=thread, to_message=offer["message"],
                       kind="question", text="next")
        self.assertEqual(reply["status"], "accepted")
        self.assertEqual(client("activities")["locations"], [])

    def test_same_location_live_archive(self):
        a, b = self.screen("a"), self.screen("b")
        client = self.connect()
        result = a.call("send_message", to=b.id, subject="in flight", text="first")
        key = a.call("thread_status", thread=result["thread"])["activity_id"]
        cwd = str(self.work)
        self.assertEqual(client("activities")["locations"], [cwd])
        self.assertEqual(client("activities", cwd=cwd)["items"][0]["id"], key)
        self.assertIn("first", self.run_cli("show", key))
        self.assertEqual(client("activity", cwd=cwd, id=key)["items"][0]["status"], "pending")
        self.assertEqual(json.loads(self.run_cli("prune", "--id", key, "--apply"))["running"], 1)
        self.assertEqual(self.accept(b)["text"], "first")
        self.assertEqual(client("activity", cwd=cwd, id=key)["items"][0]["status"], "delivered")

    def test_conclusion_before_limit_and_early_reply_rejected_on_failure(self):
        a, b = self.screen("a"), self.screen("b")
        thread = a.call("send_message", to=b.id, subject="s", text="start")["thread"]
        msg = self.accept(b)
        for kind in ["question", "answer"] * 3 + ["question", "conclusion"]:
            result = b.call("reply", thread=thread, to_message=msg["message"], kind=kind, text=kind)
            self.assertEqual(result["status"], "accepted")
            msg = self.accept(a)
            a, b = b, a
        self.assertEqual(a.read()["state"], "closed")
        self.assertEqual(b.read()["reason"], "conclusion")
        thread = a.call("send_message", to=b.id, subject="s", text="start")["thread"]
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        msg = b.read()
        b.write(method="reply", params=dict(thread=thread, to_message=msg["message"],
                                           kind="answer", text="early"))
        b.write(method="reject", params={"message": msg["message"]})
        self.assertIn("error", b.read())
        self.assertEqual(a.read()["delivery"], "undelivered")

    def test_revert_before_handoff_is_undelivered(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="topic", text="proposal")
        offer = b.read()
        b.write(method="reject", params={"message": offer["message"], "reason": "undo"})
        notice = a.read()
        self.assertEqual(notice["thread"], result["thread"])
        self.assertEqual(notice["delivery"], "undelivered")
        self.assertEqual(notice["reason"], "undo")
        self.assertEqual(notice["state"], "closed")

    def accept(self, receiver):
        offer = receiver.read()
        receiver.write(method="ready", params={"message": offer["message"]})
        data = receiver.read()
        receiver.write(method="delivered", params={"message": data["message"]})
        self.assertEqual(receiver.read()["delivery"], "delivered")
        return data

    def test_decision_before_waiting_ack_keeps_original_reply_target(self):
        a, b = self.screen("a"), self.screen("b")
        proposal = a.call("send_message", to=b.id, subject="s", text="start")
        self.accept(b)
        target = dict(thread=proposal["thread"], to_message=proposal["message"])
        waiting = b.call("reply", **target, kind="waiting", text="need approval")
        self.assertEqual(a.read()["message"], waiting["message"])
        self.assertEqual(a.call("ready", message=waiting["message"])["kind"], "waiting")
        b.write(method="reply", params=dict(**target, kind="answer", text="decided"), tag="answer")
        b.write(method="thread_status", params={"thread": proposal["thread"]}, tag="barrier")
        self.assertEqual(b.read()["tag"], "barrier")
        self.assertEqual(a.call("delivered", message=waiting["message"])["state"], "waiting")
        self.assertEqual(b.read()["status"], "accepted")
        self.assertEqual(self.accept(a)["text"], "decided")

    def test_early_answer_and_waiting(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="start")
        thread = result["thread"]
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        args = dict(thread=thread, to_message=offer["message"], text="wait", kind="waiting")
        b.write(method="reply", params=args)
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertEqual(b.read()["delivery"], "delivered")
        self.assertEqual(b.read()["status"], "accepted")
        self.accept(a)
        self.assertIn("error", b.call("reply", **args))
        args["kind"] = "conclusion"
        self.assertEqual(b.call("reply", **args)["status"], "accepted")
        self.accept(a)
        self.assertEqual(a.read()["state"], "closed")
        self.assertEqual(b.read()["state"], "closed")
        self.assertIn("error", b.call("reply", **args))

    def pause_at_limit(self, a, b):
        result = a.call("send_message", to=b.id, subject="s", text="start")
        thread = result["thread"]
        msg = self.accept(b)
        for _ in range(8):
            result = b.call("reply", thread=thread, to_message=msg["message"], kind="answer", text="next")
            self.assertEqual(result["status"], "accepted")
            msg = self.accept(a)
            a, b = b, a
        self.assertEqual(a.read()["state"], "paused")
        self.assertEqual(b.read()["state"], "paused")
        return thread, msg

    def test_disconnect_invalidates_pending_resume(self):
        for initial in ("paused", "disconnected"):
            with self.subTest(initial=initial):
                a, b = self.screen(initial), self.screen(initial + "-next")
                thread, msg = self.pause_at_limit(a, b)

                def reconnect(screen):
                    screen.proc.stdin.close()
                    self.assertEqual(b.read()["state"], "disconnected")
                    back = self.screen(initial, proof=screen.proof)
                    self.assertEqual(back.id, screen.id)
                    return back

                if initial == "disconnected":
                    a = reconnect(a)
                b.write(method="thread_control", params={"thread": thread, "action": "resume"})
                check = b.read()
                a = reconnect(a)
                b.write(method="verified", params={"challenge": check["challenge"], "active": True})
                result = b.read()
                status = a.call("thread_status", thread=thread)
                self.assertEqual(status["state"], "disconnected")
                self.assertIn("error", result)
                self.assertEqual(b.resume(thread, b)["state"], "open")
                self.assertEqual(b.notification["to_message"], msg["message"])

    def test_reply_before_resume_acknowledgement(self):
        for outcome in ("delivered", "reject", "unknown", "close"):
            with self.subTest(outcome=outcome):
                a, b = self.screen("a-" + outcome), self.screen("b-" + outcome)
                thread, msg = self.pause_at_limit(a, b)
                a.write(method="thread_control", params={"thread": thread, "action": "resume"})
                b.write(method="verified", params={"challenge": b.read()["challenge"], "active": True})
                control = b.read()["control"]
                args = dict(thread=thread, to_message=msg["message"], kind="answer", text="early")
                b.write(method="reply", params=args, tag="reply")
                b.write(method="thread_status", params={"thread": thread}, tag="barrier")
                self.assertEqual(b.read()["tag"], "barrier")
                if outcome == "close":
                    b.write(method="thread_control", params={"thread": thread, "action": "close"})
                b.write(method="continued", params={"thread": thread, "control": control,
                                                     "status": "delivered" if outcome == "close" else outcome})
                result = a.read()
                reply = b.read()
                self.assertEqual(reply["tag"], "reply")
                if outcome == "delivered":
                    self.assertEqual(result["state"], "open")
                    self.assertEqual(reply["status"], "accepted")
                    self.assertEqual(self.accept(a)["text"], "early")
                    self.assertEqual(a.call("thread_status", thread=thread)["next"], a.id)
                else:
                    self.assertIn("error", result)
                    self.assertIn("error", reply)
                    self.assertEqual(a.read()["message"], msg["message"])
                    self.assertEqual(a.call("thread_status", thread=thread)["message"], msg["message"])

    def test_resume_requires_notification_acceptance(self):
        a, b = self.screen("a"), self.screen("b")
        thread, _ = self.pause_at_limit(a, b)
        for outcome, delivery, state in (("reject", "undelivered", "paused"),
                                         ("unknown", "unknown", "closed")):
            a.write(method="thread_control", params={"thread": thread, "action": "resume"})
            b.write(method="verified", params={"challenge": b.read()["challenge"], "active": True})
            notification = b.read()
            self.assertEqual(b.call("thread_status", thread=thread)["state"], "paused")
            b.write(method="continued", params={"thread": thread, "control": notification["control"],
                                                "status": outcome})
            self.assertIn("error", a.read())
            for screen in (a, b):
                notice = screen.read()
                self.assertEqual((notice["resume_delivery"], notice["state"]), (delivery, state))
                self.assertEqual(notice["delivery"], "delivered")

    def test_pause_and_resume_only_by_parties(self):
        a, b, c = self.screen("a"), self.screen("b"), self.screen("c")
        thread, msg = self.pause_at_limit(a, b)
        self.assertIn("error", b.call("reply", thread=thread, to_message=msg["message"], kind="question", text="next"))
        self.assertIn("error", c.call("thread_control", thread=thread, action="resume"))
        b.proc.stdin.close()
        self.assertEqual(a.read()["state"], "disconnected")
        b = self.screen("b", proof=b.proof)
        self.assertIn("error", b.call("reply", thread=thread, to_message=msg["message"],
                                      kind="question", text="next"))
        self.assertIn("error", a.resume(thread, b, available=False))
        self.assertEqual(a.resume(thread, b)["state"], "open")
        self.assertEqual(b.notification["to"], b.id)
        for _ in range(8):
            b.call("reply", thread=thread, to_message=msg["message"], kind="answer", text="next")
            msg = self.accept(a)
            a, b = b, a
        self.assertEqual(a.read()["state"], "paused")

    def test_close_during_handoff_is_unknown(self):
        a, b = self.screen("a"), self.screen("b")
        result = a.call("send_message", to=b.id, subject="s", text="start")
        offer = b.read()
        b.write(method="ready", params={"message": offer["message"]})
        b.read()
        a.write(method="thread_control", params={"thread": result["thread"], "action": "close"})
        self.assertEqual(b.read()["delivery"], "unknown")
        b.write(method="delivered", params={"message": offer["message"]})
        self.assertIn("error", b.read())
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
