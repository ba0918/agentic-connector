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
