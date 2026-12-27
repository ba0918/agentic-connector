"""Local ACP fixture: stdout is reserved for JSON-RPC."""
import json
import sys
import signal
from pathlib import Path

name, *flags = sys.argv[1:]
session = "session-" + name
archive = Path(session)
if "signal" in flags:
    def finished(*_):
        Path("done").write_text("done")
        sys.exit()
    signal.signal(signal.SIGTERM, finished)


def send(**data):
    print(json.dumps(dict(jsonrpc="2.0", **data)), flush=True)


def update(kind, text):
    send(method="session/update", params=dict(sessionId=session,
         update=dict(sessionUpdate=kind, content=dict(type="text", text=text))))


codex = dict(model="gpt-6.2-astra", level="low")


def codex_options():
    def select(key, category, current, *values):
        return dict(id=key, category=category, type="select", currentValue=current,
                    options=[dict(value=value) for value in values])
    return [select("fast-mode", None, "off", "off", "on"),
            select("collaboration_mode", None, "default", "default"),
            select("mode", "mode", "read-only", "read-only"),
            select("model", "model", codex["model"], "gpt-6.3-astra", "gpt-6.2-astra"),
            select("reasoning_effort", "thought_level", codex["level"], "low", "medium", "high")]


def codex_session():
    """Models, modes and options as codex-acp 2.16.1 reports them."""
    return dict(models=dict(currentModelId="{model}[{level}]".format(**codex),
                            availableModels=[dict(modelId=f"{model}[{level}]")
                                             for model in ("gpt-6.2-astra", "gpt-6.3-astra")
                                             for level in ("low", "high")]),
                modes=dict(currentModeId="read-only"), configOptions=codex_options())


