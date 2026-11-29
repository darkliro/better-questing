#!/usr/bin/env bash
# Build the package from this checkout and launch it in a prepared Sunrise client.
#
# Required:
#   SUNRISE_RESOURCES   the prepared client resources, e.g. ~/.local/share/sunrise-client/26.3
# Optional:
#   SUNRISE_CHECKOUT    a Sunrise checkout at the commit pinned in mod/sunrise-mod.toml
#                       (default: ../sunrise-test, then $HOME/sunrise-test)
#   SUNRISE_SDK_BASE    an already built developer SDK base folder; derived from the checkout
#                       when omitted
#   SUNRISE_SDK_TRUSTED_KEY  the matching developer key; read from the base folder when omitted
#   CARGO_TARGET_DIR    where cargo and cargo-sunrise-mod build (default: <repo>/target,
#                       or the system temp dir when the checkout is read-only)
#
# Any extra arguments are forwarded to the game, after `--`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECKOUT="${SUNRISE_CHECKOUT:-$ROOT/../sunrise-test}"
if [[ ! -d "$CHECKOUT" ]]; then
    CHECKOUT="$HOME/sunrise-test"
fi
RESOURCES="${SUNRISE_RESOURCES:?set SUNRISE_RESOURCES to the prepared sunrise-client resources}"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
if ! mkdir -p "$TARGET" 2>/dev/null || [[ ! -w "$TARGET" ]]; then
    TARGET="${TMPDIR:-/tmp}/better-questing-target"
    mkdir -p "$TARGET"
fi
TOOLCHAIN="${RUSTUP_TOOLCHAIN:-1.99.1}"
COMMIT="$(sed -n 's/^sunrise = "\([0-9a-f]\{40\}\)"/\1/p' "$ROOT/mod/sunrise-mod.toml")"
if [[ -z "$COMMIT" ]]; then
    echo "error: mod/sunrise-mod.toml has no 40-hex [native].sunrise pin" >&2
    exit 1
fi

export RUSTUP_TOOLCHAIN="$TOOLCHAIN"
export CARGO_TARGET_DIR="$TARGET"
export RUSTC_WRAPPER="${RUSTC_WRAPPER:-sccache}"
export CARGO_INCREMENTAL=0
export BETTER_QUESTING_SDK_BASE="${BETTER_QUESTING_SDK_BASE:-$CHECKOUT/target/developer-sdk-${COMMIT:0:12}}"

echo "packaging against $CHECKOUT ($COMMIT)"
python3 "$ROOT/packaging/build_smod.py" --sdk-dir "$CHECKOUT" --build

STAGE="$ROOT/dist/better_questing-$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/mod/sunrise-mod.toml" | head -1)"
if [[ ! -d "$STAGE" ]]; then
    echo "error: no staging folder at $STAGE" >&2
    exit 1
fi

export SUNRISE_SDK_BASE="${SUNRISE_SDK_BASE:-$BETTER_QUESTING_SDK_BASE}"
if [[ -z "${SUNRISE_SDK_TRUSTED_KEY:-}" && -f "$SUNRISE_SDK_BASE/developer-key.pub" ]]; then
    export SUNRISE_SDK_TRUSTED_KEY="$(cat "$SUNRISE_SDK_BASE/developer-key.pub")"
fi
export PATH="$TARGET/debug:$PATH"

cd "$STAGE"
exec cargo sunrise-mod run --resources "$RESOURCES" -- --world BQTest --creative "$@"
