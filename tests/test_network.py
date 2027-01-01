import os
import signal
import socket
import subprocess
from tests.messaging_support import MessagingCase


class Network(MessagingCase):
    def setUp(self):
        super().setUp()
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.address = f"127.0.0.1:{s.getsockname()[1]}"
        self.start = ["hub", "start", "--listen", self.address, "--name", "desk"]

    def machine(self, name):
        self.env["HOME"] = str(self.root / name)
        self.env["XDG_CONFIG_HOME"] = str(self.root / name / ".config")
        passwd = self.root / f"passwd-{name}"
        passwd.write_text((self.root / "passwd").read_text().replace(
            f"{self.root}/account", f"{self.root}/{name}/account"))
        self.sandbox[self.sandbox.index("/etc/passwd")-1] = str(passwd)
        return self.root / name / ".config/agentic-connector/network"

    def command(self, *args, data="", success=True):
        p = subprocess.run(self.sandbox + self.cli + list(args), cwd=self.work, env=self.env,
                           text=True, input=data, capture_output=True)
        self.assertEqual(p.returncode == 0, success, p.stderr)
        return p.stdout + p.stderr

    def launch(self, consent="yes\n"):
        self.machine("desk")
        p = subprocess.Popen(self.sandbox + self.cli + self.start, cwd=self.work, env=self.env,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, start_new_session=True)
        self.addCleanup(p.stdout.close)
        self.addCleanup(p.wait)
        self.addCleanup(self.stop, p)
        p.stdin.write(consent)
        p.stdin.close()
        self.assertEqual(p.stdout.readline().strip(), f"Hub: {self.address} (desk)")
        return p

    def stop(self, p):
        if p.poll() is None:
            os.killpg(p.pid, signal.SIGTERM)
            p.wait()
        p.stdout.read()

    def invite(self, name):
        self.machine("desk")
        return self.run_cli("hub", "invite", name).removeprefix("招待: ") + "\n"

    def join(self, name):
        invitation = self.invite(name)
        path = self.machine(name)
        result = self.command("network", "join", data=invitation + "yes\n")
        self.assertIn(f"登録完了: {name}", result)
        self.assertNotIn(invitation.strip(), result)
        return path

    def test_consent_registration_restart_and_revocation(self):
        desk = self.machine("desk")
        self.command(*self.start, data="no\n", success=False)
        self.assertFalse((desk / "hub.json").exists())
        hub = self.launch()
        self.command(*self.start, success=False)
        invitation = self.invite("phone")
        self.command("hub", "invite", "phone", success=False)
        phone = self.machine("phone")
        self.command("network", "join", data=invitation+"no\n", success=False)
        self.assertFalse((phone / "node.json").exists())
        self.command("network", "join", data=invitation+"yes\n")
        for path in [phone / "node.json", desk / "hub.json"]:
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.machine("other")
        self.command("network", "join", data=invitation+"yes\n", success=False)
        self.stop(hub)
        self.launch("")
        self.machine("phone")
        self.assertIn(" connected", self.run_cli("network", "status"))
        self.machine("desk")
        self.run_cli("hub", "revoke", "phone")
        self.machine("phone")
        self.assertIn("revoked", self.run_cli("network", "status"))
        self.run_cli("network", "leave")
        self.assertFalse((phone / "node.json").exists())

    def find(self, screen, machine):
        for _ in range(100):
            peers = screen.call("peers")["items"]
            for item in peers:
                if item.get("machine") == machine:
                    return item["id"]
            self.run_cli("network", "status")
        self.fail(f"Missing {machine}")

    def test_route_and_record_at_each_endpoint(self):
        self.launch()
        hub = self.screen("same")
        self.join("phone")
        a = self.screen("same")
        self.join("tablet")
        b = self.screen("same", self.root)
        self.find(b, "desk")
        dest = self.find(a, "tablet")
        self.find(hub, "phone")
        self.find(hub, "tablet")
        msg = a.call("send_message", to=dest, subject="private-title", text="private-body")
        self.assertEqual(msg["status"], "accepted")
        key = msg["thread"]
        self.assertEqual(a.call("thread_status", thread=key)["delivery"], "pending")
        self.assertIn("error", hub.call("thread_control", thread=key, action="close"))
        data = self.accept(b)
        self.assertEqual(data["sender"]["machine"], "phone")
        self.assertEqual(data["to"], b.id)
        self.assertEqual(data["text"], "private-body")
        self.assertIn("error", a.call("reply", thread=key, to_message=msg["message"],
                                      kind="question", text="wrong"))
        self.assertEqual(b.call("reply", thread=key, to_message=msg["message"],
                                kind="answer", text="response")["status"], "accepted")
        self.assertEqual(self.accept(a)["text"], "response")
        self.assertEqual(a.call("thread_control", thread=key, action="close")["state"], "closed")
        for s in (a, b):
            self.assertEqual(s.read()["state"], "closed")
        ids = []
        for name, s, own, other in [("phone", a, self.work, self.root), ("tablet", b, self.root, self.work)]:
            self.machine(name)
            archive = s.call("thread_status", thread=key)["activity_id"]
            ids.append(archive)
            output = self.run_cli("show", archive)
            for value in ["private-body", "response", "phone", "tablet"]:
                self.assertIn(value, output)
            rpc = self.connect()
            self.assertEqual(rpc("activities")["locations"], [str(own)])
            self.assertEqual(rpc("activity", cwd=str(other), id=archive)["error"], "not_found")
            self.run_cli("prune", "--cwd", str(other), "--apply")
            self.assertEqual(len(rpc("activity", cwd=str(own), id=archive)["items"]), 2)
            self.run_cli("prune", "--id", archive, "--apply")
            self.assertFalse(s.call("thread_status", thread=key)["recorded"])
        self.assertNotEqual(*ids)
        self.machine("desk")
        self.assertEqual(self.run_cli("list"), "")
        for path in (self.root / "desk").rglob("*"):
            if path.is_file():
                self.assertNotIn(b"private-body", path.read_bytes())
