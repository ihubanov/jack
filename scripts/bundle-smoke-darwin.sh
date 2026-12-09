#!/usr/bin/env bash
# macOS bundle smoke (#357) — the darwin artifact ALONE is the subject.
#
# Same discipline as scripts/bundle-smoke.sh (#269/#272): unpack the tarball, run the TARBALL'S OWN
# install.sh under `env -i`, then assert the installed tree really runs ON THIS PLATFORM. It builds
# nothing: an artifact argument is REQUIRED, so "no artifact" fails instead of testing target/.
#
# WHAT THIS ARTIFACT IS, and why it is not the full Linux bundle yet. Step 1 of #357 ships `jack`
# plus a darwin `sage-gui` (cross-built in CI, whose pin is checked there by the strings -ldflags
# embeds). The Hunch judge is deliberately ABSENT: install.sh FAILS by design (#269 A2) when
# python3 < 3.10, and macOS's system python3 is 3.9, so bundling hunch.pyz before an interpreter is
# established would turn every install on the operator's Mac into a documented refusal. This smoke
# therefore asserts the shape the artifact ACTUALLY has, and fails if `hunch.pyz` or `bundle.lock`
# appears — at that point these assertions are stale and must be widened in the same change that
# adds the judge.
#
# The arch assertion is the part only a target-host run can make, and it is why this job exists:
# the CI builder proves the pin is EMBEDDED, this proves the cross-built binary is an arm64 Mach-O
# that macOS actually loads.
#
# Usage:
#   scripts/bundle-smoke-darwin.sh <artifact.tar.gz> [--keep]
#   scripts/bundle-smoke-darwin.sh --self-test      # fabricated tarballs; no bundle, no build
# Exit: 0 PASS, 1 FAIL (named step), 2 usage.

set -euo pipefail

PROG=bundle-smoke-darwin
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

usage() {
    printf '%s\n' \
        "usage: scripts/bundle-smoke-darwin.sh <artifact.tar.gz> [--keep]" \
        "       scripts/bundle-smoke-darwin.sh --self-test"
}

# A minimal PATH, stated rather than inherited: sh/tar/install/mktemp/file live in these.
MIN_PATH="/usr/local/bin:/usr/bin:/bin"

# require_members <unpacked-dir> — the step-1 member set, both directions.
require_members() {
    local d="$1" f
    [ -f "$d/install.sh" ] || die "artifact carries no install.sh — not a bundle artifact"
    for f in jack sage-gui sage-version.lock ops/sage-pin-check.sh; do
        [ -e "$d/$f" ] || die "artifact is missing $f — not the #357 step-1 darwin bundle"
    done
    # An `if`, not `[ -e ... ] && die`: as the LAST statement of the loop that `&&` returns 1 when
    # the file is absent, and under `set -e` the caller would abort with no message at all.
    for f in hunch.pyz bundle.lock; do
        if [ -e "$d/$f" ]; then
            die "artifact carries $f, but this smoke asserts the JUDGE-LESS step-1 shape; widen these assertions in the change that adds the judge (#357)"
        fi
    done
    return 0
}

# host_guard — the assertions below are claims about THIS platform, so a run elsewhere is a usage
# error, never a verdict.
host_guard() {
    [ "$(uname -s)" = Darwin ] ||
        die "this smoke asserts macOS behaviour and must run on the macos-arm64 runner (uname -s = $(uname -s))" 2
    [ "$(uname -m)" = arm64 ] ||
        die "runner is $(uname -m); the artifact under test is arm64" 2
    command -v file >/dev/null 2>&1 ||
        die "no 'file' on this host — the Mach-O assertion cannot run" 2
}

# assert_macho <bin> <label> — `file` must name a Mach-O arm64 image. Catches the whole class of
# "built for the builder, not the target": an ELF, an x86_64 Mach-O, or a script.
assert_macho() {
    local bin="$1" what="$2" out
    out="$(file "$bin")"
    case "$out" in
        *Mach-O*arm64*) say "shape     $what: Mach-O arm64" ;;
        *) die "$what is not a Mach-O arm64 image: $out" ;;
    esac
}

