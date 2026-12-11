#!/usr/bin/env bash
# Build the statically-linked `jack` binary and package it as the single M8 release
# artifact — `jack-<version>-linux-x64.tar.gz` (+ .sha256). This is the artifact the
# clean-container gate (#97) installs from and that the release pipeline (#100) publishes
# to the GitLab generic package registry.
#
# Static link, two supported routes (they are NOT equivalent):
#   * x86_64-unknown-linux-musl (DEFAULT, the SHIPPED artifact per the M8 decision) —
#     SELF-CONTAINED: musl has its own resolver/iconv and never dlopen()s NSS, so the binary
#     references no host shared object at all (`libnss_*`/`ld-linux` absent). Needs a musl C
#     cross-compiler (`musl-tools` / `x86_64-linux-musl-gcc`) for `ring`'s C/asm, and the
#     target added (`rustup target add x86_64-unknown-linux-musl`).
#   * x86_64-unknown-linux-gnu with `-C target-feature=+crt-static` — GLIBC-STATIC, kept as a
#     NON-DEFAULT option: no PT_INTERP, so it starts with no loader, but glibc still dlopen()s
#     the host's matching NSS/gconv objects (libnss_*.so.2) for hostname resolution and iconv,
#     so it is not portably static. Needs only the HOST C compiler.
# Either way `ldd`/`file` report a statically-linked executable and it runs with no interpreter
# and no Rust toolchain on the host. The musl route is additionally asserted to carry no glibc
# NSS/ld-linux reference. See docs/release/packaging.md §1.2.
#
# Usage:
#   scripts/release.sh [--version V] [--target TRIPLE] [--out DIR] [--no-sha256] [--print-version]
#                  [--print-derived-version] [--print-stamp]
#                  [--sage-gui PATH] [--no-sage] [--require-sage-bundle]
#                  [--hunch PATH] [--no-hunch] [--require-bundle]
#                  [--python-runtime PATH] [--no-python-runtime]
#   SAGE node bundling (#147): the artifact carries the pinned sage-gui, sourced by scripts/sage-vendor.sh
#   (build from the pinned source) or --sage-gui <verified binary>. --no-sage omits it (dev only);
#   --require-sage-bundle makes a missing node a FAILURE (the shipping path sets this). The
#   artifact's CONTENTS are checked independently by scripts/sage-bundle-gate.sh.
#   Bundle composition (#269): --hunch <zipapp> adds the dynmem judge; the artifact also carries
#   sage-version.lock, bundle.lock and the check scripts that consume them, so the install can
#   verify itself on a clean machine. --require-bundle makes an incomplete bundle a FAILURE (the
#   shipping path sets it). bundle.lock is emitted ONLY when every member is staged — its presence
#   is install.sh's switch, and a half-built artifact carrying it would refuse to install.
#   The judge's INTERPRETER (#516): --python-runtime <pinned install_only tarball> stages it as
#   `python-runtime.tar.gz` so the bundle runs hunch.pyz with its OWN CPython instead of the host's.
#   Its sha256 is verified HERE against bundle.lock (PYTHON_RUNTIME_SHA256), and on a linux-x64
#   --require-bundle build a missing runtime is a FAILURE. With PYTHON_RUNTIME_PRUNE=1 the verified
#   tree is pruned, its interpreter's debug info is stripped, and it is re-packed (the prune set and
#   the strip live in docs/provenance/ci/516-bundled-python.md); its PSF-2.0 text is staged to
#   THIRD-PARTY-LICENSES/python.LICENSE, and the derived digest is written to the artifact's
#   bundle.lock as PYTHON_RUNTIME_STAGED_SHA256. The asset is fetched by the CI
#   `build` job (runner egress), never built here.
#
# Version resolution: --version, else $CI_COMMIT_TAG, else `v<workspace.version>-g<short-sha>`,
# where <workspace.version> is read from `[workspace.package]` in the root Cargo.toml — NEVER a
# literal. (#139: the old `v0.1.0-g<sha>` ignored a workspace bump, so a bump moved 5 crates and
# still shipped `jack-v0.1.0-…`.) `--print-version` prints the resolved version and exits, no build.
# Output:  <out>/jack-<version>-<artifact-slug>.tar.gz  and  ...tar.gz.sha256, where the slug
# follows the TARGET: `linux-x64` (default), `linux-arm64`, `macos-arm64`, `macos-x64` (#357).
#
# The packaging is Jack's own artifact contract, pinned by docs/release/packaging.md.

set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD

# HOW THE BUNDLED JUDGE INTERPRETER MAY BE RUN is decided ONCE, from its ELF header (#709): the
# only Linux runner is aarch64 while this artifact is x86_64-musl, so being able to EXECUTE the
# staged interpreter is not a given. scripts/py-run-mode.sh owns that decision (native / qemu /
# inspect) and the e_machine gates behind it. It is sourced INSIDE the python-runtime branch, not
# at the top: the version seams (`--print-version`, `--print-derived-version`) exit before it and
# must not depend on it, and the file lives under `scripts/` rather than `ops/` because `ops/` is
# pruned wholesale from the publish export while this script is published.

VERSION="${CI_COMMIT_TAG:-}"
# SHIPPED default: musl-static (M8 decision, #99). Override with --target x86_64-unknown-linux-gnu
# for the non-default glibc-static route.
TRIPLE="x86_64-unknown-linux-musl"
OUT="$ROOT/dist"
DO_SHA=1
# SAGE node bundling (#147). The artifact MUST carry the pinned node, else install.sh's
# `$SRCDIR/sage-gui` branch is unreachable and Jack ships brainless. Sourced by scripts/sage-vendor.sh
# (build from the pinned source, or --sage-gui <verified binary>). A missing node WARNS by default;
# the SHIPPING path sets --require-sage-bundle (or JACK_REQUIRE_SAGE_BUNDLE=1) to FAIL, and
# scripts/sage-bundle-gate.sh independently inspects the artifact's contents.
SAGE_GUI="${JACK_SAGE_GUI:-}"
NO_SAGE=0
REQUIRE_SAGE="${JACK_REQUIRE_SAGE_BUNDLE:-0}"
# Bundle composition (#269). The artifact is the WHOLE stack, not just jack+sage-gui: it also
# carries bundle.lock, the two pin-check scripts (so the check is reachable on a clean machine —
# `ops/` is excluded from the export), and hunch.pyz when --hunch is given. --require-bundle
# makes a missing REQUIRED component a FAILURE; the shipping path sets it.
HUNCH_PYZ="${JACK_HUNCH_PYZ:-}"
NO_HUNCH=0
REQUIRE_BUNDLE="${JACK_REQUIRE_BUNDLE:-0}"
# The judge's interpreter (#516): a pinned python-build-standalone `install_only` tarball, staged
# as-is and extracted by install.sh. Never "latest"; the pin is PYTHON_RUNTIME_URL/SHA256 in
# bundle.lock and the digest is verified below, so a wrong or moved asset never reaches a user.
PYTHON_RUNTIME="${JACK_PYTHON_RUNTIME:-}"
NO_PYTHON_RUNTIME=0

while [ $# -gt 0 ]; do
    case "$1" in
        --version)  VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --target)   TRIPLE=$2; shift 2 ;;
        --target=*) TRIPLE=${1#*=}; shift ;;
        --out)      OUT=$2; shift 2 ;;
        --out=*)    OUT=${1#*=}; shift ;;
        --no-sha256) DO_SHA=0; shift ;;
        --sage-gui)  SAGE_GUI=$2; shift 2 ;;
        --sage-gui=*) SAGE_GUI=${1#*=}; shift ;;
        --no-sage)   NO_SAGE=1; shift ;;
        --require-sage-bundle) REQUIRE_SAGE=1; shift ;;
        --hunch)     HUNCH_PYZ=$2; shift 2 ;;
        --hunch=*)   HUNCH_PYZ=${1#*=}; shift ;;
        --no-hunch)  NO_HUNCH=1; shift ;;
        --python-runtime) PYTHON_RUNTIME=$2; shift 2 ;;
        --python-runtime=*) PYTHON_RUNTIME=${1#*=}; shift ;;
        --no-python-runtime) NO_PYTHON_RUNTIME=1; shift ;;
        --require-bundle) REQUIRE_BUNDLE=1; shift ;;
        --print-version) PRINT_VERSION=1; shift ;;
        --print-derived-version) PRINT_DERIVED_VERSION=1; shift ;;
        --print-stamp)   PRINT_STAMP=1; shift ;;
        -h|--help)  sed -n '2,48p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "release: unknown argument '$1'" >&2; exit 2 ;;
    esac
done

# workspace_version(): the ONE source of truth — `[workspace.package].version` in the root
# manifest, never a literal (#139). Manifest parse first (deterministic, no toolchain);
# `cargo metadata` is the fallback. Called with cwd = the repo root (set at the top of this file).
workspace_version() {
    local v
    v="$(sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml \
         | sed -n 's/^version[[:space:]]*=[[:space:]]*"\(.*\)".*/\1/p' | head -1)"
    if [ -z "$v" ]; then
        v="$(cargo metadata --no-deps --format-version 1 2>/dev/null \
             | python3 -c 'import sys,json; print(json.load(sys.stdin)["packages"][0]["version"])' 2>/dev/null || true)"
    fi
    printf '%s' "$v"
}

