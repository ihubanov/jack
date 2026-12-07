#!/usr/bin/env bash
# Bundle install gate (#269, #271) — the artifact's OWN installer and the artifact's OWN pin
# check must agree about the installed tree.
#
# Why this exists: `bundle-pin-check.sh` reads the installed hunch at
# `<prefix>/lib/jack/hunch.pyz`; whether that file EXISTS is decided entirely by `install.sh`.
# A gate that asked only "did install.sh exit 0?" stays green while the installer writes
# nothing and the checker never looks — the exact defect this gate was opened for. So this
# gate re-implements NEITHER half. It runs both shipped halves in the order the user runs
# them, and asserts on the checker's own verdict:
#
#   artifact-root/
#     install.sh                the shipped installer
#     ops/bundle-pin-check.sh   the shipped checker (artifact path)
#     bundle.lock               the pins both halves read
#
#   1. run      PREFIX=<work>/prefix sh   <root>/install.sh
#   2. run      PREFIX=<work>/prefix bash <root>/ops/bundle-pin-check.sh
#   3. require rc=0 AND the CHECKER's output to carry an `ok:   hunch` line.
#   4. require the INSTALLER's output to carry that same verdict line.
#
# Step 3 is the non-vacuity assertion. `HUNCH_REQUIRED=0` makes an ABSENT hunch exit 0 with an
# `indeterminate:` line, so a gate that only looked at the exit code would go green on an
# artifact that ships no judge at all. Requiring the checker to have COMPARED the installed
# hunch against the pin is the difference between "in the set" and "exercised".
#
# Step 4 is the same assertion one level in, and it exists because a post-!566 install.sh runs
# the pin check ITSELF (:288) and dies on drift. Two consequences the gate must not blur:
#   - a drifting bundle reds as [install], not [check] — the installer's own `die` fires first,
#     and that is the PRODUCTION path, so it must be reported as such;
#   - an installer that copies a matching judge but never verifies it still exits 0 and still
#     leaves a tree my step 2 accepts. Only "did the verdict line appear in the installer's own
#     output" separates composing the bundle from merely shipping it — hence [compose].
#
# The differential's environment is stated, not assumed. This gate starts install.sh as a CHILD,
# so step 2's standalone run and the installer's own :292 run share one environment; the only
# difference is the working directory, and both invoke the checker by absolute path with an
# explicit `PREFIX=`. The gate sets PREFIX and nothing else — it neither sources the artifact's
# environment nor scrubs its own — so an install.sh that starts depending on a variable the gate
# does not set is a REAL difference and must be added here, not discovered from a green.
#
# Health is covered through the installer's EXIT CODE, not its verdict line: install.sh runs
# bundle-health-check.sh at :294-296 and `die`s on failure, so an unhealthy bundle reds as
# [install] before step 2 runs. The PIN check is re-run because step 3 must inspect its output
# for non-vacuity; health is not re-run, so a reworded health line cannot red this gate.
#
# Which arms this gate can reach is a property of the ARTIFACT's installer, not of this branch:
# the gate runs whatever install.sh the artifact-root carries. Two vintages, both measured:
#   pre-!566   install.sh 212 lines, blob 904d004e — no compose block at all (0 occurrences of
#              `bundle-pin-check`). Here [check] is REACHABLE and RED — the installer writes no
#              hunch, the shipped checker names it — and [compose] cannot be demonstrated at
#              all, because the installer never runs a checker.
#   post-!566  install.sh 305 lines, blob 27a40071 (main 67a697d7; the !566 merge 6f2a608e is an
#              ancestor of this branch's base) — hunch is installed at :259 and the guard at
#              :279-297 runs the shipped checker at :292 and dies on drift. Here the positive
#              arm is reachable, and a drifting bundle reds as [install], not [check], because
#              the installer's own `die` fires first.
# That pre-!566 red is the GAP this gate was opened for, not a defect in the gate. The self-test
# plants both vintages, so neither arm's reachability depends on which artifact is on the bench.
#
# Every assertion here is on a VERDICT, not on prose this gate does not own. The installer's
# die sentences belong to install.sh and may be reworded at any time; the strings this gate
# anchors on were measured, and are stated by ref so a future red can be told from a rename:
#   - `ok:   hunch <version>`  — bundle-pin-check.sh:105 at main 67a697d7, blob 81feb489
#     (three spaces, column 0). This branch's only change to that file is a +3-line header
#     comment (blob 0787bf37), so the same string sits at :108 there. install.sh:292 runs the
#     checker with no pipe or indent, so it arrives here verbatim in the installer's own log.
#     That provenance is a contract of the INVOCATION, not of the message: anyone who wraps that
#     call in a pipe or in an `if` that swallows stdout destroys the discriminator silently.
#   - `FAIL: hunch reports ` — bundle-pin-check.sh:44 at main 67a697d7 (:47 on this branch),
#     the checker's drift refusal, emitted by check_version as `FAIL: $label reports '...'`.
#     Used only as a SHAPE marker in the self-test.
#
# Residual, stated rather than papered over: the self-test's case 9 third clause asserts the
# checker's refusal line, but the line it matches is the FIXTURE checker's (heredoc'd below), not
# the shipped ops/bundle-pin-check.sh's. So the differential pins the INVOCATION, not the
# checker's prose: the fixture carries a copy of the checker's shape by design, and a reword of
# the shipped script cannot red this gate. The consequence is the mirror of that stability — the
# self-test cannot detect drift between the fixture and the shipped checker; the shipped checker
# is exercised only by the real-run arm, on a real artifact, which is why that arm is required.
#
# #82 fail-clean arm (self-test cases 10-13). #82's defect was the ORDER of install.sh's own
# sections: the bundle preflight ran AFTER the jack/sage-gui/hunch installs, so a refusal left a
# partial prefix behind. A fixture installer mirroring the FIXED order would prove nothing, so
# these arms run the SHIPPED install.sh from SELF_ROOT against a bundle that cannot verify. The
# assertions stay on SHAPE — non-zero exit and an install target with ZERO entries — never on
# install.sh's die prose, which is core's and may be reworded. Two cases keep that from passing
# vacuously:
#   - case 12 is a PLANTED mutant that writes the prefix FIRST and only then refuses (the pre-#82
#     order); the arm must CATCH it.
#   - case 13 is the DIFFERENTIAL: the same builder with NOTHING omitted, plus a pin-check stub
#     that fails, must reach the installs and leave a POPULATED prefix. That is what makes the
#     empty prefix in 10/11 evidence of the PREFLIGHT refusing, not of install.sh being unable to
#     run at all in this fixture.
# Case 13 stops at install.sh's 2d pin check by construction (the pin check runs before health),
# so no judge, no embedding endpoint and no network is contacted; the arm sets no JACK_* variable.
#
# Usage:
#   scripts/bundle-install-gate.sh <artifact-root|tarball> [--work DIR]
#   scripts/bundle-install-gate.sh --self-test
#
# Exit 0 = installed tree verified end to end. 1 = a named drift class (message on stderr).
# 2 = usage error.

