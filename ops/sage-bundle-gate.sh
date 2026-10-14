#!/usr/bin/env bash
# SAGE bundle gate (#147) — does the RELEASE ARTIFACT actually CONTAIN the node?
#
# WHY THIS IS NEW WORK. Every existing test passes over a node-less artifact:
#   * ops/release.sh built `jack` + install.sh + LICENSE + NOTICE and nothing else — no sage-gui;
#   * install.sh's bundle branch ("if a sage-gui was shipped alongside the artifact") was therefore
#     NEVER reachable — it was waiting for a file the build never produced;
#   * the M8 clean-container gate proves install.sh RUNS against an artifact. It says nothing about
#     what the artifact HAD TO WORK WITH. `tar tzf` gave exactly ./jack ./install.sh ./LICENSE
#     ./NOTICE, and every gate was green — the closed-on-a-spec shape of #141/#144 in a new place.
#
# So this gate checks the artifact's CONTENTS, not the installer's behaviour:
#   1. the tarball CONTAINS ./sage-gui;
#   2. the extracted sage-gui is EXECUTABLE;
#   3. its `sage-gui version` matches sage-version.lock (tag + full sha) — the same pin
#      ops/sage-pin-check.sh enforces.
# It is NEGATIVE-CONTROLLED: `--self-test` builds synthetic tarballs and proves it goes RED when the
# file is REMOVED, when it is not executable, and when the version drifts — so a green cannot mean
# "the scan matched nothing".
#
#   ops/sage-bundle-gate.sh <tarball>       # PASS(0) / FAIL(1); run from anywhere
#   ops/sage-bundle-gate.sh --self-test     # prove all four branches on synthetic tarballs
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LOCK="$ROOT/sage-version.lock"

read_pin() { sed -n "s/^$1=//p" "$LOCK" | head -1; }

# check_bundle <tarball> — 0 when the artifact contains an executable node matching the pin.
check_bundle() {
    local tb="$1" tmp tag sha short out
    [ -f "$tb" ] || { echo "FAIL: no tarball at $tb"; return 1; }
    tag="$(read_pin SAGE_TAG)"
    sha="$(read_pin SAGE_SHA)"
    short="${sha:0:12}"

    if ! tar tzf "$tb" 2>/dev/null | grep -qx './sage-gui'; then
        echo "FAIL: $tb contains no ./sage-gui — the node was not bundled"
        return 1
    fi
    tmp="$(mktemp -d)"
    local rc=0
    if ! tar xzf "$tb" -C "$tmp" ./sage-gui 2>/dev/null; then
        echo "FAIL: could not extract ./sage-gui from $tb"
        rc=1
    elif [ ! -x "$tmp/sage-gui" ]; then
        echo "FAIL: ./sage-gui in the artifact is not executable"
        rc=1
    else
        out="$("$tmp/sage-gui" version 2>&1 || true)"
        case "$out" in
            *"$tag"*) ;;
            *) echo "FAIL: bundled sage-gui reports '$out'; pin tag is $tag"; rc=1 ;;
        esac
        if [ "$rc" -eq 0 ]; then
            case "$out" in
                *"$sha"* | *"$short"*) ;;
                *) echo "FAIL: bundled sage-gui does not report pinned commit $sha (got: '$out')"; rc=1 ;;
            esac
        fi
    fi
    rm -rf "$tmp"
    if [ "$rc" -eq 0 ]; then
        echo "OK: $tb contains an executable sage-gui matching pin $tag ($sha)"
    fi
    return "$rc"
}

_self_test() {
    [ -f "$LOCK" ] || { echo "SELF-TEST FAIL: no pin file $LOCK"; exit 1; }
    local tag sha short tmp fails=0
    tag="$(read_pin SAGE_TAG)"; sha="$(read_pin SAGE_SHA)"; short="${sha:0:12}"
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    mksage() { printf '#!/bin/sh\necho "%s"\n' "$1" >"$2"; chmod "$3" "$2"; }
    mkstage() { # gradestage <tar> ; then caller fills $tmp/stage
        ( cd "$tmp/stage" && tar czf "$1" . )
    }

    # (1) matching, executable -> PASS
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit $short, built today)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/good.tgz"
    if check_bundle "$tmp/good.tgz" >/dev/null; then echo "ok:   matching bundle accepted"; else
        echo "FAIL: matching bundle rejected"; fails=$((fails + 1)); fi

    # (2) sage-gui REMOVED -> RED (the negative control this gate exists for)
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"; printf '#!/bin/sh\necho jack\n' >"$tmp/stage/jack"; chmod 755 "$tmp/stage/jack"
    mkstage "$tmp/missing.tgz"
    if check_bundle "$tmp/missing.tgz" >/dev/null 2>&1; then echo "FAIL: bundle WITHOUT sage-gui NOT caught"; fails=$((fails + 1)); else
        echo "ok:   bundle without sage-gui rejected"; fi

    # (3) not executable -> RED
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 644
    mkstage "$tmp/noexec.tgz"
    if check_bundle "$tmp/noexec.tgz" >/dev/null 2>&1; then echo "FAIL: non-executable sage-gui NOT caught"; fails=$((fails + 1)); else
        echo "ok:   non-executable sage-gui rejected"; fi

    # (4) version drifts from the pin -> RED
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui v0.0.0 (commit deadbeefdeadbeef)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/drift.tgz"
    if check_bundle "$tmp/drift.tgz" >/dev/null 2>&1; then echo "FAIL: drifting sage-gui NOT caught"; fails=$((fails + 1)); else
        echo "ok:   drifting sage-gui rejected"; fi

    if [ "$fails" -eq 0 ]; then echo "SELF-TEST PASS: matching accepted; missing/!exec/drift rejected"; exit 0; fi
    echo "SELF-TEST FAIL: $fails case(s)"; exit 1
}

case "${1:-}" in
    --self-test) _self_test ;;
    "") echo "usage: ops/sage-bundle-gate.sh <tarball> | --self-test" >&2; exit 2 ;;
    *) check_bundle "$1" ;;
esac
