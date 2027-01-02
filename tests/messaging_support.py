import hmac
import json
import os
import subprocess
from pathlib import Path
from select import select
from time import monotonic
from tests.support import Sandbox


class Screen:
    def __init__(self, proc):
        self.proc = proc
        self.buffer = bytearray()

    def write(self, **data):
        print(json.dumps(data), file=self.proc.stdin, flush=True)

    def read(self):
        deadline = monotonic() + 10
        while True:
            while b"\n" not in self.buffer:
                remaining = deadline - monotonic()
                if remaining <= 0 or not select([self.proc.stdout], [], [], remaining)[0]:
                    raise TimeoutError("No complete relay event within 10 seconds")
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    raise EOFError("Relay disconnected before the expected event")
                self.buffer.extend(chunk)
            line, _, self.buffer = self.buffer.partition(b"\n")
            item = json.loads(line)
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


class MessagingCase(Sandbox):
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
            config = Path(self.env.get("CLAUDE_CONFIG_DIR", self.env["HOME"])) / ".claude.json"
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

    def accept(self, receiver):
        offer = receiver.read()
        self.assertEqual(offer["event"], "offer")
        prepare = receiver.call("prepare", message=offer["message"])
        self.assertEqual(prepare["event"], "prepare")
        self.assertNotIn("text", prepare)
        data = receiver.call("ready", message=prepare["message"])
        self.assertEqual(data["message"], offer["message"])
        self.assertEqual(receiver.call("delivered", message=data["message"])["delivery"], "delivered")
        return data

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
