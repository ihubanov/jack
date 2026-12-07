#!/bin/sh
# Jack bootstrap installer — the operator-facing ONE command (issue #113, plan §7 M8).
#
# Fetches the PUBLISHED release artifact (`jack-<version>-linux-x64.tar.gz` + its `.sha256`)
# from the GitLab generic package registry, verifies the digest, unpacks it, and runs the
# installer that ships INSIDE the artifact — which installs the sibling static `jack` binary
# entirely offline (no network, no Rust toolchain). This is the same install the #97
# clean-container gate performs; this script only adds the operator-facing fetch step, so the
# registry layout stays the one #100 published (no new layout is assumed).
#
# One command (hosts shown literally; the built-in default is redacted for publication, #106):
#
#   curl -fsSL https://<gitlab-host>/<group>/<project>/-/raw/<tag>/bootstrap.sh | \
#     JACK_BASE_URL=https://<gitlab-host>/api/v4/projects/13/packages/generic/jack \
#     sh -s -- --version <tag>
#
# Usage:
#   bootstrap.sh [--version V] [--base-url URL] [--from PATH|URL] [--prefix DIR] [--help]
#
# Environment:
#   JACK_BASE_URL  generic-package base, e.g.
#                  https://<gitlab-host>/api/v4/projects/13/packages/generic/jack
#   JACK_VERSION   release version/tag (or --version)
#   PREFIX         install prefix (default: ~/.local) -> binary at $PREFIX/bin/jack
#
# The base URL is consulted ONLY when the artifact must be downloaded. `--from PATH` (a local
# tarball, or an unpacked directory) installs with no network and no base URL at all — the
# offline sibling path is preserved unchanged (see install.sh, #99/#106).
#
# This script installs the LINUX x86-64 artifact only: HOST_TRIPLE is fixed to `linux-x64` and
# the digest is checked with GNU `sha256sum -c`. On macOS, unpack a local artifact and run its
# `install.sh` instead — that script is POSIX and falls back to BSD `shasum -a 256 -c`.
#
# Exit 0 on a verified install; non-zero (with a message on stderr) otherwise.

set -eu

PROG=jack
HOST_TRIPLE=linux-x64
DEFAULT_BASE_URL="https://<gitlab-host>/api/v4/projects/13/packages/generic/jack"

PREFIX="${PREFIX:-${HOME:-/root}/.local}"
VERSION="${JACK_VERSION:-}"
BASE_URL="${JACK_BASE_URL:-$DEFAULT_BASE_URL}"
FROM=""
TMP=""

say() { printf '%s\n' "$*" >&2; }
die() { say "bootstrap: $*"; exit 1; }

# #518: the trust next-step, printed ONLY when the artifact's own installer does not print it
# itself. bootstrap always finishes by running that installer (#99/#106 offline sibling path), so
# for a CURRENT artifact this note would otherwise appear twice. Grep that installer for the
# command the note names: present => it says its own line, so stay silent; absent => an artifact
# built before #518, so say it here. A NOTE only, never a command: trust is a deliberate
# per-directory decision (Jack may read, edit and execute files there), so an installer that
# granted it would trust every future directory unreviewed.
trust_note() {
    if grep -q -- '--trust-workspace' "$1" 2>/dev/null; then return 0; fi
    say "bootstrap: NOTE a fresh HOME starts with no trusted workspaces, so the first jack turn"
    say "bootstrap:      refuses until its directory is trusted. To trust one deliberately, run:"
    say "bootstrap:        cd <your-project> && jack --trust-workspace"
    say "bootstrap:      bootstrap does not run that for you - trust is per directory."
}

# Only the download branch consults BASE_URL; keep the redaction check at that site so an
# offline install (`--from PATH`) never trips it (the #106/#99 offline-order regression).
require_base_url() {
    case "$BASE_URL" in
      *"<gitlab-host>"*)
        say "bootstrap: no package base URL — set JACK_BASE_URL or pass --base-url (the built-in"
        say "           default was redacted for publication)."
        exit 2 ;;
    esac
}

