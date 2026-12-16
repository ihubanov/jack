#!/usr/bin/env bash
# Bundle pin check (#269) — do the INSTALLED components match bundle.lock?
#
# Why this exists, and why it ships INSIDE the artifact:
#   install.sh's SAGE pin check has never run on a clean machine. This script and
#   sage-pin-check.sh now live in `scripts/` (public since #709 p2), and `scripts/release.sh`
#   copies both INTO the artifact under `ops/` — the artifact-internal path is the contract with
#   install.sh and with already-shipped tarballs, so it does not follow the repo move. The
#   verification is therefore reachable with no git checkout and no network, and in a full bundle
#   install.sh enters the guard and dies on any drift.
#
# Contract (install.sh and the CI smoke both rely on it):
#   PREFIX=<prefix> bash scripts/bundle-pin-check.sh
#     0  every PRESENT component matches its pin
#     1  a REQUIRED component is missing, or a present component DRIFTED (stderr names it)
#     2  usage error (no PREFIX, unreadable lock)
#   An absent OPTIONAL component is INDETERMINATE and STATED, exit 0 — the same contract as
#   sage-pin-check.sh. It is never a silent pass.
#
# It reads the locks relative to its OWN file, so it works from the artifact root, from a repo
# checkout, and by absolute path. It reads the INSTALLED tree only through PREFIX.
#
#   scripts/bundle-pin-check.sh --self-test   # prove every branch on synthetic prefix trees

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
SAGE_LOCK="$ROOT/sage-version.lock"
BUNDLE_LOCK="$ROOT/bundle.lock"

read_pin() {  # read_pin <file> <KEY>
    sed -n "s/^$2=//p" "$1" | head -1
}

# check_version <label> <reported-output> <tag> <sha> — 0 when the output names both.
check_version() {
    local label="$1" out="$2" tag="$3" sha="$4" short="$5"
    if [ -z "$tag" ] || [ -z "$sha" ]; then
        echo "FAIL: $label pin is incomplete in the lock (tag='$tag' sha='$sha')" >&2
        return 1
    fi
    case "$out" in
        *"$tag"*) ;;
        *) echo "FAIL: $label reports '$out'; pinned tag is $tag" >&2; return 1 ;;
    esac
    case "$out" in
        *"$sha"* | *"$short"*) ;;
        *) echo "FAIL: $label reports '$out'; pinned commit is $sha" >&2; return 1 ;;
    esac
    return 0
}

