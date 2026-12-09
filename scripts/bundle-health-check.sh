#!/usr/bin/env bash
# Bundle health check (#269 A3, #272) — does an INSTALLED bundle actually WORK?
#
# This script lives in `scripts/` (public since #709 p2) and is STAGED into the release artifact
# under `ops/` — that artifact-internal path is the contract with install.sh and with already
# shipped tarballs, so it does not follow the repo move. In the artifact the checker sits next to
# `bundle.lock`, `sage-version.lock` and the installed tree.
#
# Checks, IN ORDER, naming the failing component:
#   1. jack      — `jack --version` runs and prints something
#   2. sage-gui  — its own report carries SAGE_TAG + SAGE_SHA from `sage-version.lock`
#   3. hunch     — its own report carries HUNCH_TAG + HUNCH_SHA from `bundle.lock`
#   4. judge     — one calibrated yes/no through `hunch --selftest` (#271), which stands up its
#                  own OpenAI-compatible stub; no network and no model credentials needed
#
# A binary that is present but reports the wrong pin is a FAILURE, not a warning: this is the
# "a hunch built from another commit turns the install RED, with the component named" acceptance.
#
# Usage:
#   scripts/bundle-health-check.sh [--prefix DIR]
#   scripts/bundle-health-check.sh --self-test    # CI-safe: stub components + pin files, no bundle
#
# Env: PREFIX (default ~/.local), JACK_BIN, JACK_SAGE_BIN, JACK_HUNCH
# Exit: 0 healthy, 1 a named component failed, 2 usage, 3 INDETERMINATE (no bundle installed)

set -euo pipefail

PROG=bundle-health-check
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
fail() { printf '%s: FAIL: %s\n' "$PROG" "$*" >&2; exit 1; }

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
SAGE_LOCK="$ROOT/sage-version.lock"
BUNDLE_LOCK="$ROOT/bundle.lock"

read_pin() { sed -n "s/^$2=//p" "$1" | head -1; }

# hunch_python — the interpreter the judge runs under (#516). The bundle's OWN pinned CPython is
# preferred; the host python3 is only a fallback for legacy artifacts. Empty output means neither.
hunch_python() {
    local bundled="${PREFIX:-}/lib/jack/python/bin/python3"
    if [ -x "$bundled" ]; then printf '%s\n' "$bundled"; return 0; fi
    command -v python3 2>/dev/null || return 1
}

# hunch_exec <path> [args...] — a zipapp is run through the selected interpreter; an installed shim
# is run as-is (it selects the interpreter itself).
hunch_exec() {
    local bin="$1" py; shift
    case "$bin" in
        *.pyz)
            py="$(hunch_python)" || { say "FAIL: judge — no interpreter: the bundled Python runtime is absent and no python3 is on PATH (#516)"; return 1; }
            "$py" "$bin" "$@" ;;
        *)     "$bin" "$@" ;;
    esac
}

# check_jack <bin>
check_jack() {
    local bin="$1" out
    [ -x "$bin" ] || { say "FAIL: jack — not executable at $bin"; return 1; }
    out="$("$bin" --version 2>&1)" || { say "FAIL: jack — '$bin --version' exited non-zero: $out"; return 1; }
    [ -n "$out" ] || { say "FAIL: jack — '$bin --version' printed nothing"; return 1; }
    say "OK: jack — $out"
}

# check_sage <bin> <lock>
check_sage() {
    local bin="$1" lock="$2" tag sha short out
    [ -x "$bin" ] || { say "FAIL: sage-gui — not executable at $bin"; return 1; }
    [ -f "$lock" ] || { say "FAIL: sage-gui — no pin file at $lock"; return 1; }
    tag="$(read_pin "$lock" SAGE_TAG)"
    sha="$(read_pin "$lock" SAGE_SHA)"
    [ -n "$tag" ] && [ -n "$sha" ] || { say "FAIL: sage-gui — $lock names no SAGE_TAG/SAGE_SHA"; return 1; }
    short="${sha:0:12}"
    out="$("$bin" version 2>&1 || true)"
    case "$out" in
        *"$tag"*) ;;
        *) say "FAIL: sage-gui — reports '$out'; pin tag is $tag"; return 1 ;;
    esac
    case "$out" in
        *"$sha"*|*"$short"*) ;;
        *) say "FAIL: sage-gui — does not report pinned commit $sha (got '$out')"; return 1 ;;
    esac
    say "OK: sage-gui — matches pin $tag ($sha)"
}

