#!/usr/bin/env bash
# Build the statically-linked `jack` binary and package it as the single M8 release
# artifact — `jack-<version>-linux-x64.tar.gz` (+ .sha256). This is the artifact the
# clean-container gate (#97) installs from and that the release pipeline (#100) publishes
# to the GitLab generic package registry.
#
# Static link, two supported routes:
#   * x86_64-unknown-linux-gnu with `-C target-feature=+crt-static` (default) — links the
#     glibc it is built against into the binary; needs only the HOST C compiler, so it
#     works on the stock `rust:1-bookworm` runner with no extra packages.
#   * x86_64-unknown-linux-musl — needs a musl C cross-compiler (`musl-tools`) for `ring`'s
#     C/asm; pass `--target x86_64-unknown-linux-musl` once that is installed.
# Either way `ldd`/`file` report a statically-linked executable and it runs with no libc,
# no interpreter and no Rust toolchain on the host.
#
# Usage:
#   ops/release.sh [--version V] [--target TRIPLE] [--out DIR] [--no-sha256]
#
# Version resolution: --version, else $CI_COMMIT_TAG, else `v0.1.0-g<short-sha>`.
# Output:  <out>/jack-<version>-linux-x64.tar.gz  and  ...tar.gz.sha256
#
# The packaging itself reproduces no reference behavior (plan §6.2/§13): Jack's own
# artifact contract, pinned by docs/release/packaging.md.

set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD

VERSION="${CI_COMMIT_TAG:-}"
TRIPLE="x86_64-unknown-linux-gnu"
OUT="$ROOT/dist"
DO_SHA=1

while [ $# -gt 0 ]; do
    case "$1" in
        --version)  VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --target)   TRIPLE=$2; shift 2 ;;
        --target=*) TRIPLE=${1#*=}; shift ;;
        --out)      OUT=$2; shift 2 ;;
        --out=*)    OUT=${1#*=}; shift ;;
        --no-sha256) DO_SHA=0; shift ;;
        -h|--help)  sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "release: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

if [ -z "$VERSION" ]; then
    VERSION="v0.1.0-g$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
fi
HOST_TRIPLE=linux-x64
NAME="jack-${VERSION}-${HOST_TRIPLE}.tar.gz"
BINARY="target/${TRIPLE}/release/jack"

# --- build (static) -------------------------------------------------------------------
BUILD_FLAGS=(--release --workspace --all-features --target "$TRIPLE")
RUSTFLAGS_EXTRA=""
case "$TRIPLE" in
    *-musl) ;;                                   # musl targets link statically by default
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
# HARD gate: a statically-linked binary has no PT_INTERP segment and no `ld-linux` reference.
# If either check fails the artifact is not static, so the build fails loudly — the M8
# contract (#99/#97) is "runs with no dynamic loader", not "probably static".
if command -v readelf >/dev/null 2>&1; then
    if readelf -l "$BINARY" 2>/dev/null | grep -q 'INTERP'; then
        echo "release: ERROR: $BINARY has a dynamic interpreter (PT_INTERP) — not static" >&2
        exit 1
    fi
elif grep -qa 'ld-linux' "$BINARY"; then
    echo "release: ERROR: $BINARY references ld-linux — not static" >&2
    exit 1
fi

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

mkdir -p "$OUT"
tar -czf "$OUT/$NAME" -C "$STAGE" .
if [ "$DO_SHA" = 1 ]; then
    ( cd "$OUT" && sha256sum "$NAME" > "$NAME.sha256" )
fi

echo "release: artifact  $OUT/$NAME"
echo "release: checksum  $(cat "$OUT/$NAME.sha256" 2>/dev/null || echo '(skipped)')"
