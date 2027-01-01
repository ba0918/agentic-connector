"""Run a disposable two-machine smoke test. Build with --bundle FILE.

Copy the resulting zipapp to the client, then run it there with
--ssh user@host --remote-script /path/to/check.pyz --remote-bin /path/to/bin
--listen HOST_IP --binary /local/path/to/bin. Omit --ssh for loopback.
Both Linux machines need Python 3.9+ and bubblewrap with working user namespaces.
"""
import argparse
import hashlib
import ipaddress
import os
from pathlib import Path
import shlex
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import zipfile


def bundle(output):
    root = Path(__file__).resolve().parents[1]
    with zipfile.ZipFile(output, "x", zipfile.ZIP_DEFLATED) as archive:
        archive.write(__file__, "__main__.py")
        for name in ("__init__", "support", "messaging_support"):
            path = f"tests/{name}.py"
            archive.write(root / path, path)


def port_for(address):
    for port in range(18700, 18710):
        with socket.socket() as sock:
            try:
                sock.bind((address, port))
            except OSError:
                continue
            return f"{address}:{port}"
    raise RuntimeError(f"Cannot bind {address}:18700–18709")


def check(value, step):
    if not value:
        raise RuntimeError(step)


def progress(message):
    print(message, file=sys.stderr, flush=True)


def remote_command(args):
    cmd = ["python3", args.remote_script or sys.argv[0], "--hub",
           "--listen", str(args.listen), "--binary", args.remote_bin or args.binary]
    if args.ssh:
        return ["ssh", "-T", "-o", "ConnectTimeout=10", "--", args.ssh, shlex.join(cmd)]
    return cmd


def hub(case, args, digest):
    address = port_for(str(args.listen))
    with subprocess.Popen(case.sandbox + case.cli + [
            "hub", "start", "--listen", address, "--name", "desk"],
            cwd=case.work, env=case.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, start_new_session=True) as server:
        try:
            server.stdin.write("yes\n")
            server.stdin.close()
            check(server.stdout.readline().strip() == f"Hub: {address} (desk)", "Hub startup")
            screen = case.screen("desk")
            progress(f"Hub: {address}")
            # Older builds use a localized label before the same base64 token.
            _, separator, invitation = case.run_cli("hub", "invite", "client").partition(": ")
            check(separator and invitation and not any(c.isspace() for c in invitation),
                  "Unexpected invitation format")
            print(digest, invitation, flush=True)
            check(sys.stdin.readline() == "ready\n", "Client not ready")
            incoming = case.accept(screen)
            check(incoming["sender"]["machine"] == "client" and incoming["text"] == "ping",
                  "Hub did not receive ping")
            key = incoming["thread"]
            reply = screen.call("reply", thread=key, to_message=incoming["message"],
                                kind="answer", text="pong")
            check(reply.get("status") == "accepted", "Reply rejected")
            verify_close(case, screen, key, "Hub")
            check(sys.stdin.readline() == "done\n", "Client did not finish")
        finally:
            if server.poll() is None:
                os.killpg(server.pid, signal.SIGTERM)


def verify_close(case, screen, key, side):
    event = screen.read()
    check(event.get("thread") == key and event.get("state") == "closed", "Closure notice")
    status = screen.call("thread_status", thread=key)
    check(status.get("delivery") == "delivered", "Delivery not confirmed")
    record = case.run_cli("show", status["activity_id"])
    check("ping" in record and "pong" in record, "Incomplete local activity")
    progress(f"OK ({side}): closed, delivered, ping + pong in local activity")


def client(case, args, digest):
    with subprocess.Popen(remote_command(args), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as remote:
        try:
            fingerprint, _, invite = remote.stdout.readline().strip().partition(" ")
            check(invite and fingerprint == digest, "Hub failed or binary SHA-256 differs")
            join = subprocess.run(case.sandbox + case.cli + ["network", "join"],
                                  input=invite + "\nyes\n", text=True, capture_output=True,
                                  cwd=case.work, env=case.env, timeout=15)
            check(join.returncode == 0, f"Join failed; check reachability of {args.listen}:18700–18709")
            screen = case.screen("client")
            deadline = time.monotonic() + 15
            while True:
                peers = screen.call("peers")["items"]
                dest = next((p["id"] for p in peers if p.get("machine") == "desk"), None)
                if dest:
                    break
                check(time.monotonic() < deadline, "Hub screen missing")
                time.sleep(0.1)
            progress("OK: matching binaries, registration, peer discovery")
            print("ready", file=remote.stdin, flush=True)
            sent = screen.call("send_message", to=dest, subject="network smoke", text="ping")
            check(sent.get("status") == "accepted", "Proposal rejected")
            key = sent["thread"]
            answer = case.accept(screen)
            check(answer["thread"] == key and answer["text"] == "pong"
                  and answer["sender"]["machine"] == "desk", "Reply mismatch")
            screen.call("thread_control", thread=key, action="close")
            verify_close(case, screen, key, "client")
            print("done", file=remote.stdin, flush=True)
            check(remote.wait(timeout=15) == 0, "Hub verification failed")
            case.run_cli("network", "leave")
        finally:
            remote.stdin.close()
            if remote.poll() is None:
                try:
                    remote.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    remote.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle")
    parser.add_argument("--binary", default="target/release/agentic-connector")
    parser.add_argument("--listen", type=ipaddress.IPv4Address, default="127.0.0.1")
    parser.add_argument("--ssh")
    parser.add_argument("--remote-script")
    parser.add_argument("--remote-bin")
    parser.add_argument("--hub", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.bundle:
        return bundle(args.bundle)
    if args.ssh and not (args.remote_script and args.remote_bin):
        parser.error("--ssh requires --remote-script and --remote-bin")
    if args.hub and sys.stdout.isatty():
        parser.error("--hub is an internal operation; run the client instead")
    if args.listen.is_unspecified:
        parser.error("Specify a single interface address")
    check(shutil.which("bwrap"), "Install bubblewrap (sudo apt install bubblewrap)")
    if not zipfile.is_zipfile(sys.argv[0]):
        sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
    from tests.messaging_support import MessagingCase

    binary = Path(args.binary).resolve(strict=True)
    if not args.ssh:
        args.remote_script = str(Path(args.remote_script or sys.argv[0]).resolve())
        args.remote_bin = str(Path(args.remote_bin or binary).resolve())
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    os.environ["CONNECTOR"] = str(binary)
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        os.chdir(root)
        case = MessagingCase()
        try:
            case.setUp()
            signal.alarm(90)
            case.run_cli("--version")
            (hub if args.hub else client)(case, args, digest)
        finally:
            case.doCleanups()
            os.chdir("/tmp")
    if not args.hub:
        progress("PASS: bidirectional network smoke test")


if __name__ == "__main__":
    main()
