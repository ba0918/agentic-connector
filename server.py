import asyncio
import json
import sys

from registry import Registry, REGISTER, TEXT, obj, valid
from delegate import delegate

JOB = obj("name profile prompt", name=TEXT, profile=TEXT, prompt=TEXT)

TOOLS = {
    "register": ("Register an ACP agent for user or connected project. Set update=true "
                 "to replace conflicts. allow_unverified permits missing model reports only.", REGISTER),
    "agents": ("List effective agents and their launch profiles.", obj()),
    "delegate": ("Run jobs concurrently in an existing absolute cwd. Returns results in input order.",
                 obj("cwd subject jobs", cwd=TEXT, subject=TEXT,
                     jobs=dict(type="array", minItems=1, items=JOB))),
}


async def call(registry, name, arguments):
    if name not in TOOLS or not valid(arguments, TOOLS[name][1]):
        return {"error": "invalid_arguments"}
    if name == "register":
        return registry.register(**arguments)
    if name == "delegate":
        return await delegate(registry.agents(), **arguments)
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
