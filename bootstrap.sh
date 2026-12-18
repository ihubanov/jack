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

# The RELEASE minisign public key — the same key crates/jack-cli/src/update.rs compiles in
# (`PUBLIC_KEY`), so an artifact the updater would accept is the only artifact this installer
# will unpack (#387). A build carrying a different key rejects every genuine release, so this
# must never be a stand-in. It is a LITERAL on purpose and no environment variable may move it:
# an override reachable from the environment would be a bypass of exactly this check, and an
# installer runs before any binary exists to enforce the updater's own key rule.
RELEASE_PUBKEY="RWSjL3wc4ePgfd1nrVEfHpHHBRoNhp/idqhvGahBiTO1WIIkHKHV6lK6"

PREFIX="${PREFIX:-${HOME:-/root}/.local}"
VERSION="${JACK_VERSION:-}"
BASE_URL="${JACK_BASE_URL:-$DEFAULT_BASE_URL}"
FROM=""
TMP=""
# NETWORK=1 on the two download arms (`--from <url>` and `--version`): only there is a missing
# digest or signature a hard refusal (#387). A local `--from <tarball>` keeps today's behaviour.
NETWORK=0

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

# require_release_digest <artifact> <label> — on the NETWORK path a missing `.sha256` is a hard
# refusal (#387). The pre-#387 code printed a notice and unpacked anyway.
require_release_digest() {
    if [ ! -f "$1.sha256" ]; then
        die "no .sha256 published for $2 — refusing to install without a digest (#387)"
    fi
}

