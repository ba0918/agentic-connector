import json
import re

from storage import locked, replace


NAME = "agentic-connector"
STRING = r'"(?:[^"\\]|\\.)*"'
TOKEN = re.compile(STRING + r'|//[^\r\n]*|/\*.*?\*/', re.S)
TRAILING = re.compile(STRING + r'|,(?=\s*[}\]])', re.S)
SPACE = re.compile(r"\s*")
COLON = re.compile(r"\s*:\s*")
SEPARATOR = re.compile(r"\s*,?")


def clean(text):
    # Keep offsets stable so updates can leave unrelated comments intact.
    text = TOKEN.sub(lambda m: m[0] if m[0].startswith('"') else " " * len(m[0]), text)
    return TRAILING.sub(lambda m: " " if m[0] == "," else m[0], text)


class DuplicateKey(ValueError):
    pass


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise DuplicateKey
    return obj


def edit(text, source, keys, value):
    decoder = json.JSONDecoder()
    start = source.index("{")
    for index, key in enumerate(keys):
        pos = start + 1
        while True:
            pos = SPACE.match(source, pos).end()
            if source[pos] == "}":
                for part in reversed(keys[index+1:]):
                    value = {part: value}
                addition = json.dumps({key: value}, ensure_ascii=False)[1:-1]
                if source[start+1:pos].strip():
                    addition += ","
                return text[:start+1] + addition + text[start+1:]
            name, pos = decoder.raw_decode(source, pos)
            pos = COLON.match(source, pos).end()
            _, end = decoder.raw_decode(source, pos)
            if name == key:
                start = pos
                break
            pos = SEPARATOR.match(source, end).end()
    return text[:start] + json.dumps(value, ensure_ascii=False) + text[end:]


def install(base, project, command, update):
    entry = {"type": "local", "command": command}
    with locked(base / "opencode.json"):
        roots = [base]
        if project:
            hidden = (base / ".opencode").resolve()
            if not hidden.is_relative_to(base):
                return "conflict"
            if hidden != base:
                roots.append(hidden)
        configs = {}
        matches = []
        for root in roots:
            for filename in ("opencode.json", "opencode.jsonc"):
                path = root / filename
                if not path.exists():
                    continue
                text = path.read_text()
                source = clean(text)
                try:
                    data = json.loads(source, object_pairs_hook=unique_object)
                except DuplicateKey:
                    return "conflict"
                configs[path] = text, source, data
                mcp = data.get("mcp", {})
                for keys, servers in [(("mcp", NAME), mcp),
                                      (("mcp", "servers", NAME), mcp.get("servers", {}))]:
                    if NAME in servers:
                        matches.append((path, keys, servers[NAME]))

        if matches:
            changes = [(path, keys) for path, keys, old in matches if old != entry]
            if not changes:
                return "unchanged"
            if not update:
                return "conflict"
        else:
            target = next(reversed(configs), base / "opencode.json")
            changes = [(target, ("mcp", "servers", NAME))]

        for path, keys in changes:
            text, source, data = configs.get(path, ("{}", "{}", {}))
            if path.suffix == ".jsonc":
                text = edit(text, source, keys, entry)
                source = clean(text)
                data = json.loads(source)
            else:
                servers = data
                for key in keys[:-1]:
                    servers = servers.setdefault(key, {})
                servers[NAME] = entry
                text = json.dumps(data, ensure_ascii=False, indent=2)
            configs[path] = text, source, data
        for path in dict.fromkeys(path for path, _ in changes):
            replace(path, configs[path][0].removesuffix("\n"))
        return "updated" if matches else "added"