def claude_session(model, *offered):
    """Options as claude-agent-acp reports them: no `models` field."""
    return dict(configOptions=[dict(id="model", category="model", type="select", currentValue=model,
                                    options=[dict(value=value) for value in offered])])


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
    if "claude" in flags and msg["method"] in (
            "session/set_config_option", "session/set_model", "session/prompt"):
        with open("requests-" + name, "a") as out:
            out.write(json.dumps([msg["method"], params]) + "\n")
    match msg["method"]:
        case "session/cancel":
            assert params["sessionId"] == session
            if "ask-on-stop" in flags:
                Path("stop-choices").write_text(authorize())
            if "progress-fault" in flags:
                Path("agentic-connector").chmod(0o700)
                update("agent_message_chunk", "-during-cancel")
            if "storage-outage" in flags:
                if "redirect" in flags:
                    Path("agentic-connector").unlink()
                Path("offline").rename("agentic-connector")
            Path("cancel-" + name).write_text(session)
            if "ignore" in flags:
                break
            if "contradictory-stop" in flags:
                send(id=pending, error=dict(code=-32603, message="stop failed"),
                     result=dict(stopReason="cancelled"))
                continue
            send(id=pending, result=dict(stopReason="cancelled"))
            continue
        case "initialize":
            if "unscoped" in flags:
                send(id=0, method="session/request_permission", params=dict(
                    toolCall=dict(toolCallId="0", title="read", kind="read"),
                    options=[dict(optionId="no", kind="reject_once", name="Reject")]))
                assert json.loads(input())["result"]["outcome"]["optionId"] == "no"
                send(method="session/update", params=dict(update=dict(
                    sessionUpdate="agent_message_chunk", content=dict(type="text", text="stray"))))
            if "initializing" in flags:
                Path("initializing").write_text("ready")
                continue
            result = dict(protocolVersion=1, agentCapabilities={"loadSession": "unsupported" not in flags})
        case "session/load":
            if "ask-load" in flags:
                Path("loading").touch()
                authorize()
            if "stall-load" in flags or "pause-load" in flags:
                if "stall-load" in flags:
                    signal.signal(signal.SIGTERM, signal.SIG_IGN)
                Path("loading").write_text("ready")
                continue
            if params["sessionId"] != session or not archive.exists():
                send(id=msg["id"], error=dict(code=-32602, message="gone"))
                continue
            update("user_message_chunk", archive.read_text())
            update("agent_message_chunk", name)
            if "large-history" in flags:
                for _ in range(5):
                    update("agent_message_chunk", "x" * (1 << 20))
            result = dict(models=dict(currentModelId="m", availableModels=[]))
            if "codex" in flags:
                result = codex_session()
            if "claude" in flags:
                # Loading resets the model to the default unless it is kept.
                offered = ["default"] if "unoffered" in flags else ["default", "opus"]
                result = claude_session("opus" if "kept" in flags else "default", *offered)
            if "invalid-load" in flags:
                result = json.loads(flags[flags.index("invalid-load") + 1])
            if "mode-only" in flags:
                send(method="session/update", params=dict(sessionId=session, update=dict(
                    sessionUpdate="config_option_update",
                    configOptions=[dict(id="model", category="model", currentValue="other")])))
                result = dict(configOptions=[dict(id="mode", category="mode", currentValue="ask")])
        case "session/set_config_option" | "session/set_model" if "codex" in flags:
            with open("switches-" + name, "a") as out:
                out.write(json.dumps([msg["method"], params]) + "\n")
            if msg["method"] == "session/set_model":
                target = params["modelId"].removesuffix("]").split("[")
                accepted = len(target) == 2
            else:
                target = [params["value"]]
                accepted = params["configId"] == "model" and target[0] in ("gpt-6.3-astra", "gpt-6.2-astra")
            if "fixed" in flags or not accepted:
                send(id=msg["id"], error=dict(code=-32602, message="Invalid params"))
                continue
            if "unchanged" not in flags:
                codex.update(zip(("model", "level"), target))
            result = dict(configOptions=codex_options())
            if msg["method"] == "session/set_model":
                if "silent" not in flags:
                    send(method="session/update", params=dict(sessionId=session, update=dict(
                        sessionUpdate="config_option_update", **result)))
                result = {}
        case "session/set_config_option" | "session/set_model" if "claude" in flags:
            if msg["method"] == "session/set_model":
                send(id=msg["id"], error=dict(code=-32601, message="Method not found"))
                continue
            if "fixed" in flags or params["configId"] != "model" or params["value"] != "opus":
                send(id=msg["id"], error=dict(code=-32602, message="Invalid params"))
                continue
            result = {} if "silent" in flags else claude_session(
                "default" if "unchanged" in flags else "opus", "default", "opus")
        case "session/set_config_option":
            assert params["sessionId"] == session
            assert params["configId"] == flags[flags.index("select") + 1]
            assert params["value"] == flags[flags.index("select") + 2]
            if "fixed" in flags:
                send(id=msg["id"], error=dict(code=-32602, message="unsupported"))
                continue
            result = json.loads(flags[flags.index("select") + 3])
            if "notify" in flags:
                send(method="session/update", params=dict(sessionId=session, update=dict(
                    sessionUpdate="config_option_update",
                    configOptions=json.loads(flags[flags.index("notify") + 1]))))
        case "session/set_model":
            if "fixed" in flags:
                send(id=msg["id"], error=dict(code=-32601, message="unsupported"))
                continue
            Path("model").write_text(params["modelId"])
            if "silent" not in flags:
                selected = "m" if "unchanged" in flags else params["modelId"]
                send(method="session/update", params=dict(sessionId=session, update=dict(
                    sessionUpdate="config_option_update",
                    configOptions=[dict(id="model", category="model", currentValue=selected)])))
            result = {}
        case "session/new":
            assert params["cwd"] == str(Path.cwd())
            if "before-prompt" in flags:
                Path("prepared").write_text("ready")
                Path("deliver").read_text()
            result = dict(sessionId=session)
            if "contradict" in flags:
                result["configOptions"] = [dict(id="model", category="model", currentValue="m")]
            if "missing" not in flags:
                result["models"] = dict(currentModelId="other" if "wrong" in flags else "m",
                                        availableModels=[])
            if "codex" in flags:
                result.update(codex_session())
            if "claude" in flags:
                del result["models"]
                result.update(claude_session("opus", "default", "opus"))
            if "model-report" in flags:
                result.update(json.loads(flags[flags.index("model-report") + 1]))
        case "session/prompt":
            assert params["sessionId"] == session
            text = params["prompt"][0]["text"]
            archive.write_text(text)
            if "count" in flags:
                with open("deliveries", "a") as out:
                    out.write("1")
            if "duplicate-permission" in flags:
                field = flags[flags.index("duplicate-permission") + 1]
                request = json.dumps(dict(jsonrpc="2.0", id=77, method="session/request_permission",
                    params=dict(sessionId=session, toolCall=dict(toolCallId="task"),
                                options=[dict(optionId="yes", kind="allow_once", name="Allow")])))
                print(request.replace(f'"{field}":', f'"{field}":"other","{field}":'), flush=True)
                choice = json.loads(input())["result"]["outcome"]
                update("agent_message_chunk", choice.get("optionId", "cancelled"))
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
            if "progress-fault" in flags:
                Path("agentic-connector").chmod(0o500)
                pending = msg["id"]
                update("agent_message_chunk", "before-cancel")
                continue
            if "storage-outage" in flags:
                Path("agentic-connector").rename("offline")
                if "redirect" in flags:
                    Path("agentic-connector").symlink_to(
                        Path.cwd().parent / "account/.local/state/agentic-connector/activity-quota")
                pending = msg["id"]
                update("agent_message_chunk", "fragment")
                continue
            if "wait" in flags:
                pending = msg["id"]
                update("agent_message_chunk", "private-fragment")
                if "gate" in flags:
                    Path("ready-" + name).write_text("ready")
                continue
            if "hold" in flags and text.startswith("task-"):
                update("agent_message_chunk", "partial-private")
                Path("ready").write_text("ready")
                continue
            if "pause-answer" in flags:
                update("agent_message_chunk", "prefix-")
                Path("finish").read_text()
            if "drop" in flags:
                break
            if "oversize" in flags:
                update("agent_message_chunk", "x" * (16 * 1024 * 1024))
            if "large-answer" in flags:
                pending = msg["id"]
                for _ in range(5):
                    update("agent_message_chunk", "x" * (1 << 20))
            if "empty" not in flags:
                update("agent_message_chunk", authorize() if "ask" in flags else name)
            result = dict(stopReason=next((f for f in flags if f in (
                "max_tokens", "max_turn_requests", "refusal", "unrecognized")), "end_turn"))
    send(id=msg["id"], result=result)
