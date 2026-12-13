import hashlib
import json
import re
import time

from storage import locked, replace, xdg_home


def fingerprint(profile, entry):
    launch = {k: v for k, v in profile.items() if k != "quota"}
    settings = [launch, entry.get("allow_unverified", False)]
    return hashlib.sha256(json.dumps(settings, sort_keys=True).encode()).hexdigest()


def latest(row):
    return row.get("attempt", row)


def unresolved(row):
    for work in (latest(row), row):
        if work["status"] == "unknown":
            return work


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
    if unresolved(old) and not job.get("continue_unknown"):
        return "unknown"


class Records:
    def __init__(self, root=None):
        data = xdg_home("XDG_DATA_HOME", ".local/share")
        self.root = root or data / "agentic-connector"

    def path(self, key):
        if not re.fullmatch("[0-9a-f]{32}", key):
            raise ValueError
        return self.root / (key + ".json")

    def claim(self, key):
        return locked(self.path(key), wait=False)

    def read(self, key):
        return json.loads(self.path(key).read_bytes())

    def recover_locked(self, key):
        row = self.read(key)
        changed = False
        for work in (row, latest(row)):
            if work["status"] in ("starting", "running"):
                work["status"] = "unknown"
                changed = True
        if changed:
            self.write(row)
        return row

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
                        row = self.recover_locked(path.stem)
                        if not unresolved(row) and latest(row)["time"] <= cutoff:
                            path.unlink()
                            continue
                except BlockingIOError:
                    row = self.read(path.stem)
                if row["cwd"] == cwd:
                    result.append(row)
            except FileNotFoundError:
                continue
        return sorted(result, key=lambda r: latest(r)["time"], reverse=True)
