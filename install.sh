#!/bin/sh
# Jack installer — installs the static `jack` binary from a single release artifact.
#
# Two ways in, one script:
#   1. From inside an unpacked release tarball (`jack-<version>-linux-x64.tar.gz`):
#      the binary sits next to this script, so it is installed directly — fully offline,
#      no network, no toolchain. This is the path the M8 clean-container gate (#97) uses.
#   2. From the network (`curl -fsSL .../install.sh | sh`): pass `--version`/`$JACK_VERSION`
#      and the script fetches `jack-<version>-linux-x64.tar.gz` from the GitLab generic
#      package registry, verifies its `.sha256` if published, unpacks, and installs.
#
# The artifact is a statically-linked Linux x86-64 binary (no libc, no interpreter, no
# Rust toolchain on the host). Installing is a copy; running needs nothing else.
#
# Usage:
#   install.sh [--prefix DIR] [--version V] [--from PATH|URL] [--base-url URL] [--help]
#
# Environment:
#   PREFIX        install prefix (default: ~/.local)         -> binary at $PREFIX/bin/jack
#   JACK_VERSION  release version/tag, e.g. v0.1.0           (needed for the network path)
#   JACK_BASE_URL generic-package base URL                   (override for mirrors)
#
# Exit 0 on a verified install; non-zero (with a message on stderr) otherwise.

set -eu

PROG=jack
HOST_TRIPLE=linux-x64
DEFAULT_BASE_URL="https://<gitlab-host>/api/v4/projects/13/packages/generic/jack"

PREFIX="${PREFIX:-${HOME:-/root}/.local}"
VERSION="${JACK_VERSION:-}"
FROM=""
BASE_URL="${JACK_BASE_URL:-$DEFAULT_BASE_URL}"
TMP=""
BINARY=""

say() { printf '%s\n' "$*" >&2; }
die() { say "$PROG install: $*"; exit 1; }

# require_base_url — called only on the network path, where BASE_URL is actually consulted.
# The built-in default was redacted for publication (#106), so an offline install (sibling
# binary or --from PATH) must never reach this check; validating it at parse time broke the
# #97 clean-container path, which needs no network at all.
require_base_url() {
    case "$BASE_URL" in
      *"<gitlab-host>"*)
        printf 'install.sh: no package base URL — set JACK_BASE_URL or pass --base-url (the built-in\n' >&2
        printf '            default was redacted for publication).\n' >&2
        exit 2 ;;
    esac
}

usage() {
    cat >&2 <<EOF
Jack installer — install the static $PROG binary from one release artifact.

Usage: install.sh [options]
  --prefix DIR     install prefix (default: $HOME/.local; binary -> DIR/bin/$PROG)
  --version V      release version/tag to download (or set JACK_VERSION)
  --from PATH|URL  install from a local artifact/tarball or a URL
  --base-url URL   generic-package base URL (or set JACK_BASE_URL)
  -h, --help       show this help

Inside an unpacked release tarball the sibling $PROG binary is used with no network.
EOF
    exit "${1:-0}"
}

# unpack <tarball>: verify a sibling .sha256 if present, extract, and set BINARY.
unpack() {
    TAR=$1
    [ -f "$TAR" ] || die "artifact not found: $TAR"
    if [ -f "$TAR.sha256" ]; then
        ( cd "$(dirname -- "$TAR")" && sha256sum -c "$(basename -- "$TAR").sha256" >/dev/null 2>&1 ) \
            || die "checksum verification failed for $TAR"
        say "$PROG install: checksum OK"
    else
        say "$PROG install: no .sha256 alongside artifact — skipping checksum"
    fi
    mkdir -p "$TMP/unpacked"
    tar -xzf "$TAR" -C "$TMP/unpacked" || die "failed to unpack $TAR"
    if [ -f "$TMP/unpacked/$PROG" ]; then
        BINARY="$TMP/unpacked/$PROG"
    elif [ -f "$TMP/unpacked/bin/$PROG" ]; then
        BINARY="$TMP/unpacked/bin/$PROG"
    else
        die "artifact $TAR does not contain a $PROG binary"
    fi
}

# fetch <url> <dest> — curl or wget, non-fatal (used for the optional .sha256).
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        return 1
    fi
}

# Always succeed: a false `[ -n "$TMP" ]` here would become the script's exit status.
cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; }
trap cleanup EXIT INT TERM

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)    [ $# -ge 2 ] || die "--prefix needs a directory"; PREFIX=$2; shift 2 ;;
        --prefix=*)  PREFIX=${1#*=}; shift ;;
        --version)   [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
        --version=*) VERSION=${1#*=}; shift ;;
        --from)      [ $# -ge 2 ] || die "--from needs a path or URL"; FROM=$2; shift 2 ;;
        --from=*)    FROM=${1#*=}; shift ;;
        --base-url)  [ $# -ge 2 ] || die "--base-url needs a URL"; BASE_URL=$2; shift 2 ;;
        --base-url=*) BASE_URL=${1#*=}; shift ;;
        -h|--help)   usage 0 ;;
        *)           die "unknown argument '$1' (try --help)" ;;
    esac
done

# Locate this script's directory (empty when piped to a shell: $0 may be "sh"/absent).
SRCDIR=""
if [ -n "${0:-}" ] && [ -e "$0" ]; then
    SRCDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