# check_hunch <path> <lock>
check_hunch() {
    local bin="$1" lock="$2" tag sha short out
    [ -f "$bin" ] || { say "FAIL: hunch — not installed at $bin"; return 1; }
    [ -f "$lock" ] || { say "FAIL: hunch — no bundle lock at $lock"; return 1; }
    tag="$(read_pin "$lock" HUNCH_TAG)"
    sha="$(read_pin "$lock" HUNCH_SHA)"
    [ -n "$tag" ] && [ -n "$sha" ] || { say "FAIL: hunch — $lock names no HUNCH_TAG/HUNCH_SHA"; return 1; }
    short="${sha:0:12}"
    out="$(hunch_exec "$bin" --version 2>&1 || true)"
    case "$out" in
        *"$tag"*) ;;
        *) say "FAIL: hunch — reports '$out'; pin tag is $tag"; return 1 ;;
    esac
    case "$out" in
        *"$sha"*|*"$short"*) ;;
        *) say "FAIL: hunch — does not report pinned commit $sha (got '$out')"; return 1 ;;
    esac
    say "OK: hunch — matches pin $tag ($sha)"
}

# check_judge <path> — prove a judge ANSWERS, not merely that a file exists (#269 A3).
check_judge() {
    local bin="$1" out
    out="$(hunch_exec "$bin" --selftest 2>&1)" || {
        say "FAIL: judge — 'hunch --selftest' exited non-zero (a judge did not answer): $out"
        return 1
    }
    say "OK: judge — hunch --selftest answered against its stub model"
}

# #436 S3 route (a): the memory gate's judge is SAGE's OWN, served by the managed Ollama the
# node installs. Jack bundles no judge model, so there is no judge-model artifact to verify here.