# git_short_sha(): a FIXED-WIDTH abbreviation (#359). `git rev-parse --short` is not a fixed-width
# API: core.abbrev=auto picks a minimum from the repo's object count and git LENGTHENS it further
# when that prefix is ambiguous, so one commit named `g1a2b3c4` on a small clone became `g1a2b3c40a`
# on a big one — the artifact filename stopped being reproducible and differed between a developer,
# a shallow CI and a full clone. `--short=N` is likewise a MINIMUM, so it can still widen.
# We therefore take the FULL 40-char object id and truncate it ourselves: the width is a property
# of this constant, not of the clone. ops/version-gate.sh asserts this exact width independently
# (against a known oid, not by re-reading this constant), so drift to either side goes red.
JACK_SHORT_SHA_WIDTH=12
git_short_sha() {
    local oid
    oid="$(git rev-parse HEAD 2>/dev/null)" || oid=""
    # Only a full 40-char hex object id is truncated. Anything else (no git, an unborn HEAD, the
    # `unknown` fallback) is passed through UNCHANGED — slicing a diagnostic would turn it into a
    # different diagnostic.
    if [ "${#oid}" -ne 40 ]; then
        printf '%s' "${oid:-unknown}"
        return
    fi
    case "$oid" in
        *[!0-9a-f]*) printf '%s' "$oid"; return ;;
    esac
    printf '%s' "${oid:0:$JACK_SHORT_SHA_WIDTH}"
}

# --- the `VERSION` FILE (#138) --------------------------------------------------------
# `git describe` reads TAGS, and the published tree has none: it is a fresh single-root export
# with no history (#151). A build of the public tree therefore described nothing and fell back to
# `v<workspace.version>-g<sha>` — `v0.2.0-…` — while every installed copy travelled the internal
# history and reports `0.2.29xx`. A numeric comparison then read the NEW public build as OLDER
# than what was installed, so an upgrade refused it or downgrade-looped.
#
# The fix is a VERSION file the SYNC writes into the export, carrying the internal derived
# version. It is consulted FIRST and `git describe` is the fallback, so numbering stays continuous
# across both histories: the next public build is `0.2.30xx+`, not `0.2.0`.
#
# Read from the REPO ROOT, not the script's dir: the export carries it at the root beside
# Cargo.toml, and callers run with cwd there. Trimmed and validated, so a padded hand edit is not
# a version. A MISSING file is not an error — that is the ordinary internal checkout, which
# describes its tags.
version_file() {
    local f="${VERSION_FILE:-VERSION}" v=""
    [ -f "$f" ] || return 1
    # `tr -d` rather than a `sed s///p` substitution: sed's `p` FLAG only prints when a
    # substitution actually happened, so on the ordinary no-whitespace file the `p` never fired and
    # the function returned empty — while a padded file passed. Trim first, then the check below.
    v="$(sed -n '1p' "$f" 2>/dev/null | tr -d '[:space:]')"
    [ -n "$v" ] || return 1
    # Same shape the derived form has — exactly `MAJOR.MINOR.PATCH` — so a stray line cannot become
    # a version. The `vX.Y.0` tag rule is not applied here: the file IS the count, and its PATCH is a
    # commit count, so it is normally non-zero.
    case "$v" in
        *[!0-9.]*|.*|*.|*..*) return 1 ;;
    esac
    [ "$(printf '%s' "$v" | tr -cd '.' | wc -c)" -eq 2 ] || return 1
    printf '%s' "$v"
}

# --- the DERIVED version (#700) -------------------------------------------------------
# `MAJOR.MINOR` from the latest `vX.Y.0` tag, `PATCH` from the number of commits since it:
#
#   git describe --tags --match 'v*.*.0' --long   ->  v0.2.0-1752-ga541fd3ad
#   derived version                               ->  0.2.1752
#
# This is what stops every main build calling itself `0.2.0` because a manifest literal says so.
# The RULE matches `crates/jack-tui/src/version_from_tag.rs` (the compiled crate's parser): only
# `vX.Y.0` tags count, so a milestone release stays deliberate and a hand-cut `v0.2.1` cannot fight
# the commit count. Two implementations exist because one runs in bash and one in a Rust build
# script; both are driven from the SAME `git describe` line, and `ops/version-gate.sh` asserts the
# shapes independently.
#
# Returns non-zero with no output when neither the VERSION file nor git can answer: no tags
# fetched, a shallow clone, or no git at all. What that MEANS is the caller's decision — see
# JACK_REQUIRE_DERIVED_VERSION below.
derived_version() {
    local line head tag res count major minor patch
    # The FILE wins where it exists (#138): the published tree has no tags to describe, and this is
    # how its numbering continues the internal one instead of restarting at 0.2.0.
    if version_file; then return 0; fi
    line="$(git describe --tags --match 'v*.*.0' --long 2>/dev/null)" || return 1
    line="${line%%$'\n'*}"
    line="${line%-dirty}"
    # `v0.2.0-1752-ga541fd3ad` -> head `v0.2.0-1752`, count `1752`, tag `v0.2.0`, sha `a541fd3ad`.
    # From the RIGHT: a tag or a ref may itself contain a dash.
    case "$line" in
        *-g*) head="${line%-g*}"; res="${line##*-g}" ;;
        *) return 1 ;;
    esac
    count="${head##*-}"; tag="${head%-*}"
    case "$count" in ''|*[!0-9]*) return 1 ;; esac
    case "$res" in ''|*[!0-9a-fA-F]*) return 1 ;; esac
    case "$tag" in
        v*.*.0) ;;
        *) return 1 ;;
    esac
    res="${tag#v}"
    major="${res%%.*}"; res="${res#*.}"
    minor="${res%%.*}"; patch="${res#*.}"
    case "$major" in ''|*[!0-9]*) return 1 ;; esac
    case "$minor" in ''|*[!0-9]*) return 1 ;; esac
    [ "$patch" = "0" ] || return 1
    printf '%s.%s.%s' "$major" "$minor" "$count"
}

if [ -z "$VERSION" ]; then
    # Precedence: an explicit --version, else $CI_COMMIT_TAG (a tag release IS its version, and the
    # publish path under packages/generic/jack/<tag>/ depends on that shape), else the DERIVED
    # number (the VERSION file where the sync wrote one, otherwise `git describe`), else — only
    # when the caller has not demanded strictness — the workspace fallback.
    if derived="$(derived_version)"; then
        VERSION="v${derived}-g$(git_short_sha)"
    elif [ "${JACK_REQUIRE_DERIVED_VERSION:-0}" = 1 ]; then
        # The issue's central requirement: NEVER silently fall back to 0.2.0. A build that cannot
        # see the tag has a broken checkout (a depth-limited clone with no tags), and shipping it
        # labelled `0.2.0` is the exact defect #700 exists to remove. Say why, and fail.
        echo "release: FATAL: cannot derive the version — no VERSION file and no reachable 'vX.Y.0' tag (#138/#700)." >&2
        echo "release: 'git describe --tags --match v*.*.0 --long' found nothing." >&2
        echo "release: THIS is a checkout problem, not a code problem: the clone has no tags, no" >&2
        echo "release: history, or both. On GitHub Actions set BOTH checkout inputs on the job's" >&2
        echo "release: actions/checkout step — 'fetch-depth: 0' for the history and 'fetch-tags: true'" >&2
        echo "release: for the tags. Neither alone is enough: tags on a still-shallow clone make the" >&2
        echo "release: PATCH count answer a plausible wrong number, exit 0, and stay silently wrong." >&2
        echo "release: Elsewhere, unshallow and fetch tags by hand; 'GIT_DEPTH=0' alone is a GitLab" >&2
        echo "release: variable and does nothing on GitHub. Refusing to fall back to the workspace" >&2
        echo "release: literal — that is how every build became 0.2.0." >&2
        exit 1
    else
        VERSION="v$(workspace_version)-g$(git_short_sha)"
    fi
fi

# --print-version: emit the resolved version and exit, no build. This is the seam version-gate.sh
# uses to prove the version FOLLOWS a workspace bump instead of a literal.
if [ "${PRINT_VERSION:-0}" = 1 ]; then
    printf '%s\n' "$VERSION"; exit 0
fi

# --print-derived-version: emit ONLY the derived `MAJOR.MINOR.PATCH` — no `v`, no `-g<sha>`, no
# build. This is the number a binary BAKES IN and prints as `jack 0.2.1752 (...)`, so it is a
# separate seam from --print-version, whose `v…-g…` shape the artifact name and #139's perturbation
# arm both depend on. Exits non-zero with no output when the tag is unreachable, so CI can never
# mistake "no tag" for a version.
if [ "${PRINT_DERIVED_VERSION:-0}" = 1 ]; then
    if d="$(derived_version)"; then
        printf '%s\n' "$d"; exit 0
    fi
    echo "release: cannot derive the version — no VERSION file and no reachable 'vX.Y.0' tag (#138/#700)" >&2
    exit 1