# run_smoke <artifact> <sandbox-root> — the live arm, in order: shape, then the artifact's own
# installer, then execution on this host.
run_smoke() {
    local art="$1" sb="$2" home prefix tdsb unpack
    home="$sb/home"; prefix="$sb/prefix"; tdsb="$sb/tmp"; unpack="$sb/artifact"
    mkdir -p "$home" "$tdsb" "$unpack"

    tar -xzf "$art" -C "$unpack" || die "unpack failed: $art"
    require_members "$unpack"
    say "unpacked  jack, sage-gui, sage-version.lock, ops/sage-pin-check.sh (no judge — step 1)"
    host_guard

    env -i HOME="$home" PATH="$MIN_PATH" TMPDIR="$tdsb" \
        sh "$unpack/install.sh" --prefix "$prefix" ||
        die "install.sh FAILED from the artifact alone (see its message above for the component)"
    say "installed via the artifact's own install.sh"

    # #357 S3 — the two HOST-DEPENDENT installer paths, MEASURED here rather than assumed.
    #
    # (a) host_slug: the network path builds the artifact name from the host. A wrong mapping on a
    #     Mac 404s the download — or fetches an ELF. Assert the exact slug this host must produce.
    local slug
    slug="$(env -i HOME="$home" PATH="$MIN_PATH" TMPDIR="$tdsb" \
        sh "$unpack/install.sh" --print-slug 2>/dev/null)" ||
        die "install.sh --print-slug failed — the host→artifact mapping cannot be measured here"
    [ "$slug" = "macos-arm64" ] ||
        die "install.sh maps this runner to '$slug', not macos-arm64 — the network path would fetch the wrong artifact"
    say "mapped    install.sh host slug: $slug"

    # (b) verify_sha256 with BSD tooling: install a SECOND prefix from the tarball itself, so the
    #     sibling .sha256 is consulted. macOS has no `sha256sum`; this reds unless `shasum -a 256 -c`
    #     verifies the release checksum on this host.
    local prefix2="$sb/prefix-sha256"
    [ -f "$art.sha256" ] ||
        die "no $art.sha256 beside the artifact — the checksum path cannot be measured"
    env -i HOME="$home" PATH="$MIN_PATH" TMPDIR="$tdsb" \
        sh "$unpack/install.sh" --from "$art" --prefix "$prefix2" ||
        die "install.sh --from TARBALL failed — the SHA-256 path is broken on this host (shasum)"
    [ -x "$prefix2/bin/jack" ] || die "the checksummed install produced no $prefix2/bin/jack"
    say "verified  install.sh --from with the sibling .sha256 (BSD shasum)"

    [ -x "$prefix/bin/jack" ] || die "missing component: $prefix/bin/jack"
    [ -x "$prefix/bin/sage-gui" ] || die "missing component: $prefix/bin/sage-gui"

    assert_macho "$prefix/bin/jack" jack
    assert_macho "$prefix/bin/sage-gui" sage-gui

    local v g
    v="$("$prefix/bin/jack" --version 2>&1)" || die "installed jack failed to run: $v"
    say "ran       jack --version: $v"
    g="$("$prefix/bin/sage-gui" version 2>&1)" || die "installed sage-gui failed to run: $g"
    say "ran       sage-gui version: $g"

    # The EXECUTABLE pin check — the half the CI cross-build explicitly deferred. It runs the
    # shipped script against the installed node, exactly as install.sh does on a user's machine.
    env -i HOME="$home" PATH="$prefix/bin:$MIN_PATH" TMPDIR="$tdsb" \
        JACK_SAGE_BIN="$prefix/bin/sage-gui" \
        bash "$unpack/ops/sage-pin-check.sh" ||
        die "the shipped sage-pin-check FAILED on the installed node — the cross-built pin check did not transfer to execution"
    say "MACOS-BUNDLE: jack + darwin sage-gui installed and EXECUTED here; hunch.pyz ABSENT by design in step 1 (#357)"
    say "PASS: the darwin artifact installs and runs from itself alone"
}

