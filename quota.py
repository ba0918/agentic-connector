"""Read local CLI quotas without retaining account data."""
import asyncio
import json
import os
import re
import signal
from contextlib import suppress
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from zoneinfo import ZoneInfo

from storage import unique_object

MAX_RESPONSE = 1 << 20
COMMANDS = {
    "codex": ("codex", "app-server"),
    "agy": ("agy", "usage", "--json"),
    "go": ("opencode", "api", "get", "/api/experimental/usage/limits"),
    "claude": ("claude", "--strict-mcp-config", "--setting-sources", "user",
               "--settings", '{"remoteControlAtStartup":false,"disableAllHooks":true}',
               "--print", "--no-session-persistence", "--output-format", "json", "/usage"),
}


def unknown(reason):
    return {"status": "unknown", "reason": reason}


def window(value, reset, *, fraction=False, milliseconds=False):
    if type(value) not in (int, float) or not 0 <= value <= (1 if fraction else 100):
        raise ValueError
    amount = Decimal(str(value))
    result = {"remaining_percent": float(amount * 100 if fraction else 100 - amount)}
    if reset is not None:
        if isinstance(reset, str):
            date = datetime.fromisoformat(reset)
            if date.tzinfo is None:
                raise ValueError
        elif type(reset) in (int, float):
            date = datetime.fromtimestamp(reset / (1000 if milliseconds else 1), UTC)
        else:
            raise ValueError
        result["resets_at"] = date.astimezone(UTC).isoformat().replace("+00:00", "Z")
    return result


def claude_reset(text, now):
    match = re.fullmatch(r"(?:([A-Z][a-z]{2}) (\d{1,2}), )?(\d{1,2})(?::(\d{2}))?"
                         r"(am|pm) \(([\w/+-]+)\)", text)
    if not match:
        return None
    month, day, hour, minute, half, zone = match.groups()
    if not 1 <= int(hour) <= 12:
        return None
    try:
        local = now.astimezone(ZoneInfo(zone))
        reset = local.replace(hour=int(hour) % 12 + (12 if half == "pm" else 0),
                              minute=int(minute or 0), second=0, microsecond=0)
        # Claude omits the year on weekly resets and the date on session resets.
        if month:
            number = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split().index(month) + 1
            reset = reset.replace(year=local.year + (number < local.month), month=number, day=int(day))
        elif reset < local:
            reset += timedelta(days=1)
        if local <= reset <= local + timedelta(days=7):
            return reset.isoformat()
    except (KeyError, ValueError, OverflowError, OSError):
        pass
    return None


def claude_periods(data, now):
    if (data["local_command"] != "usage" or data["is_error"] is not False
            or data["subtype"] != "success" or data["num_turns"] != 0):
        raise ValueError
    windows = {}
    labels = {"Current session": "5h", "Current week (all models)": "weekly"}
    for line in data["result"].splitlines():
        line = line.strip()
        for label, key in labels.items():
            if not line.startswith(label):
                continue
            value, _, reset = line[len(label):].partition(" · resets ")
            match = re.fullmatch(r": (\d{1,3}(?:\.\d+)?)% used(?: · day \d+ of \d+)?", value)
            if not match or key in windows:
                raise ValueError
            windows[key] = window(float(match[1]), claude_reset(reset, now))
    if "weekly" not in windows:
        raise ValueError
    return windows