fi

# --- the BUILD STAMP (#687) -----------------------------------------------------------
# `jack --version` and the stream-json init frame name the BUILD, not just the version: the short
# commit sha and the commit date, plus `-dirty` for a working-tree build. Without it every main
# build printed the same `jack 0.2.0` as the `v0.2.0` tag, so nobody pinning Jack could tell which
# one they were running.
#
# The values are passed through the BUILD ENVIRONMENT because a binary that read git at RUN time
# would report the user's checkout instead of the build it is. `crates/jack-tui/build.rs` forwards
# each name to the crate and re-runs when one changes, so a cached `target/` cannot keep an older
# commit's stamp.
#
# THE RULE: `unknown`, never a wrong sha. A name is exported only when its value is VERIFIED here —
# an absent one stays unset, and the binary then prints `unknown`. Exporting `unknown` itself would
# be harmless in value but would defeat "unset means unrecorded", so it is simply not exported.
#
# Every lookup is best-effort: `set -e` is on, and a build on a machine without git (or a
# `--print-version` caller using a stub `git`) must not fail over a diagnostic label.
git_commit_date() {
    local d=""
    d="$(git log -1 --format=%cs 2>/dev/null)" || d=""
    case "$d" in
        [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]) printf '%s' "$d" ;;
    esac
}
# `--untracked-files=no` is the whole point (#687): plain `git status --porcelain` also lists
# UNTRACKED paths, and the CI `build` job stages its own inputs — `sage-gui`, `hunch.pyz`,
# `python-runtime.tar.gz`, `.cargo/` — into the checkout root before calling this script, none of
# them gitignored. Those are the job's INPUTS, not uncommitted work, so counting them labelled
# every CI build `-dirty` and the stamp lied about the build it names. git's own `describe --dirty`
# has always ignored untracked files, so this matches the convention the suffix came from. A
# modified TRACKED file still says dirty: that is a build of something other than the commit it
# names, which is exactly what the suffix is for.
git_tree_dirty() {
    local s=""
    if s="$(git status --porcelain --untracked-files=no 2>/dev/null)" && [ -n "$s" ]; then
        printf '1'
    fi
}

STAMP_SHA="$(git_short_sha)"
# Only a full-width object id is a commit; `git_short_sha` yields `unknown` (or a diagnostic) when
# git cannot answer, and that must not reach the binary dressed up as a sha.
if [ "${#STAMP_SHA}" -eq "$JACK_SHORT_SHA_WIDTH" ]; then
    export JACK_BUILD_COMMIT="${JACK_BUILD_COMMIT:-$STAMP_SHA}"
fi
STAMP_DATE="$(git_commit_date)"
if [ -n "$STAMP_DATE" ]; then
    export JACK_BUILD_DATE="${JACK_BUILD_DATE:-$STAMP_DATE}"
fi
STAMP_DIRTY="$(git_tree_dirty)"
if [ -n "$STAMP_DIRTY" ]; then
    export JACK_BUILD_DIRTY="${JACK_BUILD_DIRTY:-$STAMP_DIRTY}"
fi
# The DERIVED version travels to the compiler the same way the stamp does (#700): `build.rs`
# forwards it as `cargo:rustc-env=JACK_BUILD_VERSION`, and `build_stamp()` prints it instead of
# `CARGO_PKG_VERSION`. NOT written into `Cargo.toml` — that would modify a TRACKED file, and the
# dirty predicate below would then honestly stamp every CI build `-dirty` while the tree was clean,
# which is the dishonesty #687 fixed.
if derived="$(derived_version)"; then
    export JACK_BUILD_VERSION="${JACK_BUILD_VERSION:-$derived}"
fi
STAMP_LINE="release: build stamp ${JACK_BUILD_COMMIT:-unknown} ${JACK_BUILD_DATE:-unknown}${JACK_BUILD_DIRTY:+-dirty}"
# --print-stamp: emit the stamp and exit, no build. This is the seam ops/version-gate.sh uses to
# prove a CLEAN tree reports no `-dirty` (#687). The defect it guards was invisible precisely
# because nothing asserted on the stamp the build job only PRINTED, so `-dirty` could come back
# without a single red check.
if [ "${PRINT_STAMP:-0}" = 1 ]; then
    printf '%s\n' "$STAMP_LINE"; exit 0
fi
echo "$STAMP_LINE"

# The artifact NAME follows the TARGET, never the builder's OS (#357). A darwin build produced on
# the mac runner (or cross-built) is `jack-<v>-macos-arm64.tar.gz`; naming it linux-x64 because
# this script was written on Linux would publish a Mach-O under an ELF's name.
case "$TRIPLE" in
    x86_64-*-linux-*)  ARTIFACT_SLUG=linux-x64 ;;
    aarch64-*-linux-*) ARTIFACT_SLUG=linux-arm64 ;;
    aarch64-*-darwin)  ARTIFACT_SLUG=macos-arm64 ;;
    x86_64-*-darwin)   ARTIFACT_SLUG=macos-x64 ;;
    *)                 ARTIFACT_SLUG="$TRIPLE" ;;
esac
NAME="jack-${VERSION}-${ARTIFACT_SLUG}.tar.gz"
BINARY="target/${TRIPLE}/release/jack"

# --- build (static) -------------------------------------------------------------------
# `--exclude jack-sage-testkit` is LOAD-BEARING, not tidiness (#691). This build is
# `--all-features`, and every workspace member is in scope, so the throwaway TLS identity the
# remote-node tests handshake against would be a build target by default. It is a test-support
# crate and must never reach an artifact: excluding it here means no release build compiles it
# at all, whatever feature set is requested. `ops/release-testkit-gate.sh` asserts the shipped
# binary carries none of its material, with a positive control that the detector reds when the
# material IS present.
BUILD_FLAGS=(--release --workspace --all-features --exclude jack-sage-testkit --target "$TRIPLE")
RUSTFLAGS_EXTRA=""
case "$TRIPLE" in
    *-musl)
        # musl targets link statically by default. cc-rs (ring's C/asm) looks for the exact
        # `<triple>-gcc` name; Debian's musl-tools ships it as plain `musl-gcc`, so point
        # cc-rs at that when the triple-named wrapper is absent.
        #
        # #861: sqlite-vec's single C file typedefs `u_int8_t`/`u_int16_t`/`u_int64_t` beside
        # its `<stdint.h>` include. glibc exports those BSD names and C11 tolerates the redundant
        # typedef, but musl exports neither, so the file does not compile against musl at all and
        # the static musl x86_64 build (the SHIPPED one) fails at cc-rs. Spelling each one as the
        # standard type it aliases makes the typedef a legal no-op on musl and changes nothing on
        # glibc, so it is set for every musl triple rather than for one arch.
        # The values must be SINGLE TOKENS: cc-rs splits CFLAGS on spaces, so `-DVAR=unsigned char`
        # reaches the compiler as `-DVAR=unsigned\` plus a stray `char` word (measured, 8m19s of
        # rebuild wasted). `-Du_int8_t=uint8_t` is the one-token spelling of the same thing.
        export CFLAGS_x86_64_unknown_linux_musl="-Du_int8_t=uint8_t -Du_int16_t=uint16_t -Du_int64_t=uint64_t"
        export CFLAGS_aarch64_unknown_linux_musl="$CFLAGS_x86_64_unknown_linux_musl"
        #
        # #691: the CC_* variable name is ARCH-SPECIFIC and must match the TARGET. Setting only
        # CC_x86_64_... on an aarch64 build leaves cc-rs to look for `aarch64-linux-musl-gcc`,
        # which musl-tools does not ship, so ring's C/asm fails to compile for no obvious reason.
        # `musl-gcc` targets the HOST arch — that is what makes the native arm64 job cheap, and
        # it is exactly why the x86_64 job cannot use it: on an arm64 host `musl-gcc -m64` is
        # rejected, which is why `build` crosses from arm64 instead of building natively.
        #
        # #709: `cargo zigbuild` supplies its OWN C compiler (zig's `cc`, which already knows
        # every triple) and sets the CC_* variables itself. Exporting `musl-gcc` on top would
        # override it and put the host-arch compiler back in charge of a foreign target, which is
        # the exact x86_64 failure this job moved to zigbuild to escape. So the musl-gcc wiring
        # below applies only to a PLAIN cargo build.
        if printf '%s' "${CARGO:-cargo}" | grep -q zigbuild; then
            echo "release: musl target via cargo-zigbuild — zig supplies the C compiler"
        else
        case "$TRIPLE" in
            aarch64-*-linux-musl)
                if ! command -v aarch64-linux-musl-gcc >/dev/null 2>&1 \
                   && command -v musl-gcc >/dev/null 2>&1; then
                    export CC_aarch64_unknown_linux_musl=musl-gcc
                    echo "release: C compiler -> musl-gcc (aarch64)"
                fi
                ;;
            *)
                if ! command -v x86_64-linux-musl-gcc >/dev/null 2>&1 \
                   && command -v musl-gcc >/dev/null 2>&1; then
                    export CC_x86_64_unknown_linux_musl=musl-gcc
                    echo "release: C cross-compiler -> musl-gcc"
                fi
                ;;
        esac
        fi
        ;;
    *-apple-darwin)
        # Apple's toolchain does not produce a static Mach-O against libSystem, and macOS REFUSES
        # to run one. +crt-static is a Linux glibc flag; passing it here would at best be a no-op
        # and at worst emit a binary the platform cannot load, so the darwin arm sets nothing and
        # the linkage gate below states the platform contract instead of pretending to verify it.
        echo "release: darwin target — dynamic against libSystem (Apple requirement); no static-link flag"
        ;;
    *)      RUSTFLAGS_EXTRA="-C target-feature=+crt-static" ;;