set -uo pipefail

# The tree this gate lives in — the repo root on a branch, the artifact root when this gate is
# unpacked inside an artifact. The #82 fail-clean arms run the SHIPPED install.sh from here,
# never a fixture that mirrors it: the defect was install.sh's own ORDER, so a fixture would
# prove only that the fixture is ordered correctly.
SELF_ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"

say() { printf '%s\n' "$*"; }

# fail <class> <message> — one exit point per drift class, so a trace names what broke.
fail() {
    printf 'FAIL [%s]: %s\n' "$1" "${*:2}" >&2
    exit 1
}

usage() {
    cat >&2 <<'USAGE'
usage: scripts/bundle-install-gate.sh <artifact-root|tarball> [--work DIR]
       scripts/bundle-install-gate.sh --self-test

Runs the artifact's own install.sh into a scratch prefix, then the artifact's own
bundle-pin-check.sh against that prefix, and requires the checker to have
actually checked hunch. Exit 0 = verified install; 1 = named drift class; 2 = usage.
USAGE
    exit 2
}

gate() {  # gate <artifact-root> <work-dir>
    local root="$1" work="$2"
    local prefix="$work/prefix"

    # --- artifact shape. Two distinct absences, two distinct messages: a missing checker and
    # a missing lock are different defects (an export that dropped ops/ vs a release that
    # built without a bundle), and a generic "missing artifact" line names neither.
    [ -f "$root/ops/bundle-pin-check.sh" ] ||
        fail artifact "artifact root has no ops/bundle-pin-check.sh ($root) — the pin check was not shipped, so nothing below can verify the install"
    [ -f "$root/bundle.lock" ] ||
        fail artifact "artifact root has no bundle.lock ($root) — the shipped checker reads its pins from there and would refuse with exit 2"
    [ -f "$root/install.sh" ] ||
        fail artifact "artifact root has no install.sh ($root)"

    mkdir -p "$prefix" || fail work "cannot create $prefix"

    # --- the shipped installer, invoked the way a user invokes it.
    local inst_rc=0
    PREFIX="$prefix" sh "$root/install.sh" >"$work/install.log" 2>&1 || inst_rc=$?
    if [ "$inst_rc" -ne 0 ]; then
        tail -n 20 "$work/install.log" | sed 's/^/  install| /' >&2
        fail install "install.sh exited $inst_rc (log: $work/install.log)"
    fi

    # --- the shipped checker, against the tree the installer just wrote.
    #
    # The checker's two streams go into ONE file rather than a `$( ... 2>&1)` substitution: the
    # plain foreground call waits for the child, so by the next line it has exited and both streams
    # are on disk — the capture is complete by construction, and the later reads are file reads,
    # which cannot SIGPIPE (#828). See the helper notes in the self-test for why that matters.
    local chk_log="$work/check.log" chk_rc=0
    : > "$chk_log"
    PREFIX="$prefix" bash "$root/ops/bundle-pin-check.sh" >"$chk_log" 2>&1 || chk_rc=$?
    if [ "$chk_rc" -ne 0 ]; then
        sed 's/^/  check| /' "$chk_log" >&2
        fail check "the artifact's own ops/bundle-pin-check.sh rejected the installed tree (exit $chk_rc)"
    fi

    # --- non-vacuity: the hunch arm must have RUN, not merely been allowed to pass.
    # A FILE read, never `printf ... | grep -q`: the pipeline's `printf` takes SIGPIPE once `grep -q`
    # exits on its first match, and under `set -o pipefail` that makes the pipeline non-zero — so
    # under `if !` the branch fires for output that DID match.
    if ! grep -q '^ok:   hunch ' "$chk_log"; then
        sed 's/^/  check| /' "$chk_log" >&2
        fail coverage "the pin check exited 0 without checking hunch — no 'ok:   hunch' line. An absent judge under HUNCH_REQUIRED=0 is INDETERMINATE, and an indeterminate install is not a passing one"
    fi

    # --- composition: the INSTALLER must have verified the bundle it wrote. The artifact carries
    # a bundle.lock (asserted above), so a post-!566 install.sh enters its bundle block and its
    # log carries the checker's verdict; an installer that writes a matching judge and skips the
    # check leaves a tree step 2 accepts, and this line is the only thing that catches it.
    if ! grep -q '^ok:   hunch ' "$work/install.log"; then
        tail -n 20 "$work/install.log" | sed 's/^/  install| /' >&2
        fail compose "install.sh exited 0 but its output carries no bundle pin check verdict ('ok:   hunch') — the installer never verified the bundle it wrote. Shipping a judge is not composing one"
    fi

    cat "$chk_log"
    say "PASS: install.sh wrote a tree the shipped pin check verifies, hunch included"
}

