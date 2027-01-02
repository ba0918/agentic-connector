import hmac
import json
import subprocess
import sys
from pathlib import Path
from tests.messaging_support import MessagingCase


class MessagingViews(MessagingCase):
    def test_restart_without_relay_does_not_start_one(self):
        self.assertIn("not running", self.run_cli("messaging", "restart", "--yes"))
        self.assertFalse(list(self.root.rglob("relay.sock")))

    def test_restart_requires_consent_and_waits_for_reconnection(self):
        # Sibling user namespaces cannot inspect each other's /proc/PID/exe.
        subprocess.run(self.sandbox + [sys.executable, "-m", "tests.restart_relay",
                                       str(self.root)] + self.cli, env=self.env,
                       cwd=Path(__file__).resolve().parents[1], check=True)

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
