#!/usr/bin/env bash
# SAGE pin check (#147) — does the bundled sage-gui match sage-version.lock?
#
# It is MANUAL by nature (CI has no sage-gui bundle): the real check runs when a
# bundle exists — `install.sh` invokes it against the freshly installed `sage-gui`,
# and anyone can run it directly:
#     JACK_SAGE_BIN=/path/to/sage-gui bash ops/sage-pin-check.sh
#     bash ops/sage-pin-check.sh --self-test
#
# Honesty (the #183 lesson): a pin with no staleness check rots silently — the same
# shape as m8-gate-staleness. So this exits NON-ZERO on drift, is INDETERMINATE
# (stated, exit 3) when there is no bundle to inspect, and `--self-test` proves it
# goes RED on a mismatched bundle instead of only ever printing OK. (exit 3, not 0:
# a caller VERIFYING a binary it just produced must not read "nothing to check" as a pass.)
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LOCK="$ROOT/sage-version.lock"

read_pin() { sed -n "s/^$1=//p" "$LOCK" | head -1; }

# check <bin> — 0 when the bundle matches the pin, non-zero otherwise.
check() {
    local bin="$1" tag sha short out
    tag="$(read_pin SAGE_TAG)"
    sha="$(read_pin SAGE_SHA)"
    short="${sha:0:12}"
    out="$("$bin" version 2>&1 || true)"
    case "$out" in
        *"$tag"*) ;;
        *) echo "FAIL: bundled sage-gui reports '$out'; pin tag is $tag"; return 1 ;;
    esac
    case "$out" in
        *"$sha"* | *"$short"*) ;;
        *) echo "FAIL: bundled sage-gui does not report pinned commit $sha (got: '$out')"; return 1 ;;
    esac
    echo "OK: bundled sage-gui matches pin $tag ($sha)"
    return 0
}

if [ "${1:-}" = "--self-test" ]; then
    [ -f "$LOCK" ] || { echo "SELF-TEST FAIL: no pin file $LOCK"; exit 1; }
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT
    tag="$(read_pin SAGE_TAG)"
    sha="$(read_pin SAGE_SHA)"
    short="${sha:0:12}"
    printf '#!/bin/sh\necho "sage-gui %s (commit %s, built today)"\n' "$tag" "$short" >"$TMP/match"
    printf '#!/bin/sh\necho "sage-gui v0.0.0 (commit deadbeefdeadbeef, built yesterday)"\n' >"$TMP/drift"
    printf '#!/bin/sh\necho "sage-gui %s (commit deadbeefdeadbeef, built today)"\n' "$tag" >"$TMP/wrongcommit"
    chmod +x "$TMP/match" "$TMP/drift" "$TMP/wrongcommit"

    fails=0
    if check "$TMP/match" >/dev/null; then echo "ok:   matching bundle accepted"; else
        echo "FAIL: matching bundle rejected"; fails=$((fails + 1)); fi
    if check "$TMP/drift" >/dev/null 2>&1; then echo "FAIL: drifting tag NOT caught"; fails=$((fails + 1)); else
        echo "ok:   drifting tag rejected"; fi
    if check "$TMP/wrongcommit" >/dev/null 2>&1; then echo "FAIL: right tag, wrong commit NOT caught"; fails=$((fails + 1)); else
        echo "ok:   right tag but wrong commit rejected"; fi
    if [ "$fails" -eq 0 ]; then echo "SELF-TEST PASS: match accepted; drift + wrong-commit rejected"; exit 0; fi
    echo "SELF-TEST FAIL: $fails case(s)"; exit 1
fi

[ -f "$LOCK" ] || { echo "FAIL: missing pin file $LOCK"; exit 1; }
BIN="${JACK_SAGE_BIN:-}"
[ -n "$BIN" ] || BIN="$(command -v sage-gui 2>/dev/null || true)"
if [ -z "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "INDETERMINATE: no sage-gui to check against pin $(read_pin SAGE_TAG) ($(read_pin SAGE_SHA)) — set JACK_SAGE_BIN or install the bundle"
    # exit 3, NOT 0: a caller that uses this to VERIFY a binary it just produced must treat
    # "nothing to check" as a FAILURE, not a pass. (Caught in CI: a mis-built sage-gui that landed
    # nowhere made sage-vendor print INDETERMINATE and still report success.)
    exit 3
fi
check "$BIN"
