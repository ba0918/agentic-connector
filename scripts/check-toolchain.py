"""Require the declared minimum, pinned toolchain and active compiler to agree."""
from pathlib import Path
import subprocess
import tomllib


msrv = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]["rust-version"]
pinned = tomllib.loads(Path("rust-toolchain.toml").read_text(encoding="utf-8"))["toolchain"]["channel"]
actual = subprocess.check_output(["rustc", "--version"], text=True).split()[1]
if not msrv == pinned == actual:
    raise SystemExit(
        f"Rust version mismatch: Cargo.toml={msrv}, rust-toolchain.toml={pinned}, rustc={actual}"
    )
