"""Local interactive agy stand-in. The TUI owns MCP, title and shell children."""
import json
import os
from pathlib import Path
import subprocess
import sys


home = Path.home() / ".gemini"
config = json.loads((home / "config/mcp_config.json").read_text())
entry = config["mcpServers"]["agentic-message"]["args"][0]
title = json.loads((home / "antigravity-cli/settings.json").read_text())["title"]["command"]


def switch(session):
    data = dict(conversation_id=session, conversation_title="test", cwd=os.getcwd())
    subprocess.run(["sh", "-c", title], input=json.dumps(data), text=True, check=True)


def request(method, **params):
    print(json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)),
          file=server.stdin, flush=True)
    return json.loads(server.stdout.readline())["result"]


def peers(session):
    meta = {"antigravity.google/conversation_id": session,
            "antigravity.google/root_conversation_id": "main"}
    return json.loads(request("tools/call", name="peers", _meta=meta)["content"][0]["text"])


with subprocess.Popen(["node", entry], stdin=-1, stdout=-1, text=True) as server:
    request("initialize", protocolVersion="2025-06-18")
    switch("main")
    env = dict(os.environ, ANTIGRAVITY_CONVERSATION_ID="main",
               ANTIGRAVITY_ROOT_CONVERSATION_ID="main", ANTIGRAVITY_AGENTAPI_EXE=sys.argv[1])
    subprocess.run(["node", entry, "join"], env=env, check=True, stdout=subprocess.DEVNULL)
    print(json.dumps([peers("child"), peers("main")]), flush=True)
    input()
    switch("another")
    print(json.dumps(peers("main")), flush=True)
    server.stdin.close()
