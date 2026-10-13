#!/usr/bin/env bash
# Build the statically-linked `jack` binary and package it as the single M8 release
# artifact — `jack-<version>-linux-x64.tar.gz` (+ .sha256). This is the artifact the
# clean-container gate (#97) installs from and that the release pipeline (#100) publishes
# to the GitLab generic package registry.
#
# Static link, two supported routes (they are NOT equivalent):
#   * x86_64-unknown-linux-musl (DEFAULT, the SHIPPED artifact per the M8 decision) —
#     SELF-CONTAINED: musl has its own resolver/iconv and never dlopen()s NSS, so the binary
#     references no host shared object at all (`libnss_*`/`ld-linux` absent). Needs a musl C
#     cross-compiler (`musl-tools` / `x86_64-linux-musl-gcc`) for `ring`'s C/asm, and the
#     target added (`rustup target add x86_64-unknown-linux-musl`).
#   * x86_64-unknown-linux-gnu with `-C target-feature=+crt-static` — GLIBC-STATIC, kept as a
#     NON-DEFAULT option: no PT_INTERP, so it starts with no loader, but glibc still dlopen()s
#     the host's matching NSS/gconv objects (libnss_*.so.2) for hostname resolution and iconv,
#     so it is not portably static. Needs only the HOST C compiler.
# Either way `ldd`/`file` report a statically-linked executable and it runs with no interpreter
# and no Rust toolchain on the host. The musl route is additionally asserted to carry no glibc
# NSS/ld-linux reference. See docs/release/packaging.md §1.2.
#
# Usage:
#   ops/release.sh [--version V] [--target TRIPLE] [--out DIR] [--no-sha256] [--print-version]
#                  [--sage-gui PATH] [--no-sage] [--require-sage-bundle]
#   SAGE node bundling (#147): the artifact carries the pinned sage-gui, sourced by ops/sage-vendor.sh
#   (build from the pinned source) or --sage-gui <verified binary>. --no-sage omits it (dev only);
#   --require-sage-bundle makes a missing node a FAILURE (the shipping path sets this). The
#   artifact's CONTENTS are checked independently by ops/sage-bundle-gate.sh.
#
# Version resolution: --version, else $CI_COMMIT_TAG, else `v<workspace.version>-g<short-sha>`,
# where <workspace.version> is read from `[workspace.package]` in the root Cargo.toml — NEVER a
# literal. (#139: the old `v0.1.0-g<sha>` ignored a workspace bump, so a bump moved 5 crates and
# still shipped `jack-v0.1.0-…`.) `--print-version` prints the resolved version and exits, no build.
# Output:  <out>/jack-<version>-linux-x64.tar.gz  and  ...tar.gz.sha256
#
# The packaging itself reproduces no reference behavior (plan §6.2/§13): Jack's own
# artifact contract, pinned by docs/release/packaging.md.

set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD

VERSION="${CI_COMMIT_TAG:-}"
# SHIPPED default: musl-static (M8 decision, #99). Override with --target x86_64-unknown-linux-gnu
# for the non-default glibc-static route.
TRIPLE="x86_64-unknown-linux-musl"
OUT="$ROOT/dist"
DO_SHA=1
# SAGE node bundling (#147). The artifact MUST carry the pinned node, else install.sh's
# `$SRCDIR/sage-gui` branch is unreachable and Jack ships brainless. Sourced by ops/sage-vendor.sh
# (build from the pinned source, or --sage-gui <verified binary>). A missing node WARNS by default;
# the SHIPPING path sets --require-sage-bundle (or JACK_REQUIRE_SAGE_BUNDLE=1) to FAIL, and
# ops/sage-bundle-gate.sh independently inspects the artifact's contents.
SAGE_GUI="${JACK_SAGE_GUI:-}"
NO_SAGE=0
REQUIRE_SAGE="${JACK_REQUIRE_SAGE_BUNDLE:-0}"