esac
# $CARGO may carry a toolchain selector (e.g. `CARGO="cargo +1.96.1"`); word-split on purpose
# so the local fleet can build the >=1.88 dependency tree while CI's 1.98 uses the default.
# shellcheck disable=SC2086
CARGO_CMD=${CARGO:-cargo}
# `cargo zigbuild` IS the subcommand: `cargo-zigbuild` takes build's own arguments directly and
# rejects a trailing `build` word with `unexpected argument 'build' found` (exit 2, job
# 145942491798 — the x86_64 musl leg, which only reaches this line once the tag fetch works).
# A plain `cargo` (and `cargo +toolchain`) does need the word, so add it only for those.
case " $CARGO_CMD " in
    *zigbuild*) BUILD_WORD="" ;;
    *) BUILD_WORD="build" ;;
esac
echo "release: building $TRIPLE (artifact $ARTIFACT_SLUG)$([ -n "$RUSTFLAGS_EXTRA" ] && echo " via $RUSTFLAGS_EXTRA")"
# shellcheck disable=SC2086
RUSTFLAGS="${RUSTFLAGS:-} ${RUSTFLAGS_EXTRA}" \
    CARGO_INCREMENTAL=0 \
    $CARGO_CMD $BUILD_WORD "${BUILD_FLAGS[@]}"

[ -x "$BINARY" ] || { echo "release: expected binary at $BINARY" >&2; exit 1; }

if command -v file >/dev/null 2>&1; then
    file "$BINARY"
fi
# HARD gate: a statically-linked binary has no PT_INTERP segment, so it starts with no
# dynamic loader. Fail loudly if it has one — the M8 contract (#99/#97) is "runs with no
# interpreter", not "probably static".
# NOTE on the fallback: do NOT scan for the string `ld-linux`. A glibc-static binary
# contains that path (its bundled dlopen machinery) while still having no PT_INTERP, so a
# string scan would reject a valid artifact. `ldd` is the correct discriminator: a dynamic
# binary prints `name => path` lines, a static one prints "statically linked" / "not a
# dynamic executable" and nothing else.
case "$TRIPLE" in
    *-apple-darwin)
        # There is no PT_INTERP to gate: every macOS executable is dynamically linked against
        # libSystem, and `ldd` does not exist. State the platform contract so this arm can never
        # be read as the Linux "static linkage unverified" warning; the Mach-O shape is asserted
        # by the bundle smoke, on the target (#357).
        echo "release: darwin target — Mach-O against libSystem by design; the PT_INTERP/static gate does not apply"
        ;;
    *)
        if command -v readelf >/dev/null 2>&1; then
            if readelf -l "$BINARY" 2>/dev/null | grep -q 'INTERP'; then
                echo "release: ERROR: $BINARY has a dynamic interpreter (PT_INTERP) — not static" >&2
                exit 1
            fi
        elif command -v ldd >/dev/null 2>&1; then
            if ldd "$BINARY" 2>&1 | grep -q '=>'; then
                echo "release: ERROR: $BINARY is dynamically linked (ldd shows dependencies)" >&2
                exit 1
            fi
        else
            echo "release: WARNING: neither readelf nor ldd present — static linkage unverified" >&2
        fi
        ;;
esac

# The shipped (musl) artifact must be SELF-CONTAINED, not merely interpreter-less: a
# glibc-static binary passes the PT_INTERP gate yet still references libnss_* / ld-linux.
# Fail if the musl build carries those — that would mean it is not really the musl route.
case "$TRIPLE" in
    *-musl)
        if grep -qaE 'libnss_|ld-linux' "$BINARY"; then
            echo "release: ERROR: musl target but $BINARY references glibc NSS/ld-linux — not self-contained" >&2
            exit 1
        fi
        ;;
esac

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

# --- the bundle's OWN record and checks (#269) ------------------------------------------
# Both locks, and the check scripts that consume them. The check scripts live in scripts/
# (public), but their ARTIFACT-side home stays ops/ (see the stage loop below), so an installer
# with no git checkout can still verify what it just installed — the gap this artifact closes.
install -m 0644 "$ROOT/sage-version.lock" "$STAGE/sage-version.lock"
# bundle.lock is staged at the END, and ONLY when the bundle is complete: its mere presence
# switches install.sh into "every member is mandatory" mode. A half-built artifact carrying it
# would refuse to install (correctly) and red install-smoke for a reason nobody can act on.
BUNDLE_OPS_OK=1
# SOURCE is scripts/ (repo side, public since #709 p2); DESTINATION is ops/ (artifact side).
# The artifact-internal path is a CONTRACT with already-shipped bundles and with install.sh's
# lookups, so it does not follow the repo move: moving it here would strand every installed and
# in-flight tarball. install.sh accepts both locations for the repo-checkout case.
mkdir -p "$STAGE/ops"
for script in sage-pin-check.sh bundle-pin-check.sh bundle-health-check.sh; do
    if [ -f "$ROOT/scripts/$script" ]; then
        install -m 0755 "$ROOT/scripts/$script" "$STAGE/ops/$script"
    else
        BUNDLE_OPS_OK=0
        echo "release: WARNING: scripts/$script missing — the bundle cannot be completed without it" >&2
    fi
done

# Third-party attribution that must TRAVEL with the binaries (Apache-2.0 §4 / MIT).
mkdir -p "$STAGE/THIRD-PARTY-LICENSES"
if [ -f "$ROOT/licensing/apache-2.0/LICENSE" ]; then
    install -m 0644 "$ROOT/licensing/apache-2.0/LICENSE" "$STAGE/THIRD-PARTY-LICENSES/sage.LICENSE"
fi
if [ -f "$ROOT/licensing/third-party/hunch-LICENSE.txt" ]; then
    install -m 0644 "$ROOT/licensing/third-party/hunch-LICENSE.txt" \
        "$STAGE/THIRD-PARTY-LICENSES/hunch.LICENSE"
elif [ "$REQUIRE_BUNDLE" = 1 ]; then
    echo "release: ERROR: --require-bundle: licensing/third-party/hunch-LICENSE.txt is missing;" >&2
    echo "         the MIT notice must travel with the zipapp" >&2
    exit 1
fi

# #861: SQLite is public domain (no obligation, recorded for provenance); sqlite-vec is
# MIT OR Apache-2.0 and Jack takes the Apache-2.0 half, whose §4 makes the text travel.
if [ -f "$ROOT/licensing/third-party/sqlite-NOTICE.txt" ]; then
    install -m 0644 "$ROOT/licensing/third-party/sqlite-NOTICE.txt" \
        "$STAGE/THIRD-PARTY-LICENSES/sqlite-NOTICE"
fi
for half in MIT APACHE; do
    if [ -f "$ROOT/licensing/third-party/sqlite-vec-LICENSE-$half.txt" ]; then
        install -m 0644 "$ROOT/licensing/third-party/sqlite-vec-LICENSE-$half.txt" \
            "$STAGE/THIRD-PARTY-LICENSES/sqlite-vec-LICENSE-$half"
    elif [ "$REQUIRE_BUNDLE" = 1 ]; then
        echo "release: ERROR: --require-bundle: licensing/third-party/sqlite-vec-LICENSE-$half.txt" >&2
        echo "         is missing; the sqlite-vec licence must travel with the binary" >&2
        exit 1
    fi
done

# --- bundle the pinned SAGE node (#147) ------------------------------------------------
# Without this the artifact is brainless and install.sh's `$SRCDIR/sage-gui` branch never fires.
GUI_DEST="$STAGE/sage-gui"
if [ "$NO_SAGE" = 1 ]; then
    echo "release: --no-sage: the artifact will NOT contain sage-gui (dev build only)" >&2
elif [ -n "$SAGE_GUI" ]; then
    install -m 0755 "$SAGE_GUI" "$GUI_DEST"
    JACK_SAGE_BIN="$GUI_DEST" bash "$ROOT/scripts/sage-pin-check.sh" ||
        { echo "release: ERROR: --sage-gui does not match sage-version.lock" >&2; exit 1; }
    echo "release: bundled sage-gui from $SAGE_GUI"
