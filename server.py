import asyncio
import json
import sys

from registry import Registry, REGISTER, TEXT, BOOL, obj, valid
from delegate import delegate
from quota import quota
from records import Records
from storage import directory

JOB = obj("prompt", name=TEXT, profile=TEXT, prompt=TEXT, id=TEXT, model=TEXT,
          continue_unknown=BOOL)

TOOLS = {
    "register": ("Register an ACP agent for user or connected project. Set update=true "
                 "to replace conflicts. allow_unverified permits missing model reports only.", REGISTER),
    "agents": ("List effective agents and their launch profiles.", obj()),
    "quota": ("Check remaining quota by period and shared profiles before choosing reviewers.", obj()),
    "consultations": ("List consultations for cwd with Unix timestamps.", obj("cwd", cwd=TEXT)),
    "history": ("Load messages from the original agent without sending a prompt.",
                obj("cwd id", cwd=TEXT, id=TEXT, profile=TEXT)),
    "delegate": ("Run jobs concurrently in an existing absolute cwd. New: name, profile, prompt. "
                 "Resume: id, prompt; explicitly specify profile and/or model to accept changes, "
                 "continue_unknown=true only after checking the workspace. Results in input order.",
                 obj("cwd subject jobs", cwd=TEXT, subject=TEXT,
                     jobs=dict(type="array", minItems=1, items=JOB))),
}


async def call(registry, name, arguments):
    if name not in TOOLS or not valid(arguments, TOOLS[name][1]):
        return {"error": "invalid_arguments"}
    if name == "register":
        return registry.register(**arguments)
    if name == "quota":
        return await quota(registry.agents())
    if name == "delegate":
        return await delegate(registry.agents(), **arguments)
    if name == "consultations":
        return Records().list(directory(arguments["cwd"]))
    if name == "history":
        args = arguments.copy()
        return (await delegate(registry.agents(), args.pop("cwd"), "", [args], history=True))[0]
    return list(registry.agents().values())


async def respond(registry, request):
    response = {"jsonrpc": "2.0", "id": request["id"]}
    params = request.get("params", {})
    try:
        match request.get("method"):
            case "initialize":
                version = params.get("protocolVersion")
                if version not in ("2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"):
                    version = "2025-06-18"
                result = dict(protocolVersion=version, capabilities={"tools": {}},
                              serverInfo=dict(name="agentic-connector", version="1"))
            case "ping":
                result = {}
            case "tools/list":
                result = {"tools": [dict(name=k, description=d, inputSchema=s)
                                    for k, (d, s) in TOOLS.items()]}
            case "tools/call":
                value = await call(registry, params["name"], params.get("arguments", {}))
                result = dict(content=[dict(type="text", text=json.dumps(value, ensure_ascii=False))],
                              isError=isinstance(value, dict) and "error" in value)
            case _:
                raise LookupError
        response["result"] = result
    except LookupError:
        response["error"] = dict(code=-32601, message="Unknown method or missing parameter")
    except Exception:
        response["error"] = dict(code=-32603, message="Connector error; check settings and storage")
    print(json.dumps(response), flush=True)


async def serve(project):
    registry = Registry(project)
    reader = asyncio.StreamReader(limit=16 << 20)
    await asyncio.get_running_loop().connect_read_pipe(
        lambda: asyncio.StreamReaderProtocol(reader), sys.stdin.buffer)
    tasks = {}
    try:
        async for line in reader:
            try:
                request = json.loads(line)
            except ValueError:
                continue
            if "id" in request:
                key = request["id"]
                task = asyncio.create_task(respond(registry, request))
                tasks[key] = task
                task.add_done_callback(lambda t, k=key: tasks.pop(k, None) if tasks.get(k) is t else None)
            elif request.get("method") == "notifications/cancelled":
                task = tasks.get(request["params"]["requestId"])
                if task:
                    task.cancel()
    finally:
        for task in tasks.values():
            task.cancel()
        await asyncio.gather(*tasks.values(), return_exceptions=True)
