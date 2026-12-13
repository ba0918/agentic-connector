"""Verify the package version against the files distributed with a release."""
from pathlib import Path
import re
import tomllib


def read(path):
    return Path(path).read_text(encoding="utf-8")


package = tomllib.loads(read("Cargo.toml"))["package"]
version = package["version"]
locked = tomllib.loads(read("Cargo.lock"))["package"]
changelog = read("CHANGELOG.md")
checks = {
    "Cargo.lock": [p["version"] for p in locked if p["name"] == package["name"]],
    "apm.yml": re.findall(r"^version: (\S+)$", read("apm.yml"), re.MULTILINE),
    "CHANGELOG.md (latest release)": re.findall(
        r"^## \[([0-9][^]]*)\]", changelog, re.MULTILINE
    )[:1],
    "CHANGELOG.md (comparison)": re.findall(
        r"^\[Unreleased\]: https://github\.com/ba0918/agentic-connector/compare/v(\S+)\.\.\.HEAD$",
        changelog, re.MULTILINE,
    ),
    "CHANGELOG.md (release link)": re.findall(
        rf"^\[{re.escape(version)}\]: https://github\.com/ba0918/agentic-connector/releases/tag/v(\S+)$",
        changelog, re.MULTILINE,
    ),
}
for source, values in checks.items():
    if values != [version]:
        raise SystemExit(f"{source}: expected {version} from Cargo.toml, found {values}")
print(f"{package['name']} {version}: release versions agree")