check() {  # check <prefix>
    local prefix="$1" rc=0
    [ -r "$SAGE_LOCK" ] || { echo "FAIL: sage-version.lock not found beside ops/ ($SAGE_LOCK)" >&2; return 2; }
    [ -r "$BUNDLE_LOCK" ] || { echo "FAIL: bundle.lock not found beside ops/ ($BUNDLE_LOCK)" >&2; return 2; }

    # jack — always required. Its version is derived at build, so there is no pin to compare;
    # what matters here is that the installed binary RUNS.
    if [ ! -x "$prefix/bin/jack" ]; then
        echo "FAIL: required component jack is missing ($prefix/bin/jack)" >&2
        rc=1
    elif ! out="$("$prefix/bin/jack" --version 2>/dev/null)"; then
        echo "FAIL: required component jack did not run (--version failed)" >&2
        rc=1
    else
        echo "ok:   jack $out"
    fi

    # SAGE node — required. The pin of record is sage-version.lock (see BUNDLE_SAGE_LOCK).
    local sage_tag sage_sha
    sage_tag="$(read_pin "$SAGE_LOCK" SAGE_TAG)"
    sage_sha="$(read_pin "$SAGE_LOCK" SAGE_SHA)"
    if [ ! -x "$prefix/bin/sage-gui" ]; then
        echo "FAIL: required component sage-gui is missing ($prefix/bin/sage-gui)" >&2
        rc=1
    else
        local out
        out="$("$prefix/bin/sage-gui" version 2>&1 || true)"
        if check_version sage-gui "$out" "$sage_tag" "$sage_sha" "${sage_sha:0:12}"; then
            echo "ok:   sage-gui $out"
        else
            rc=1
        fi
    fi

    # The judge's interpreter (#516): the bundled CPython is the one hunch.pyz runs under, so it is
    # the one to check. Its version is a pin (PYTHON_RUNTIME_VERSION); a present-but-drifting
    # interpreter is a FAILURE, not a warning.
    local py_path py_out py_want
    py_path="$prefix/lib/jack/python/bin/python3"
    if [ -x "$py_path" ]; then
        py_out="$("$py_path" --version 2>&1 || true)"
        py_want="$(read_pin "$BUNDLE_LOCK" PYTHON_RUNTIME_VERSION)"
        case "$py_out" in
            *"$py_want"*) echo "ok:   python runtime $py_out" ;;
            *) echo "FAIL: bundled python runtime reports '$py_out'; pinned is $py_want" >&2; rc=1 ;;
        esac
    fi

    # Hunch — the judge. Requiredness is declared in the lock (HUNCH_REQUIRED), so the lock owns
    # the flip from "not built yet" to "must be present", not this script.
    local h_tag h_sha h_req h_path h_out h_py
    h_tag="$(read_pin "$BUNDLE_LOCK" HUNCH_TAG)"
    h_sha="$(read_pin "$BUNDLE_LOCK" HUNCH_SHA)"
    h_req="$(read_pin "$BUNDLE_LOCK" HUNCH_REQUIRED)"
    h_path="$prefix/lib/jack/hunch.pyz"
    h_py="python3"
    if [ -x "$py_path" ]; then
        h_py="$py_path"
    fi
    if [ ! -f "$h_path" ]; then
        if [ "${h_req:-0}" = "1" ]; then
            echo "FAIL: required component hunch is missing ($h_path)" >&2
            rc=1
        else
            echo "indeterminate: hunch is not installed and HUNCH_REQUIRED=$h_req — not checked."
            echo "               (flip HUNCH_REQUIRED=1 in bundle.lock when the build emits it)"
        fi
    else
        h_out="$("$h_py" "$h_path" --version 2>&1 || true)"
        if check_version hunch "$h_out" "$h_tag" "$h_sha" "${h_sha:0:12}"; then
            echo "ok:   hunch $h_out"
        else
            rc=1
        fi
    fi

    return "$rc"
}