while [ $# -gt 0 ]; do
    case "$1" in
        --version)  VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --target)   TRIPLE=$2; shift 2 ;;
        --target=*) TRIPLE=${1#*=}; shift ;;
        --out)      OUT=$2; shift 2 ;;
        --out=*)    OUT=${1#*=}; shift ;;
        --no-sha256) DO_SHA=0; shift ;;
        --sage-gui)  SAGE_GUI=$2; shift 2 ;;
        --sage-gui=*) SAGE_GUI=${1#*=}; shift ;;
        --no-sage)   NO_SAGE=1; shift ;;
        --require-sage-bundle) REQUIRE_SAGE=1; shift ;;
        --print-version) PRINT_VERSION=1; shift ;;
        -h|--help)  sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "release: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

# workspace_version(): the ONE source of truth — `[workspace.package].version` in the root
# manifest, never a literal (#139). Manifest parse first (deterministic, no toolchain);
# `cargo metadata` is the fallback. Called with cwd = the repo root (set at the top of this file).
workspace_version() {
    local v
    v="$(sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml \
         | sed -n 's/^version[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' | head -1)"
    if [ -z "$v" ]; then
        v="$(cargo metadata --no-deps --format-version 1 2>/dev/null \
             | python3 -c 'import sys,json; print(json.load(sys.stdin)["packages"][0]["version"])' 2>/dev/null || true)"
    fi
    printf '%s' "$v"
}

if [ -z "$VERSION" ]; then
    VERSION="v$(workspace_version)-g$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
fi

# --print-version: emit the resolved version and exit, no build. This is the seam version-gate.sh
# uses to prove the version FOLLOWS a workspace bump instead of a literal.
if [ "${PRINT_VERSION:-0}" = 1 ]; then
    printf '%s\n' "$VERSION"; exit 0
fi

HOST_TRIPLE=linux-x64
NAME="jack-${VERSION}-${HOST_TRIPLE}.tar.gz"
BINARY="target/${TRIPLE}/release/jack"

# --- build (static) -------------------------------------------------------------------
BUILD_FLAGS=(--release --workspace --all-features --target "$TRIPLE")
RUSTFLAGS_EXTRA=""
case "$TRIPLE" in
    *-musl)
        # musl targets link statically by default. cc-rs (ring's C/asm) looks for the exact
        # `<triple>-gcc` name; Debian's musl-tools ships it as plain `musl-gcc`, so point
        # cc-rs at that when the triple-named wrapper is absent.
        if ! command -v x86_64-linux-musl-gcc >/dev/null 2>&1 \
           && command -v musl-gcc >/dev/null 2>&1; then
            export CC_x86_64_unknown_linux_musl=musl-gcc
            echo "release: C cross-compiler -> musl-gcc"
        fi
        ;;
    *)      RUSTFLAGS_EXTRA="-C target-feature=+crt-static" ;;
esac
# $CARGO may carry a toolchain selector (e.g. `CARGO="cargo +1.96.1"`); word-split on purpose
# so the local fleet can build the >=1.88 dependency tree while CI's 1.98 uses the default.
# shellcheck disable=SC2086
CARGO_CMD=${CARGO:-cargo}
echo "release: building $TRIPLE (static)$([ -n "$RUSTFLAGS_EXTRA" ] && echo " via $RUSTFLAGS_EXTRA")"
RUSTFLAGS="${RUSTFLAGS:-} ${RUSTFLAGS_EXTRA}" \
    CARGO_INCREMENTAL=0 \
    $CARGO_CMD build "${BUILD_FLAGS[@]}"

[ -x "$BINARY" ] || { echo "release: expected binary at $BINARY" >&2; exit 1; }

if command -v file >/dev/null 2>&1; then
    file "$BINARY"