# ---------------------------------------------------------------------------------------------
# Self-test: every branch reachable on synthetic artifacts, each negative PLANTED (the fixture
# breaks one thing, and the gate must name exactly that class). The stub checker mirrors the
# shipped contract — including the HUNCH_REQUIRED=0 indeterminate arm — so case 4 is the
# vacuous-green control: the checker exits 0 and the gate still must red.
self_test() {
    local fails=0 tmp
    tmp="$(mktemp -d)"
    trap 'rm -rf "${tmp:-}"' EXIT

    # make_artifact <dir> <hunch-mode: good|absent|drift> <required: 0|1> [verify: compose|legacy]
    # `compose` mirrors post-!566 install.sh: install, then run the shipped checker and die on
    # drift. `legacy` mirrors the 212-line installer on main: install only, never verify.
    make_artifact() {
        local d="$1" mode="$2" req="$3" vfy="${4:-compose}"
        mkdir -p "$d/ops"
        cat > "$d/bundle.lock" <<LOCK
BUNDLE_SCHEMA=1
HUNCH_TAG=v9.9.9-fixture
HUNCH_SHA=0123456789abcdef0123456789abcdef01234567
HUNCH_REQUIRED=$req
LOCK
        cat > "$d/install.sh" <<'INST'
#!/bin/sh
set -eu
PREFIX="${PREFIX:?}"
mkdir -p "$PREFIX/bin" "$PREFIX/lib/jack"
printf '#!/bin/sh\necho "jack 0.1.0"\n' > "$PREFIX/bin/jack"
printf '#!/bin/sh\necho "sage-gui v11.23.23 (commit 96c297521ea5)"\n' > "$PREFIX/bin/sage-gui"
chmod +x "$PREFIX/bin/jack" "$PREFIX/bin/sage-gui"
INST
        case "$mode" in
        good)
            cat >> "$d/install.sh" <<'INST'
cat > "$PREFIX/lib/jack/hunch.pyz" <<PY
import sys
print("hunch v9.9.9-fixture+0123456789abcdef0123456789abcdef01234567")
PY
INST
            ;;
        drift)
            cat >> "$d/install.sh" <<'INST'