elif bash "$ROOT/scripts/sage-vendor.sh" "$GUI_DEST"; then
    echo "release: bundled the pinned sage-gui (built from source at the pinned sha)"
else
    WARN="release: WARNING: no sage-gui bundled — the artifact installs with NO SAGE node. Provide a Go toolchain, or --sage-gui <verified binary>."
    if [ "$REQUIRE_SAGE" = 1 ]; then
        echo "$WARN" >&2
        echo "release: --require-sage-bundle: refusing to ship a node-less artifact" >&2
        exit 1
    fi
    echo "$WARN" >&2
fi

# --- bundle Hunch, the dynmem judge (#269, #271) ---------------------------------------
# Prebuilt zipapp at the artifact root; install.sh places it at <prefix>/lib/jack/hunch.pyz and
# invokes it as `python3 <path>` (no shebang, no exec bit). Its pin is verified HERE against
# bundle.lock, so a zipapp built from the wrong commit never reaches a user.
H_TAG="$(sed -n 's/^HUNCH_TAG=//p' "$ROOT/bundle.lock" | head -1)"
H_SHA="$(sed -n 's/^HUNCH_SHA=//p' "$ROOT/bundle.lock" | head -1)"
if [ "$NO_HUNCH" = 1 ]; then
    echo "release: --no-hunch: the artifact will NOT contain hunch.pyz (dev build only)" >&2
elif [ -n "$HUNCH_PYZ" ]; then
    [ -f "$HUNCH_PYZ" ] || { echo "release: ERROR: --hunch $HUNCH_PYZ does not exist" >&2; exit 1; }
    H_OUT="$(python3 "$HUNCH_PYZ" --version 2>&1 || true)"
    case "$H_OUT" in
        *"$H_TAG"*) ;;
        *) echo "release: ERROR: bundled hunch reports '$H_OUT'; bundle.lock pins $H_TAG" >&2; exit 1 ;;
    esac
    case "$H_OUT" in
        *"$H_SHA"*|*"${H_SHA:0:12}"*) ;;
        *) echo "release: ERROR: bundled hunch does not report pinned commit $H_SHA (got: '$H_OUT')" >&2; exit 1 ;;
    esac
    install -m 0644 "$HUNCH_PYZ" "$STAGE/hunch.pyz"
    echo "release: bundled hunch ($H_OUT)"
else
    H_WARN="release: WARNING: no hunch.pyz bundled — the artifact installs WITHOUT the dynmem judge (#271). Pass --hunch <zipapp>."
    if [ "$REQUIRE_BUNDLE" = 1 ]; then
        echo "$H_WARN" >&2
        echo "release: --require-bundle: refusing to ship a judge-less artifact" >&2
        exit 1
    fi
    echo "$H_WARN" >&2
fi

# --- bundle the Hunch JUDGE'S INTERPRETER (#516) ---------------------------------------
# `hunch.pyz` is a Python zipapp. Requiring the host's python3 made the M8 clean-container install
# impossible (debian:bookworm-slim has none), so the linux-x64 bundle now carries its own pinned
# CPython. The UPSTREAM asset is verified HERE against bundle.lock, so a moved or wrong download
# never ships. With PYTHON_RUNTIME_PRUNE=1 the verified tree is then pruned, re-packed
# deterministically and staged as `python-runtime.tar.gz`; its PSF-2.0 text is staged to
# `THIRD-PARTY-LICENSES/python.LICENSE` from the SAME tree. The shipped bytes are derived, so the
# derived digest is recorded in the ARTIFACT's bundle.lock as PYTHON_RUNTIME_STAGED_SHA256 (below)
# and install.sh verifies against it. The prune set is recorded in
# docs/provenance/ci/516-bundled-python.md — keep the two in sync.
#
# RUN MODE (#709). Everything the prune needs — the import trace that authorises it, the
# post-strip probe, the final witness — used to EXECUTE the staged interpreter. Under the aarch64
# build job the staged one is x86_64, so both died with "Exec format error" (rc=126). The mode is
# now decided from the ELF header alone (scripts/py-run-mode.sh): native, explicit qemu, or `inspect`,
# where the arch-independent work runs under a HOST interpreter and the build says out loud which
# parts it therefore did NOT verify.
sha256_hex() {  # sha256_hex <file> — hex digest to stdout; 1 when no digest tool exists
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        return 1
    fi
}
# Which pin set applies is decided by the BUILD TARGET, never by the builder's architecture
# (#691). The unsuffixed PYTHON_RUNTIME_* keys are the x86_64 pin of record and keep that exact
# meaning; the aarch64 bundle reads the ARM64-suffixed set. Doing this by target — not by
# `uname -m` — is what stops a wrong-arch interpreter from ever being staged: every digest check
# downstream proves bytes-identity only, so nothing else would catch an x86_64 ELF inside an arm64
# bundle until it hit "Exec format error" on the consumer's CPU.
case "$TRIPLE" in
    aarch64-*-linux-*) PY_KIND=ARM64 ;;
    *)                 PY_KIND="" ;;
esac
if [ -n "$PY_KIND" ]; then
    PY_URL="$(sed -n "s/^PYTHON_RUNTIME_${PY_KIND}_URL=//p" "$ROOT/bundle.lock" | head -1)"
    PY_SHA="$(sed -n "s/^PYTHON_RUNTIME_${PY_KIND}_SHA256=//p" "$ROOT/bundle.lock" | head -1)"
    PY_VER="$(sed -n "s/^PYTHON_RUNTIME_${PY_KIND}_VERSION=//p" "$ROOT/bundle.lock" | head -1)"
else
    PY_URL="$(sed -n 's/^PYTHON_RUNTIME_URL=//p' "$ROOT/bundle.lock" | head -1)"
    PY_SHA="$(sed -n 's/^PYTHON_RUNTIME_SHA256=//p' "$ROOT/bundle.lock" | head -1)"
    PY_VER="$(sed -n 's/^PYTHON_RUNTIME_VERSION=//p' "$ROOT/bundle.lock" | head -1)"
fi
PY_LIC_PATH="$(sed -n 's/^PYTHON_RUNTIME_LICENCE_PATH=//p' "$ROOT/bundle.lock" | head -1)"
PY_PRUNE="$(sed -n 's/^PYTHON_RUNTIME_PRUNE=//p' "$ROOT/bundle.lock" | head -1)"
# The digest of the bytes actually staged. Equal to the upstream pin unless the tree was pruned;
# the bundle.lock stamp reads this so a dev build and the shipping build share one code path.
PY_STAGED_SHA=""
if [ "$NO_PYTHON_RUNTIME" = 1 ]; then
    echo "release: --no-python-runtime: the artifact will NOT contain the judge's interpreter (dev build only)" >&2
