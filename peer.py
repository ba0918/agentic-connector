"""Local ACP fixture: stdout is reserved for JSON-RPC."""
import json
import sys
from pathlib import Path

name, *flags = sys.argv[1:]
session = "session-" + name
archive = Path(session)


def send(**data):
    print(json.dumps(dict(jsonrpc="2.0", **data)), flush=True)


def update(kind, text):
    send(method="session/update", params=dict(sessionId=session,
         update=dict(sessionUpdate=kind, content=dict(type="text", text=text))))


def authorize():
    choices = []
    for i, kind in enumerate(["read", "edit", "execute"]):
        options = ["allow_always", "reject_once"]
        if i < 2:
            options.append("allow_once")
        send(id=i, method="session/request_permission", params=dict(
            sessionId=session, toolCall=dict(toolCallId=str(i), title=kind, kind=kind),
            options=[dict(optionId=k, kind=k, name=k) for k in options]))
        choices.append(json.loads(input())["result"]["outcome"]["optionId"])
    return ",".join(choices)


for line in sys.stdin:
    msg = json.loads(line)
    params = msg["params"]
    match msg["method"]:
        case "initialize":
            result = dict(protocolVersion=1, agentCapabilities={"loadSession": True})
        case "session/new":
            assert params["cwd"] == str(Path.cwd())
            result = dict(sessionId=session)
            if "missing" not in flags:
                result["models"] = dict(currentModelId="other" if "wrong" in flags else "m",
                                        availableModels=[])
        case "session/prompt":
            assert params["sessionId"] == session
            text = params["prompt"][0]["text"]
            archive.write_text(text)
            if "barrier" in flags:
                with open("gate", "r" if name == "first" else "w") as gate:
                    if name == "first":
                        gate.read()
                    else:
                        Path(name).write_text(text)
                        update("agent_message_chunk", "second")
                        send(id=msg["id"], result=dict(stopReason="end_turn"))
                        continue
            Path(name).write_text(text)
            if "drop" in flags:
                break
            if "empty" not in flags:
                update("agent_message_chunk", authorize() if "ask" in flags else name)
            result = dict(stopReason="end_turn")
    send(id=msg["id"], result=result)
