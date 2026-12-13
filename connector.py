"""Local MCP connector for Linux and WSL (Python 3.11+)."""
import argparse
import json
import os
import sys
from pathlib import Path

from storage import DuplicateKey, directory, locked, replace, setting, unique_object, xdg_home


def setup(args):
    project = directory(args.project) if args.project else None
    command = [sys.executable, str(Path(__file__).resolve()), "serve"]
    if project:
        command += ["--project", project]
    if args.product == "claude":
        path = (Path(project) / ".mcp.json" if project else
                Path(os.getenv("CLAUDE_CONFIG_DIR", Path.home())) / ".claude.json")
        entry = {"type": "stdio", "command": command[0], "args": command[1:]}
    elif args.product == "gemini":
        path = Path.home() / ".gemini/config/mcp_config.json"
        entry = {"command": command[0], "args": command[1:], "disabled": False}
    else:
        from opencode_config import install
        base = Path(project) if project else xdg_home("XDG_CONFIG_HOME", ".config") / "opencode"
        return install(base, project, command, args.update)
    with locked(path):
        if project and not path.resolve().is_relative_to(project):
            return "conflict"
        try:
            data = json.loads(path.read_bytes(), object_pairs_hook=unique_object) if path.exists() else {}
        except DuplicateKey:
            return "conflict"
        status = setting(data.setdefault("mcpServers", {}), "agentic-connector", entry, args.update)
        if status in ("added", "updated"):
            replace(path, json.dumps(data, ensure_ascii=False, indent=2))
        return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    install = commands.add_parser("setup", help="Configure the agentic-connector MCP server")
    install.add_argument("product", choices=["claude", "opencode", "gemini"],
                         help="gemini configures Antigravity CLI (agy), user scope only")
    install.add_argument("scope", choices=["user", "project"])
    install.add_argument("--project")
    install.add_argument("--update", action="store_true")
    commands.add_parser("serve", help="Serve MCP over stdio").add_argument("--project")
    commands.add_parser("quota", help="Show remaining quota by source and profile").add_argument("--project")
    commands.add_parser("delete", help="Remove connector metadata only").add_argument("id")
    args = parser.parse_args()
    if args.action == "delete":
        from records import Records
        print(Records().delete(args.id))
        return
    if args.action == "quota":
        import asyncio
        from quota import quota
        from registry import Registry
        registry = Registry(directory(args.project) if args.project else None)
        print(json.dumps(asyncio.run(quota(registry.agents())), ensure_ascii=False, indent=2))
        return
    if args.action == "serve":
        import asyncio
        from server import serve
        return asyncio.run(serve(directory(args.project) if args.project else None))
    if args.product == "gemini" and args.scope != "user":
        parser.error("gemini (Antigravity CLI) supports user scope only")
    if (args.scope == "project") != bool(args.project):
        parser.error("--project DIR is required only for project scope")
    print(setup(args))


if __name__ == "__main__":
    main()