fi
# HARD gate: a statically-linked binary has no PT_INTERP segment, so it starts with no
# dynamic loader. Fail loudly if it has one — the M8 contract (#99/#97) is "runs with no
# interpreter", not "probably static".
# NOTE on the fallback: do NOT scan for the string `ld-linux`. A glibc-static binary
# contains that path (its bundled dlopen machinery) while still having no PT_INTERP, so a
# string scan would reject a valid artifact. `ldd` is the correct discriminator: a dynamic
# binary prints `name => path` lines, a static one prints "statically linked" / "not a
# dynamic executable" and nothing else.
if command -v readelf >/dev/null 2>&1; then
    if readelf -l "$BINARY" 2>/dev/null | grep -q 'INTERP'; then
        echo "release: ERROR: $BINARY has a dynamic interpreter (PT_INTERP) — not static" >&2
        exit 1
    fi
elif command -v ldd >/dev/null 2>&1; then
    if ldd "$BINARY" 2>&1 | grep -q '=>'; then
        echo "release: ERROR: $BINARY is dynamically linked (ldd shows dependencies)" >&2
        exit 1
    fi
else
    echo "release: WARNING: neither readelf nor ldd present — static linkage unverified" >&2
fi

# The shipped (musl) artifact must be SELF-CONTAINED, not merely interpreter-less: a
# glibc-static binary passes the PT_INTERP gate yet still references libnss_* / ld-linux.
# Fail if the musl build carries those — that would mean it is not really the musl route.
case "$TRIPLE" in
    *-musl)
        if grep -qaE 'libnss_|ld-linux' "$BINARY"; then
            echo "release: ERROR: musl target but $BINARY references glibc NSS/ld-linux — not self-contained" >&2
            exit 1
        fi
        ;;
esac

# --- stage ----------------------------------------------------------------------------
STAGE=$(mktemp -d "${TMPDIR:-/tmp}/jack-release.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT
install -m 0755 "$BINARY" "$STAGE/jack"
install -m 0755 "$ROOT/install.sh" "$STAGE/install.sh"
for extra in LICENSE NOTICE; do
    if [ -f "$ROOT/$extra" ]; then
        install -m 0644 "$ROOT/$extra" "$STAGE/$extra"
    fi
done

# --- bundle the pinned SAGE node (#147) ------------------------------------------------
# Without this the artifact is brainless and install.sh's `$SRCDIR/sage-gui` branch never fires.
GUI_DEST="$STAGE/sage-gui"
if [ "$NO_SAGE" = 1 ]; then
    echo "release: --no-sage: the artifact will NOT contain sage-gui (dev build only)" >&2
elif [ -n "$SAGE_GUI" ]; then
    install -m 0755 "$SAGE_GUI" "$GUI_DEST"
    JACK_SAGE_BIN="$GUI_DEST" bash "$ROOT/ops/sage-pin-check.sh" ||
        { echo "release: ERROR: --sage-gui does not match sage-version.lock" >&2; exit 1; }
    echo "release: bundled sage-gui from $SAGE_GUI"
elif bash "$ROOT/ops/sage-vendor.sh" "$GUI_DEST" >/dev/null 2>&1; then
    echo "release: bundled the pinned sage-gui (built from source at the pinned sha)"
else
    WARN="release: WARNING: no sage-gui bundled — the artifact installs with NO SAGE node. Provide a Go toolchain, or --sage-gui <verified binary>."
    if [ "$REQUIRE_SAGE" = 1 ]; then
        echo "$WARN" >&2
        echo "release: --require-sage-bundle: refusing to ship a node-less artifact" >&2
        exit 1
    fi
    echo "$WARN" >&2
fi

mkdir -p "$OUT"
tar -czf "$OUT/$NAME" -C "$STAGE" .
if [ "$DO_SHA" = 1 ]; then
    ( cd "$OUT" && sha256sum "$NAME" > "$NAME.sha256" )
fi

echo "release: artifact  $OUT/$NAME"
echo "release: checksum  $(cat "$OUT/$NAME.sha256" 2>/dev/null || echo '(skipped)')"