elif [ -n "$PYTHON_RUNTIME" ]; then
    [ -f "$PYTHON_RUNTIME" ] || { echo "release: ERROR: --python-runtime $PYTHON_RUNTIME does not exist" >&2; exit 1; }
    [ -n "$PY_SHA" ] || { echo "release: ERROR: bundle.lock names no PYTHON_RUNTIME_SHA256" >&2; exit 1; }
    [ -n "$PY_LIC_PATH" ] || PY_LIC_PATH="python/lib/python3.12/LICENSE.txt"
    PY_GOT="$(sha256_hex "$PYTHON_RUNTIME")" ||
        { echo "release: ERROR: neither sha256sum nor shasum is on PATH — cannot verify the python runtime" >&2; exit 1; }
    [ "$PY_GOT" = "$PY_SHA" ] ||
        { echo "release: ERROR: python runtime sha256 mismatch — bundle.lock pins $PY_SHA, got $PY_GOT from $PYTHON_RUNTIME" >&2; exit 1; }
    PY_BYTES="$(wc -c <"$PYTHON_RUNTIME" | tr -d ' ')"
    # The trace needs the zipapp. With no hunch there is nothing to trace, and deleting paths
    # without a trace is exactly what the block below forbids: stage the verified tree UNPRUNED.
    if [ "$PY_PRUNE" = 1 ] && [ ! -f "$STAGE/hunch.pyz" ]; then
        echo "release: WARNING: PYTHON_RUNTIME_PRUNE=1 but no hunch.pyz was staged — no import trace is possible, so the verified runtime is staged UNPRUNED (nothing is deleted unproven)" >&2
        PY_PRUNE=0
    fi
    if [ "$PY_PRUNE" = 1 ]; then
        PY_WORK="$(mktemp -d "${TMPDIR:-/tmp}/jack-pyprune.XXXXXX")"
        trap 'rm -rf "$STAGE" "$PY_WORK"' EXIT
        tar -xzf "$PYTHON_RUNTIME" -C "$PY_WORK" ||
            { echo "release: ERROR: cannot extract $PYTHON_RUNTIME for pruning" >&2; exit 1; }
        [ -x "$PY_WORK/python/bin/python3" ] ||
            { echo "release: ERROR: $PYTHON_RUNTIME has no python/bin/python3 — refusing to prune an unexpected tree" >&2; exit 1; }
        # HOW IT MAY BE RUN (#709) — decided ONCE, here, before anything executes it, and gated on
        # the staged interpreter's OWN ELF header: a wrong arch is fatal in every mode, because the
        # bundle would carry it to the consumer. The mode is native / qemu / inspect; inspect is not
        # a pass, it is a different, stated verification (see the trace and probe below).
        # shellcheck source=./py-run-mode.sh
        # shellcheck disable=SC1091
        . "$ROOT/scripts/py-run-mode.sh"
        pymode_setup "$PY_WORK/python/bin/python3" "$PY_WORK/python" || {
            echo "release: ERROR: cannot decide whether the staged interpreter can run here (#709)" >&2
            exit 1
        }
        PY_BIN="$PY_WORK/python/bin/python3.12"
        PY_LIBVER="$(basename "$PY_BIN" | sed -n 's/^python\([0-9]*\.[0-9]*\)$/\1/p')"
        [ -n "$PY_LIBVER" ] ||
            { echo "release: ERROR: cannot read the runtime's python version from $(basename "$PY_BIN") (#516)" >&2; exit 1; }
        case "$PY_EXEC_MODE" in
            inspect) PY_WHO="the HOST interpreter $PY_HOSTPY (the bundled one was NOT executed)" ;;
            *)       PY_WHO="the bundled interpreter ($PY_EXEC_MODE)" ;;
        esac
        echo "release: interpreter RUN MODE: $PY_EXEC_MODE — $PY_EXEC_DETAIL$PY_EXEC_NOTE"
        [ -f "$PY_WORK/$PY_LIC_PATH" ] ||
            { echo "release: ERROR: the bundled runtime has no $PY_LIC_PATH — refusing to ship without its PSF-2.0 text (#516)" >&2; exit 1; }
        PY_KB_BEFORE="$(du -sk "$PY_WORK/python" | awk '{print $1}')"
        # SHOW THE ARTIFACT'S REAL SHAPE (#516 follow-up): the total alone hid that this asset is
        # the UNSTRIPPED `install_only` build. The 15 largest paths make the next reviewer see what
        # dominates it (measured: a 113.5 MiB `lib/libpython3.12.so.1.0` and a 65 MiB
        # `bin/python3.12`, both carrying debug_info) instead of guessing from one number.
        echo "release: python runtime — $PY_KB_BEFORE KiB unpacked; 15 largest paths (KiB):"
        PY_DU="$(du -ak "$PY_WORK/python" | sort -rn)"
        printf '%s\n' "$PY_DU" |
            awk -v root="$PY_WORK/python" '$2 != root' |
            sed -n '1,15p' |
            while read -r kb path; do
                printf 'release:   %8s KiB  %s\n' "$kb" "${path#"$PY_WORK/python/"}"
            done

        # TRACE-DRIVEN PRUNE (#516 follow-up). The previous hard-coded set under-matched this
        # layout (it removed 5,888 KiB of 226,664 KiB). The set below is deleted ONLY when the
        # Hunch self-test import trace proves nothing under it is loaded: the bundled interpreter
        # runs `hunch.pyz --selftest` in-process (scripts/python-import-trace.py) and dumps every
        # `sys.modules[...].__file__`. `-I` keeps the trace hermetic (no host user site-packages)
        # and `-B` stops bytecode writes into the tree, which the deterministic re-pack forbids.
        #
        # Why the biggest entry is a SHARED lib: this asset statically links libpython into
        # `bin/python3.12` (its DT_NEEDED has no libpython) and ships the same library again as
        # `lib/libpython3.12.so.1.0`. No module in the trace resolves under `lib/`, and the
        # post-prune `--selftest` below is what proves the interpreter never loads it. There is NO
        # `libpython*.a` under `config-*` in this asset (measured: config-* carries only
        # python.o/Makefile/Setup); the `*.a` sweep is kept for a future asset that does.
        #
        # `test` is ABSENT in this asset (kept as a no-op for a future one). The tcl/tk runtime
        # (`libtcl*`, `libtk*`, `tcl9*`, `itcl`, `thread3.0.6`, `_tkinter.so`) is reachable only
        # through the pruned `tkinter` package; `_dbm`/`_crypt` are left so `lib-dynload` stays
        # non-empty (an absent platform lib dir makes the interpreter print a startup warning).
        PY_PRUNE_PATHS=(
            lib/python3.12/test
            lib/python3.12/idlelib
            lib/python3.12/tkinter
            lib/python3.12/turtledemo
            lib/python3.12/ensurepip
            lib/python3.12/lib2to3
            lib/python3.12/site-packages
            include
            share
            lib/libpython3.12.so.1.0
            lib/libpython3.12.so
            lib/libtcl9.0.so
            lib/libtcl9tk9.0.so
            lib/tcl9
            lib/tcl9.0
            lib/tk9.0
            lib/itcl4.3.8
            lib/thread3.0.6
            lib/pkgconfig
        )
        PY_PRUNE_GLOBS=( 'lib/python3.12/lib-dynload/_tkinter*.so' )

        PY_PYC_BEFORE="$(find "$PY_WORK/python" -type f -name '*.pyc' | wc -l | tr -d ' ')"
        PY_TRACE="$PY_WORK/.import-trace.txt"
        PY_TRACE_ERR="$PY_WORK/.import-trace.err"
        PY_TRACE_RC=0
        # The trace is ARCH-INDEPENDENT work: it runs the zipapp in-process and records which of
        # its own modules come from where, so under `inspect` it runs under the host interpreter and
        # is folded onto the BUNDLED layout afterwards. It stays the authority for every prune.
        TRACE_ROOT="$PY_WORK/python"
        export TRACE_ROOT
        pymode_run "$PY_WORK/python/bin/python3" -I -B \
            "$ROOT/scripts/python-import-trace.py" "$STAGE/hunch.pyz" --selftest \
            > "$PY_TRACE" 2> "$PY_TRACE_ERR" || PY_TRACE_RC=$?
        unset TRACE_ROOT
        [ "$PY_TRACE_RC" -eq 0 ] || {
            echo "release: ERROR: hunch --selftest failed under $PY_WHO (rc=$PY_TRACE_RC, mode $PY_EXEC_MODE) — refusing to prune a runtime that cannot run the judge (#516)" >&2
            sed -n '1,40p' "$PY_TRACE_ERR" >&2
            exit 1
        }
        if [ "$PY_EXEC_MODE" = inspect ]; then
            # Fold the host stdlib prefixes to `lib/<ver>/`, or every candidate that lives in the
            # stdlib would look UNIMPORTED and be pruned on evidence that could never match.
            pymode_trace_fold "$PY_TRACE" "$PY_LIBVER" "$PY_HOSTPY"
        fi
        PY_TRACE_N="$(awk '!/^#/ { n++ } END { print n+0 }' "$PY_TRACE")"
        echo "release: python import trace — $PY_TRACE_N module paths from hunch --selftest under $PY_WHO"
        grep -m1 '^SELFTEST ' "$PY_TRACE_ERR" | sed "s|^|release: witness via $PY_WHO: |" || true

        # FAIL BOTH WAYS: a candidate the trace shows loaded is never deleted (below), and the
        # pruned tree must still pass the SAME --selftest after deletion. Either failure aborts
        # the build.
        trace_has() {  # trace_has <rel> — true when a load path is <rel> or under it
            awk -v p="$1" '$0 == p || index($0, p "/") == 1 { found = 1 } END { exit !found }' "$PY_TRACE"
        }
        for rel in "${PY_PRUNE_PATHS[@]}"; do
            if trace_has "$rel"; then
                echo "release: ERROR: prune candidate '$rel' appears in the hunch import trace — refusing to prune a path the judge loads (#516)" >&2
                awk -v p="$rel" '$0 == p || index($0, p "/") == 1' "$PY_TRACE" | sed -n '1,5p' >&2
                exit 1
            fi
        done
        for pat in "${PY_PRUNE_GLOBS[@]}"; do
            for f in "$PY_WORK/python"/$pat; do
                [ -e "$f" ] || continue
                rel="${f#"$PY_WORK/python/"}"
                if trace_has "$rel"; then
                    echo "release: ERROR: prune candidate '$rel' (matched by '$pat') appears in the hunch import trace — refusing (#516)" >&2
                    exit 1
                fi
            done
        done

        py_kb_label() {  # py_kb_label <rel> — "<n> KiB" under the runtime, or ABSENT
            if [ -e "$PY_WORK/python/$1" ]; then
                printf '%s KiB' "$(du -sk "$PY_WORK/python/$1" | awk '{print $1}')"
            else
                printf 'ABSENT'
            fi
        }
        for rel in "${PY_PRUNE_PATHS[@]}"; do
            echo "release: python prune candidate $rel: $(py_kb_label "$rel") before"
        done

        ( cd "$PY_WORK/python" && rm -rf "${PY_PRUNE_PATHS[@]}" ) ||
            { echo "release: ERROR: pruning the python runtime failed" >&2; exit 1; }
        for pat in "${PY_PRUNE_GLOBS[@]}"; do
            rm -f "$PY_WORK/python"/$pat ||
                { echo "release: ERROR: pruning the python runtime failed ($pat)" >&2; exit 1; }
        done
        find "$PY_WORK/python" -type f -name '*.a' -delete ||
            { echo "release: ERROR: removing bundled static libs failed" >&2; exit 1; }
        for rel in "${PY_PRUNE_PATHS[@]}"; do
            echo "release: python prune candidate $rel: $(py_kb_label "$rel") after"
        done

        # STRIP THE INTERPRETER'S DEBUG INFO (#516 follow-up). After the trace-driven prune,
        # `bin/python3.12` is the single largest remaining path (measured 66,584 KiB; `file` says
        # "with debug_info, not stripped"). `--strip-debug` removes only the `.debug_*` sections,
        # so the interpreter and the stdlib it actually uses are untouched.
        #
        # WHY `rust-objcopy`, NOT BINUTILS: this asset is BOLT-optimized, and every GNU binutils
        # rewrite (strip/objcopy 2.40 in the CI build image, 2.46 locally) relocates `.dynstr` out
        # of its PT_LOAD, leaving a zeroed hole; the stripped interpreter then dies with
        # `undefined symbol: , version `. The Rust toolchain shipped by the SAME build image also
        # carries LLVM's objcopy, which preserves the layout. `LD_LIBRARY_PATH` points at that
        # toolchain's lib dir so `rust-objcopy` finds its `libLLVM`.
        [ -f "$PY_BIN" ] ||
            { echo "release: ERROR: the bundled runtime has no bin/python3.12 — refusing to ship an unmeasured interpreter (#516)" >&2; exit 1; }
        PY_RUSTC="$(command -v rustc || true)"
        [ -n "$PY_RUSTC" ] ||
            { echo "release: ERROR: rustc is not on PATH — cannot locate rust-objcopy to strip bin/python3.12 (#516)" >&2; exit 1; }
        PY_SYSROOT="$("$PY_RUSTC" --print sysroot)" ||
            { echo "release: ERROR: 'rustc --print sysroot' failed — cannot locate rust-objcopy (#516)" >&2; exit 1; }
        PY_HOST="$("$PY_RUSTC" -vV | sed -n 's/^host: //p')" ||
            { echo "release: ERROR: 'rustc -vV' failed — cannot locate rust-objcopy (#516)" >&2; exit 1; }
        [ -n "$PY_HOST" ] ||
            { echo "release: ERROR: rustc reported no host triple — cannot locate rust-objcopy (#516)" >&2; exit 1; }
        PY_OBJCOPY="$PY_SYSROOT/lib/rustlib/$PY_HOST/bin/rust-objcopy"
        [ -x "$PY_OBJCOPY" ] ||
            { echo "release: ERROR: $PY_OBJCOPY is missing — the Rust toolchain ships no rust-objcopy, so bin/python3.12 cannot be stripped (#516)" >&2; exit 1; }

        cp -p "$PY_BIN" "$PY_WORK/.python3.12.pre-strip" ||
            { echo "release: ERROR: cannot back up bin/python3.12 before stripping (#516)" >&2; exit 1; }
        PY_BIN_KB_BEFORE="$(du -sk "$PY_BIN" | awk '{print $1}')"
        PY_KB_PRESTRIP="$(du -sk "$PY_WORK/python" | awk '{print $1}')"
        LD_LIBRARY_PATH="$PY_SYSROOT/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            "$PY_OBJCOPY" --strip-debug "$PY_BIN" ||
            { echo "release: ERROR: $PY_OBJCOPY --strip-debug bin/python3.12 failed (#516)" >&2; exit 1; }
        # Rust's objcopy writes 0755; pin it so the deterministic re-pack does not depend on the
        # source asset's group-writable 0775 mode.
        chmod 0755 "$PY_BIN"
        PY_STRIPPED=1

        # RUN-PROBE (#516). A smaller interpreter that cannot start or answer the judge is worse
        # than a large one, so a stripped run must pass BOTH a bare start and the SAME
        # `hunch --selftest` witness the install path uses (`-B`: no bytecode writes into the tree).
        # If the stripped run fails, restore the byte-identical unstripped binary and WARN — a size
        # regression is not a build failure. Only a runtime that cannot run even UNSTRIPPED is a
        # FAILURE, because then nothing shippable remains.
        #
        # #709: in `inspect` mode NOTHING is executed, so an "Exec format error" can never be
        # misread as a strip defect. The strip is then proven by INSPECTION instead
        # (scripts/py-run-mode.sh: same arch, .debug_* gone, unchanged load shape, byte-identical
        # dynamic link tables), which is exactly what a strip defect breaks and exactly what an arch
        # mismatch does not. A failure there is still a full rollback + WARN, never an abort: with
        # the interpreter unrunnable, "also re-run it and see" cannot tell us anything new.
        SELECTED_OUT="$PY_WORK/.selftest.out"
        py_selftest() {  # py_selftest <python> <out> — run the judge's selftest through the mode
            : > "$2"
            pymode_run "$1" -I -B "$STAGE/hunch.pyz" --selftest > "$2" 2>&1
        }
        py_probe() {  # py_probe <python> <out> — 0 iff it STARTS and the judge's selftest passes
            : > "$2"  # never let a failed start leave a stale selftest log behind
            "$1" -I -B -c pass > /dev/null 2>&1 || return 1
            py_selftest "$1" "$2"
        }
        if [ "$PY_EXEC_MODE" = inspect ]; then
            if pymode_strip_check "$PY_WORK/.python3.12.pre-strip" "$PY_BIN"; then
                echo "release: stripped bin/python3.12 debug info with rust-objcopy --strip-debug (verified by INSPECTION — no start was possible on this host)"
            else
                echo "release: WARNING: the STRIPPED interpreter failed INSPECTION (not execution) — restoring the unstripped bin/python3.12 (#516)" >&2
                cp -p "$PY_WORK/.python3.12.pre-strip" "$PY_BIN" ||
                    { echo "release: ERROR: cannot restore the unstripped bin/python3.12 (#516)" >&2; exit 1; }
                PY_STRIPPED=0
                pymode_strip_check "$PY_WORK/.python3.12.pre-strip" "$PY_BIN" &&
                    echo "release: WARNING: shipping the UNSTRIPPED bin/python3.12 — it is the byte-identical pre-strip file (#516)" >&2
            fi
        elif py_probe "$PY_BIN" "$SELECTED_OUT"; then
            echo "release: stripped bin/python3.12 debug info with rust-objcopy --strip-debug (verified by a RUN under $PY_EXEC_MODE)"
        else
            echo "release: WARNING: the STRIPPED interpreter failed its run-probe — restoring the unstripped bin/python3.12 (a size regression is accepted over a broken judge) (#516)" >&2
            sed -n '1,20p' "$SELECTED_OUT" >&2 || true
            cp -p "$PY_WORK/.python3.12.pre-strip" "$PY_BIN" ||
                { echo "release: ERROR: cannot restore the unstripped bin/python3.12 (#516)" >&2; exit 1; }
            PY_STRIPPED=0
            py_probe "$PY_BIN" "$SELECTED_OUT" || {
                echo "release: ERROR: bin/python3.12 does not run even UNSTRIPPED — refusing to ship a broken interpreter (#516)" >&2
                sed -n '1,40p' "$SELECTED_OUT" >&2 || true
                exit 1
            }
            echo "release: WARNING: shipping the UNSTRIPPED bin/python3.12 — the unstripped run-probe (start + hunch --selftest) passes (#516)" >&2
        fi
        rm -f "$PY_WORK/.python3.12.pre-strip"
        PY_BIN_KB_AFTER="$(du -sk "$PY_BIN" | awk '{print $1}')"
        PY_KB_AFTER_STRIP="$(du -sk "$PY_WORK/python" | awk '{print $1}')"
        echo "release: bin/python3.12 $PY_BIN_KB_BEFORE KiB -> $PY_BIN_KB_AFTER KiB (stripped=$PY_STRIPPED)"
        echo "release: python runtime total unpacked before/after strip: $PY_KB_PRESTRIP KiB -> $PY_KB_AFTER_STRIP KiB (stripped=$PY_STRIPPED)"

        # The pruned (and, when executed, stripped) tree must still run the judge. Executed modes
        # already ran this exact selftest in the probe above; `inspect` has not, and must: the prune
        # is what can break the judge, so the witness is regenerated here instead of skipped, and a
        # failure is fatal. Its verdict is the HOST interpreter's, though — a failure could also be a
        # host-python incompatibility, so the message names both.
        if [ "$PY_EXEC_MODE" = inspect ]; then
            py_selftest "$PY_BIN" "$SELECTED_OUT" || {
                echo "release: ERROR: the PRUNED runtime fails hunch --selftest under the host interpreter (rc=$?, mode inspect) — a path the judge loads was pruned, or the host python is incompatible (#516)" >&2
                sed -n '1,40p' "$SELECTED_OUT" >&2 || true
                exit 1
            }
        fi
        # The accepted witness line for the build trace, always labelled with WHO produced it.
        grep -m1 '^SELFTEST ' "$SELECTED_OUT" | sed "s|^|release: witness via $PY_WHO: |" || true
        PY_PYC_AFTER="$(find "$PY_WORK/python" -type f -name '*.pyc' | wc -l | tr -d ' ')"
        [ "$PY_PYC_AFTER" = "$PY_PYC_BEFORE" ] || {
            echo "release: ERROR: the tracing runs wrote bytecode into the runtime ($PY_PYC_BEFORE -> $PY_PYC_AFTER .pyc) — the deterministic re-pack would not be reproducible (#516)" >&2
            exit 1
        }
        # Deterministic re-pack: sorted names, fixed mtime/owner, and `gzip -n` (no name/time),
        # so the same pinned input yields the same digest for a given tar/gzip.
        ( cd "$PY_WORK" && tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner \
              -cf - python | gzip -n ) > "$STAGE/python-runtime.tar.gz" ||
            { echo "release: ERROR: re-packing the pruned python runtime failed" >&2; exit 1; }
        install -m 0644 "$PY_WORK/$PY_LIC_PATH" "$STAGE/THIRD-PARTY-LICENSES/python.LICENSE"
        PY_KB_AFTER="$(du -sk "$PY_WORK/python" | awk '{print $1}')"
        PY_STAGED_SHA="$(sha256_hex "$STAGE/python-runtime.tar.gz")" ||
            { echo "release: ERROR: cannot digest the staged python runtime" >&2; exit 1; }
        PY_STAGED_BYTES="$(wc -c <"$STAGE/python-runtime.tar.gz" | tr -d ' ')"
        echo "release: pruned python runtime $PY_VER ($PY_BYTES B download -> $PY_STAGED_BYTES B staged; $PY_KB_BEFORE KiB -> $PY_KB_AFTER KiB unpacked)"
        echo "release: python runtime upstream sha256=$PY_SHA staged sha256=$PY_STAGED_SHA"
    else
        # Nothing below unpacks or runs this tree, so the arch of the one file that MUST be
        # target-native is read straight out of the tarball and gated here (#709): a wrong-arch
        # runtime would otherwise travel all the way to "Exec format error" on the consumer's CPU.
        PY_MEMBER_TMP="$STAGE/.python3.member"
        if ! tar -xOf "$PYTHON_RUNTIME" python/bin/python3 > "$PY_MEMBER_TMP" 2>/dev/null &&
           ! tar -xOf "$PYTHON_RUNTIME" python/bin/python3.12 > "$PY_MEMBER_TMP" 2>/dev/null; then
            echo "release: ERROR: $PYTHON_RUNTIME carries neither python/bin/python3 nor python/bin/python3.12 — cannot verify its arch (#709)" >&2
            exit 1
        fi
        pymode_check_arch "$PY_MEMBER_TMP" "$(basename "$PYTHON_RUNTIME") python/bin/python3" ||
            { echo "release: ERROR: the python runtime is not built for $TRIPLE (#709)" >&2; exit 1; }
        rm -f "$PY_MEMBER_TMP"
        install -m 0644 "$PYTHON_RUNTIME" "$STAGE/python-runtime.tar.gz"
        PY_STAGED_SHA="$PY_SHA"
        if ! tar -xOf "$PYTHON_RUNTIME" "$PY_LIC_PATH" > "$STAGE/THIRD-PARTY-LICENSES/python.LICENSE" 2>/dev/null; then
            echo "release: ERROR: the bundled runtime has no $PY_LIC_PATH — refusing to ship without its PSF-2.0 text (#516)" >&2
            exit 1
        fi
        chmod 0644 "$STAGE/THIRD-PARTY-LICENSES/python.LICENSE"
        echo "release: bundled python runtime $PY_VER ($PY_BYTES bytes download) sha256=$PY_SHA"
    fi
