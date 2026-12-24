"""Local Codex stand-in. Its process has the command line of the daemon that
owns interactive sessions, or of `codex exec`, and starts hooks and the MCP
server the way Codex does."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib


home = Path(os.environ["CODEX_HOME"])
config = tomllib.loads((home / "config.toml").read_text())["mcp_servers"]["agentic-message"]
hooks = json.loads((home / "hooks.json").read_text())["hooks"]
# Codex might pass only a few variables to MCP servers besides the configured
# ones. As a precaution, give them no others.
reduced = {name: os.environ[name] for name in ("HOME", "PATH")}
servers = []


def screen():
    servers.append(subprocess.Popen(
        ["sh", "-c", '"$@"; exit', "wrapper", config["command"], *config["args"]],
        env=reduced | config["env"], stdin=-1, stdout=-1, text=True))


def close(server):
    server.stdin.close()
    server.wait()


def close_owner(child):
    # The connector's process is the child of its wrapper.
    stat = Path(f"/proc/{child}/stat").read_text()
    wrapper = int(stat.rpartition(")")[2].split()[1])
    owner, = [server for server in servers if server.pid == wrapper]
    servers.remove(owner)
    close(owner)


def hook(**event):
    for group in hooks[event["hook_event_name"]]:
        for item in group["hooks"]:
            subprocess.run(["sh", "-c", item["command"]], input=json.dumps(event), text=True,
                           check=True, timeout=item["timeout"])


def call(name, arguments, meta, index=0):
    server = servers[index]
    print(json.dumps(dict(jsonrpc="2.0", id=1, method="tools/call",
                          params=dict(name=name, arguments=arguments, _meta=meta))),
          file=server.stdin, flush=True)
    return json.loads(json.loads(server.stdout.readline())["result"]["content"][0]["text"])


ACTIONS = {"hook": lambda event: hook(**event), "call": lambda args: call(*args),
           "screen": lambda _: screen(), "close_owner": close_owner,
           "close": lambda index: close(servers.pop(index))}
screen()
print(json.dumps(sys.orig_argv), flush=True)
for line in sys.stdin:
    (action, value), = json.loads(line).items()
    print(json.dumps(ACTIONS[action](value)), flush=True)
for server in servers:
    close(server)