# verify_release_signature <artifact> — prove WHO BUILT the artifact (#387): check the published
# `.minisig` against the key compiled into crates/jack-cli/src/update.rs.
#
# Tier 1 `minisign` on PATH (`-H`: the release signs pre-hashed `ED`, the shape the updater's
# `allow_legacy = false` insists on). Tier 2 `python3` on PATH running a stdlib-only verifier
# (BLAKE2b-512 pre-hash + RFC 8032 Ed25519), the same ladder install.sh uses. Neither -> refuse.
verify_release_signature() {
    _vs_tar=$1
    _vs_sig="$_vs_tar.minisig"
    if [ ! -f "$_vs_sig" ]; then
        die "no .minisig published for $_vs_tar — refusing to unpack an unverifiable artifact (#387)"
    fi
    if command -v minisign >/dev/null 2>&1; then
        if minisign -V -H -P "$RELEASE_PUBKEY" -m "$_vs_tar" -x "$_vs_sig" >/dev/null 2>&1; then
            say "bootstrap: minisig OK"
            return 0
        fi
        die "minisig verification FAILED for $_vs_tar — the artifact is not signed by the release key (#387)"
    fi
    if command -v python3 >/dev/null 2>&1; then
        _vs_py="$_vs_tar.minisigverify.py"
        cat >"$_vs_py" <<'PYEOF'
import base64, hashlib, sys

P = 2 ** 255 - 19
L = 2 ** 252 + 27742317777372353535851937790883648493
D = (-121665 * pow(121666, P - 2, P)) % P
I = pow(2, (P - 1) // 4, P)
BY = (4 * pow(5, P - 2, P)) % P


def _xrecover(y):
    xx = (y * y - 1) * pow(D * y * y + 1, P - 2, P) % P
    x = pow(xx, (P + 3) // 8, P)
    if (x * x - xx) % P != 0:
        x = (x * I) % P
    if x % 2 != 0:
        x = P - x
    return x


BX = _xrecover(BY) % P
B = (BX, BY % P)


def _add(p1, p2):
    x1, y1 = p1
    x2, y2 = p2
    den = (D * x1 * x2 * y1 * y2) % P
    return ((x1 * y2 + x2 * y1) * pow(1 + den, P - 2, P) % P,
            (y1 * y2 + x1 * x2) * pow(1 - den, P - 2, P) % P)


def _mul(pt, e):
    q = (0, 1)
    while e:
        if e & 1:
            q = _add(q, pt)
        pt = _add(pt, pt)
        e >>= 1
    return q


def _decode(s):
    y = int.from_bytes(s, "little") & ((1 << 255) - 1)
    x = _xrecover(y)
    if (x & 1) != ((s[31] >> 7) & 1):
        x = P - x
    if (-x * x + y * y - 1 - D * x * x * y * y) % P != 0:
        raise ValueError("point not on the curve")
    return (x, y)


def _verify(pub, msg, sig):
    a = _decode(pub)
    r = _decode(sig[:32])
    s = int.from_bytes(sig[32:], "little")
    if s >= L:
        raise ValueError("scalar out of range")
    h = int.from_bytes(hashlib.sha512(sig[:32] + pub + msg).digest(), "little") % L
    if _mul(B, s) != _add(r, _mul(a, h)):
        raise ValueError("signature does not match")


def main():
    pub_b64, art, sig_path = sys.argv[1], sys.argv[2], sys.argv[3]
    pb = base64.b64decode(pub_b64)
    if len(pb) != 42:
        raise ValueError("the embedded release key is malformed")
    with open(sig_path, "r") as fh:
        lines = [ln.strip() for ln in fh.read().splitlines() if ln.strip()]
    if len(lines) < 2 or lines[0].startswith("untrusted comment:") is False:
        raise ValueError("the .minisig is malformed")
    sb = base64.b64decode(lines[1])
    if len(sb) != 74:
        raise ValueError("the .minisig is malformed")
    if sb[:2] == b"Ed":
        raise ValueError("legacy (non-prehashed) minisign signature refused")
    if sb[:2] != b"ED":
        raise ValueError("unknown minisign signature algorithm")
    if sb[2:10] != pb[2:10]:
        raise ValueError("the signature's key id is not the release key")
    with open(art, "rb") as fh:
        digest = hashlib.blake2b(fh.read(), digest_size=64).digest()
    _verify(pb[10:], digest, sb[10:])


try:
    main()
except Exception as exc:
    sys.stderr.write("minisig: %s\n" % exc)
    sys.exit(1)
PYEOF
        if python3 "$_vs_py" "$RELEASE_PUBKEY" "$_vs_tar" "$_vs_sig" >/dev/null 2>&1; then
            rm -f "$_vs_py"
            say "bootstrap: minisig OK (python3 verifier)"
            return 0
        fi
        rm -f "$_vs_py"
        die "minisig verification FAILED for $_vs_tar — the artifact is not signed by the release key (#387)"
    fi
    die "cannot verify $_vs_tar.minisig — neither minisign nor python3 is on PATH, and this installer will not unpack an artifact whose signer it cannot check. Install minisign (apt-get install minisign / brew install minisign) or pass --from with a local tarball."
}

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
            NETWORK=1
            NAME="${FROM##*/}"
            ART="$TMP/$NAME"
            say "bootstrap: downloading $FROM"
            fetch "$FROM" "$ART" || die "download failed: $FROM"
            fetch "$FROM.sha256" "$ART.sha256" 2>/dev/null || true
            fetch "$FROM.minisig" "$ART.minisig" 2>/dev/null || true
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
    NETWORK=1
    require_base_url
    NAME="jack-${VERSION}-${HOST_TRIPLE}.tar.gz"
    ART="$TMP/$NAME"
    URL="${BASE_URL%/}/${VERSION}/${NAME}"
    say "bootstrap: downloading $URL"
    fetch "$URL" "$ART" || die "download failed: $URL"
    fetch "$URL.sha256" "$ART.sha256" 2>/dev/null || true
    fetch "$URL.minisig" "$ART.minisig" 2>/dev/null || true
else
    die "nothing to install: pass --version <tag> (with a base URL), --from <path|url>, or --help"
fi

# --- 2. verify + unpack ----------------------------------------------------------------
if [ "$NETWORK" = 1 ]; then
    # #387: on the NETWORK path a missing digest or a missing/unverifiable signature is a hard
    # refusal, and both checks finish before `tar -xzf` so nothing unverified is ever unpacked.
    require_release_digest "$ART" "$ART"
fi
if [ -f "$ART.sha256" ]; then
    ( cd "$TMP" && sha256sum -c "$(basename -- "$ART").sha256" >/dev/null 2>&1 ) \
        || die "checksum verification failed for $ART"
    say "bootstrap: checksum OK"
else
    say "bootstrap: no .sha256 published — skipping checksum"
fi
if [ "$NETWORK" = 1 ]; then
    verify_release_signature "$ART"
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