cat > "$PREFIX/lib/jack/hunch.pyz" <<PY
import sys
print("hunch v9.9.9-fixture+ffffffffffffffff")
PY
INST
            ;;
        absent) : ;;   # writes no hunch at all — the defect this gate exists for
        esac
        if [ "$vfy" = compose ]; then
            cat >> "$d/install.sh" <<'INST'
SELF="$0"; case "$SELF" in */*) ROOT=$(CDPATH= cd -- "$(dirname -- "$SELF")" && pwd) ;; *) ROOT=$(pwd) ;; esac
PREFIX="$PREFIX" bash "$ROOT/ops/bundle-pin-check.sh" ||
    { echo "install: bundle pin check FAILED — refusing to install a drifting bundle" >&2; exit 1; }
INST
        fi
        cat > "$d/ops/bundle-pin-check.sh" <<'CHK'
#!/usr/bin/env bash
set -uo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ -r "$root/bundle.lock" ] || { echo "FAIL: bundle.lock not found beside ops/ ($root/bundle.lock)" >&2; exit 2; }
req="$(sed -n 's/^HUNCH_REQUIRED=//p' "$root/bundle.lock" | head -1)"
tag="$(sed -n 's/^HUNCH_TAG=//p' "$root/bundle.lock" | head -1)"
sha="$(sed -n 's/^HUNCH_SHA=//p' "$root/bundle.lock" | head -1)"
p="$PREFIX/lib/jack/hunch.pyz"
if [ ! -f "$p" ]; then
    if [ "${req:-0}" = "1" ]; then
        echo "FAIL: required component hunch is missing ($p)" >&2; exit 1
    fi
    echo "indeterminate: hunch is not installed and HUNCH_REQUIRED=$req — not checked."
    exit 0
fi
out="$(python3 "$p" --version 2>&1 || true)"
case "$out" in *"$tag"*) ;; *) echo "FAIL: hunch reports '$out'; pinned tag is $tag" >&2; exit 1 ;; esac
case "$out" in *"$sha"*) ;; *) echo "FAIL: hunch reports '$out'; pinned commit is $sha" >&2; exit 1 ;; esac
echo "ok:   hunch $out"
CHK
        chmod +x "$d/install.sh" "$d/ops/bundle-pin-check.sh"
    }

    # expect <desc> <want-rc> <want-class|-> <artifact> [must-contain|-] [work]
    #
    # How each case is RUN and each verdict READ. Two defects, both scheduler races, one family
    # (#828), and both were live here:
    #
    # CAPTURE. `out="$(bash "$0" ... 2>&1)" || rc=$?` re-reads the child through a pipe and needs
    # the `|| rc=$?` + `set -e` dance to get its status. Write stdout and stderr into ONE file
    # instead and let the plain foreground call wait: by the next line the child has exited and both
    # streams are in the file, complete by construction, and the reads that follow are file reads.
    #
    # MATCHING. NEVER `printf '%s' "$out" | grep -q`. `grep -q` exits at its FIRST match, the
    # pipeline's `printf` still has bytes to write, takes SIGPIPE, and under `set -o pipefail` the
    # PIPELINE reports 141 — a FAILURE — for output that in fact matched, so the case reds for the
    # WRONG reason. It scales with the output's size and the load, which is why a byte-identical
    # tree passes on an MR pipeline and fails on main. Same family as the CI row this MR answers.
    # The remedy is the one ops/publish-voice-gate.sh took (`out_has`, #828).
    #
    # Semantics are PRESERVED per site: the class pattern keeps `grep -q` (a BRE — it contains the
    # escaped brackets `\[`/`\]`), the must-contain pattern keeps `grep -qF` (a literal, since it
    # is a copy of a real message with regex metacharacters in it). `--` so a pattern may start `-`.
    local outf="$tmp/case.out"
    out_has() { grep -q  -- "$2" "$1"; }  # out_has <file> <BRE>
    out_has_f() { grep -qF -- "$2" "$1"; }  # out_has_f <file> <literal>

    expect() {
        local desc="$1" want="$2" want_class="$3" art="$4" want_extra="${5:--}" wk="${6:-}"
        local rc=0
        [ -n "$wk" ] || wk="$(mktemp -d "$tmp/w.XXXX")"
        : > "$outf"
        bash "$0" "$art" --work "$wk" >"$outf" 2>&1 || rc=$?
        if [ "$rc" -ne "$want" ]; then
            echo "  FAIL: $desc -> rc=$rc (want $want)"; sed 's/^/        /' "$outf"
            fails=$((fails+1))
        elif [ "$want_class" != "-" ] && ! out_has "$outf" "FAIL \[$want_class\]"; then
            echo "  FAIL: $desc -> rc correct but no 'FAIL [$want_class]' line"; sed 's/^/        /' "$outf"
            fails=$((fails+1))
        elif [ "$want_extra" != "-" ] && ! out_has_f "$outf" "$want_extra"; then
            echo "  FAIL: $desc -> rc/class correct but output lacks: $want_extra"; sed 's/^/        /' "$outf"
            fails=$((fails+1))
        else
            echo "  ok:   $desc"
        fi
    }

    # --- #82 fail-clean helpers (see the header). ---
    # make_shipped_artifact <dir> [omit] — an artifact root built from the SHIPPED install.sh and
    # its two shipped checkers, with non-empty member stubs and an executable `jack` (install.sh
    # requires -x on it). `omit` removes exactly ONE shipped piece, so a refusal is attributable
    # to that omission rather than to a broken fixture.
    make_shipped_artifact() {
        local d="$1" omit="${2:-}" m pysha
        mkdir -p "$d/ops"
        cp "$SELF_ROOT/install.sh" "$d/install.sh"
        cp "$SELF_ROOT/bundle.lock" "$d/bundle.lock"
        cp "$SELF_ROOT/scripts/bundle-pin-check.sh" "$d/ops/bundle-pin-check.sh"
        cp "$SELF_ROOT/scripts/bundle-health-check.sh" "$d/ops/bundle-health-check.sh"
        for m in jack sage-gui hunch.pyz; do printf 'fixture-member\n' > "$d/$m"; done
        # #516: the SHIPPED lock names the judge's interpreter, so a COMPLETE bundle must carry
        # `python-runtime.tar.gz` with the pinned digest. Build a tiny stand-in with the real
        # member layout (`python/bin/python3`) and pin ITS digest into this fixture's lock, so the
        # preflight and extraction are exercised for real without shipping 68 MB into a self-test.
        mkdir -p "$d/.pyfix/python/bin"
        printf '#!/bin/sh\nexit 0\n' > "$d/.pyfix/python/bin/python3"
        chmod 0755 "$d/.pyfix/python/bin/python3"
        tar -czf "$d/python-runtime.tar.gz" -C "$d/.pyfix" python
        rm -rf "$d/.pyfix"
        if command -v sha256sum >/dev/null 2>&1; then
            pysha="$(sha256sum "$d/python-runtime.tar.gz" | cut -d' ' -f1)"
        else
            pysha="$(shasum -a 256 "$d/python-runtime.tar.gz" | cut -d' ' -f1)"
        fi
        sed "s/^PYTHON_RUNTIME_SHA256=.*/PYTHON_RUNTIME_SHA256=$pysha/" \
            "$d/bundle.lock" > "$d/bundle.lock.new" && mv "$d/bundle.lock.new" "$d/bundle.lock"
        chmod +x "$d/jack" "$d/sage-gui"
        [ -n "$omit" ] && rm -f "$d/$omit"
        return 0
    }

    # shr_install <artifact> <prefix> — run the SHIPPED install.sh; return 0 only when the refusal
    # was FAIL-CLEAN (non-zero exit AND zero entries under the install target). Sets SHR_WHY.
    shr_install() {
        local art="$1" prefix="$2" rc=0 out n
        SHR_WHY=""
        out="$(PREFIX="$prefix" sh "$art/install.sh" 2>&1)" || rc=$?
        [ "$rc" -ne 0 ] || { SHR_WHY="installer exited 0 on a bundle it cannot verify"; return 1; }
        n="$(find "$prefix" -mindepth 1 2>/dev/null | wc -l | tr -d ' ')"
        [ "${n:-0}" -eq 0 ] ||
            { SHR_WHY="refused AFTER writing $n path(s) under the install target (not fail-clean)"; return 1; }
        return 0
    }

    # expect_refuse <desc> <clean|caught|populated> <artifact> <prefix>
    #   clean     — the shipped installer must refuse with ZERO entries written
    #   caught    — the artifact is an install-then-refuse MUTANT; shr_install must REJECT it
    #   populated — the differential: the install must proceed and write, proving the empty
    #               prefix in `clean` came from the preflight rather than from a broken fixture
    expect_refuse() {
        local desc="$1" want="$2" art="$3" prefix="$4" rc=0 n
        case "$want" in
        clean)
            if shr_install "$art" "$prefix"; then echo "  ok:   $desc"
            else echo "  FAIL: $desc -> $SHR_WHY"; fails=$((fails+1)); fi ;;
        caught)
            if shr_install "$art" "$prefix"; then
                echo "  FAIL: $desc -> the arm accepted an install-then-refuse mutant (vacuous)"
                fails=$((fails+1))
            else echo "  ok:   $desc (caught: $SHR_WHY)"; fi ;;
        populated)
            PREFIX="$prefix" sh "$art/install.sh" >/dev/null 2>&1 || rc=$?
            n="$(find "$prefix" -mindepth 1 2>/dev/null | wc -l | tr -d ' ')"
            if [ "$rc" -ne 0 ] && [ "${n:-0}" -gt 0 ]; then
                echo "  ok:   $desc (rc=$rc, $n path(s) written)"
            else
                echo "  FAIL: $desc -> rc=$rc entries=$n (did not reach the installs)"
                fails=$((fails+1))
            fi ;;
        esac
    }

    # 1. POSITIVE: installer writes a matching hunch AND verifies it; gate green.
    make_artifact "$tmp/good" good 1 compose
    expect "installer writes and verifies a matching hunch -> 0" 0 - "$tmp/good"

    # 2. PLANTED (the legacy shape — the tarball this gate first measured): installer writes no
    #    hunch and never verifies -> the gate's own checker run is the red -> check class.
    make_artifact "$tmp/absent-required" absent 1 legacy
    expect "legacy installer writes no hunch (required) -> check" 1 check "$tmp/absent-required"

    # 3. PLANTED: hunch present at the expected path but DRIFTED, legacy installer -> check
    #    class. This is what proves the gate asserts on the checker's verdict, not on existence.
    make_artifact "$tmp/drift" drift 1 legacy
    expect "hunch present but drifted (legacy) -> check" 1 check "$tmp/drift"

    # 4. PLANTED, the vacuous-green control: OPTIONAL hunch, absent, checker exits 0 with an
    #    indeterminate line — the gate must still red as COVERAGE, not pass.
    make_artifact "$tmp/absent-optional" absent 0 legacy
    expect "absent optional hunch (checker exits 0) -> coverage" 1 coverage "$tmp/absent-optional"

    # 5. PLANTED: the checker was not shipped -> artifact class, distinct from 6.
    make_artifact "$tmp/no-checker" good 1
    rm "$tmp/no-checker/ops/bundle-pin-check.sh"
    expect "artifact root without ops/bundle-pin-check.sh -> artifact" 1 artifact "$tmp/no-checker"

    # 6. PLANTED: the lock was not shipped -> artifact class.
    make_artifact "$tmp/no-lock" good 1
    rm "$tmp/no-lock/bundle.lock"
    expect "artifact root without bundle.lock -> artifact" 1 artifact "$tmp/no-lock"

    # 7. PLANTED: the installer itself fails -> install class, so a broken installer is never
    #    reported as a pin drift.
    make_artifact "$tmp/bad-install" good 1 compose
    printf '#!/bin/sh\necho "install: cannot create prefix" >&2\nexit 3\n' > "$tmp/bad-install/install.sh"
    expect "install.sh exits 3 -> install" 1 install "$tmp/bad-install"

    # 8. PLANTED, the composition control: the installer writes a MATCHING hunch (so step 2 of
    #    the gate passes on its own run) but never verifies it. Shipping is not composing ->
    #    compose class. Without this arm the gate calls an unverified install green.
    make_artifact "$tmp/no-compose" good 1 legacy
    expect "installer writes hunch but never verifies it -> compose" 1 compose "$tmp/no-compose"

    # 9. PLANTED, and it pins the PRODUCTION taxonomy for post-!566 trees: the installer runs
    #    the shipped checker itself and dies on drift -> install class, not check. A future red
    #    at a post-!566 sha will arrive here; reading it as "the gate's check failed" would
    #    misplace the defect in the installer's own verification step.
    #
    #    Asserted by SHAPE, never by the installer's die prose. That prose is core's text
    #    (install.sh:289 at 63ffb8d5) and will be reworded; asserting it would red this gate
    #    for a reason unrelated to the gate. The three shape clauses are: rc!=0, the gate's own
    #    [install] class, and the CHECKER's refusal sentence surfacing in the installer's log
    #    (`FAIL: hunch reports '...'`, measured at c8d6a800:44). The third clause is what makes
    #    this a pin-check refusal and not an unrelated installer bug — and it is the FIXTURE
    #    checker's text (the heredoc below), so this clause pins the invocation contract, not the
    #    shipped script's prose. A reword of bundle-pin-check.sh leaves this green by design.
    make_artifact "$tmp/self-verify-fail" drift 1 compose
    expect "installer self-verifies and dies on drift -> install" 1 install \
        "$tmp/self-verify-fail" "FAIL: hunch reports '"

    # 10. PLANTED (#82 fail-clean): the SHIPPED install.sh, handed a bundle whose own lock
    #     demands a checker that was not shipped, must refuse BEFORE it writes anything.
    make_shipped_artifact "$tmp/fc-unverifiable" ops/bundle-health-check.sh
    expect_refuse "shipped install.sh refuses an unverifiable bundle with an EMPTY prefix" clean \
        "$tmp/fc-unverifiable" "$tmp/fc-unverifiable.prefix"

    # 11. PLANTED (#82 fail-clean): a required member is missing — same requirement.
    make_shipped_artifact "$tmp/fc-incomplete" sage-gui
    expect_refuse "shipped install.sh refuses an incomplete bundle with an EMPTY prefix" clean \
        "$tmp/fc-incomplete" "$tmp/fc-incomplete.prefix"

    # 12. PLANTED CONTROL — the pre-#82 order. This mutant writes the prefix FIRST and refuses
    #     only afterwards; shr_install must CATCH it, or 10/11 would pass vacuously.
    make_shipped_artifact "$tmp/fc-mutant" sage-gui
    cat > "$tmp/fc-mutant/install.sh" <<'MUT'