elif [ "$REQUIRE_BUNDLE" = 1 ] && { [ "$ARTIFACT_SLUG" = linux-x64 ] || [ "$ARTIFACT_SLUG" = linux-arm64 ]; } && [ "$NO_HUNCH" != 1 ]; then
    # #691: linux-arm64 carries hunch.pyz too, so it is held to the same rule as linux-x64. Naming
    # only linux-x64 here would let the arm64 bundle ship a judge with NO interpreter while
    # `--require-bundle` reported success — the failure would surface as a runtime "no interpreter"
    # on the fleet host instead of as a red build.
    echo "release: ERROR: --require-bundle: no python runtime bundled, but the $ARTIFACT_SLUG bundle" >&2
    echo "         carries hunch.pyz and must run it without the host's python3 (#516)." >&2
    echo "         Pass --python-runtime <pinned install_only tarball>." >&2
    exit 1
else
    echo "release: WARNING: no python runtime bundled — hunch.pyz will run under the host python3" >&2
fi

# --- bundle.lock: all-or-nothing -------------------------------------------------------
# See the note at the top of the stage: its presence is install.sh's switch. Emit it only when
# EVERY member is staged, so an incomplete artifact stays a valid legacy one instead of one that
# refuses to install. --require-bundle turns "incomplete" into a FAILURE (the shipping path).
BUNDLE_COMPLETE=0
# On linux-x64 the judge AND its interpreter are one member-set (#516): a bundle.lock emitted
# without python-runtime.tar.gz would make install.sh refuse to install — the half-built shape
# this all-or-nothing rule exists to prevent.
if [ "$BUNDLE_OPS_OK" = 1 ] && [ -f "$STAGE/hunch.pyz" ] && [ -f "$STAGE/sage-gui" ] &&
   { { [ "$ARTIFACT_SLUG" != linux-x64 ] && [ "$ARTIFACT_SLUG" != linux-arm64 ]; } || [ -f "$STAGE/python-runtime.tar.gz" ]; }; then
    BUNDLE_COMPLETE=1
