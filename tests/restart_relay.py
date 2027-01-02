"""Run both versions inside the same isolated account."""
import os
import pwd
from pathlib import Path
import subprocess
import sys

from tests.messaging_support import MessagingCase


def check(root, current, previous=None):
    case = MessagingCase()
    case.root = Path(root)
    case.assertEqual(Path(pwd.getpwuid(os.getuid()).pw_dir), case.root / "account")
    case.assertEqual(Path.home(), case.root)
    case.work = case.root / "work"
    case.env = os.environ.copy()
    case.sandbox = []
    case.cli = [previous or current]
    try:
        first = case.screen("a")
        cmd = [current, "messaging", "restart"]
        cancel = subprocess.run(cmd, input="no\n", text=True, capture_output=True)
        case.assertIn("threads", cancel.stderr)
        case.assertEqual(first.call("peers")["items"], [])
        with subprocess.Popen(cmd + ["--yes"], text=True, stdout=subprocess.PIPE) as restart:
            first.proc.wait(5)
            back = case.screen("a", proof=first.proof)
            case.assertNotEqual(first.id, back.id)
            output, _ = restart.communicate(timeout=5)
            case.assertEqual(restart.returncode, 0)
            case.assertIn("Restarted", output)
            case.assertEqual(back.call("peers")["self"], {"product": "opencode"})
    finally:
        case.doCleanups()


if __name__ == "__main__":
    check(*sys.argv[1:])
