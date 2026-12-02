#!/usr/bin/env bash
# scripts/sage-vendor.sh <dest> — obtain the PINNED sage-gui for the release artifact (#147).
#
# SOURCING DECISION (defended in the #147 bundle MR): BUILD FROM THE PINNED UPSTREAM SOURCE by
# default. Reasons: the binary's provenance is then VERIFIABLE — it is built AT the recorded full
# sha — and no opaque blob sits in git. A verified PREBUILT binary is supported via `--from`, for a
# mirrored release asset, and is STILL verified against sage-version.lock before it is accepted
# (upstream publishes goreleaser assets; a tag can move, so a fetched asset must be pinned by a
# recorded checksum to be as trustworthy as a source build).
#
#   scripts/sage-vendor.sh <dest>                       # build from source at SAGE_SHA (needs go; clones
#                                                   #   SAGE_UPSTREAM unless SAGE_SRC_DIR is set)
#   SAGE_SRC_DIR=/path/checkout scripts/sage-vendor.sh <dest>
#   scripts/sage-vendor.sh <dest> --from /path/sage-gui # use a prebuilt binary (verified vs the pin)
#   GOOS=darwin GOARCH=arm64 scripts/sage-vendor.sh <dest> --cross
#                                                   # build for ANOTHER platform (#357): verify the
#                                                   #   pin by the tag+sha strings `-ldflags -X`
#                                                   #   embeds, because this host cannot EXECUTE a
#                                                   #   foreign binary. The executable check runs on
#                                                   #   the target (bundle smoke on the mac runner).
#   scripts/sage-vendor.sh --self-test
#
# The result is ALWAYS verified by scripts/sage-pin-check.sh. A mismatch is fatal: no drifting node is
# ever staged into the artifact.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LOCK="$ROOT/sage-version.lock"
read_pin() { sed -n "s/^$1=//p" "$LOCK" | head -1; }

verify() {
    JACK_SAGE_BIN="$1" bash "$ROOT/scripts/sage-pin-check.sh" ||
        { echo "FAIL: $1 does not match the pin in $LOCK"; exit 1; }
}

# verify_strings <bin> — the CROSS-build check (#357). The pin check EXECUTES the binary, which a
# Linux builder cannot do with a Mach-O, so a cross build would either skip verification (silent
# weakening) or fail on "Exec format error" (indistinguishable from drift). This reads the two
# strings `-ldflags -X main.version/main.commit` EMBED instead. It is STRONGER than nothing and
# WEAKER than executing: it proves the built artifact carries the pinned identity, not that it
# runs. The executable proof is the bundle smoke on the target platform, which this prints.
verify_strings() {
    local bin="$1" tag sha
    tag="$(read_pin SAGE_TAG)"
    sha="$(read_pin SAGE_SHA)"
    grep -aq -- "$tag" "$bin" ||
        { echo "FAIL: $bin does not embed the pinned tag $tag" >&2; exit 1; }
    grep -aq -- "$sha" "$bin" ||
        { echo "FAIL: $bin does not embed the pinned commit $sha" >&2; exit 1; }
    echo "sage-vendor: $bin embeds pin $tag ($sha) — STRING-level check (cross build);" >&2
    echo "             the executable check belongs to the target platform's bundle smoke (#357)." >&2
}

build_from_source() {
    local dest="$1" sha src
    sha="$(read_pin SAGE_SHA)"
    src="${SAGE_SRC_DIR:-}"
    if [ -z "$src" ]; then
        command -v git >/dev/null 2>&1 || { echo "FAIL: git is required to fetch SAGE $sha" >&2; exit 1; }
        # #309: WHERE the clone lands is part of the BINARY. Go embeds source paths in the
        # runtime symbol table and `-s -w` does not strip them, so a `mktemp -d` clone made two
        # builds of the SAME pin differ — which makes the Go cache's central claim ("a warm hit
        # produces the same output as a cold miss") uncheckable. SAGE_BUILD_ROOT gives CI a STABLE
        # clone path, so a cold build and a warm build are byte-identical. Unset (the local
        # default) keeps the throwaway temp dir.
        if [ -n "${SAGE_BUILD_ROOT:-}" ]; then
            src="$SAGE_BUILD_ROOT/src"
            rm -rf "$src"
            mkdir -p "$src"
        else
            src="$(mktemp -d)"
        fi
        # shellcheck disable=SC2064
        trap "rm -rf '$src'" EXIT
        git clone -q "$(read_pin SAGE_UPSTREAM)" "$src" || { echo "FAIL: clone $(read_pin SAGE_UPSTREAM)" >&2; exit 1; }
        ( cd "$src" && git checkout -q "$sha" ) || { echo "FAIL: checkout $sha" >&2; exit 1; }
    fi
    command -v go >/dev/null 2>&1 || {
        echo "FAIL: a Go toolchain is required to build sage-gui from the pinned source — the release" >&2
        echo "      job must add one (CI item for jack-architect), or pass --from <verified binary>." >&2
        exit 1
    }
    # CGO_ENABLED=0 matches upstream's goreleaser build (sage-gui is pure Go — no GUI/native deps),
    # so it builds in a plain golang image. The ldflags embed the PINNED tag + FULL sha into the
    # binary's own `version` output, so scripts/sage-pin-check.sh can confirm what it was built from
    # (upstream's goreleaser embeds only the SHORT commit; we embed the full sha).
    local tag build_date
    tag="$(read_pin SAGE_TAG)"
    # #309: the embedded build DATE must be deterministic for the same reason as the clone path.
    # `$(date -u ...)` made every build differ, so "a warm cache hit yields the identical binary"
    # could never be shown. The pinned commit's own committer date is stable for a given sha;
    # SAGE_BUILD_DATE overrides it (and SAGE_SRC_DIR users can pass a value).
    if [ -n "${SAGE_BUILD_DATE:-}" ]; then
        build_date="$SAGE_BUILD_DATE"
    else
        build_date="$( (cd "$src" && git log -1 --format=%cI) 2>/dev/null || true)"
    fi
    ( cd "$src" && CGO_ENABLED=0 go build \
        -ldflags "-s -w -X main.version=$tag -X main.commit=$sha -X main.date=$build_date" \
        -o "$dest" ./cmd/sage-gui ) || { echo "FAIL: go build ./cmd/sage-gui" >&2; exit 1; }
}