usage() {
    cat >&2 <<EOF
Jack bootstrap installer — fetch the published release artifact and install $PROG.

Usage: bootstrap.sh [options]
  --version V      release version/tag to download (or set JACK_VERSION)
  --base-url URL   generic-package base URL (or set JACK_BASE_URL)
  --from PATH|URL  install from a local artifact/tarball, an unpacked directory, or a URL
  --prefix DIR     install prefix (default: \$HOME/.local; binary -> DIR/bin/$PROG)
  -h, --help       show this help

Downloads jack-<version>-linux-x64.tar.gz (+ .sha256) from the generic package registry,
verifies the digest, unpacks it, and runs the installer inside the artifact.
EOF
    exit "${1:-0}"
}

# fetch <url> <dest> — curl or wget.
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        die "neither curl nor wget is available"
    fi
}

cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; }
trap cleanup EXIT INT TERM

while [ $# -gt 0 ]; do
    case "$1" in
        --version)   [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --base-url)  [ $# -ge 2 ] || die "--base-url needs a URL"; BASE_URL=$2; shift 2 ;;
        --base-url=*) BASE_URL=${1#*=}; shift ;;
        --from)      [ $# -ge 2 ] || die "--from needs a path or URL"; FROM=$2; shift 2 ;;
        --from=*)    FROM=${1#*=}; shift ;;
        --prefix)    [ $# -ge 2 ] || die "--prefix needs a directory"; PREFIX=$2; shift 2 ;;
        --prefix=*)  PREFIX=${1#*=}; shift ;;
        -h|--help)   usage 0 ;;
        *)           die "unknown argument '$1' (try --help)" ;;
    esac
done

TMP=$(mktemp -d)
ART=""

# --- 1. obtain the artifact ------------------------------------------------------------
if [ -n "$FROM" ]; then
    if [ -d "$FROM" ]; then
        # An already-unpacked artifact tree: hand straight to its installer (offline).
        INSTALLER=""
        for cand in "$FROM/install.sh" "$FROM/install"; do
            [ -f "$cand" ] && INSTALLER=$cand && break
        done
        [ -n "$INSTALLER" ] || die "no installer found in directory: $FROM"
        say "bootstrap: installing from unpacked artifact $FROM"
        sh "$INSTALLER" --prefix "$PREFIX"
        trust_note "$INSTALLER"
        exit 0
    fi
    case "$FROM" in
        *://*)
            NAME="${FROM##*/}"
            ART="$TMP/$NAME"
            say "bootstrap: downloading $FROM"
            fetch "$FROM" "$ART" || die "download failed: $FROM"
            fetch "$FROM.sha256" "$ART.sha256" 2>/dev/null || true
            ;;
        *)
            [ -f "$FROM" ] || die "artifact not found: $FROM"
            NAME="${FROM##*/}"
            ART="$TMP/$NAME"
            cp "$FROM" "$ART"
            if [ -f "$FROM.sha256" ]; then cp "$FROM.sha256" "$ART.sha256"; fi
            ;;
    esac
elif [ -n "$VERSION" ]; then
    require_base_url
    NAME="jack-${VERSION}-${HOST_TRIPLE}.tar.gz"
    ART="$TMP/$NAME"
    URL="${BASE_URL%/}/${VERSION}/${NAME}"
    say "bootstrap: downloading $URL"
    fetch "$URL" "$ART" || die "download failed: $URL"
    fetch "$URL.sha256" "$ART.sha256" 2>/dev/null || true
else
    die "nothing to install: pass --version <tag> (with a base URL), --from <path|url>, or --help"
fi

# --- 2. verify + unpack ----------------------------------------------------------------
if [ -f "$ART.sha256" ]; then
    ( cd "$TMP" && sha256sum -c "$(basename -- "$ART").sha256" >/dev/null 2>&1 ) \
        || die "checksum verification failed for $ART"
    say "bootstrap: checksum OK"
else
    say "bootstrap: no .sha256 published — skipping checksum"
fi

mkdir -p "$TMP/unpacked"
tar -xzf "$ART" -C "$TMP/unpacked" || die "failed to unpack $ART"

# --- 3. install via the artifact's own installer (offline sibling path) -----------------
INSTALLER=""
for cand in "$TMP/unpacked/install.sh" "$TMP/unpacked/install"; do
    [ -f "$cand" ] && INSTALLER=$cand && break
done
[ -n "$INSTALLER" ] || die "artifact $ART contains no installer (expected install.sh)"
say "bootstrap: running the artifact's installer"
sh "$INSTALLER" --prefix "$PREFIX"
trust_note "$INSTALLER"
