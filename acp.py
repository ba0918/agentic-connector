import asyncio
import json


class Rejected(Exception):
    pass


CONFLICTING_MODELS = object()
STOP_REASONS = ("cancelled", "end_turn", "max_tokens", "max_turn_requests", "refusal")


def matches_session(params, session):
    return isinstance(session, str) and bool(session) and params.get("sessionId") == session


def permission(params, session, policy):
    options = params.get("options", [])
    allow = (policy == "allow" and matches_session(params, session)
             and isinstance(params.get("toolCall"), dict)
             and isinstance(params["toolCall"].get("toolCallId"), str)
             and params["toolCall"].get("toolCallId"))
    if isinstance(options, list) and all(isinstance(o, dict) for o in options):
        ids = [o.get("optionId") for o in options]
        for kind in (["allow_once", "reject_once"] if allow else ["reject_once"]):
            for option, key in zip(options, ids):
                if (option.get("kind") == kind and isinstance(key, str)
                        and key and ids.count(key) == 1):
                    return dict(outcome="selected", optionId=key)
    return {"outcome": "cancelled"}


class Agent:
    def __init__(self, profile):
        self.profile = profile
        self.seq = 0
        self.session = None
        self.messages = []
        self.process = None
        self.model = self.option = None
        self.observe = None
        self.prompt_sent = False
        self.stopped = False
        self.prompt_deadline = None

    async def start(self, cwd):
        self.process = await asyncio.create_subprocess_exec(
            self.profile["command"], *self.profile["args"], cwd=cwd,
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL, limit=16 << 20)
        info = await self.rpc("initialize", protocolVersion=1, clientCapabilities={})
        if info.get("protocolVersion") != 1:
            raise Rejected
        self.capabilities = info.get("agentCapabilities", {})

    async def close(self):
        if self.process:
            self.process.stdin.close()
            if self.process.returncode is None:
                try:
                    self.process.terminate()
                except ProcessLookupError:
                    pass
            try:
                await asyncio.wait_for(self.process.wait(), 0.5)
            except TimeoutError:
                if self.process.returncode is None:
                    self.process.kill()

    async def send(self, **packet):
        payload = (json.dumps(dict(jsonrpc="2.0", **packet)) + "\n").encode()
        prompt = packet.get("method") == "session/prompt"
        if prompt and asyncio.get_running_loop().time() >= self.prompt_deadline:
            raise TimeoutError
        self.process.stdin.write(payload)
        if prompt:
            self.prompt_sent = True
        await self.process.stdin.drain()

    async def rpc(self, method, **params):
        self.seq += 1
        await self.send(id=self.seq, method=method, params=params)
        return await self.receive()

    async def receive(self):
        while True:
            # A continuously buffered stream must still yield to cancellation.
            await asyncio.sleep(0)
            line = await self.process.stdout.readline()
            if not line:
                raise EOFError
            packet = json.loads(line)
            if "method" in packet:
                await self.incoming(packet)
            elif packet.get("id") == self.seq:
                if "error" in packet:
                    raise Rejected
                return packet["result"]

    async def cancel(self):
        self.observe = None
        if self.stopped:
            return True
        if self.prompt_sent:
            try:
                async with asyncio.timeout(1):
                    await self.send(method="session/cancel", params=dict(sessionId=self.session))
                    result = await self.receive()
                    return result.get("stopReason") in STOP_REASONS
            except Exception:
                pass
        return False

    async def incoming(self, packet):
        params = packet.get("params", {})
        if packet["method"] == "session/request_permission":
            choice = permission(params, self.session, self.profile["permission"])
            if self.observe and matches_session(params, self.session):
                self.observe("permission", packet["id"])
            await self.send(id=packet["id"], result={"outcome": choice})
        elif "id" in packet:
            await self.send(id=packet["id"], error=dict(code=-32601, message="Unsupported"))
        elif packet["method"] == "session/update" and matches_session(params, self.session):
            update = params["update"]
            if self.observe and self.prompt_sent:
                self.observe("update", update)
            kind = update["sessionUpdate"]
            if kind in ("agent_message_chunk", "user_message_chunk"):
                content = update["content"]
                if content["type"] == "text":
                    self.messages.append(dict(role=kind.split("_")[0], text=content["text"]))
            elif kind == "config_option_update":
                self.apply_model(update)

    def apply_model(self, info):
        options = info.get("configOptions") or []
        reports = []
        for option in options:
            if option.get("category") == "model" or option.get("id") == "model":
                self.option = option["id"]
                if option.get("currentValue"):
                    reports.append(option["currentValue"])
        current = (info.get("models") or {}).get("currentModelId")
        def values(key):
            return [o.get("currentValue") for o in options if o.get("id") == key]

        # Antigravity CLI 1.5.29 reports this selection in both forms.
        if (current == "gemini-4-neon-high"
                and "gemini-4-neon" in values("model")
                and all(m == "gemini-4-neon" for m in reports)
                and values("thought_level") == ["high"]):
            self.model = (reports[0], current)
            return
        if current:
            reports.append(current)
        if reports:
            self.model = (reports[0] if all(m == reports[0] for m in reports)
                          else CONFLICTING_MODELS)

    async def open(self, cwd, session=None):
        if session:
            self.session = session
            info = await self.rpc("session/load", cwd=cwd, sessionId=session, mcpServers=[])
            if info.get("sessionId", session) != session:
                raise Rejected
        else:
            info = await self.rpc("session/new", cwd=cwd, mcpServers=[])
            self.session = info["sessionId"]
        if not isinstance(self.session, str) or not self.session:
            raise Rejected
        self.apply_model(info)

    async def switch(self, model):
        self.model = None
        if self.option:
            info = await self.rpc("session/set_config_option", sessionId=self.session,
                                  configId=self.option, value=model)
        else:
            info = await self.rpc("session/set_model", sessionId=self.session, modelId=model)
        self.apply_model(info or {})

    async def prompt(self, text):
        self.messages.clear()
        result = await self.rpc("session/prompt", sessionId=self.session,
                                prompt=[dict(type="text", text=text)])
        reason = result["stopReason"]
        self.stopped = reason in STOP_REASONS
        if asyncio.get_running_loop().time() >= self.prompt_deadline:
            raise TimeoutError
        if reason == "cancelled":
            return dict(status="cancelled")
        if reason != "end_turn":
            known = ("max_tokens", "max_turn_requests", "refusal")
            return dict(status="incomplete", reason=reason if reason in known else "unknown")
        answer = "".join(m["text"] for m in self.messages if m["role"] == "agent")
        return dict(status="answered", answer=answer) if answer else dict(status="no_answer")