#!/bin/sh
set -eu
PREFIX="${PREFIX:?}"
SRCDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$PREFIX/bin"
install -m 0755 "$SRCDIR/jack" "$PREFIX/bin/jack"
echo "refusing an incomplete bundle" >&2
exit 1
MUT
    expect_refuse "install-then-refuse mutant is CAUGHT (the fail-clean arm can fail)" caught \
        "$tmp/fc-mutant" "$tmp/fc-mutant.prefix"

    # 13. DIFFERENTIAL: the same builder with NOTHING omitted, plus a pin-check stub that fails at
    #     install.sh's 2d block, must reach the installs and leave a POPULATED prefix. That is what
    #     makes 10/11's empty prefix evidence of the PREFLIGHT refusing rather than of install.sh
    #     being unable to run in this fixture at all. Stops before health/judge by construction.
    make_shipped_artifact "$tmp/fc-passes-preflight"
    printf '#!/usr/bin/env bash\necho "stub pin check: deliberate 2d failure" >&2\nexit 1\n' \
        > "$tmp/fc-passes-preflight/ops/bundle-pin-check.sh"
    chmod +x "$tmp/fc-passes-preflight/ops/bundle-pin-check.sh"
    expect_refuse "complete bundle passes the preflight and installs (stub 2d pin check fails)" populated \
        "$tmp/fc-passes-preflight" "$tmp/fc-passes-preflight.prefix"

    if [ "$fails" -ne 0 ]; then
        echo "SELF-TEST FAIL: $fails case(s)"
        return 1
    fi
    echo "SELF-TEST PASS: positive green; planted negatives each name their class (check x2, coverage, compose, artifact x2, install x2); #82 fail-clean: unverifiable + incomplete refuse with an EMPTY prefix, an install-then-refuse mutant is CAUGHT, and a complete bundle passes the preflight and writes"
    return 0
}

main() {
    case "${1:-}" in
        --self-test) self_test; exit $? ;;
        ''|-h|--help) usage ;;
    esac
    local artifact="" work=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --work) [ $# -ge 2 ] || usage; work="$2"; shift 2 ;;
            --work=*) work="${1#*=}"; shift ;;
            *) [ -z "$artifact" ] || usage; artifact="$1"; shift ;;
        esac
    done
    [ -n "$artifact" ] || usage

    local owned=0
    if [ -z "$work" ]; then
        work="$(mktemp -d)"; owned=1
    fi
    # shellcheck disable=SC2064
    [ "$owned" -eq 1 ] && trap 'rm -rf "${work:-}"' EXIT

    # A tarball is the build's own output shape; a directory is an unpacked artifact. Accept
    # both so the CI job can hand over whatever it downloaded.
    local root="$artifact"
    if [ -f "$artifact" ]; then
        root="$work/artifact"
        mkdir -p "$root"
        tar -xzf "$artifact" -C "$root" || fail artifact "cannot unpack $artifact"
    elif [ ! -d "$artifact" ]; then
        fail artifact "not a directory or tarball: $artifact"
    fi

    gate "$root" "$work"
}

main "$@"
