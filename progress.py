class Progress:
    def __init__(self, start, idle, total):
        self.last = start
        self.idle = idle
        self.end = start + total
        self.seen = set()

    def limit(self):
        return min((self.end, "total"), (self.last + self.idle, "idle"))

    def advance(self, now, kind, status, identity=None):
        if now >= self.limit()[0]:
            return None
        if identity is not None:
            key = (kind, identity)
            if key in self.seen:
                return None
            self.seen.add(key)
        self.last = now
        return dict(kind=kind, status=status)

    def permission(self, now, request_id):
        return self.advance(now, "permission", "requested", request_id)

    def update(self, now, event):
        match event.get("sessionUpdate"):
            case "agent_message_chunk":
                if event.get("content", {}).get("text"):
                    return self.advance(now, "message", "received")
            case "tool_call" | "tool_call_update":
                status = event.get("status", "pending" if event["sessionUpdate"] == "tool_call" else None)
                if status in ("pending", "in_progress", "completed", "failed"):
                    return self.advance(now, "tool", status, (event["toolCallId"], status))
            case "plan":
                steps = tuple((e.get("content"), e.get("status")) for e in event["entries"])
                if steps:
                    return self.advance(now, "plan", "updated", steps)