fi

# --- 1. locate the binary: sibling (offline) or download (network) ---------------------
if [ -n "$FROM" ]; then
    case "$FROM" in
        *://*)
            TMP=$(mktemp -d)
            say "$PROG install: downloading $FROM"
            fetch "$FROM" "$TMP/artifact.tar.gz" || die "download failed: $FROM"
            fetch "$FROM.sha256" "$TMP/artifact.tar.gz.sha256" 2>/dev/null || true
            unpack "$TMP/artifact.tar.gz"
            ;;
        *)
            if [ -x "$FROM" ] && [ ! -d "$FROM" ]; then
                BINARY=$FROM
            else
                TMP=$(mktemp -d)
                if [ -f "$FROM.sha256" ]; then
                    unpack "$FROM"
                else
                    # A bare tarball with no sibling checksum: stage it so unpack can run.
                    cp "$FROM" "$TMP/artifact.tar.gz"
                    unpack "$TMP/artifact.tar.gz"
                fi
            fi
            ;;
    esac
elif [ -n "$SRCDIR" ] && [ -x "$SRCDIR/$PROG" ] && [ ! -d "$SRCDIR/$PROG" ]; then
    BINARY="$SRCDIR/$PROG"
elif [ -n "$VERSION" ]; then
    require_base_url
    TMP=$(mktemp -d)
    ART="jack-${VERSION}-${HOST_TRIPLE}.tar.gz"
    URL="${BASE_URL%/}/${VERSION}/${ART}"
    say "$PROG install: downloading $URL"
    fetch "$URL" "$TMP/$ART" || die "download failed: $URL"
    fetch "$URL.sha256" "$TMP/$ART.sha256" 2>/dev/null || true
    unpack "$TMP/$ART"
else
    die "no binary found next to this script and no --version given; try --help (or run this from inside an unpacked release tarball)"
fi

[ -n "$BINARY" ] && [ -f "$BINARY" ] || die "could not locate the $PROG binary"

# --- 2. install -----------------------------------------------------------------------
DESTDIR="$PREFIX/bin"
mkdir -p "$DESTDIR" || die "cannot create $DESTDIR"
install -m 0755 "$BINARY" "$DESTDIR/$PROG" || die "failed to install to $DESTDIR/$PROG"

# --- 2b. Jack's own SAGE node (optional bundle, #147) ---------------------------------
# Jack starts its OWN SAGE node for its brain (#147). If a `sage-gui` was shipped alongside the
# artifact, install it too (found via PATH or JACK_SAGE_BIN). Absent, Jack stays LOUD-broken
# (never a silent empty store) until a node binary is supplied.
SAGE_SRC=""
if [ -n "${JACK_SAGE_BIN:-}" ] && [ -x "$JACK_SAGE_BIN" ]; then
    SAGE_SRC="$JACK_SAGE_BIN"
elif [ -n "$SRCDIR" ] && [ -x "$SRCDIR/sage-gui" ]; then
    SAGE_SRC="$SRCDIR/sage-gui"
elif [ -n "${TMP:-}" ] && [ -x "$TMP/unpacked/sage-gui" ]; then
    SAGE_SRC="$TMP/unpacked/sage-gui"
fi
if [ -n "$SAGE_SRC" ]; then
    install -m 0755 "$SAGE_SRC" "$DESTDIR/sage-gui" || die "failed to install sage-gui to $DESTDIR/sage-gui"
    # The bundle must match the pin (#147). A drifting bundle is REFUSED, not installed
    # silently: this is the "what goes red when the bundled version drifts" point.
    # `sage-pin-check.sh` lives next to this script (repo layout); in a bare release
    # tarball without ops/, the check is skipped with a note rather than faked.
    PIN_CHECK=""
    [ -n "$SRCDIR" ] && [ -f "$SRCDIR/ops/sage-pin-check.sh" ] && PIN_CHECK="$SRCDIR/ops/sage-pin-check.sh"
    if [ -n "$PIN_CHECK" ]; then
        JACK_SAGE_BIN="$DESTDIR/sage-gui" bash "$PIN_CHECK" ||
            die "bundled sage-gui does not match sage-version.lock (see ops/sage-pin-check.sh) — refusing to install a drifting bundle"
    else
        say "$PROG install: installed sage-gui but could not verify it against the pin (ops/sage-pin-check.sh not present) — verify manually."
    fi
    say "$PROG install: installed the bundled SAGE node (sage-gui) to $DESTDIR/sage-gui"
else
    say "$PROG install: no SAGE node bundled — Jack starts its own node only if sage-gui is on PATH or JACK_SAGE_BIN is set; otherwise SAGE recall reports a loud error (never an empty store)."
fi

# --- 3. verify it runs (no toolchain needed) ------------------------------------------
VER=$("$DESTDIR/$PROG" --version 2>/dev/null) || die "installed binary failed to run: $DESTDIR/$PROG"
say "$PROG install: installed $VER to $DESTDIR/$PROG"
case ":$PATH:" in
    *":$DESTDIR:"*) ;;
    *) say "$PROG install: add $DESTDIR to your PATH, e.g. export PATH=\"$DESTDIR:\$PATH\"" ;;
esac
