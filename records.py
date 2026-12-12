import hashlib
import json
import os
import re
import time
from pathlib import Path

from storage import locked, replace


def fingerprint(profile, entry):
    settings = [profile, entry.get("allow_unverified", False)]
    return hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()


def resume_error(old, job, cwd, entry, profile):
    if old["cwd"] != cwd:
        return "wrong_workdir"
    if not old.get("session"):
        return "session_missing"
    if old["agent"] != entry["agent"]:
        return "agent_changed"
    if old["history"] != profile["history"]:
        return "history_changed"
    if old["fingerprint"] != fingerprint(profile, entry) and "profile" not in job:
        return "profile_changed"
    if job.get("model", old["model"]) != entry["model"]:
        return "model_changed"
    if old["status"] in ("running", "unknown") and not job.get("continue_unknown"):
        return "unknown"


class Records:
    def __init__(self, root=None):
        data = Path(os.getenv("XDG_DATA_HOME", Path.home() / ".local/share"))
        self.root = root or data / "agentic-connector"

    def path(self, key):
        if not re.fullmatch("[0-9a-f]{32}", key):
            raise ValueError
        return self.root / (key + ".json")

    def claim(self, key):
        return locked(self.path(key), wait=False)

    def read(self, key):
        return json.loads(self.path(key).read_bytes())

    def write(self, record):
        replace(self.path(record["id"]), json.dumps(record))

    def delete(self, key):
        try:
            with self.claim(key):
                self.path(key).unlink()
                return "deleted"
        except BlockingIOError:
            return "busy"
        except (FileNotFoundError, ValueError):
            return "not_found"

    def list(self, cwd, now=None):
        cutoff = (time.time() if now is None else now) - 90 * 86400
        result = []
        for path in self.root.glob("*.json"):
            try:
                try:
                    with self.claim(path.stem):
                        row = self.read(path.stem)
                        if row["status"] == "running":
                            row["status"] = "unknown"
                            self.write(row)
                        if row["status"] != "unknown" and row["time"] <= cutoff:
                            path.unlink()
                            continue
                except BlockingIOError:
                    row = self.read(path.stem)
                if row["cwd"] == cwd:
                    result.append(row)
            except FileNotFoundError:
                continue
        return sorted(result, key=lambda r: r["time"], reverse=True)
