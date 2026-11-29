#!/usr/bin/env python3
"""Assemble the native `BetterQuesting` project and optionally build its `.smod`.

The core crate is the tested artefact. This script materialises one native package
project under `dist/`: the core's modules become the package source, `mod/native.rs`
is its `native` module, and the manifest/assets are copied in. `--build` then runs
`cargo sunrise-mod build` in that project, which fetches the pinned SDK and packs the
real package.

Without `--build` the script still validates everything that needs no game SDK: safe
paths, one entry per path, a legal id/version/licence, and the files a native package
requires.

`--pack` writes the `.smod` itself without fetching an SDK: a native package is a
source bundle the install side compiles, so the archive is the validated staging tree
minus the registry page. It carries no `uses.json`, which means the package is made
for exactly the build it pins (`Verdict::MadeFor`); `cargo sunrise-mod build` would
add the table, but it cannot run against a Sunrise revision without a signed SDK
release. Use `--pack` only for a build pinned to a revision you build locally.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CORE = ROOT / "core" / "src"
MOD = ROOT / "mod"
DIST = ROOT / "dist"

MODULES = [
    "client.rs",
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


TEST_MODULE = "\n#[cfg(test)]\nmod tests {"


def without_tests(text: str, module: str) -> str:
    """Drop a core module's trailing `#[cfg(test)] mod tests`.

    The core's tests run in its own workspace, where dev-dependencies such as
    `sunnyquests` exist. A package refuses path dependencies and cannot resolve
    them, so the shipped source keeps only production code.
    """
    position = text.find(TEST_MODULE)
    if position < 0:
        return text
    if text.find(TEST_MODULE, position + 1) >= 0:
        fail(f"{module} has more than one test module")
    kept = text[:position].rstrip() + "\n"
    if kept.count("{") != kept.count("}"):
        fail(f"{module}'s test module does not close the file")
    depth = 0
    for character in text[position + len(TEST_MODULE) - 1 :]:
        depth += character == "{"
        depth -= character == "}"
        if depth < 0:
            fail(f"{module}'s test module has an unbalanced brace")
    if depth != 0 or not text.rstrip().endswith("}"):
        fail(f"{module}'s test module does not end the file")
    return kept


def assemble(manifest: dict, staging: Path) -> None:
    if staging.exists():
        shutil.rmtree(staging)
    (staging / "src").mkdir(parents=True)
    (staging / "assets" / manifest["id"] / "lang").mkdir(parents=True)

    for module in MODULES:
        source = (CORE / module).read_text()
        (staging / "src" / module).write_text(without_tests(source, module))
    # The core's own lib.rs is the module root; the adapter is one more module.
    lib = without_tests((CORE / "lib.rs").read_text(), "lib.rs")
    (staging / "src" / "lib.rs").write_text(lib + "\npub mod native;\npub use native::hooks;\n")
    shutil.copy2(MOD / "native.rs", staging / "src" / "native.rs")
    shutil.copy2(MOD / "screen.rs", staging / "src" / "screen.rs")

    shutil.copy2(MOD / "sunrise-mod.toml", staging / "sunrise-mod.toml")
    shutil.copy2(MOD / "Cargo.toml", staging / "Cargo.toml")
    shutil.copy2(ROOT / "README.md", staging / "README.md")
    shutil.copy2(ROOT / "LICENSE", staging / "LICENSE")
    for optional in ("page.toml", "icon.png"):
        source = MOD / optional
        if source.is_file():
            shutil.copy2(source, staging / optional)
    if (MOD / "page").is_dir():
        shutil.copytree(MOD / "page", staging / "page")
    for language in ("en_us.json", "fr_fr.json"):
        shutil.copy2(
            MOD / "assets" / manifest["id"] / "lang" / language,
            staging / "assets" / manifest["id"] / "lang" / language,
        )


SDK_DEPENDENCY = 'path = ".sunrise/sdk/api/crates/sunrise-mod-api"'


def generate_lock(staging: Path, sdk: Path) -> None:
    """Write the package's `Cargo.lock` against a local Sunrise checkout.

    The manifest names the SDK where the install side puts it (`.sunrise/sdk/...`), which
    does not exist here. The lock records names and versions only, never paths, so it is
    generated once against `sdk`'s crates and the manifest is restored byte for byte.
    """
    manifest = staging / "Cargo.toml"
    original = manifest.read_text()
    if SDK_DEPENDENCY not in original:
        fail(f"Cargo.toml no longer names {SDK_DEPENDENCY}")
    replaced = original.replace(
        SDK_DEPENDENCY, f'path = "{sdk}/crates/sunrise-mod-api"'
    )
    manifest.write_text(replaced)
    try:
        subprocess.run(
            ["cargo", "generate-lockfile"],
            cwd=staging,
            check=True,
            env=os.environ.copy(),
        )
    finally:
        manifest.write_text(original)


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
    required = {
        "sunrise-mod.toml",
        "Cargo.toml",
        "Cargo.lock",
        "src/lib.rs",
        "src/native.rs",
        "src/screen.rs",
    }
    missing = required - seen
    if missing:
        fail(f"package misses {sorted(missing)}")
    for language in ("en_us.json", "fr_fr.json"):
        relative = f"assets/better_questing/lang/{language}"
        if relative not in seen:
            fail(f"package misses {relative}")
    return files


def pack(staging: Path, files: list[Path]) -> Path:
    """Write the native source bundle: the validated tree, minus the registry page.

    A native `.smod` is what `cargo sunrise-mod build` writes: the package's own files and
    its sources, never `page.toml`/`page/` (those travel in `<id>.page.tar`) and never the
    `.sunrise/` SDK. Entries are stored in sorted order with deflate, so the same tree
    always produces the same archive on a given zip version.
    """
    archive = DIST / "better_questing.smod"
    archive.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zip_file:
        for path in files:
            relative = path.relative_to(staging).as_posix()
            if relative == "page.toml" or relative.startswith("page/"):
                continue
            zip_file.write(path, relative)
    return archive


def build(staging: Path) -> Path | None:
    if shutil.which("cargo-sunrise-mod") is None:
        fail("cargo-sunrise-mod is not on PATH")
    subprocess.run(["cargo", "sunrise-mod", "build"], cwd=staging, check=True)
    packages = sorted((staging / "target" / "sunrise-mod").glob("*.smod"))
    if not packages:
        fail("cargo sunrise-mod build produced no .smod")
    return packages[-1]


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--build",
        action="store_true",
        help="run `cargo sunrise-mod build` in the assembled native project",
    )
    parser.add_argument(
        "--pack",
        action="store_true",
        help="write the .smod locally, without fetching an SDK (pinned-build only)",
    )
    parser.add_argument(
        "--sdk-dir",
        type=Path,
        help="a local Sunrise checkout (its crates/) to write the package's Cargo.lock",
    )
    args = parser.parse_args()

    manifest = read_manifest()
    version = manifest["version"]
    staging = DIST / f"better_questing-{version}"
    assemble(manifest, staging)
    if args.sdk_dir is not None:
        generate_lock(staging, args.sdk_dir.resolve())
    files = validate_tree(staging)
    digest = hashlib.sha256((staging / "src" / "native.rs").read_bytes()).hexdigest()
    print(f"{staging} ({len(files)} files, native.rs sha256 {digest})")
    if args.pack:
        package = pack(staging, files)
        with zipfile.ZipFile(package) as zip_file:
            entries = len(zip_file.infolist())
        print(f"{package} ({package.stat().st_size} bytes, {entries} entries)")
    if args.build:
        package = build(staging)
        if package is not None:
            print(f"{package} ({package.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
