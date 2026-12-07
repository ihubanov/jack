#!/usr/bin/env bash
# SAGE bundle gate (#147) — does the RELEASE ARTIFACT actually CONTAIN the node?
#
# WHY THIS IS NEW WORK. Every existing test passes over a node-less artifact:
#   * scripts/release.sh built `jack` + install.sh + LICENSE + NOTICE and nothing else — no sage-gui;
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
#      scripts/sage-pin-check.sh (staged into the artifact as ops/sage-pin-check.sh) enforces.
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

    # NOT a pipe. `grep -q` exits on its first match while tar is still writing the archive, so
    # tar takes SIGPIPE (141) and `pipefail` turns a PRESENT member into "contains no
    # ./sage-gui". Measured: 12/12 false FAILs on a 21 KB/2001-entry artifact, and still 8/8 at
    # 1000 entries. `-F` because '.' in the pattern is otherwise a regex wildcard.
    if ! grep -qxF -- './sage-gui' <<<"$(tar tzf "$tb" 2>/dev/null)"; then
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
    # --- bundle members (#269) -----------------------------------------------------------
    # `bundle.lock` present means install.sh will REQUIRE every member. A tarball carrying the
    # lock but not the members is the failure this half exists to catch, in either direction.
    # Its ABSENCE is a legacy jack+sage artifact and is stated, not failed — the transition
    # window is exactly one MR wide and must stay green while slice C lands the payload.
    local full="$tmp/full" members_checked=0
    mkdir -p "$full"
    tar xzf "$tb" -C "$full" 2>/dev/null || { echo "FAIL: could not extract $tb"; rc=1; }
    if [ ! -f "$full/bundle.lock" ]; then
        echo "note: no ./bundle.lock in the artifact — LEGACY jack+sage composition, member checks skipped"
    else
        members_checked=1
        local b_req b_tag b_sha member
        b_req="$(sed -n 's/^HUNCH_REQUIRED=//p' "$full/bundle.lock" | head -1)"
        b_tag="$(sed -n 's/^HUNCH_TAG=//p' "$full/bundle.lock" | head -1)"
        b_sha="$(sed -n 's/^HUNCH_SHA=//p' "$full/bundle.lock" | head -1)"
        # These member paths are ARTIFACT-internal and stay `ops/`: already-shipped tarballs
        # carry them there, and scripts/release.sh still stages them there. Their repo
        # SOURCES are scripts/bundle-*.sh and scripts/sage-pin-check.sh (#709 p2).
        for member in sage-version.lock ops/sage-pin-check.sh ops/bundle-pin-check.sh \
                      ops/bundle-health-check.sh THIRD-PARTY-LICENSES/sage.LICENSE \
                      THIRD-PARTY-LICENSES/hunch.LICENSE; do
            if [ ! -s "$full/$member" ]; then
                # Stated as the ARTIFACT's defect: install.sh now performs a composition guard of
                # its own (install.sh — it requires both shipped checks via find_shipped, and a
                # non-empty jack/sage-gui/hunch.pyz via `-s`), so refusing to install an
                # incomplete bundle is a mechanism this tree can perform. It does not cover every
                # member listed here (notably sage-version.lock, ops/sage-pin-check.sh and the
                # THIRD-PARTY-LICENSES files are not individually refused), which is why the
                # consequence is still attributed to the artifact rather than to the installer.
                echo "FAIL: bundle.lock is present but ./$member is missing or empty — an incomplete bundle"
                rc=1
            fi
        done
        if [ ! -f "$full/hunch.pyz" ]; then
            if [ "${b_req:-0}" = "1" ]; then
                echo "FAIL: HUNCH_REQUIRED=1 but ./hunch.pyz is not in the artifact"
                rc=1
            else
                echo "note: HUNCH_REQUIRED=${b_req:-0} and ./hunch.pyz absent — judge not checked"
            fi
        else
            # An ABSENT or EMPTY pin is not a lenient pin — it is a comparator that cannot fail:
            # `case "$out" in *"$tag"*)` with tag='' is the pattern `**`, which matches any output.
            # Measured before this guard: bundle.lock with HUNCH_REQUIRED=1 and no HUNCH_TAG/SHA
            # (both the absent and the present-but-empty spelling) returned rc 0 on a hunch.pyz
            # printing `hunch x+y` — a green that means "the scan matched nothing". The sibling
            # consumer, bundle-pin-check.sh:41, already guards this; the artifact-side gate now
            # guards it the same way, so a renamed key in bundle.lock reds instead of passing.
            if [ -z "$b_tag" ] || [ -z "$b_sha" ]; then
                echo "FAIL: bundle.lock's hunch pin is incomplete (HUNCH_TAG='$b_tag' HUNCH_SHA='$b_sha') — the version comparators would match any output"
                rc=1
            else
                local hout
                hout="$(python3 "$full/hunch.pyz" --version 2>&1 || true)"
                case "$hout" in *"$b_tag"*) ;; *) echo "FAIL: hunch reports '$hout'; bundle.lock pins $b_tag"; rc=1 ;; esac
                case "$hout" in *"$b_sha"*|*"${b_sha:0:12}"*) ;;
                    *) echo "FAIL: hunch does not report pinned commit $b_sha (got '$hout')"; rc=1 ;; esac
            fi
        fi
    fi

    # No baked embedding endpoint (#269 S4/A6): the value must come from the user. This is a
    # property of the ARTIFACT, not of the lock's presence — a LEGACY artifact (no bundle.lock)
    # is exactly the one nobody else scans, so the check must NOT sit inside the branch above.
    # The pattern is deliberately wider than `JACK_EMBED_URL=<value>`: the likeliest real leak is
    # `export JACK_EMBED_URL="https://…"`, which the narrow pattern cannot match at all (the first
    # char after `=` is the quote). `<`, `%` and backtick are excluded so doc placeholders
    # (`<your endpoint>`, `%s`) do not red a clean artifact.
    local embed_re
    embed_re="(^|[^A-Za-z0-9_])JACK_EMBED_URL[\"']?[[:space:]]*[=:][[:space:]]*[\"']?[^\$\"'[:space:]<%\`]"
    if grep -rqaE "$embed_re" "$full" 2>/dev/null; then
        echo "FAIL: the artifact BAKES an embedding endpoint (JACK_EMBED_URL=<value>) — it must be user config only"
        rc=1
    fi

    rm -rf "$tmp"
    if [ "$rc" -eq 0 ]; then
        if [ "$members_checked" = 1 ]; then
            echo "OK: $tb contains an executable sage-gui matching pin $tag ($sha) and its bundle members"
        else
            echo "OK (LEGACY): $tb contains an executable sage-gui matching pin $tag ($sha); member checks NOT performed (no ./bundle.lock)"
        fi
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

    # --- how every self-test assertion is CAPTURED and READ (#828) ---------------------------
    #
    # TWO defects, both scheduler races, one family, and both were live in this file.
    #
    # CAPTURE. The cases used `xout="$(check_bundle ... 2>&1)" || xrc=$?`: a command substitution
    # re-reads the child through a pipe and the rc has to be recovered with a `set -e` dance. Write
    # stdout and stderr into ONE file instead and let the plain foreground call do the waiting — by
    # the next line the child has exited and BOTH streams are in the file, so the capture is
    # complete by construction. Reading a FILE is deterministic too: the same bytes every run.
    #
    # MATCHING. NEVER `printf '%s' "$xout" | grep -q`. `grep -q` exits at its FIRST match, the
    # pipeline's `printf` still has bytes to write, takes SIGPIPE, and under `set -o pipefail` the
    # PIPELINE reports 141 — a FAILURE — for output that in fact matched. Under `set -e` in an
    # `if`/`elif` the branch is skipped and the case falls to `<case> red for the WRONG reason`, so
    # a correct RED is scored as a broken gate. It scales with the output's size and the load, which
    # is why the byte-identical tree passes on an MR pipeline and fails on main. This file already
    # keeps the *productive* presence check pipe-free for exactly this reason (:39) — the assertions
    # had simply not been converted. The remedy is the one ops/publish-voice-gate.sh took (`out_has`,
    # #828): no producer process left to SIGPIPE.
    #
    # Every pattern here is a BRE and stays one (`grep`, no -E/-F): they are literal message
    # fragments, and -E would quietly re-read `.` and `(` in them. `--` so a pattern may start `-`.
    local outf="$tmp/case.out"
    out_has() { grep -q -- "$2" "$1"; }   # out_has <file> <BRE>
    capture() { : > "$outf"; }            # truncate before the child writes
    slosh() { sed 's/^/        /' "$outf"; }  # the captured output, indented, for a FAIL message

    # (1) matching, executable -> PASS
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit $short, built today)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/good.tgz"
    if check_bundle "$tmp/good.tgz" >/dev/null; then echo "ok:   matching bundle accepted"; else
        echo "FAIL: matching bundle rejected"; fails=$((fails + 1)); fi

    # (2) sage-gui REMOVED -> RED (the negative control this gate exists for), and the EXIT CODE
    # is not enough: delete the presence branch and this fixture still reds — via `could not
    # extract ./sage-gui`, one step later — so the branch's own message and its short-circuit
    # before mktemp were unasserted (measured: PASS 3/3 with the block deleted). Assert the message.
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"; printf '#!/bin/sh\necho jack\n' >"$tmp/stage/jack"; chmod 755 "$tmp/stage/jack"
    mkstage "$tmp/missing.tgz"
    local msrc=0
    capture
    check_bundle "$tmp/missing.tgz" >"$outf" 2>&1 || msrc=$?
    if [ "$msrc" -eq 0 ]; then echo "FAIL: bundle WITHOUT sage-gui NOT caught"; fails=$((fails + 1)); elif
        ! out_has "$outf" 'contains no ./sage-gui'; then
        echo "FAIL: missing sage-gui red for the WRONG reason (presence branch rotted):"; slosh; fails=$((fails + 1)); else
        echo "ok:   bundle without sage-gui rejected AS missing"; fi

    # (3) not executable -> RED, and for the RIGHT REASON. Exit code alone is not a control here:
    # deleting the exec-bit branch still reds, because running a 644 file yields empty output and
    # the TAG comparator catches that instead. Assert the message, so the exec check cannot rot
    # behind its sibling (the last planted survivor of the #567 review).
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 644
    mkstage "$tmp/noexec.tgz"
    local nxrc=0
    capture
    check_bundle "$tmp/noexec.tgz" >"$outf" 2>&1 || nxrc=$?
    if [ "$nxrc" -eq 0 ]; then
        echo "FAIL: non-executable sage-gui NOT caught"; fails=$((fails + 1))
    elif ! out_has "$outf" 'is not executable'; then
        echo "FAIL: non-executable sage-gui red for the WRONG reason (exec check rotted):"; slosh
        fails=$((fails + 1))
    else echo "ok:   non-executable sage-gui rejected AS non-executable"; fi

    # The presence check is racy when ./sage-gui is EARLY and lots of names FOLLOW it: a piped
    # `grep -q` exits on the match, tar writes on, tar dies of SIGPIPE (141), `pipefail` reports
    # a member that IS there as missing. Measured 8/8 false FAILs under the old form at this
    # size. Ordering is EXPLICIT: `tar czf . ` uses readdir order, which does not put sage-gui
    # first, so the archive must be built from a named list or this control silently passes.
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 755
    local i names first
    for i in $(seq 1 2001); do : >"$tmp/stage/filler_$i"; done
    ( cd "$tmp/stage" && tar czf "$tmp/big.tgz" ./sage-gui ./filler_* )
    # ASSERT the fixture is in the shape it is meant to test. `tar czf big.tgz .` uses readdir
    # order, which puts sage-gui mid-archive — and then the mutant PASSES, because grep -q finds
    # its match only after tar has finished writing. The kill depends on sage-gui being FIRST.
    # No pipe here: `head -1` is itself an early-exiting consumer under pipefail.
    names="$(tar tzf "$tmp/big.tgz")"; first="${names%%$'\n'*}"
    if [ "$first" != "./sage-gui" ]; then
        echo "FAIL: SIGPIPE control fixture disarmed — first entry is '$first', not ./sage-gui (a reordered argv would silently stop killing the mutant)"; fails=$((fails + 1))
    elif check_bundle "$tmp/big.tgz" >/dev/null 2>&1; then
        echo "ok:   large artifact (2002 entries, sage-gui first) accepted"
    else echo "FAIL: large artifact reported a MISSING member it contains (SIGPIPE race)"; fails=$((fails + 1)); fi

    # (4) version drifts from the pin -> RED
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui v0.0.0 (commit deadbeefdeadbeef)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/drift.tgz"
    if check_bundle "$tmp/drift.tgz" >/dev/null 2>&1; then echo "FAIL: drifting sage-gui NOT caught"; fails=$((fails + 1)); else
        echo "ok:   drifting sage-gui rejected"; fi

    # --- bundle members (#269): the lock says "every member is mandatory" -----------------
    mkfull() {  # mkfull <tar> <hunch-version-output> <drop-member|-> [embed-line] [hunch-required]
        rm -rf "$tmp/stage"; mkdir -p "$tmp/stage/ops" "$tmp/stage/THIRD-PARTY-LICENSES"
        printf '#!/bin/sh\necho jack\n' >"$tmp/stage/jack"; chmod 755 "$tmp/stage/jack"
        mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 755
        cp "$LOCK" "$tmp/stage/sage-version.lock"
        printf 'HUNCH_TAG=%s\nHUNCH_SHA=%s\nHUNCH_REQUIRED=%s\n' "$tag" "$sha" "${5:-1}" >"$tmp/stage/bundle.lock"
        # NON-empty: the gate checks `-s`, so a zero-byte member must not be the fixture norm —
        # otherwise every drop-member case would red on the fixture rather than on the gate.
        printf '# fixture member\n' >"$tmp/stage/ops/sage-pin-check.sh"
        printf '# fixture member\n' >"$tmp/stage/ops/bundle-pin-check.sh"
        printf '# fixture member\n' >"$tmp/stage/ops/bundle-health-check.sh"
        printf 'fixture licence\n' >"$tmp/stage/THIRD-PARTY-LICENSES/sage.LICENSE"
        printf 'fixture licence\n' >"$tmp/stage/THIRD-PARTY-LICENSES/hunch.LICENSE"
        printf 'print(%s)\n' "'$2'" >"$tmp/stage/hunch.pyz"
        [ "$3" = "-" ] || rm -f "$tmp/stage/$3"
        [ -n "${4:-}" ] && printf '%s\n' "$4" >"$tmp/stage/install.sh"
        mkstage "$1"
    }

    mkfull "$tmp/full.tgz" "hunch $tag+$sha" "-"
    if check_bundle "$tmp/full.tgz" >/dev/null 2>&1; then echo "ok:   complete bundle accepted"; else
        echo "FAIL: complete bundle rejected"; fails=$((fails + 1)); fi

    mkfull "$tmp/nohunch.tgz" "hunch $tag+$sha" "hunch.pyz"
    if check_bundle "$tmp/nohunch.tgz" >/dev/null 2>&1; then echo "FAIL: bundle with HUNCH_REQUIRED=1 and NO hunch.pyz NOT caught"; fails=$((fails + 1)); else
        echo "ok:   required hunch missing rejected"; fi

    # Row-level coverage: EVERY member row is dropped in its own fixture. Only dropping
    # ops/bundle-pin-check.sh was covered before, so five of the six rows could silently stop
    # being required. A block-level deletion (the whole loop) is caught by all six.
    local member slug
    for member in sage-version.lock ops/sage-pin-check.sh ops/bundle-pin-check.sh \
                  ops/bundle-health-check.sh THIRD-PARTY-LICENSES/sage.LICENSE \
                  THIRD-PARTY-LICENSES/hunch.LICENSE; do
        slug="$(printf '%s' "$member" | tr '/' '_')"
        mkfull "$tmp/drop_$slug.tgz" "hunch $tag+$sha" "$member"
        if check_bundle "$tmp/drop_$slug.tgz" >/dev/null 2>&1; then
            echo "FAIL: bundle missing ./$member NOT caught"; fails=$((fails + 1))
        else echo "ok:   missing ./$member rejected"; fi
    done

    # A present-but-EMPTY member is not "present": `-s` is what makes that true.
    mkfull "$tmp/empty_member.tgz" "hunch $tag+$sha" "-"
    : >"$tmp/stage/ops/bundle-health-check.sh"
    mkstage "$tmp/empty_member.tgz"
    if check_bundle "$tmp/empty_member.tgz" >/dev/null 2>&1; then
        echo "FAIL: EMPTY bundle member accepted (present is not enough)"; fails=$((fails + 1))
    else echo "ok:   empty bundle member rejected"; fi

    mkfull "$tmp/hdrift.tgz" "hunch v0.0.0+deadbeefdeadbeef" "-"
    if check_bundle "$tmp/hdrift.tgz" >/dev/null 2>&1; then echo "FAIL: drifting hunch NOT caught"; fails=$((fails + 1)); else
        echo "ok:   drifting hunch rejected"; fi

    mkfull "$tmp/embed.tgz" "hunch $tag+$sha" "-" 'JACK_EMBED_URL=https://baked.example/v1/embeddings'
    if check_bundle "$tmp/embed.tgz" >/dev/null 2>&1; then echo "FAIL: a BAKED embedding endpoint NOT caught"; fails=$((fails + 1)); else
        echo "ok:   baked JACK_EMBED_URL rejected"; fi

    # The likeliest real leak is the DOUBLE-QUOTED form; `JACK_EMBED_URL=[^$"[:space:]]` cannot
    # match it at all, because the first char after `=` is the quote.
    mkfull "$tmp/embed_dq.tgz" "hunch $tag+$sha" "-" 'export JACK_EMBED_URL="https://baked.example/v1/embeddings"'
    if check_bundle "$tmp/embed_dq.tgz" >/dev/null 2>&1; then
        echo "FAIL: baked DOUBLE-QUOTED embedding endpoint NOT caught"; fails=$((fails + 1))
    else echo "ok:   baked double-quoted JACK_EMBED_URL rejected"; fi

    # Space AROUND the `=` is the one remaining shell spelling worth a fixture: the optional quote
    # sits before `[[:space:]]*`, so `NAME = value` matches. Measured, not assumed — and measured
    # again here so a later "tightening" of the pattern cannot silently lose it.
    mkfull "$tmp/embed_sp.tgz" "hunch $tag+$sha" "-" 'JACK_EMBED_URL = https://baked.example/v1/embeddings'
    if check_bundle "$tmp/embed_sp.tgz" >/dev/null 2>&1; then
        echo "FAIL: spaced JACK_EMBED_URL (= with spaces) NOT caught"; fails=$((fails + 1))
    else echo "ok:   spaced JACK_EMBED_URL rejected"; fi

    # ...while a doc PLACEHOLDER must NOT red a clean artifact (the widening's false-positive arm).
    mkfull "$tmp/embed_ph.tgz" "hunch $tag+$sha" "-" 'JACK_EMBED_URL=<your embedding endpoint>'
    if check_bundle "$tmp/embed_ph.tgz" >/dev/null 2>&1; then
        echo "ok:   doc placeholder JACK_EMBED_URL=<...> tolerated"
    else echo "FAIL: doc placeholder reds a clean artifact (over-wide pattern)"; fails=$((fails + 1)); fi

    # TAG and SHA comparators are siblings: a fixture that drifts BOTH is caught by the tag check
    # alone, leaving the sha check unexercised (and vice versa). Drift one, keep the other — for
    # sage and for hunch — so neither comparator can rot behind its sibling.
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui $tag (commit 0000000000000000000000000000000000000000)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/sage_shadrift.tgz"
    if check_bundle "$tmp/sage_shadrift.tgz" >/dev/null 2>&1; then
        echo "FAIL: sage SHA drift with matching tag NOT caught"; fails=$((fails + 1))
    else echo "ok:   sage sha drift (tag matches) rejected"; fi

    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    mksage "sage-gui vNOTTHETAG-9999 (commit $short)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/sage_tagdrift.tgz"
    if check_bundle "$tmp/sage_tagdrift.tgz" >/dev/null 2>&1; then
        echo "FAIL: sage TAG drift with matching sha NOT caught"; fails=$((fails + 1))
    else echo "ok:   sage tag drift (sha matches) rejected"; fi

    mkfull "$tmp/h_shadrift.tgz" "hunch $tag+0000000000000000000000000000000000000000" "-"
    if check_bundle "$tmp/h_shadrift.tgz" >/dev/null 2>&1; then
        echo "FAIL: hunch SHA drift with matching tag NOT caught"; fails=$((fails + 1))
    else echo "ok:   hunch sha drift (tag matches) rejected"; fi

    mkfull "$tmp/h_tagdrift.tgz" "hunch vNOTTHETAG-9999+$sha" "-"
    if check_bundle "$tmp/h_tagdrift.tgz" >/dev/null 2>&1; then
        echo "FAIL: hunch TAG drift with matching sha NOT caught"; fails=$((fails + 1))
    else echo "ok:   hunch tag drift (sha matches) rejected"; fi

    # An incomplete pin passes VACUOUSLY: with HUNCH_TAG='' the tag comparator's pattern is `**`,
    # which matches any output at all. Measured (both spellings, rc 0 against `hunch x+y`) before
    # the guard. The fixture must red with the INCOMPLETE-PIN message — the tag comparator alone
    # cannot catch this, so the assertion is the control.
    local pout prc
    mkfull "$tmp/pin_absent.tgz" "hunch x+y" "-"
    grep -v '^HUNCH_\(TAG\|SHA\)=' "$tmp/stage/bundle.lock" >"$tmp/stage/bundle.lock.new"
    mv "$tmp/stage/bundle.lock.new" "$tmp/stage/bundle.lock"; mkstage "$tmp/pin_absent.tgz"
    prc=0; capture
    check_bundle "$tmp/pin_absent.tgz" >"$outf" 2>&1 || prc=$?
    if [ "$prc" -eq 0 ]; then
        echo "FAIL: bundle.lock with the hunch pin ABSENT passed vacuously"; fails=$((fails + 1))
    elif ! out_has "$outf" 'hunch pin is incomplete'; then
        echo "FAIL: absent hunch pin red for the WRONG reason:"; slosh; fails=$((fails + 1))
    else echo "ok:   ABSENT hunch pin rejected as incomplete"; fi

    mkfull "$tmp/pin_empty.tgz" "hunch x+y" "-"
    printf 'HUNCH_TAG=\nHUNCH_SHA=\nHUNCH_REQUIRED=1\n' >"$tmp/stage/bundle.lock"
    mkstage "$tmp/pin_empty.tgz"
    prc=0; capture
    check_bundle "$tmp/pin_empty.tgz" >"$outf" 2>&1 || prc=$?
    if [ "$prc" -eq 0 ]; then
        echo "FAIL: bundle.lock with EMPTY hunch pins passed vacuously"; fails=$((fails + 1))
    elif ! out_has "$outf" 'hunch pin is incomplete'; then
        echo "FAIL: empty hunch pin red for the WRONG reason:"; slosh; fails=$((fails + 1))
    else echo "ok:   EMPTY hunch pin rejected as incomplete"; fi

    # LEGACY artifact (no bundle.lock): exit 0 is right, but the terminal line must not CLAIM
    # member checks it never performed.
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    printf '#!/bin/sh\necho jack\n' >"$tmp/stage/jack"; chmod 755 "$tmp/stage/jack"
    mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 755
    mkstage "$tmp/legacy.tgz"
    local lrc=0
    capture
    check_bundle "$tmp/legacy.tgz" >"$outf" 2>&1 || lrc=$?
    if [ "$lrc" -ne 0 ]; then
        echo "FAIL: lockless (legacy) artifact rejected (rc=$lrc)"; slosh; fails=$((fails + 1))
    elif out_has "$outf" 'and its bundle members'; then
        echo "FAIL: legacy artifact CLAIMS member checks it never performed"; fails=$((fails + 1))
    elif ! out_has "$outf" 'OK (LEGACY)'; then
        echo "FAIL: legacy artifact did not state that member checks were skipped"; fails=$((fails + 1))
    else echo "ok:   legacy artifact accepted AND states members were not checked"; fi

    # ...and a LEGACY artifact carrying a baked endpoint must still RED: the scan is a property
    # of the artifact, not of the lock's presence. This is the gap that shipped before this fix.
    # The install.sh must be the SHIPPED one, not a one-line stub: check_bundle is a
    # `grep -rqaE` over the whole artifact, so a stub proves only that the pattern matches at
    # line 1 — never that the scan covers a real installer with the embed line buried at the
    # end. Assert the fixture is in that shape (same lesson as the SIGPIPE fixture at (3)
    # above): a re-stubbed one-liner would silently stop the mutant from killing the scan.
    rm -rf "$tmp/stage"; mkdir -p "$tmp/stage"
    printf '#!/bin/sh\necho jack\n' >"$tmp/stage/jack"; chmod 755 "$tmp/stage/jack"
    mksage "sage-gui $tag (commit $short)" "$tmp/stage/sage-gui" 755
    cp "$ROOT/install.sh" "$tmp/stage/install.sh"
    mkstage "$tmp/legacy_shipped.tgz"
    # Control 1: the SHIPPED installer bakes nothing, so this shape must be GREEN. A red here
    # means the fixture is broken (or install.sh really did ship a baked endpoint) — either way
    # the baked-endpoint row below would no longer be evidence.
    if ! check_bundle "$tmp/legacy_shipped.tgz" >/dev/null 2>&1; then
        echo "FAIL: legacy artifact with the SHIPPED install.sh rejected — the fixture itself reds"; fails=$((fails + 1))
    else echo "ok:   legacy artifact with the SHIPPED install.sh accepted"; fi
    # Control 2: append the baked line at the END of that same file, so a scan that reads only
    # the head of the file cannot pass this row.
    printf 'export JACK_EMBED_URL="https://baked.example/v1/embeddings"\n' >>"$tmp/stage/install.sh"
    local llines
    llines="$(wc -l <"$tmp/stage/install.sh")"
    if [ "$llines" -lt 100 ]; then
        echo "FAIL: legacy baked fixture DISARMED — install.sh has $llines lines, so the baked line is near the top (a stub only proves the pattern matches)"; fails=$((fails + 1))
    fi
    mkstage "$tmp/legacy_baked.tgz"
    local lbrc=0
    capture
    check_bundle "$tmp/legacy_baked.tgz" >"$outf" 2>&1 || lbrc=$?
    if [ "$lbrc" -eq 0 ]; then
        echo "FAIL: LEGACY artifact with a baked endpoint NOT caught (scan is inside the else)"; fails=$((fails + 1))
    elif ! out_has "$outf" 'BAKES an embedding endpoint'; then
        echo "FAIL: legacy baked endpoint red for the WRONG reason:"; slosh; fails=$((fails + 1))
    else echo "ok:   baked endpoint rejected in a LOCKLESS artifact (SHIPPED install.sh shape)"; fi

    # --- #276: four branches the mutation audit proved UNASSERTED ---------------------------
    # Each could have its EFFECT replaced and the suite still went green, because no fixture
    # reached it. Every fixture below asserts the branch's OWN message (or, for the note, its
    # text AND the green), not just rc: an exit-code-only fixture is how a sibling branch rots
    # behind another (same lesson as the "not executable" fixture at (3) above).

    # (a) :34 — the existence guard. Delete it and the call still reds one step later
    # ("contains no ./sage-gui"), so only the message proves THIS branch ran.
    local ntrc=0
    capture
    check_bundle "$tmp/no-such-tarball.tgz" >"$outf" 2>&1 || ntrc=$?
    if [ "$ntrc" -eq 0 ]; then
        echo "FAIL: absent tarball NOT caught"; fails=$((fails + 1))
    elif ! out_has "$outf" 'no tarball at'; then
        echo "FAIL: absent tarball red for the WRONG reason (existence guard rotted):"; slosh; fails=$((fails + 1))
    else echo "ok:   absent tarball rejected AS missing"; fi

    # (b) :50 — the member is LISTED but cannot be EXTRACTED. A hardlink entry to a missing
    # target is the only shape that passes the presence grep and then fails extraction: GNU tar
    # resolves hardlinks inside an archive regardless of argv order, so a pure-tar fixture cannot
    # reach this branch (measured). Delete the branch and the call reds one step later ("not
    # executable"), so the message is the control.
    python3 - "$tmp/unlinkable.tgz" <<'PY276'
