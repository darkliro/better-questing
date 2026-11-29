#!/usr/bin/env python3
"""Assemble the native `BetterQuesting` project and optionally build its `.smod`.

The core crate is the tested artefact. This script materialises one native package
project under `dist/`: the core's modules become the package source, `mod/native.rs`
is its `native` module, and the manifest/assets are copied in. `--build` then runs
`cargo sunrise-mod build` in that project, which fetches the pinned SDK, compiles the
mod's library against the game, and packs the real package (with its `uses.json`).

Without `--build` the script still validates everything that needs no game SDK: safe
paths, one entry per path, a legal id/version/licence, and the files a native package
requires.

A native `.smod` is a **source bundle**, not a shared library: the game build compiles
`src/` into `native-mods.json`'s libraries when the mod is installed. There is no
compiled `.so` in the archive, and `runtime/` is for data files the mod opens (each
listed in `[runtime]`), never for code. Putting a `.so` under `runtime/` would be
refused as an executable package file and would not be loaded.

So when a Sunrise revision has no published SDK, `--build --sdk-dir <checkout>` builds
one from that checkout (`tools/developer_sdk.sh`), builds the mod tool in debug mode
(the only build that accepts a developer key), and compiles the mod against it. The
`.smod` it writes is the real package, pinned to that exact build. `--pack` remains for
a source-only archive without an SDK; it carries no `uses.json`, so it is usable only
on the exact build it pins and has not been compiled or fit-checked.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CORE = ROOT / "core" / "src"
MOD = ROOT / "mod"
DIST = ROOT / "dist"

MODULES = [
    "client.rs",
    "demo.rs",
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


def clean_dist(staging: Path) -> None:
    """Drop the previous archive and stale version folders before a new assemble.

    Every run rebuilds the current staging folder, so an edit in `core/` or `mod/` is never
    masked by files left from an older version. Older `dist/better_questing-*/` trees are
    removed too; `dist/` then always describes exactly the manifest's version.
    """
    archive = DIST / "better_questing.smod"
    if archive.exists():
        archive.unlink()
    for path in DIST.glob("better_questing-*"):
        if path.is_dir() and path != staging:
            shutil.rmtree(path)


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


def default_target(root: Path) -> Path:
    """A writable Cargo target, never a fixed system path.

    `CARGO_TARGET_DIR` wins. Otherwise the checkout's own `target/` is used when it can be
    written; a read-only checkout falls back to the platform temporary directory, so a
    clone under `/srv` or a package install still runs without elevated permissions.
    """
    explicit = os.environ.get("CARGO_TARGET_DIR")
    if explicit:
        return Path(explicit).expanduser().resolve()
    candidate = root / "target"
    try:
        candidate.mkdir(parents=True, exist_ok=True)
        probe = candidate / ".write-probe"
        probe.write_text("", encoding="utf-8")
        probe.unlink()
        return candidate.resolve()
    except OSError:
        return Path(tempfile.gettempdir()) / "better-questing-target"


def build(staging: Path) -> Path | None:
    environment = os.environ.copy()
    if shutil.which("cargo-sunrise-mod") is None:
        # A source checkout without the tool installed: build the one from this repository
        # instead of demanding a system-installed binary.
        tool = build_debug_tool(Path.cwd(), reuse=True)
        environment["PATH"] = f"{tool.parent}{os.pathsep}{environment.get('PATH', '')}"
    subprocess.run(
        ["cargo", "sunrise-mod", "build"], cwd=staging, check=True, env=environment
    )
    return built_package(staging)


def built_package(staging: Path) -> Path:
    packages = sorted((staging / "target" / "sunrise-mod").glob("*.smod"))
    if not packages:
        fail("cargo sunrise-mod build produced no .smod")
    return packages[-1]


def git_head(checkout: Path) -> str:
    try:
        return subprocess.check_output(
            ["git", "-C", str(checkout), "rev-parse", "HEAD"], text=True
        ).strip()
    except (OSError, subprocess.CalledProcessError) as error:
        fail(f"cannot read the commit of {checkout}: {error}")


def build_debug_tool(checkout: Path, reuse: bool = False) -> Path:
    """Build `cargo-sunrise-mod` in debug mode, the only build that trusts a developer key.

    `build()` may reuse an installed tool; a developer SDK must not, because a release
    build refuses the unsigned SDK no matter what `SUNRISE_SDK_TRUSTED_KEY` says.
    """
    if reuse and (existing := shutil.which("cargo-sunrise-mod")):
        return Path(existing)
    target = default_target(checkout)
    tool = target / "debug" / "cargo-sunrise-mod"
    # Always ask Cargo: a tool built from another commit must be rebuilt, and an up-to-date
    # one costs a no-op. Only a debug build trusts `SUNRISE_SDK_TRUSTED_KEY`.
    print(f"building the mod tool from {checkout} (debug)")
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "cargo-sunrise-mod"],
        cwd=checkout,
        check=True,
        env={**os.environ, "CARGO_TARGET_DIR": str(target)},
    )
    if not tool.is_file():
        fail(f"the mod tool build wrote no {tool}")
    return tool


def developer_sdk(checkout: Path, commit: str) -> Path:
    """Build the checkout's developer SDK once and return its release base folder.

    `tools/developer_sdk.sh` refuses an existing output folder, so the base is stable per
    commit and reused when it already holds the signed `sdk-<commit>/sdk.json`.
    """
    base = Path(
        os.environ.get(
            "BETTER_QUESTING_SDK_BASE",
            checkout / "target" / f"developer-sdk-{commit[:12]}",
        )
    ).resolve()
    sdk = base / f"sdk-{commit}"
    if not (sdk / "sdk.json").is_file():
        script = checkout / "tools" / "developer_sdk.sh"
        if not script.is_file():
            fail(f"{checkout} is not a Sunrise checkout: no {script}")
        print(f"building the developer SDK for {commit[:12]} in {base} (first run is slow)")
        subprocess.run(
            ["bash", str(script), str(base)],
            cwd=checkout,
            check=True,
            env=os.environ.copy(),
        )
    for required in (sdk / "sdk.json", base / "developer-key.pub"):
        if not required.is_file():
            fail(f"the developer SDK is incomplete: no {required}")
    return base


def build_from_checkout(staging: Path, checkout: Path, commit: str) -> Path:
    """Compile the mod against a developer SDK built from `checkout`.

    The mod tool's `build` compiles the library against the checkout's game, then packs the
    source `.smod` with `uses.json`. The library itself lives in the installed game build,
    never in the package.
    """
    head = git_head(checkout)
    if head != commit:
        fail(
            f"{checkout} is at {head}, but the manifest pins {commit}; "
            "check out the pinned commit first"
        )
    tool = build_debug_tool(checkout)
    base = developer_sdk(checkout, commit)
    key = (base / "developer-key.pub").read_text().strip()
    environment = os.environ.copy()
    environment["SUNRISE_SDK_BASE"] = str(base)
    environment["SUNRISE_SDK_TRUSTED_KEY"] = key
    environment["PATH"] = f"{tool.parent}{os.pathsep}{environment.get('PATH', '')}"
    environment.setdefault("CARGO_TARGET_DIR", str(default_target(checkout)))
    subprocess.run(["cargo", "sunrise-mod", "build"], cwd=staging, check=True, env=environment)
    return built_package(staging)


def check_native_package(package: Path) -> None:
    """Refuse a source-only package: a compiled build must carry its fit table."""
    with zipfile.ZipFile(package) as archive:
        names = set(archive.namelist())
    if "uses.json" not in names:
        fail(f"{package} has no uses.json: the native build did not run")
    if any(
        name.startswith("runtime/") and name.endswith((".so", ".dylib", ".dll"))
        for name in names
    ):
        fail(f"{package} carries code under runtime/, which the package reader refuses")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--build",
        action="store_true",
        help=(
            "compile the mod and write the .smod; with --sdk-dir, build a developer SDK "
            "from that checkout when no published SDK exists"
        ),
    )
    parser.add_argument(
        "--pack",
        action="store_true",
        help="write a source-only .smod without compiling or fit-checking it",
    )
    parser.add_argument(
        "--sdk-dir",
        type=Path,
        help=(
            "a local Sunrise checkout: writes the package's Cargo.lock, and with --build, "
            "compiles against a developer SDK built from it"
        ),
    )
    args = parser.parse_args()
    if args.pack and args.build:
        fail("--pack and --build both write dist/better_questing.smod; choose one")

    manifest = read_manifest()
    version = manifest["version"]
    staging = DIST / f"better_questing-{version}"
    clean_dist(staging)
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
        if args.sdk_dir is not None:
            package = build_from_checkout(
                staging, args.sdk_dir.resolve(), manifest["native"]["sunrise"]
            )
            check_native_package(package)
            archive = DIST / "better_questing.smod"
            shutil.copy2(package, archive)
            package = archive
        else:
            package = build(staging)
        if package is not None:
            with zipfile.ZipFile(package) as zip_file:
                entries = len(zip_file.infolist())
            print(f"{package} ({package.stat().st_size} bytes, {entries} entries)")


if __name__ == "__main__":
    main()