def periods(source, data, now):
    if source == "claude":
        return claude_periods(data, now or datetime.now(UTC)), False
    if source == "agy":
        buckets = {}
        for group in data["command"]["data"]["groups"]:
            for bucket in group["buckets"]:
                key = bucket["id"]
                if key in ("gemini-5h", "gemini-weekly"):
                    if key in buckets:
                        raise ValueError
                    buckets[key] = window(bucket["remaining_fraction"], bucket.get("reset_time"),
                                          fraction=True)
        return {"5h": buckets["gemini-5h"], "weekly": buckets["gemini-weekly"]}, False
    windows = {}
    if source == "go":
        limited = False
        for key in ("rolling", "weekly", "monthly"):
            item = data["data"]["go"][key]
            if type(item["limited"]) is not bool:
                raise ValueError
            limited |= item["limited"]
            windows[key] = window(item["percent"], item.get("resetsAt"), milliseconds=True)
        return windows, limited
    usage = data["rateLimitsByLimitId"]["codex"]
    allowed = data.get("ordinaryUsageAllowed", usage.get("ordinaryUsageAllowed", True))
    if type(allowed) is not bool:
        raise ValueError
    for key, label in (("primary", "5h"), ("secondary", "weekly")):
        item = usage[key]
        if key == "secondary" and item is None:
            continue
        minutes = item.get("windowDurationMins")
        if minutes is not None:
            if type(minutes) is not int or minutes <= 0:
                raise ValueError
            label = {300: "5h", 10080: "weekly"}.get(minutes, f"{minutes}m")
        if label in windows:
            raise ValueError
        windows[label] = window(item["usedPercent"], item.get("resetsAt"))
    return windows, not allowed


def parse(source, data, *, now=None):
    try:
        windows, limited = periods(source, data, now)
    except (KeyError, TypeError, AttributeError, ValueError, OverflowError, OSError):
        return unknown("invalid_response")
    left = min(w["remaining_percent"] for w in windows.values())
    status = "exhausted" if limited or left == 0 else "low" if left <= 10 else "available"
    return {"status": status, "windows": windows}


async def codex_limits(proc):
    async def send(**packet):
        proc.stdin.write((json.dumps(packet) + "\n").encode())
        await proc.stdin.drain()

    async def response(seq):
        while line := await proc.stdout.readline():
            message = json.loads(line, object_pairs_hook=unique_object)
            if message.get("id") == seq:
                return message["result"]
        raise ValueError

    await send(id=1, method="initialize",
               params=dict(clientInfo=dict(name="agentic-connector", version="1")))
    await response(1)
    await send(method="initialized")
    await send(id=2, method="account/rateLimits/read", params={})
    return await response(2)


async def read_output(stream):
    try:
        await stream.readexactly(MAX_RESPONSE + 1)
    except asyncio.IncompleteReadError as eof:
        return eof.partial
    raise ValueError


async def query(source, command, timeout=15):
    pipe = asyncio.subprocess.PIPE
    discard = asyncio.subprocess.DEVNULL
    try:
        proc = await asyncio.create_subprocess_exec(
            *command, stdin=pipe if source == "codex" else discard,
            stdout=pipe, stderr=discard, start_new_session=True, limit=MAX_RESPONSE)
    except FileNotFoundError:
        return unknown("not_installed")
    except OSError:
        return unknown("command_failed")
    try:
        async with asyncio.timeout(timeout):
            if source == "codex":
                data = await codex_limits(proc)
            else:
                output = await read_output(proc.stdout)
                if await proc.wait():
                    return unknown("command_failed")
                data = json.loads(output, object_pairs_hook=unique_object)
            return parse(source, data)
    except TimeoutError:
        return unknown("timeout")
    except OSError:
        return unknown("command_failed")
    except (KeyError, AttributeError, ValueError, RecursionError):
        return unknown("invalid_response")
    finally:
        # A wrapper can exit while a child still holds stdout open.
        with suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGKILL)
        if proc.stdin:
            proc.stdin.close()
        with suppress(TimeoutError):
            await asyncio.wait_for(proc.wait(), 0.5)


async def quota(agents):
    results = await asyncio.gather(*(query(key, cmd) for key, cmd in COMMANDS.items()))
    report = {key: dict(result, profiles=[]) for key, result in zip(COMMANDS, results)}
    for name, entry in agents.items():
        for profile, settings in entry["profiles"].items():
            source = settings.get("quota")
            if source is None:
                source = "unassigned"
                report.setdefault(source, dict(unknown("not_configured"), profiles=[]))
            report[source]["profiles"].append(dict(name=name, profile=profile))
    return report