self_test() {
    local fails=0 tmp
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' RETURN
    local sage_tag sage_sha h_tag h_sha
    sage_tag="$(read_pin "$SAGE_LOCK" SAGE_TAG)"
    sage_sha="$(read_pin "$SAGE_LOCK" SAGE_SHA)"

    # A synthetic lock pair + prefix tree, so every branch is reachable without the real pin.
    # The bundle lock is WRITTEN, never copied from the shipped one: HUNCH_REQUIRED is the MODE
    # flag cases 5/6 mutate, so copying the shipped value decides which world they run in — with
    # the shipped 1, case 5 (required=0) reds and case 6's 0->1 sed matches nothing. The fixture
    # owns its own value, so the flip control is independent of what the release ships.
    mkdir -p "$tmp/locks/ops" "$tmp/p"
    cp "$SAGE_LOCK" "$tmp/locks/"
    cat > "$tmp/locks/bundle.lock" <<'LOCK'
BUNDLE_SCHEMA=1
HUNCH_TAG=v9.9.9-fixture
HUNCH_SHA=0123456789abcdef0123456789abcdef01234567
HUNCH_REQUIRED=0
LOCK
    h_tag="$(read_pin "$tmp/locks/bundle.lock" HUNCH_TAG)"
    h_sha="$(read_pin "$tmp/locks/bundle.lock" HUNCH_SHA)"
    cp "$0" "$tmp/locks/ops/bundle-pin-check.sh"
    mkdir -p "$tmp/p/bin" "$tmp/p/lib/jack"
    printf '#!/bin/sh\necho "jack 0.1.0"\n' > "$tmp/p/bin/jack"
    printf '#!/bin/sh\necho "sage-gui %s (commit %s)"\n' "$sage_tag" "$sage_sha" > "$tmp/p/bin/sage-gui"
    printf '#!/bin/sh\necho "hunch %s+%s"\n' "$h_tag" "$h_sha" > "$tmp/p/lib/jack/hunch.pyz"
    chmod +x "$tmp/p/bin/jack" "$tmp/p/bin/sage-gui"
    local runner="$tmp/locks/ops/bundle-pin-check.sh"

    # How each case is RUN and each verdict READ. Two defects, both scheduler races (#828).
    #
    # 1. CAPTURE. This used to be `out="$( ... 2>&1)"` in an assignment inside this helper. A command
    #    substitution re-reads the child through a pipe, and the child's rc had to be recovered with
    #    a `|| rc=$?` + `set -e` dance. Two readers of one child, in two places, where one would do.
    #    Write stdout and stderr into ONE file instead and let the plain foreground `bash` call do
    #    the waiting: by the next line the child has exited and BOTH streams are already in the
    #    file, so the capture is complete by construction rather than by luck. Reading a FILE is also
    #    deterministic — the same bytes on every run, whatever the scheduler did.
    # 2. MATCHING. NEVER `printf '%s' "$out" | grep -q`. `grep -q` exits at its FIRST match; the
    #    pipeline's `printf` then still has bytes to write, takes SIGPIPE, and under `set -o pipefail`
    #    the PIPELINE reports 141 — a FAILURE — for output that in fact matched. Under `set -e` in
    #    an `if`/`elif` the branch is skipped and a case that DID match falls to the wrong-reason
    #    FAIL. It scales with the output's size and the machine's load, which is why the byte-
    #    identical tree passed on the MR pipeline and failed on main: the reported row was
    #    `FAIL: missing required sage-gui -> rc correct but output lacks 'required component
    #    sage-gui is missing'` with that very sentence on the next trace line. The remedy is the one
    #    ops/publish-voice-gate.sh already took (`out_has`, #828) — no producer left to SIGPIPE.
    #    `expect()` is the ONLY matcher in this self-test, so fixing it here covers every case.
    # The pattern stays BRE (`grep`, no -E/-F): all three call sites are plain BREs and widening them
    # to ERE would change what they mean. `--` so a pattern may start with `-`.
    local outf="$tmp/case.out"
    out_has() { grep -q -- "$2" "$1"; }   # out_has <file> <BRE>

    expect() {  # expect <desc> <want-rc> <prefix> [BRE]
        local desc="$1" want="$2" pfx="$3" pat="${4:-}" rc=0
        : > "$outf"
        PREFIX="$pfx" bash "$runner" >"$outf" 2>&1 || rc=$?
        if [ "$rc" -ne "$want" ]; then
            echo "  FAIL: $desc -> rc=$rc (want $want)"; sed 's/^/        /' "$outf"; fails=$((fails+1))
        elif [ -n "$pat" ] && ! out_has "$outf" "$pat"; then
            echo "  FAIL: $desc -> rc correct but output lacks '$pat'"; sed 's/^/        /' "$outf"; fails=$((fails+1))
        else
            echo "  ok:   $desc"
        fi
    }

    # 1. everything matches. HUNCH_REQUIRED=0 in the shipped lock makes hunch INDETERMINATE only
    #    when absent; here it is present, so it must be checked and pass.
    expect "all present and matching -> 0" 0 "$tmp/p" "ok:   hunch"

    # 2. sage drift -> 1
    printf '#!/bin/sh\necho "sage-gui %s (commit %s)"\n' "$sage_tag" "0000000000000000000000000000000000000000" \
        > "$tmp/p/bin/sage-gui"; chmod +x "$tmp/p/bin/sage-gui"
    expect "sage-gui drift -> 1" 1 "$tmp/p" "FAIL: sage-gui"
    printf '#!/bin/sh\necho "sage-gui %s (commit %s)"\n' "$sage_tag" "$sage_sha" > "$tmp/p/bin/sage-gui"
    chmod +x "$tmp/p/bin/sage-gui"

    # 2b. TAG drift with the sha still matching -> 1. Cases 2 and 3 drift the SHA while the tag
    #     matches, so the tag comparator could be deleted and both would still red. The reverse
    #     fixture is what makes the tag check independently controlled.
    printf '#!/bin/sh\necho "sage-gui vNOTTHETAG-9999 (commit %s)"\n' "$sage_sha" \
        > "$tmp/p/bin/sage-gui"; chmod +x "$tmp/p/bin/sage-gui"
    expect "sage-gui TAG drift, sha matches -> 1" 1 "$tmp/p" "FAIL: sage-gui"
    printf '#!/bin/sh\necho "sage-gui %s (commit %s)"\n' "$sage_tag" "$sage_sha" > "$tmp/p/bin/sage-gui"
    chmod +x "$tmp/p/bin/sage-gui"

    # 3. hunch drift -> 1
    printf '#!/bin/sh\necho "hunch %s+%s"\n' "$h_tag" "0000000000000000000000000000000000000000" \
        > "$tmp/p/lib/jack/hunch.pyz"
    expect "hunch drift -> 1" 1 "$tmp/p" "FAIL: hunch"
    # 3b. hunch TAG drift with the sha still matching -> 1 (same sibling-masking reason as 2b)
    printf '#!/bin/sh\necho "hunch vNOTTHETAG-9999+%s"\n' "$h_sha" > "$tmp/p/lib/jack/hunch.pyz"
    expect "hunch TAG drift, sha matches -> 1" 1 "$tmp/p" "FAIL: hunch"
    printf '#!/bin/sh\necho "hunch %s+%s"\n' "$h_tag" "$h_sha" > "$tmp/p/lib/jack/hunch.pyz"

    # 3c. jack present and executable but its `--version` FAILS -> 1. Case 7 only proves a MISSING
    #     binary reds; without this, the "did not run" branch is a planted survivor.
    printf '#!/bin/sh\nexit 1\n' > "$tmp/p/bin/jack"; chmod +x "$tmp/p/bin/jack"
    expect "jack present but --version fails -> 1" 1 "$tmp/p" "did not run"
    printf '#!/bin/sh\necho "jack 0.1.0"\n' > "$tmp/p/bin/jack"; chmod +x "$tmp/p/bin/jack"

    # 4. missing required sage -> 1
    mv "$tmp/p/bin/sage-gui" "$tmp/sage.off"
    expect "missing required sage-gui -> 1" 1 "$tmp/p" "required component sage-gui is missing"
    mv "$tmp/sage.off" "$tmp/p/bin/sage-gui"

    # 5. missing hunch with HUNCH_REQUIRED=0 -> 0, and it must SAY it did not check
    mv "$tmp/p/lib/jack/hunch.pyz" "$tmp/hunch.off"
    expect "absent hunch, required=0 -> 0 + INDETERMINATE" 0 "$tmp/p" "indeterminate: hunch"
    # 6. the same absence with REQUIRED=1 -> 1 (the flip is the lock's, and it is enforced)
    sed -i 's/^HUNCH_REQUIRED=0$/HUNCH_REQUIRED=1/' "$tmp/locks/bundle.lock"
    expect "absent hunch, required=1 -> 1" 1 "$tmp/p" "required component hunch is missing"
    sed -i 's/^HUNCH_REQUIRED=1$/HUNCH_REQUIRED=0/' "$tmp/locks/bundle.lock"
    mv "$tmp/hunch.off" "$tmp/p/lib/jack/hunch.pyz"

    # 7. missing jack -> 1 (never a silent pass on the binary the user asked for)
    mv "$tmp/p/bin/jack" "$tmp/jack.off"
    expect "missing jack -> 1" 1 "$tmp/p" "required component jack is missing"
    mv "$tmp/jack.off" "$tmp/p/bin/jack"

    # 8. no PREFIX -> 2 (usage, not a pass)
    local rc=0
    ( unset PREFIX; bash "$runner" ) >/dev/null 2>&1 || rc=$?
    if [ "$rc" -ne 2 ]; then echo "  FAIL: no PREFIX -> rc=$rc (want 2)"; fails=$((fails+1));
    else echo "  ok:   no PREFIX -> 2"; fi

    if [ "$fails" -ne 0 ]; then
        echo "SELF-TEST FAIL: $fails case(s)"; return 1
    fi
    echo "SELF-TEST PASS: match/drift/missing-required/absent-optional/flip/usage all reachable."
    return 0
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit $?
fi

PREFIX_DIR="${1:-${PREFIX:-}}"
case "${PREFIX_DIR}" in
    --prefix) PREFIX_DIR="${2:-}" ;;
    --prefix=*) PREFIX_DIR="${1#*=}" ;;
esac
if [ -z "$PREFIX_DIR" ]; then
    echo "bundle-pin-check: usage: PREFIX=<install prefix> bash scripts/bundle-pin-check.sh" >&2
    exit 2
fi
if [ ! -d "$PREFIX_DIR" ]; then
    echo "bundle-pin-check: no install prefix at $PREFIX_DIR" >&2
    exit 2
fi
check "$PREFIX_DIR"
