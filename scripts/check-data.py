"""Check repository data without accepting Python's permissive JSON extensions."""
import json
from pathlib import Path
import sys
import tomllib


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key!r}")
        result[key] = value
    return result


def invalid_number(token):
    raise ValueError(f"invalid JSON number: {token}")


def main(paths):
    failed = False
    for path in paths:
        try:
            text = path.read_text(encoding="utf-8")
            if path.suffix == ".json":
                json.loads(text, object_pairs_hook=unique_object, parse_constant=invalid_number)
            else:
                tomllib.loads(text)
        except (OSError, ValueError) as error:
            print(f"{path}: {error}", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main(map(Path, sys.argv[1:])))