_self_test() {
    local tmp fails=0 tag sha short
    tag="$(read_pin SAGE_TAG)"; sha="$(read_pin SAGE_SHA)"; short="${sha:0:12}"
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    printf '#!/bin/sh\necho "sage-gui %s (commit %s, built)"\n' "$tag" "$short" >"$tmp/match"; chmod +x "$tmp/match"
    printf '#!/bin/sh\necho "sage-gui v0.0.0 (commit deadbeefdeadbeef)"\n' >"$tmp/drift"; chmod +x "$tmp/drift"

    cp "$tmp/match" "$tmp/out-match"
    if ( verify "$tmp/out-match" ) >/dev/null 2>&1; then echo "ok:   a matching binary passes verify"; else
        echo "FAIL: a matching binary failed verify"; fails=$((fails + 1)); fi
    cp "$tmp/drift" "$tmp/out-drift"
    if ( verify "$tmp/out-drift" ) >/dev/null 2>&1; then echo "FAIL: a drifting binary passed verify"; fails=$((fails + 1)); else
        echo "ok:   a drifting binary is rejected"; fi
    # --from copies then verifies; a matching binary lands, a drifting one does not.
    if ( cp "$tmp/match" "$tmp/from-match"; verify "$tmp/from-match" ) >/dev/null 2>&1 &&
        [ -x "$tmp/from-match" ]; then echo "ok:   --from path verifies"; else
        echo "FAIL: --from path did not verify a matching binary"; fails=$((fails + 1)); fi
    if [ "$fails" -eq 0 ]; then echo "SELF-TEST PASS: verify accepts a match, rejects drift"; exit 0; fi
    echo "SELF-TEST FAIL: $fails case(s)"; exit 1
}

if [ "${1:-}" = "--self-test" ]; then
    _self_test
fi

DEST="${1:-}"
[ -n "$DEST" ] || { echo "usage: scripts/sage-vendor.sh <dest> [--from <binary>] | --self-test" >&2; exit 2; }
FROM=""
CROSS=0
shift
while [ $# -gt 0 ]; do
    case "$1" in
        --from) FROM="$2"; shift 2 ;;
        --from=*) FROM="${1#*=}"; shift ;;
        --cross) CROSS=1; shift ;;
        *) echo "sage-vendor: unknown argument '$1'" >&2; exit 2 ;;
    esac
done
if [ "$CROSS" = 1 ]; then
    [ -z "$FROM" ] || { echo "FAIL: --cross builds from source; it cannot verify a --from binary" >&2; exit 2; }
    [ -n "${GOOS:-}" ] && [ -n "${GOARCH:-}" ] ||
        { echo "FAIL: --cross needs GOOS and GOARCH in the environment (e.g. GOOS=darwin GOARCH=arm64)" >&2; exit 2; }
    echo "sage-vendor: cross build GOOS=$GOOS GOARCH=$GOARCH (executable verification deferred to the target)"
fi

mkdir -p "$(dirname "$DEST")"
# ABSOLUTE dest. build_from_source runs `go build -o "$dest"` INSIDE the clone dir, so a relative
# dest would land inside the clone and vanish with the trap — the CI bug that made sage-vendor print
# success while producing no file. Resolve against the CALLER's cwd, before any `cd`.
DEST="$(cd "$(dirname "$DEST")" && pwd)/$(basename "$DEST")"
if [ -n "$FROM" ]; then
    [ -x "$FROM" ] || { echo "FAIL: --from $FROM is not an executable" >&2; exit 1; }
    install -m 0755 "$FROM" "$DEST"
else
    build_from_source "$DEST"
fi
if [ "$CROSS" = 1 ]; then
    verify_strings "$DEST"
else
    verify "$DEST"
fi
echo "sage-vendor: staged pinned sage-gui at $DEST"
