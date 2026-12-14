import json
from pathlib import Path
import shutil
import subprocess
import sys
import unittest

from tests.messaging_support import MessagingCase


@unittest.skipUnless(shutil.which("node"), "agy messaging requires node")
class Agy(MessagingCase):
    def test_delivery_requires_product_ack_and_current_main(self):
        sender = self.screen("local")
        self.run_cli("messaging", "enable", "agy")
        api = self.work / "fake-agy"
        api.write_text("""#!/usr/bin/python3
import json, sys
assert sys.argv[1:4] == ["agentapi", "send-message", "main"]
print(json.dumps({"response": {"sendMessage": {"recipientId": "wrong", "content": sys.argv[4]}}}))
""")
        api.chmod(0o700)
        env = dict(self.env, PATH=str(Path(shutil.which("node")).parent) + ":" + self.env["PATH"])
        peer = Path(__file__).with_name("agy_peer.py").resolve()
        with subprocess.Popen(self.sandbox + [sys.executable, peer, api], env=env,
                              cwd=self.work, stdin=-1, stdout=-1, text=True) as proc:
            child, main = json.loads(proc.stdout.readline())
            self.assertEqual(child, {"error": "unknown_caller"})
            self.assertEqual(main["items"][0]["id"], sender.id)
            agy, = sender.call("peers")["items"]
            self.assertEqual(agy["product"], "agy")
            sender.call("send_message", to=agy["id"], subject="test", text="hello")
            self.assertEqual(sender.read()["delivery"], "unknown")
            print("switch", file=proc.stdin, flush=True)
            self.assertEqual(json.loads(proc.stdout.readline()), {"error": "unknown_caller"})
        self.assertEqual(sender.call("peers")["items"], [])
