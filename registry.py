import json
import math
import tomllib

from storage import locked, replace, setting, xdg_home


def obj(required="", **fields):
    return dict(type="object", properties=fields, required=required.split(),
                additionalProperties=False)


TEXT = {"type": "string", "minLength": 1}
BOOL = {"type": "boolean"}
SECONDS = {"type": "number", "exclusiveMinimum": 0, "description": "Seconds"}
SOURCES = ("codex", "agy", "go", "claude")
PROFILE = obj("command args history permission idle total", command=TEXT,
              quota=dict(TEXT, enum=SOURCES, description="Local CLI sharing this profile's quota"),
              args=dict(type="array", items=dict(type="string")),
              history=dict(TEXT, description="Same ID only for identical agent, account and history store"),
              permission=dict(TEXT, enum=["allow", "deny"]), idle=SECONDS, total=SECONDS)
REGISTER = obj("name scope agent model profiles", name=TEXT, agent=TEXT, model=TEXT,
               scope=dict(TEXT, enum=["user", "project"]), update=BOOL,
               allow_unverified=BOOL, profiles=dict(type="object", minProperties=1,
                                                     additionalProperties=PROFILE))


def valid(value, schema):
    match schema["type"]:
        case "object":
            if not isinstance(value, dict) or len(value) < schema.get("minProperties", 0):
                return False
            if not set(schema.get("required", ())).issubset(value):
                return False
            for key, item in value.items():
                sub = schema.get("properties", {}).get(key, schema["additionalProperties"])
                if not key or not sub or not valid(item, sub):
                    return False
            return True
        case "array":
            return (isinstance(value, list) and len(value) >= schema.get("minItems", 0)
                    and all(valid(v, schema["items"]) for v in value))
        case "boolean":
            return type(value) is bool
        case "number":
            return type(value) in (int, float) and value > 0 and math.isfinite(value)
        case "string":
            return (isinstance(value, str) and "\0" not in value
                    and len(value.strip()) >= schema.get("minLength", 0)
                    and ("enum" not in schema or value in schema["enum"]))


def literal(value):
    if isinstance(value, dict):
        return "{" + ", ".join(f"{literal(k)} = {literal(v)}" for k, v in value.items()) + "}"
    return json.dumps(value, ensure_ascii=False).replace("\x7f", "\\u007f")


class Registry:
    def __init__(self, project):
        self.project = project
        base = xdg_home("XDG_CONFIG_HOME", ".config")
        self.path = base / "agentic-connector" / "agents.toml"

    def read(self):
        if not self.path.exists():
            return {}
        with self.path.open("rb") as stream:
            data = tomllib.load(stream)
        for scope, entries in data.items():
            for name, item in entries.items():
                if (not valid(item, REGISTER) or name != item["name"]
                        or item["scope"] != ("user" if scope == "user" else "project")):
                    raise ValueError
        return data

    def agents(self):
        data = self.read()
        return data.get("user", {}) | data.get(self.project, {})

    def register(self, **entry):
        scope = self.project if entry["scope"] == "project" else "user"
        if not scope:
            return {"error": "project_required"}
        update = entry.pop("update", False)
        with locked(self.path):
            data = self.read()
            status = setting(data.setdefault(scope, {}), entry["name"], entry, update)
            if status in ("added", "updated"):
                text = "\n".join(f"{literal(k)} = {literal(v)}" for k, v in data.items())
                replace(self.path, text)
            return status