import sys, tarfile
t = tarfile.open(sys.argv[1], "w:gz")
ti = tarfile.TarInfo("./sage-gui"); ti.type = tarfile.LNKTYPE; ti.linkname = "./absent"; ti.size = 0
t.addfile(ti); t.close()
PY276
    local uxrc=0
    capture
    check_bundle "$tmp/unlinkable.tgz" >"$outf" 2>&1 || uxrc=$?
    if [ "$uxrc" -eq 0 ]; then
        echo "FAIL: unextractable ./sage-gui NOT caught"; fails=$((fails + 1))
    elif ! out_has "$outf" 'could not extract ./sage-gui from'; then
        echo "FAIL: unextractable member red for the WRONG reason (extract branch rotted):"; slosh; fails=$((fails + 1))
    else echo "ok:   unextractable ./sage-gui rejected AS unextractable"; fi

    # (c) :75 — the FULL-archive extraction. ./sage-gui extracts fine on its own, so the member
    # branch is not what reds here: a second, broken hardlink member makes the whole-archive
    # extract fail while the single-member extract succeeds.
    python3 - "$tmp/broken_member.tgz" "$tag" "$short" <<'PY276'
import sys, tarfile, io
path, tag, short = sys.argv[1], sys.argv[2], sys.argv[3]
t = tarfile.open(path, "w:gz")
data = ("#!/bin/sh\necho \"sage-gui %s (commit %s)\"\n" % (tag, short)).encode()
ti = tarfile.TarInfo("./sage-gui"); ti.size = len(data); ti.mode = 0o755
t.addfile(ti, io.BytesIO(data))
b = tarfile.TarInfo("./broken"); b.type = tarfile.LNKTYPE; b.linkname = "./absent"; b.size = 0
t.addfile(b); t.close()
PY276
    local fxrc=0
    capture
    check_bundle "$tmp/broken_member.tgz" >"$outf" 2>&1 || fxrc=$?
    if [ "$fxrc" -eq 0 ]; then
        echo "FAIL: archive whose FULL extract fails was accepted"; fails=$((fails + 1))
    elif ! out_has "$outf" 'could not extract'; then
        echo "FAIL: full-extract failure red for the WRONG reason:"; slosh; fails=$((fails + 1))
    elif out_has "$outf" 'could not extract ./sage-gui from'; then
        echo "FAIL: full-extract fixture red on the MEMBER branch, not the full-archive branch:"; slosh; fails=$((fails + 1))
    else echo "ok:   failing FULL extract rejected AS full-extract failure"; fi

    # (d) :104 — HUNCH_REQUIRED=0 with no hunch.pyz is a NOTE and the gate must stay GREEN.
    # Both halves are asserted: rc 0 (kills a mutant that turns the note into a failure) AND the
    # note text (kills a mutant that drops the statement while staying green).
    mkfull "$tmp/hunch_optional.tgz" "hunch $tag+$sha" "hunch.pyz" "" 0
    local orc=0
    capture
    check_bundle "$tmp/hunch_optional.tgz" >"$outf" 2>&1 || orc=$?
    if [ "$orc" -ne 0 ]; then
        echo "FAIL: HUNCH_REQUIRED=0 without hunch.pyz was rejected (rc=$orc)"; fails=$((fails + 1))
    elif ! out_has "$outf" 'HUNCH_REQUIRED=0 and ./hunch.pyz absent'; then
        echo "FAIL: optional-hunch artifact did not STATE that the judge was skipped:"; slosh; fails=$((fails + 1))
    else echo "ok:   HUNCH_REQUIRED=0 without hunch.pyz accepted AND stated"; fi

    if [ "$fails" -eq 0 ]; then
        echo "SELF-TEST PASS: matching accepted; missing/!exec/INCOMPLETE-PIN (all by message)/drift; large artifact not false-FAILed (ordering asserted); every member row (missing AND empty); required hunch; tag/sha drift separately (sage+hunch); baked endpoint unquoted, double-quoted and IN A LEGACY artifact with the SHIPPED install.sh (no stub; line position asserted); doc placeholder tolerated; legacy terminal line honest; #276 four branches by message (absent tarball, unextractable member, failing FULL extract, HUNCH_REQUIRED=0 note AND green)"
        exit 0
    fi
    echo "SELF-TEST FAIL: $fails case(s)"; exit 1
}

case "${1:-}" in
    --self-test) _self_test ;;
    "") echo "usage: ops/sage-bundle-gate.sh <tarball> | --self-test" >&2; exit 2 ;;
    *) check_bundle "$1" ;;
esac
