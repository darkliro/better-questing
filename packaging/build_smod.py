#!/usr/bin/env python3
"""Assemble and validate the BetterQuesting `.smod` source package.

The core crate is the tested artefact. This script copies its modules beside a
thin `native.rs` adapter and the manifest/assets into one zip. It validates the
package rules that do not need a game SDK: safe paths, one entry per path, a
legal id/version/licence, and the files a native package requires.
"""

from __future__ import annotations

import hashlib
import re
import shutil
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CORE = ROOT / "core" / "src"
MOD = ROOT / "mod"
DIST = ROOT / "dist"

MODULES = [
    "id.rs",
    "graph.rs",
    "model.rs",
    "import.rs",
    "engine.rs",
    "party.rs",
    "storage.rs",
    "net.rs",
    "commands.rs",
    "ui.rs",
]
ID = re.compile(r"^[a-z0-9_]{1,64}$")
VERSION = re.compile(r"^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$")


def fail(message: str) -> None:
    print(f"error: {message}", file=sys.stderr)
    raise SystemExit(1)


def read_manifest() -> dict:
    try:
        import tomllib
    except ModuleNotFoundError:  # Python < 3.11
        fail("Python 3.11+ is required (tomllib)")
    manifest = tomllib.loads((MOD / "sunrise-mod.toml").read_text())
    if not ID.match(manifest.get("id", "")):
        fail("manifest id is not [a-z0-9_]{1,64}")
    if not VERSION.match(manifest.get("version", "")):
        fail("manifest version is not semver")
    if manifest.get("license") != "MIT":
        fail("manifest licence must be MIT")
    native = manifest.get("native")
    if not native or not re.fullmatch(r"[0-9a-f]{40}", native.get("sunrise", "")):
        fail("manifest [native].sunrise must be a 40-hex commit")
    if native.get("game") != "26.3":
        fail("manifest [native].game must be 26.3")
    return manifest


def assemble(manifest: dict, staging: Path) -> None:
    if staging.exists():
        shutil.rmtree(staging)
    (staging / "src").mkdir(parents=True)
    (staging / "assets" / manifest["id"] / "lang").mkdir(parents=True)

    for module in MODULES:
        shutil.copy2(CORE / module, staging / "src" / module)
    # The core's own lib.rs is the module root; the adapter is one more module.
    lib = (CORE / "lib.rs").read_text()
    (staging / "src" / "lib.rs").write_text(lib + "\npub mod native;\n")
    shutil.copy2(MOD / "native.rs", staging / "src" / "native.rs")

    shutil.copy2(MOD / "sunrise-mod.toml", staging / "sunrise-mod.toml")
    shutil.copy2(MOD / "Cargo.toml", staging / "Cargo.toml")
    shutil.copy2(ROOT / "README.md", staging / "README.md")
    shutil.copy2(ROOT / "LICENSE", staging / "LICENSE")
    for language in ("en_us.json", "fr_fr.json"):
        shutil.copy2(
            MOD / "assets" / manifest["id"] / "lang" / language,
            staging / "assets" / manifest["id"] / "lang" / language,
        )


def validate_tree(staging: Path) -> list[Path]:
    files = sorted(path for path in staging.rglob("*") if path.is_file())
    seen: set[str] = set()
    for path in files:
        relative = path.relative_to(staging).as_posix()
        if relative.startswith("/") or "\\" in relative or ".." in relative.split("/"):
            fail(f"unsafe package path {relative}")
        if relative in seen:
            fail(f"duplicate package path {relative}")
        seen.add(relative)
    required = {"sunrise-mod.toml", "Cargo.toml", "src/lib.rs", "src/native.rs"}
    missing = required - seen
    if missing:
        fail(f"package misses {sorted(missing)}")
    for language in ("en_us.json", "fr_fr.json"):
        relative = f"assets/better_questing/lang/{language}"
        if relative not in seen:
            fail(f"package misses {relative}")
    return files


def write_zip(files: list[Path], staging: Path, archive: Path) -> None:
    archive.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as package:
        for path in files:
            relative = path.relative_to(staging).as_posix()
            info = zipfile.ZipInfo(relative, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            package.writestr(info, path.read_bytes())


def main() -> None:
    manifest = read_manifest()
    version = manifest["version"]
    staging = DIST / f"better_questing-{version}"
    archive = DIST / f"better_questing-{version}.smod"
    assemble(manifest, staging)
    files = validate_tree(staging)
    write_zip(files, staging, archive)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    print(f"{archive} ({len(files)} files, sha256 {digest})")


if __name__ == "__main__":
    main()