# --- self-test: prove every check goes RED on a named drift, no bundle needed ---------------
self_test() {
    local fails=0
    command -v python3 >/dev/null 2>&1 ||
        { echo "SELF-TEST FAIL: python3 is required (the Hunch stub is a python zipapp, as #269 A2 states)"; return 1; }
    ST_TMP="$(mktemp -d)"
    trap 'rm -rf "$ST_TMP"' EXIT
    mkdir -p "$ST_TMP/bin"

    printf '#!/bin/sh\necho "jack v0.0.0-selftest"\n' > "$ST_TMP/bin/jack"
    printf '#!/bin/sh\necho "sage-gui v11.23.23 (commit 96c297521ea5, built today)"\n' > "$ST_TMP/bin/sage-gui-ok"
    printf '#!/bin/sh\necho "sage-gui v0.0.0 (commit deadbeefdead, built today)"\n' > "$ST_TMP/bin/sage-gui-drift"
    printf '#!/bin/sh\nexit 1\n' > "$ST_TMP/bin/jack-broken"
    chmod +x "$ST_TMP/bin/"*

    printf 'SAGE_TAG=v11.23.23\nSAGE_SHA=96c297521ea5790029f1d0dffca0087db402d6e6\n' > "$ST_TMP/sage.lock"
    printf 'BUNDLE_SAGE_LOCK=sage-version.lock\nHUNCH_TAG=v1.6.2\nHUNCH_SHA=5016deb108ad1511794cd75fc63fb83090cdaa14\n' > "$ST_TMP/bundle.lock"

    # Hunch stubs are Python, run through the real path (`python3 <file>.pyz`) — a zipapp is a
    # python program, and python3 >= 3.10 is a stated host prerequisite of the bundle (#269 A2).
    cat > "$ST_TMP/hunch-ok.pyz" <<'EOF'
import sys
if sys.argv[1:] == ["--version"]:
    print("hunch v1.6.2 (commit 5016deb108ad, built today)")
elif sys.argv[1:] == ["--selftest"]:
    print("selftest: judge answered yes to a calibrated question")
else:
    sys.exit(2)
EOF
    cat > "$ST_TMP/hunch-drift.pyz" <<'EOF'
import sys
if sys.argv[1:] == ["--version"]:
    print("hunch v0.9.9 (commit deadbeefdead, built yesterday)")
elif sys.argv[1:] == ["--selftest"]:
    pass
else:
    sys.exit(2)
EOF
    cat > "$ST_TMP/hunch-noselftest.pyz" <<'EOF'
import sys
if sys.argv[1:] == ["--version"]:
    print("hunch v1.6.2 (commit 5016deb108ad, built today)")
else:
    print("no judge: stub endpoint refused the request")
    sys.exit(1)
EOF

    expect_ok()   { if "$@" >/dev/null 2>&1; then echo "ok:   $LABEL accepted"; else echo "FAIL: $LABEL rejected"; fails=$((fails+1)); fi; }
    expect_red()  { if "$@" >/dev/null 2>&1; then echo "FAIL: $LABEL NOT caught"; fails=$((fails+1)); else echo "ok:   $LABEL rejected"; fi; }

    LABEL="healthy jack"      expect_ok  check_jack "$ST_TMP/bin/jack"
    LABEL="broken jack"       expect_red check_jack "$ST_TMP/bin/jack-broken"
    LABEL="matching sage-gui" expect_ok  check_sage "$ST_TMP/bin/sage-gui-ok" "$ST_TMP/sage.lock"
    LABEL="drifting sage-gui" expect_red check_sage "$ST_TMP/bin/sage-gui-drift" "$ST_TMP/sage.lock"
    LABEL="matching hunch"    expect_ok  check_hunch "$ST_TMP/hunch-ok.pyz" "$ST_TMP/bundle.lock"
    LABEL="drifting hunch"    expect_red check_hunch "$ST_TMP/hunch-drift.pyz" "$ST_TMP/bundle.lock"
    LABEL="answering judge"   expect_ok  check_judge "$ST_TMP/hunch-ok.pyz"
    LABEL="silent judge"      expect_red check_judge "$ST_TMP/hunch-noselftest.pyz"

    if [ "$fails" -eq 0 ]; then
        echo "SELF-TEST PASS: pin match accepted; jack, sage-gui and hunch drift + a silent judge rejected"
        return 0
    fi
    echo "SELF-TEST FAIL: $fails case(s)"
    return 1
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit $?
fi

PREFIX="${PREFIX:-}"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)   [ $# -ge 2 ] || { say "usage error: --prefix needs a directory"; exit 2; }; PREFIX=$2; shift 2 ;;
        --prefix=*) PREFIX=${1#*=}; shift ;;
        -h|--help)  sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *)          say "usage error: unknown argument '$1'"; exit 2 ;;
    esac
done
PREFIX="${PREFIX:-${HOME:-/root}/.local}"

JACK_BIN="${JACK_BIN:-$PREFIX/bin/jack}"
JACK_SAGE_BIN="${JACK_SAGE_BIN:-$PREFIX/bin/sage-gui}"
JACK_HUNCH="${JACK_HUNCH:-$PREFIX/lib/jack/hunch.pyz}"

# Nothing installed at all: the check cannot answer, and say so instead of passing.
if [ ! -e "$JACK_BIN" ] && [ ! -e "$JACK_SAGE_BIN" ] && [ ! -e "$JACK_HUNCH" ]; then
    say "INDETERMINATE: no bundle installed under $PREFIX — nothing to check (a jack-only install is not a bundle)"
    exit 3
fi

rc=0
check_jack "$JACK_BIN" || { rc=1; say "component failed: jack"; }
check_sage "$JACK_SAGE_BIN" "$SAGE_LOCK" || { rc=1; say "component failed: sage-gui"; }
check_hunch "$JACK_HUNCH" "$BUNDLE_LOCK" || { rc=1; say "component failed: hunch"; }
if [ "$rc" -eq 0 ]; then
    check_judge "$JACK_HUNCH" || { rc=1; say "component failed: judge (hunch)"; }
else
    say "judge round-trip skipped: a component above failed, so an answer would be meaningless"
fi

if [ "$rc" -ne 0 ]; then
    say "FAIL: bundle is NOT healthy — see the named component above"
    exit 1
fi
say "PASS: bundle healthy — jack, sage-gui, hunch and the judge all answered"
