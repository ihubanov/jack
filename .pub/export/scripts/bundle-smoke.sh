#!/usr/bin/env bash
# Clean-machine bundle smoke (#269 A1, #272) — the artifact ALONE is the subject.
#
# Takes `jack-<version>-linux-x64.tar.gz` and does exactly what a user does, in a throwaway
# prefix and an EMPTY environment (env -i: fresh HOME, explicit minimal PATH, no inherited
# variables):
#
#   1. unpack the tarball into a sandbox;
#   2. run the TARBALL'S OWN install.sh, offline (sibling binaries, no network);
#   3. assert every component landed (jack, sage-gui, hunch.pyz, the jack-hunch shim);
#   4. run the TARBALL'S OWN ops/bundle-health-check.sh against the installed prefix —
#      the check install.sh could not reach before #269. The member's ARTIFACT path is `ops/`
#      (a contract with shipped tarballs); its repo source is `scripts/bundle-health-check.sh`.
#
# This script is the job body slice A wires into CI (#270); it never edits .gitlab-ci.yml.
# It builds nothing: an artifact argument is REQUIRED, so "no artifact" fails instead of
# silently testing this host's target/ tree.
#
# Usage:
#   scripts/bundle-smoke.sh <artifact.tar.gz> [--keep]
#
# Env: JACK_BUNDLE_ARTIFACT (alternative to the positional argument)
# Exit: 0 PASS, 1 FAIL (named step), 2 usage.

set -euo pipefail

PROG=bundle-smoke
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

usage() { sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'; }

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --keep)    KEEP=1; shift ;;
        -h|--help) usage; exit 0 ;;
        -*)        die "usage error: unknown option '$1'" 2 ;;
        *)         [ -z "$ART" ] || die "usage error: more than one artifact given" 2; ART=$1; shift ;;
    esac
done
[ -n "$ART" ] || { usage; exit 2; }

[ -f "$ART" ] || die "artifact not found: $ART — this smoke installs a REAL tarball, it builds nothing" 2

SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-smoke.XXXXXX")"
cleanup() {
    if [ "$KEEP" = 1 ]; then say "sandbox kept at $SB"; else rm -rf "$SB"; fi
}
trap cleanup EXIT

HOME_DIR="$SB/home"
PREFIX="$SB/prefix"
TMPDIR_SB="$SB/tmp"
UNPACK="$SB/artifact"
mkdir -p "$HOME_DIR" "$TMPDIR_SB" "$UNPACK"

# A minimal PATH, stated rather than inherited. sh/tar/install/mktemp live in these. python3 is
# NOT needed from the caller since #516: the bundle carries its own pinned interpreter.
MIN_PATH="/usr/local/bin:/usr/bin:/bin"

say "artifact  $ART"
say "sandbox   $SB"

# --- 1. unpack ------------------------------------------------------------------------------
tar -xzf "$ART" -C "$UNPACK" || die "unpack failed: $ART"
[ -f "$UNPACK/install.sh" ] || die "artifact carries no install.sh — not a bundle artifact"
for f in jack sage-gui hunch.pyz python-runtime.tar.gz bundle.lock sage-version.lock; do
    [ -e "$UNPACK/$f" ] || die "artifact is missing $f — not a full bundle (see #269 A1 / #516)"
done
say "unpacked  jack, sage-gui, hunch.pyz, python-runtime.tar.gz, bundle.lock, sage-version.lock"

# --- 2. install from the artifact, with an empty environment --------------------------------
if ! env -i HOME="$HOME_DIR" PATH="$MIN_PATH" TMPDIR="$TMPDIR_SB" \
        sh "$UNPACK/install.sh" --prefix "$PREFIX"; then
    die "install.sh FAILED from the artifact alone (see its message above for the component)"
fi
say "installed via the artifact's own install.sh"

# --- 3. assert the installed tree ----------------------------------------------------------
[ -x "$PREFIX/bin/jack" ]      || die "missing component: $PREFIX/bin/jack"
[ -x "$PREFIX/bin/sage-gui" ]  || die "missing component: $PREFIX/bin/sage-gui"
[ -f "$PREFIX/lib/jack/hunch.pyz" ] || die "missing component: $PREFIX/lib/jack/hunch.pyz"
[ -x "$PREFIX/bin/jack-hunch" ] || die "missing component: $PREFIX/bin/jack-hunch (judge shim)"
[ -x "$PREFIX/lib/jack/python/bin/python3" ] ||
    die "missing component: $PREFIX/lib/jack/python/bin/python3 (the judge's bundled interpreter, #516)"
say "tree      jack + sage-gui + hunch.pyz + jack-hunch + bundled python all present"

# #516: prove the judge needs NO host interpreter. PATH carries the shim ONLY, so `command -v
# python3` inside it cannot find one; the bundled absolute path is the only way this can work.
if ! env -i HOME="$HOME_DIR" PATH="$PREFIX/bin" TMPDIR="$TMPDIR_SB" \
        "$PREFIX/bin/jack-hunch" --version; then
    die "jack-hunch failed with no python3 on PATH — the judge is still host-interpreter dependent (#516)"
fi
say "judge     jack-hunch runs with no host python3 on PATH (bundled interpreter only)"

# --- 4. the SHIPPED health check, against the installed prefix ------------------------------
[ -f "$UNPACK/ops/bundle-health-check.sh" ] || die "artifact ships no ops/bundle-health-check.sh — the check is unreachable (the #269 defect)"
if ! env -i HOME="$HOME_DIR" PATH="$PREFIX/bin:$MIN_PATH" TMPDIR="$TMPDIR_SB" \
        bash "$UNPACK/ops/bundle-health-check.sh" --prefix "$PREFIX"; then
    die "bundle-health-check FAILED — the component named above did not verify"
fi

say "PASS: bundle smoke green — install, pins and the judge all verified from the artifact alone"