fi
if [ "$BUNDLE_COMPLETE" = 1 ]; then
    if [ -n "$PY_STAGED_SHA" ] && { [ "$PY_STAGED_SHA" != "$PY_SHA" ] || [ -n "$PY_KIND" ]; }; then
        # The shipped python-runtime.tar.gz is a DERIVED (pruned) tree, so its digest differs from
        # the upstream asset pin. Record it in the ARTIFACT's lock — the copy install.sh reads —
        # while leaving the upstream PYTHON_RUNTIME_SHA256 untouched as the pin of record (#516).
        #
        # #691: an ARCH-SUFFIXED build always stamps this key, even when the digest happens to equal
        # the pin (PRUNE off). The lock copied below carries the x86_64 PYTHON_RUNTIME_SHA256, and
        # install.sh falls back to exactly that key — so without this an unpruned arm64 artifact
        # would fail install with a digest mismatch that looks like drift but is really a wrong key.
        {
            cat "$ROOT/bundle.lock"
            printf '\n# Generated by scripts/release.sh (#516): sha256 of the PRUNED python-runtime.tar.gz\n'
            printf '# actually shipped in this artifact. PYTHON_RUNTIME_SHA256 above pins the upstream asset.\n'
            printf 'PYTHON_RUNTIME_STAGED_SHA256=%s\n' "$PY_STAGED_SHA"
        } > "$STAGE/bundle.lock"
        chmod 0644 "$STAGE/bundle.lock"
    else
        install -m 0644 "$ROOT/bundle.lock" "$STAGE/bundle.lock"
    fi
    echo "release: bundle complete — bundle.lock staged (install.sh will require every member)"
elif [ "$REQUIRE_BUNDLE" = 1 ]; then
    echo "release: ERROR: --require-bundle: the bundle is incomplete" >&2
    echo "         (hunch.pyz / sage-gui / ops trio must all be staged, plus python-runtime.tar.gz" >&2
    echo "          on linux-x64 — the judge's interpreter, #516)" >&2
    exit 1
else
    echo "release: bundle INCOMPLETE — no bundle.lock in the artifact; it stays a legacy" >&2
    echo "         jack+sage artifact and install.sh will not require the bundle" >&2
fi

mkdir -p "$OUT"
tar -czf "$OUT/$NAME" -C "$STAGE" .

# sha256sum is GNU coreutils; macOS ships `shasum` and no `sha256sum` (#357). Both emit the SAME
# "<hex>  <name>" line, which `sha256sum -c` and `shasum -a 256 -c` both consume, so the digest
# file stays portable whichever builder produced it. No digest tool at all is a FAILURE, not a
# skipped step: a published artifact without one is exactly what install.sh's network path needs.
sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1"
    else
        echo "release: ERROR: neither sha256sum nor shasum present — cannot checksum $1" >&2
        return 1
    fi
}
if [ "$DO_SHA" = 1 ]; then
    ( cd "$OUT" && sha256_of "$NAME" > "$NAME.sha256" )
fi

echo "release: artifact  $OUT/$NAME"
echo "release: checksum  $(cat "$OUT/$NAME.sha256" 2>/dev/null || echo '(skipped)')"