# self_test — prove the three assertions above can go RED on a fabricated shape. No bundle needed,
# and none of the cells can pass by falling through the host guard: members are checked FIRST.
self_test() {
    local fails=0
    # GLOBAL, not `local`: an EXIT trap runs after the function's locals are gone, and with
    # `set -u` a trap that reads a vanished local turns a PASS into rc=1 at shutdown (measured).
    ST_TMP="$(mktemp -d)"
    trap 'rm -rf "${ST_TMP:-}"' EXIT
    mkdir -p "$ST_TMP/missing" "$ST_TMP/full"
    printf '#!/bin/sh\necho stub install\n' > "$ST_TMP/missing/install.sh"
    chmod +x "$ST_TMP/missing/install.sh"
    cp "$ST_TMP/missing/install.sh" "$ST_TMP/full/install.sh"
    printf 'stub\n' > "$ST_TMP/full/hunch.pyz"
    printf 'HUNCH_TAG=x\n' > "$ST_TMP/full/bundle.lock"
    tar -czf "$ST_TMP/missing.tar.gz" -C "$ST_TMP/missing" .
    tar -czf "$ST_TMP/full.tar.gz" -C "$ST_TMP/full" .

    # A non-Mach-O fixture: real ELF magic, so `file` names it definitively on any host.
    printf '\177ELF\002\001\001\n' > "$ST_TMP/elf"
    printf 'padding to look like an object\n' >> "$ST_TMP/elf"

    local tmp="$ST_TMP"
    if ( require_members "$tmp/missing" ) >/dev/null 2>&1; then
        echo "FAIL: an incomplete member set was accepted"; fails=$((fails + 1))
    else
        echo "ok:   RED — incomplete member set refused"
    fi
    if ( require_members "$tmp/full" ) >/dev/null 2>&1; then
        echo "FAIL: a judge-bearing artifact was accepted by the step-1 assertions"; fails=$((fails + 1))
    else
        echo "ok:   RED — judge-bearing shape refused (assertions are step-1 specific)"
    fi
    if ( assert_macho "$tmp/elf" fixture ) >/dev/null 2>&1; then
        echo "FAIL: an ELF was accepted as a Mach-O arm64 binary"; fails=$((fails + 1))
    else
        echo "ok:   RED — non-Mach-O fixture refused"
    fi

    if [ "$fails" -eq 0 ]; then
        echo "SELF-TEST PASS: member set (both directions) and the Mach-O shape assertion are load-bearing"
        return 0
    fi
    echo "SELF-TEST FAIL: $fails case(s)"
    return 1
}

ART="${JACK_BUNDLE_ARTIFACT:-}"
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --self-test) self_test; exit $? ;;
        --keep)      KEEP=1; shift ;;
        -h|--help)   usage; exit 0 ;;
        -*)          die "usage error: unknown option '$1'" 2 ;;
        *)           [ -z "$ART" ] || die "usage error: more than one artifact given" 2; ART=$1; shift ;;
    esac
done
[ -n "$ART" ] || { usage; exit 2; }
[ -f "$ART" ] || die "artifact not found: $ART — this smoke installs a REAL tarball, it builds nothing" 2

SB="$(mktemp -d "${TMPDIR:-/tmp}/jack-bundle-smoke-macos.XXXXXX")"
cleanup() {
    if [ "$KEEP" = 1 ]; then say "sandbox kept at $SB"; else rm -rf "$SB"; fi
}
trap cleanup EXIT

say "artifact  $ART"
say "host      $(uname -s) $(uname -m)"
run_smoke "$ART" "$SB"
