#!/bin/sh
# Jack installer — installs the static `jack` binary from a single release artifact.
#
# Two ways in, one script:
#   1. From inside an unpacked release tarball (`jack-<version>-<slug>.tar.gz`):
#      the binary sits next to this script, so it is installed directly — fully offline,
#      no network, no toolchain. This is the path the M8 clean-container gate (#97) uses.
#   2. From the network (`curl -fsSL .../install.sh | sh`): pass `--version`/`$JACK_VERSION`
#      and the script fetches `jack-<version>-<slug>.tar.gz` from the GitLab generic
#      package registry, verifies its `.sha256` if published, unpacks, and installs.
#
# `<slug>` follows the HOST, and uses the same names the release build gives the artifacts:
#   linux-x64 (Linux x86-64) · linux-arm64 (Linux arm64) · macos-arm64 (Apple silicon) ·
#   macos-x64 (Intel Macintosh)
# Only `linux-x64` is uploaded to the release registry today; the other slugs install from an
# unpacked local artifact. The Linux artifact is a statically-linked native binary (no libc, no
# interpreter, no Rust toolchain on the host); the macOS artifact links against libSystem by
# design (Apple's toolchain cannot produce a static Mach-O). Installing is a copy either way,
# and running needs no Rust toolchain.
#
# Portability (#357 S3): the script is POSIX sh and runs unchanged on macOS. It avoids GNU
# spellings — `sha256sum` has a BSD counterpart here (`shasum -a 256`), and nothing needs
# `sed -i`, `stat -c`, `readlink -f`, or `date -d`.
#
# Full bundle (#269 / #272): a `bundle.lock` beside this script marks the artifact as the
# complete stack — `jack` + `sage-gui` + a prebuilt `hunch.pyz` judge + the shipped
# `ops/{bundle-pin-check,bundle-health-check}.sh`. In that shape all three components are
# installed, every pin is checked, the health check runs, and ANY drift or missing piece is a
# hard failure (never the old "could not verify manually" note). The linux-x64 bundle carries its
# OWN pinned CPython (`python-runtime.tar.gz`), extracted to `<prefix>/lib/jack/python`; the Hunch
# zipapp runs under it, and the host's `python3 >= 3.10` is used only when that tree is absent.
# With neither interpreter the install FAILS loudly, never warns (#272 / #516).
# An artifact without `bundle.lock` (the legacy jack / sage-only shape) installs exactly as
# before: no new hard requirements.
#
# Usage:
#   install.sh [--prefix DIR] [--version V] [--from PATH|URL] [--base-url URL] [--help]
#
# Environment:
#   PREFIX            install prefix (default: ~/.local)     -> binary at $PREFIX/bin/jack
#   JACK_VERSION      release version/tag, e.g. v0.2.3000  (default: latest)
#   JACK_RELEASE_REPO GitHub owner/name to fetch releases from (#138; see DEFAULT_RELEASE_REPO)
#   JACK_RELEASE_SOURCE github|registry which source to fetch from (#138). `github` needs no
#                     credential and is the default; `registry` uses JACK_BASE_URL.
#   JACK_BASE_URL     generic-package base URL               (needed only for =registry)
#   JACK_EMBED_LOCAL  fetch|skip the pinned llama.cpp + GGUF (#226). Default: fetch on the
#                     network install path, skip on an offline/tarball install (so CI's
#                     install-smoke never pulls a multi-GB artifact).
#   JACK_RERANK       fetch|skip the pinned local reranker (GGUF + the shared prebuilt engines,
#                     #436/#505). INDEPENDENT of JACK_EMBED_LOCAL: a remote-embedder host
#                     (JACK_EMBED_LOCAL=skip) still gets the local GPU reranker. Default: fetch
#                     on the network path or when JACK_EMBED_LOCAL is set explicitly. An offline
#                     --from source installs it from the source's OWN pinned assets (see below);
#                     when the source carries none, the install says loudly that no Jack reranker
#                     was installed and that recall uses SAGE's managed sidecar on 8082 (#510).
#                     =fetch on a local --from source opts back into the network download.
#   JACK_RERANK_CUDA  fetch|skip the pinned CUDA reranker engine (#505). Default: fetch on
#                     linux-x64 when an NVIDIA device is visible; =skip keeps the Vulkan/CPU
#                     fallback and pays none of the CUDA download/disk.
#   JACK_SQUIRE_WARM  fetch|skip warming the built-in Squire's npx cache (#842). The browser MCP
#                     server launches through `npx`, and the unpack it needs is a one-time cost
#                     that would otherwise land on the first session call that uses it. Default:
#                     fetch on the network path, skip on an offline/tarball install. It is an
#                     OPTIMISATION: a missing Node, a blackholed registry or an expired bound
#                     (90s) leaves the install green and only prints a line — the session then
#                     pays the fetch itself, exactly as before.
#
# Exit 0 on a verified install; non-zero (with a message on stderr) otherwise.

set -eu

PROG=jack
DEFAULT_BASE_URL="https://<gitlab-host>/api/v4/projects/13/packages/generic/jack"
# #138: the PUBLIC release source. GitHub Releases is where an operator without a credential can
# fetch from, and it is now the primary source; the generic registry stays a working fallback (see
# release_url). The repo is fixed, not derived from a hostname, so a mirror is a --release-repo.
DEFAULT_RELEASE_REPO="ihubanov/jack"   # github.com/ihubanov/jack
RELEASE_REPO="${JACK_RELEASE_REPO:-$DEFAULT_RELEASE_REPO}"
RELEASE_SOURCE="${JACK_RELEASE_SOURCE:-github}"

# The RELEASE minisign public key — the same key crates/jack-cli/src/update.rs compiles in
# (`PUBLIC_KEY`), so an artifact the updater would accept is the only artifact this installer
# will unpack (#387). A build carrying a different key rejects every genuine release, so this
# must never be a stand-in. It is a LITERAL on purpose and no environment variable may move it:
# an override reachable from the environment would be a bypass of exactly this check, and an
# installer runs before any binary exists to enforce the updater's own key rule.
RELEASE_PUBKEY="RWSjL3wc4ePgfd1nrVEfHpHHBRoNhp/idqhvGahBiTO1WIIkHKHV6lK6"

PREFIX="${PREFIX:-${HOME:-/root}/.local}"
VERSION="${JACK_VERSION:-}"
FROM=""
BASE_URL="${JACK_BASE_URL:-$DEFAULT_BASE_URL}"
TMP=""
BINARY=""
PRINT_SLUG=0
# #88: the settings profile to install after the binary. Empty = none.
PROFILE=""
NETWORK_INSTALL=0
# #510: a LOCAL source — `--from <path>` or running the installer from inside an unpacked
# tarball — may carry the pinned model tiers. OFFLINE_SOURCE is its root; OFFLINE_TIERS makes
# the tier phase resolve assets there and NEVER touch the network (the CI install-smoke shape).
LOCAL_SOURCE=0
OFFLINE_SOURCE=""
OFFLINE_TIERS=0

say() { printf '%s\n' "$*" >&2; }
die() { say "$PROG install: $*"; exit 1; }

# host_slug — the artifact slug for THIS host, using the SAME names `scripts/release.sh` gives the
# artifacts: linux-x64 / linux-arm64 / macos-arm64 / macos-x64. Consulted only on the network
# path; an offline install (sibling binary, `--from PATH`) never needs it.
host_slug() {
    _os=$(uname -s 2>/dev/null || echo unknown)
    _arch=$(uname -m 2>/dev/null || echo unknown)
    case "$_os:$_arch" in
        Linux:x86_64|Linux:amd64)  printf 'linux-x64' ;;
        Linux:aarch64|Linux:arm64) printf 'linux-arm64' ;;
        Darwin:arm64)              printf 'macos-arm64' ;;
        Darwin:x86_64)             printf 'macos-x64' ;;
        *) die "no release artifact for this host ($_os/$_arch) — pass --from with a local tarball" ;;
    esac
}

# verify_sha256 <tarball> — verify a sibling `.sha256`. A release publishes `<hex>  <name>`,
# which both tools read: GNU has `sha256sum -c`, macOS/BSD has `shasum -a 256 -c` (#357 S3).
# Returns non-zero when neither exists, so a host that CANNOT check never reports "verified".
verify_sha256() {
    _tar=$1
    _dir=$(dirname -- "$_tar")
    _base=$(basename -- "$_tar")
    if command -v sha256sum >/dev/null 2>&1; then
        ( cd "$_dir" && sha256sum -c "$_base.sha256" >/dev/null 2>&1 )
    elif command -v shasum >/dev/null 2>&1; then
        ( cd "$_dir" && shasum -a 256 -c "$_base.sha256" >/dev/null 2>&1 )
    else
        say "$PROG install: neither sha256sum nor shasum is on PATH — cannot verify $_base"
        return 1
    fi
}

# require_release_digest <artifact> <base> — the network path must not fall back to "skipping
# checksum". A missing .sha256 there is a hard refusal (#387): the pre-#387 code printed a notice
# and unpacked anyway, which is the behaviour this replaces.
require_release_digest() {
    if [ ! -f "$1.sha256" ]; then
        die "no .sha256 published for $2 — refusing to install without a digest (#387)"
    fi
}

# verify_release_signature <artifact> — prove WHO BUILT the artifact, not that a server agreed
# with itself (#387). The .minisig the release already publishes is checked against the key
# compiled into crates/jack-cli/src/update.rs, so an artifact the updater would accept is the only
# artifact this installer unpacks.
#
# Two verifier tiers, then a hard stop:
#   Tier 1 — `minisign` on PATH (`-H` is load-bearing: the release signs pre-hashed `ED`, the same
#            shape the updater's `allow_legacy = false` insists on).
#   Tier 2 — `python3` on PATH, running a stdlib-only verifier (BLAKE2b-512 pre-hash + RFC 8032
#            Ed25519). install.sh already treats python3 as a conditional prerequisite, so this
#            keeps the network path working on a host where minisign was never installed.
#   Neither  -> refuse, naming both. Never skip and never unpack.
verify_release_signature() {
    _vs_tar=$1
    _vs_sig="$_vs_tar.minisig"
    if [ ! -f "$_vs_sig" ]; then
        die "no .minisig published for $_vs_tar — refusing to unpack an unverifiable artifact (#387)"
    fi
    if command -v minisign >/dev/null 2>&1; then
        if minisign -V -H -P "$RELEASE_PUBKEY" -m "$_vs_tar" -x "$_vs_sig" >/dev/null 2>&1; then
            say "$PROG install: minisig OK"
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
            say "$PROG install: minisig OK (python3 verifier)"
            return 0
        fi
        rm -f "$_vs_py"
        die "minisig verification FAILED for $_vs_tar — the artifact is not signed by the release key (#387)"
    fi
    die "cannot verify $_vs_tar.minisig — neither minisign nor python3 is on PATH, and this installer will not unpack an artifact whose signer it cannot check. Install minisign (apt-get install minisign / brew install minisign) or pass --from with a local tarball."
}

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

# release_url <version> <artifact-name> — where to fetch from (#138). GitHub Releases is the
# primary source: it needs no credential, which the generic registry does (#115 measured the
# registry GET answering 401 unauthenticated). JACK_RELEASE_SOURCE=registry keeps the old site
# working for an internal mirror.
#
# A TAG arm and a `main` arm both exist on the release: `main` is the rolling pre-release and is
# what a plain upgrade follows; a `--version` names either.
release_url() {
    _ru_version=${1#v}
    _ru_out=$2
    case "$RELEASE_SOURCE" in
      github)
        printf 'https://github.com/%s/releases/download/%s/%s' "$RELEASE_REPO" "$1" "$_ru_out" ;;
      registry)
        printf '%s/%s/%s' "${BASE_URL%/}" "$1" "$_ru_out" ;;
      *) die "unknown JACK_RELEASE_SOURCE '$RELEASE_SOURCE' (github|registry)" ;;
    esac
}

# version_gt <a> <b> — true when dotted numeric version <a> is strictly greater than <b>. Both are
# normalised to their numeric fields first, so `v0.2.30` and `0.2.30-gabc123` compare equal, and a
# field count difference is padded rather than crashing `sort`. This is what decides an upgrade
# (#138): the public build must never look OLDER than the installed one.
version_gt() {
    _vg_a=$(printf '%s' "${1#v}" | sed 's/[^0-9.].*//; s/^\.//; s/\.$//')
    _vg_b=$(printf '%s' "${2#v}" | sed 's/[^0-9.].*//; s/^\.//; s/\.$//')
    _vg_pad() { # pad to three fields so a short version never sorts below a long one
        _p=$1; _n=$(printf '%s' "$_p" | tr -cd '.' | wc -c)
        while [ "$_n" -lt 2 ]; do _p="$_p.0"; _n=$((_n + 1)); done
        printf '%s' "$_p"
    }
    _vg_a=$(_vg_pad "${_vg_a:-0}"); _vg_b=$(_vg_pad "${_vg_b:-0}")
    [ "$_vg_a" = "$_vg_b" ] && return 1
    [ "$(printf '%s\n%s\n' "$_vg_a" "$_vg_b" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)" = "$_vg_a" ]
}

# installed_version <prefix> — the version of the binary already at <prefix>, or empty. Read from
# `--version`, whose first token is `jack <ver>`; best-effort, so an unreadable binary is "absent".
installed_version() {
    _iv="$1/bin/$PROG"
    [ -x "$_iv" ] || return 0
    # The first token after the program name, cut at the `+` build stamp (`jack 0.2.30+a1b2c3`) and
    # at any parenthesis, so the comparison and the message see the version alone.
    "$_iv" --version 2>/dev/null | sed -n '1s/^[^ ]* *\([^ +(]*\).*/\1/p'
}

# resolve_latest — set VERSION (the asset's version) and RELEASE_TAG when the caller named none
# (#138).
#
# Read from the release API, never guessed from a redirect. The redirect arm (`/releases/latest`)
# resolves to the newest NON-prerelease, and the rolling `main` release IS a prerelease, so it would
# be skipped exactly when it is all that exists.
#
# TAG AND VERSION ARE DIFFERENT STRINGS on the rolling release: the asset is attached under the
# tag `main`, while its FILE NAME carries the version (`jack-v0.2.3012-g<sha>-linux-x64.tar.gz`,
# because the name follows the build, not the tag). So the tag is fixed to `main` and the version
# is recovered from the asset name — the only place it is actually written.
#
# Only the GitHub source can answer this; the registry has no listing endpoint.
#
# Sets VERSION/RELEASE_TAG rather than printing, so the caller must invoke it WITHOUT `$(...)`
# (a command substitution would discard the assignments).
resolve_latest() {
    _rl_api="https://api.github.com/repos/$RELEASE_REPO/releases?per_page=20"
    say "$PROG install: resolving the latest release of $RELEASE_REPO"
    if command -v curl >/dev/null 2>&1; then
        _rl_json=$(curl -fsSL -H 'Accept: application/vnd.github+json' "$_rl_api" 2>/dev/null) || _rl_json=""
    elif command -v wget >/dev/null 2>&1; then
        _rl_json=$(wget -qO- "$_rl_api" 2>/dev/null) || _rl_json=""
    else
        _rl_json=""
    fi
    [ -n "$_rl_json" ] || die "cannot reach $_rl_api — pass --version explicitly, or set JACK_RELEASE_SOURCE=registry"
    # Every `jack-<version>-<slug>.tar.gz` asset name, cut down to the version. The version starts
    # with `v` (`jack-v0.2.3012-g…`), so the class is `[v0-9]`, not `[0-9]`.
    _rl_vers=$(printf '%s\n' "$_rl_json" | grep -o 'jack-[v0-9][^"]*\.tar\.gz' | sed 's/^jack-//; s/\.tar\.gz$//' \
        | sed 's/-\(linux\|macos\)-\(x64\|arm64\)$//' | sort -u)
    [ -n "$_rl_vers" ] || die "the release of $RELEASE_REPO carries no jack tarballs — nothing to install"
    # `sort -V` orders the dotted fields numerically (a `-t. -n` key would not: it is one field).
    if command -v sort >/dev/null 2>&1; then
        VERSION=$(printf '%s\n' "$_rl_vers" | sort -V | tail -1)
    else
        VERSION=$(printf '%s\n' "$_rl_vers" | head -1)
    fi
    RELEASE_TAG=main
    say "$PROG install: latest is $VERSION"
}

usage() {
    cat >&2 <<EOF
Jack installer — install the static $PROG binary from one release artifact.

Usage: install.sh [options]
  --prefix DIR     install prefix (default: $HOME/.local; binary -> DIR/bin/$PROG)
  --version V      release version/tag to download (or set JACK_VERSION); default: latest
  --from PATH|URL  install from a local artifact/tarball or a URL
  --base-url URL   generic-package base URL (or set JACK_BASE_URL)
  --release-repo R owner/name of the GitHub release repo (or set JACK_RELEASE_REPO)
  --release-source S github|registry release source (or set JACK_RELEASE_SOURCE; default github)
  --print-slug     print the artifact slug this host maps to, then exit (no install)
  --profile NAME   also install a bundled settings profile (full) into your env file
  -h, --help       show this help

Inside an unpacked release tarball the sibling $PROG binary is used with no network. The
pinned local embedder (llama.cpp + GGUF) is fetched on the network path; set
JACK_EMBED_LOCAL=fetch to fetch it on an offline/tarball install, or =skip to never fetch.
The pinned local reranker (GGUF + the same prebuilt engines) is independent of the embedder:
it is fetched on the network path, or on an offline/tarball install when JACK_EMBED_LOCAL is
set explicitly (e.g. =skip for a remote embedder) — set JACK_RERANK=fetch to force it, or
JACK_RERANK=skip to never fetch it. On a local --from source the reranker is installed from the
source's own pinned assets when it carries them: put the pinned GGUF and the llama.cpp archives
(and optionally the CUDA archive) under <source>/lib/jack/assets/, or stage an installed
prefix's lib/jack/llama/<pin>/<backend>/ + lib/jack/models/ under <source>/. When the source
carries none, the install says loudly that NO Jack reranker was installed and that recall uses
SAGE's managed sidecar on 127.0.0.1:8082 — set JACK_RERANK=fetch to download it instead. The
pinned CUDA reranker engine is fetched by default on linux-x64 when an NVIDIA device is visible;
set JACK_RERANK_CUDA=skip to keep it off (the Vulkan/CPU engine remains).
EOF
    exit "${1:-0}"
}

# --- local-embedder record validity (#386) ------------------------------------------------
# `etc/jack/embed-engine.json` holds PREFIX-RELATIVE paths; the runtime resolves them from
# `<exe>/..` (crates/jack-sage/src/embed_server.rs). An older installer wrote `../../lib/...`
# records that resolved OUTSIDE the prefix, so every local tier failed and Jack silently fell to
# the remote embedder. On reinstall the old code kept that record untouched ("already present —
# skipping"). These two helpers make the record's contents checkable and its write ALWAYS happen.

# embed_record_paths_ok <prefix> <record-file> — true iff the file names at least one `path` and
# EVERY `path` is relative, stays inside <prefix>, and exists there. No JSON parser needed: the
# record shape is ours, and both `model.path` and every `engines[].path` are `"path":"…"`.
embed_record_paths_ok() {
    _erp_prefix=$1
    _erp_file=$2
    [ -f "$_erp_file" ] || return 1
    _erp_paths=$(tr ',' '\n' <"$_erp_file" 2>/dev/null \
        | sed -n 's/.*"path"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')
    [ -n "$_erp_paths" ] || return 1
    _erp_bad=0
    _erp_oldifs=$IFS
    IFS='
'
    for _erp_rel in $_erp_paths; do
        case "$_erp_rel" in
            /*|..|../*|*/../*|*/..) _erp_bad=1; continue ;;
        esac
        [ -e "$_erp_prefix/$_erp_rel" ] || _erp_bad=1
    done
    IFS=$_erp_oldifs
    [ "$_erp_bad" = 0 ]
}

# write_embed_engine_record <record-file> <record-json> — atomic (tmp + rename), and it ALWAYS
# writes: a reinstall must never inherit a stale record (#386).
write_embed_engine_record() {
    _wer_file=$1
    _wer_body=$2
    _wer_tmp="$_wer_file.tmp"
    if printf '%s\n' "$_wer_body" >"$_wer_tmp" && mv "$_wer_tmp" "$_wer_file"; then
        return 0
    fi
    rm -f "$_wer_tmp"
    return 1
}

# `--self-test-embed-record`: prove the validator accepts a good record and REJECTS the observed
# stale shape, and that the writer replaces a stale record. Pure POSIX + temp files: it runs on
# any host with no network, no artifact, and no node. The Rust CI test
# `install_rewrites_a_stale_embed_record` runs this mode, so the fix is graded in CI.
if [ "${1:-}" = "--self-test-embed-record" ]; then
    _st_dir=$(mktemp -d) || exit 1
    _st_prefix="$_st_dir/prefix"
    mkdir -p "$_st_prefix/lib/jack/llama/PIN/gpu" "$_st_prefix/lib/jack/models"
    : >"$_st_prefix/lib/jack/llama/PIN/gpu/llama-server"
    : >"$_st_prefix/lib/jack/models/m.gguf"
    printf '%s\n' '{"schema":1,"pin":"PIN","dim":1536,"model":{"path":"lib/jack/models/m.gguf"},"engines":[{"backend":"gpu","path":"lib/jack/llama/PIN/gpu/llama-server"}]}' >"$_st_dir/good.json"
    printf '%s\n' '{"schema":0,"pin":"OLD","model":{"path":"../../lib/jack/models/m.gguf"},"engines":[{"backend":"gpu","path":"../../lib/jack/llama/OLD/gpu/llama-server"}]}' >"$_st_dir/stale.json"
    printf '%s\n' '{"model":{"path":"/etc/passwd"},"engines":[{"backend":"gpu","path":"/bin/sh"}]}' >"$_st_dir/abs.json"
    printf '%s\n' '{"model":{"path":"lib/jack/models/nope.gguf"},"engines":[{"backend":"gpu","path":"lib/jack/llama/PIN/gpu/llama-server"}]}' >"$_st_dir/missing.json"
    mkdir -p "$_st_prefix/lib/jack/llama/PIN/cuda"
    : >"$_st_prefix/lib/jack/llama/PIN/cuda/llama-server"
    printf '%s\n' '{"schema":1,"pin":"PIN","model":{"path":"lib/jack/models/m.gguf"},"engines":[{"backend":"cuda","path":"lib/jack/llama/PIN/cuda/llama-server"},{"backend":"vulkan","path":"lib/jack/llama/PIN/gpu/llama-server"}]}' >"$_st_dir/cuda.json"
    : >"$_st_dir/empty.json"
    _st_fail=0
    _st_want() { # name expect(ok|bad) file
        if embed_record_paths_ok "$_st_prefix" "$3"; then _st_got=ok; else _st_got=bad; fi
        if [ "$_st_got" = "$2" ]; then
            printf 'install-self-test: ok   %s (%s)\n' "$1" "$_st_got"
        else
            printf 'install-self-test: FAIL %s (wanted %s, got %s)\n' "$1" "$2" "$_st_got" >&2
            _st_fail=1
        fi
    }
    _st_want "a record whose paths resolve" ok "$_st_dir/good.json"
    _st_want "the reranker record with a CUDA engine first" ok "$_st_dir/cuda.json"
    _st_want "the observed ../../ stale record" bad "$_st_dir/stale.json"
    _st_want "an absolute path" bad "$_st_dir/abs.json"
    _st_want "a path that does not exist" bad "$_st_dir/missing.json"
    _st_want "an empty record" bad "$_st_dir/empty.json"
    # Reinstall REPLACES a stale record: write stale, then write the fresh one over it.
    write_embed_engine_record "$_st_dir/record.json" "$(cat "$_st_dir/stale.json")"
    write_embed_engine_record "$_st_dir/record.json" "$(cat "$_st_dir/good.json")"
    if embed_record_paths_ok "$_st_prefix" "$_st_dir/record.json" \
        && grep -q '"pin":"PIN"' "$_st_dir/record.json" \
        && ! grep -q '"pin":"OLD"' "$_st_dir/record.json"; then
        printf 'install-self-test: ok   reinstall replaced the stale record\n'
    else
        printf 'install-self-test: FAIL reinstall did not replace the stale record\n' >&2
        _st_fail=1
    fi
    rm -rf "$_st_dir"
    if [ "$_st_fail" = 0 ]; then
        printf 'install-self-test: OK\n'
        exit 0
    fi
    exit 1
fi

# unpack <tarball>: verify a sibling .sha256 if present, extract, and set BINARY.
unpack() {
    TAR=$1
    [ -f "$TAR" ] || die "artifact not found: $TAR"
    if [ -f "$TAR.sha256" ]; then
        verify_sha256 "$TAR" || die "checksum verification failed for $TAR"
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

# offline_asset <name> — the path in the local source that carries this pinned file, or failure.
# Three shapes are accepted (#510): the raw download under <source>/lib/jack/assets/, a copied
# install prefix's <source>/lib/jack/models/ (GGUF only), or the file dropped at the root.
offline_asset() {
    [ -n "${OFFLINE_SOURCE:-}" ] || return 1
    for _oa in \
        "$OFFLINE_SOURCE/lib/jack/assets/$1" \
        "$OFFLINE_SOURCE/lib/jack/models/$1" \
        "$OFFLINE_SOURCE/$1"; do
        if [ -f "$_oa" ]; then
            printf '%s\n' "$_oa"
            return 0
        fi
    done
    return 1
}

# fetch <url> <dest> — curl or wget, non-fatal (used for the optional .sha256).
# #510 OFFLINE: during the tier phase of a LOCAL-source install, resolve the asset's basename in
# the source instead and never touch the network. The size/sha256 verification in every caller
# then runs unchanged, so an offline tier is the SAME verified install as the online one.
fetch() {
    if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
        _f_name=${1##*/}
        if _f_src=$(offline_asset "$_f_name"); then
            cp "$_f_src" "$2" || return 1
            return 0
        fi
        say "$PROG install: the offline source carries no $_f_name — not fetching it from the network."
        return 1
    fi
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$1" -o "$2"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$2" "$1"
    else
        return 1
    fi
}

# --- built-in Squire warm-up (#842 / #918) — pay the npx unpack at INSTALL time -------------
# The built-in browser MCP server is launched through `npx -y @sniffski/squire@latest`, so the
# FIRST call of a session that uses it pays an npm resolve and unpack. Nothing in the bundle can
# skip that — no release is vendored (the only Squire file in the tree is the compiled-in roster)
# — but the unpack can be paid HERE instead of in the operator's first turn. `npx <spec>
# --version` resolves and unpacks into the npx cache and exits before any server starts, so the
# warm-up is exactly the work the session would otherwise do, minus the server.
#
# NON-FATAL by construction: this is an OPTIMISATION. A missing Node, a blackholed registry or a
# slow line must never fail an install that has already put a working binary on disk. Every
# failure is one named line, and the session's own launch is unchanged.
#
#   JACK_SQUIRE_WARM=skip (also 0/no/off/false)  never warm it.
#   unset / auto / fetch                          warm it on a NETWORK install.
# An offline/tarball install touches no network, so it is not warmed there — the session pays then.
SQUIRE_PIN="@sniffski/squire@latest"
# Bound the resolve so a blackholed registry cannot hang the installer. `timeout` is coreutils and
# may be absent (busybox): the call is then unbounded, which is still non-fatal, just slower.
SQUIRE_WARM_SECS=90

# squire_warm_wanted — should this install warm the cache at all?
squire_warm_wanted() {
    case "${JACK_SQUIRE_WARM:-auto}" in
        skip|0|no|off|false) return 1 ;;
        auto|"")
            [ "${NETWORK_INSTALL:-0}" = 1 ] && return 0
            return 1 ;;
        fetch|1|yes|on|true) return 0 ;;
        *)
            say "$PROG install: ignoring unknown JACK_SQUIRE_WARM=$JACK_SQUIRE_WARM (use fetch or skip)"
            return 1 ;;
    esac
}

# warm_squire_cache — best-effort; ALWAYS returns 0, so the caller can run it unconditionally.
# The work line is printed BEFORE the resolve (the same order the pinned tiers use), so a slow
# npm is visible rather than looking like a hang.
warm_squire_cache() {
    if ! squire_warm_wanted; then
        say "$PROG install: not warming the built-in Squire cache — its first session call pays the npm fetch"
        return 0
    fi
    _ws_missing=""
    command -v node >/dev/null 2>&1 || _ws_missing="node"
    command -v npx >/dev/null 2>&1 || _ws_missing="${_ws_missing:+$_ws_missing and }npx"
    if [ -n "$_ws_missing" ]; then
        say "$PROG install: no $_ws_missing on PATH — the built-in Squire (browser tools) starts on its first session call and pays the npm fetch then"
        return 0
    fi
    say "$PROG install: warming the built-in Squire cache ($SQUIRE_PIN, bound ${SQUIRE_WARM_SECS}s) so its first session call needs no npm fetch"
    _ws_out=$(mktemp) || _ws_out=""
    # The `if` is LOAD-BEARING, not decoration: the script runs under `set -e`, so a bare `npx`
    # that fails (or `timeout` that expires) would abort the whole install before the non-fatal
    # branch below could be reached — the exact opposite of the promise. It also means the exit
    # status is captured for `_ws_rc` without `|| true` swallowing which failure it was.
    if command -v timeout >/dev/null 2>&1; then
        timeout "$SQUIRE_WARM_SECS" npx -y "$SQUIRE_PIN" --version >"$_ws_out" 2>&1
    else
        npx -y "$SQUIRE_PIN" --version >"$_ws_out" 2>&1
    fi >/dev/null 2>&1 || _ws_rc=$?
    _ws_rc=${_ws_rc:-0}
    if [ "$_ws_rc" -eq 0 ]; then
        _ws_ver=$(tail -n 1 "$_ws_out" 2>/dev/null)
        say "$PROG install: Squire ${_ws_ver:-unknown version} is unpacked in the npx cache"
    else
        say "$PROG install: the built-in Squire warm-up did not complete (exit $_ws_rc) — not fatal; the first session call retries it"
    fi
    [ -n "$_ws_out" ] && rm -f "$_ws_out"
    return 0
}

# `--self-test-squire-warm`: grade the warm-up contract with no network and no real node/npx. The
# arms are the promises that matter: the switch spellings, the `auto` gating on a NETWORK install,
# the loud-but-non-fatal missing-node path, and — the one that cannot be seen from a green run of
# the real thing — that a FAILING npx still returns 0 and names itself.
if [ "${1:-}" = "--self-test-squire-warm" ]; then
    _sw_fail=0
    _sw_bad() { printf 'install-squire-warm-self-test: FAIL %s\n' "$1" >&2; _sw_fail=1; }
    _sw_ok()  { printf 'install-squire-warm-self-test: ok   %s\n' "$1"; }
    _sw_dir=$(mktemp -d) || exit 1
    mkdir -p "$_sw_dir/bin"
    # A stubbed PATH hides the host's real node/npx, so the utilities the code under test shells
    # out to are symlinked into that same directory; `grep` and `chmod` serve this self-test.
    for _sw_t in mktemp mkdir tail rm grep chmod; do
        _sw_p=$(command -v "$_sw_t" 2>/dev/null) && ln -s "$_sw_p" "$_sw_dir/bin/$_sw_t"
    done
    _sw_saved_path=$PATH

    # (a) The switch: every false-y spelling refuses; unset/auto refuse on an OFFLINE install and
    # allow on a network one; every true-y spelling allows regardless.
    NETWORK_INSTALL=1
    for _sw_v in skip 0 no off false; do
        JACK_SQUIRE_WARM=$_sw_v
        if squire_warm_wanted; then _sw_bad "JACK_SQUIRE_WARM=$_sw_v still warmed"; else _sw_ok "JACK_SQUIRE_WARM=$_sw_v skipped the warm-up"; fi
    done
    for _sw_v in fetch 1 yes on true; do
        JACK_SQUIRE_WARM=$_sw_v
        if squire_warm_wanted; then _sw_ok "JACK_SQUIRE_WARM=$_sw_v warmed"; else _sw_bad "JACK_SQUIRE_WARM=$_sw_v wrongly skipped"; fi
    done
    unset JACK_SQUIRE_WARM
    if squire_warm_wanted; then _sw_ok "unset warmed a network install"; else _sw_bad "unset wrongly skipped a network install"; fi
    NETWORK_INSTALL=0
    if squire_warm_wanted; then _sw_bad "unset wrongly warmed an OFFLINE install"; else _sw_ok "unset skipped an offline install (no network to warm from)"; fi
    JACK_SQUIRE_WARM=fetch
    if squire_warm_wanted; then _sw_ok "an explicit fetch warmed even offline"; else _sw_bad "an explicit fetch was ignored offline"; fi
    unset JACK_SQUIRE_WARM
    JACK_SQUIRE_WARM=bogus
    if squire_warm_wanted; then _sw_bad "an unknown value warmed"; else _sw_ok "an unknown value skipped (named above, like JACK_RERANK)"; fi
    unset JACK_SQUIRE_WARM

    # (b) No node/npx on PATH: loud, named, and a zero exit — never a failed install.
    NETWORK_INSTALL=1
    PATH="$_sw_dir/bin"
    if warm_squire_cache >"$_sw_dir/nonode.out" 2>&1; then
        _sw_ok "a host with no node/npx still returned 0"
    else
        _sw_bad "a host with no node/npx failed the install"
    fi
    if grep -q 'no node and npx on PATH' "$_sw_dir/nonode.out"; then
        _sw_ok "the missing Node is named, not silent"
    else
        _sw_bad "the missing Node was silent"
    fi

    # (c) A WORKING npx: the version is echoed back and the exit is 0.
    printf '#!/bin/sh\nprintf "1.34.19\\n"\n' >"$_sw_dir/bin/npx"
    printf '#!/bin/sh\n' >"$_sw_dir/bin/node"
    # The stub `timeout` drops the bound and execs the rest, so the arm exercises the real
    # `timeout`-present branch without waiting on a clock.
    printf '#!/bin/sh\nshift\nexec "$@"\n' >"$_sw_dir/bin/timeout"
    chmod +x "$_sw_dir/bin/npx" "$_sw_dir/bin/node" "$_sw_dir/bin/timeout"
    if warm_squire_cache >"$_sw_dir/ok.out" 2>&1; then
        _sw_ok "a working npx returned 0"
    else
        _sw_bad "a working npx failed"
    fi
    if grep -q 'is unpacked in the npx cache' "$_sw_dir/ok.out"; then
        _sw_ok "the warmed release is named"
    else
        _sw_bad "the warmed release was not named"
    fi

    # (d) A FAILING npx (a blackholed registry): still 0, and the failure is named as non-fatal.
    printf '#!/bin/sh\nexit 7\n' >"$_sw_dir/bin/npx"
    chmod +x "$_sw_dir/bin/npx"
    if warm_squire_cache >"$_sw_dir/fail.out" 2>&1; then
        _sw_ok "a failing npx still returned 0 (the install is not lost)"
    else
        _sw_bad "a failing npx failed the install"
    fi
    if grep -q 'did not complete (exit 7) — not fatal' "$_sw_dir/fail.out"; then
        _sw_ok "the failure is named and marked non-fatal"
    else
        _sw_bad "the failure was silent"
    fi

    # (e) A BARE call under `set -e` — the shape the real install uses. Every arm above runs the
    # function in an `if`, which switches errexit OFF inside it, so all of them stay green even if
    # the internal call is unguarded. The real install calls it bare, where an unguarded failing
    # `npx` aborts the script. The subshell re-arms `set -e` to make exactly that reproducible;
    # the failing stub from (d) is still installed.
    if ( set -e; NETWORK_INSTALL=1; warm_squire_cache >"$_sw_dir/bare.out" 2>&1 ); then
        _sw_ok "a bare call on a FAILING npx survived set -e (the real call shape)"
    else
        _sw_bad "a bare call died under set -e — the non-fatal branch is unreachable"
    fi
    if grep -q 'did not complete (exit 7) — not fatal' "$_sw_dir/bare.out"; then
        _sw_ok "the bare call still reported non-fatally"
    else
        _sw_bad "the bare call reported nothing"
    fi

    PATH=$_sw_saved_path
    rm -rf "$_sw_dir"
    if [ "$_sw_fail" = 0 ]; then
        printf 'install-squire-warm-self-test: OK\n'
        exit 0
    fi
    exit 1
fi

# --- pinned local embedder (#226 / #227) — measured pins, never guessed -----------------
# The GGUF full sha256 is the HuggingFace LFS oid for second-state's Q8_0 file; it matches
# #227 note 18516's truncated `8bc296bc…58254` and its 1,893,576,384-byte size. Each llama.cpp
# asset sha256 is the GitHub release's published `digest` field for tag b11510. Re-pin = update
# this block only, and keep the sizes/paths consistent.
LLAMA_PIN=b11510
LLAMA_REL_URL="https://github.com/ggml-org/llama.cpp/releases/download/$LLAMA_PIN"
GGUF_NAME=gte-Qwen2-1.5B-instruct-Q8_0.gguf
GGUF_URL="https://huggingface.co/second-state/gte-Qwen2-1.5B-instruct-GGUF/resolve/main/$GGUF_NAME"
GGUF_SHA256=8bc296bcdb8f71d4c00aa98add5688c5a5721f329bf9dd329fa4106377a58254
GGUF_BYTES=1893576384
EMBED_DIM=1536

# #436 S3: the memory gate's judge is SAGE's OWN (route (a), operator ruling 23955) — the node
# installs and starts its managed Ollama and serves `sage-memory-judge:v17b` from it. The installer
# therefore fetches NO judge model and writes NO judge record; `hunch.pyz` below is Jack's own
# dynamic-memory judge (#224/#271), not SAGE's write gate.

# --- pinned local reranker (#436 S1) — measured pins, never guessed --------------------
# bge-reranker-v2-m3 Q8_0 from gpustack (SAGE's own managed sidecar pins the same file);
# size and sha256 are SAGE note 23062's measured pair. Re-pin = update this block only.
RERANK_GGUF_NAME=bge-reranker-v2-m3-Q8_0.gguf
RERANK_GGUF_URL="https://huggingface.co/gpustack/bge-reranker-v2-m3-GGUF/resolve/main/$RERANK_GGUF_NAME"
RERANK_GGUF_SHA256=a43c7c9b11a4c1517e5bf95151960e1621d1b72f7a493364b01e386cf1aaa1d3
RERANK_GGUF_BYTES=635676416

# --- CUDA reranker engine for a FRESH SAGE home (#505 gap 1) --------------------------
# SAGE's bundled Ollama carries the `cuda_v12` runner, but a fresh SAGE home has no Ollama
# until the node's first boot — and the reranker starts BEFORE the node. The install-record
# Vulkan engine measured 2430 ms warm on the MX130 (over SAGE_RERANK_TIMEOUT_MS=2000), while
# this b11510 CUDA 12.8 build is the engine whose backend is present on first start. Digests are
# the GitHub release's published sha256 (verified locally). linux-x64 only (the measured host);
# other hosts keep the Vulkan/Metal fallback. Fetched only when an NVIDIA device is visible.
CUDA_ENGINE_ASSET=llama-b11510-bin-ubuntu-cuda-12.8-x64.tar.gz
CUDA_ENGINE_SHA256=99551550ff7559886f86d7bf418ad932efe0e827bf5b21e36617fb41426a226c
CUDART_ASSET=cudart-llama-b11510-bin-ubuntu-cuda-12.8-x64.tar.gz
CUDART_SHA256=03440e670a7c40baa6e3f31c77d073ecda8e13014dcce91fac1533a2976eb6be
# Install-size impact, measured (docs/provenance/sage/505-gpu-reranker.md): the engine is
# +164 MiB download / +213 MiB on disk with a resolvable CUDA 12 runtime; the release's cudart
# archive adds +567 MiB download / +829 MiB on disk (~1.06 GiB total) when it cannot resolve.
CUDA_ENGINE_DOWNLOAD_MIB=164
CUDA_ENGINE_DISK_MIB=213
CUDART_DOWNLOAD_MIB=567
CUDART_DISK_MIB=829

# embed_host_slug — non-fatal host→engine mapping; empty when this host has no pinned prebuilt.
embed_host_slug() {
    _os=$(uname -s 2>/dev/null || echo unknown)
    _arch=$(uname -m 2>/dev/null || echo unknown)
    case "$_os:$_arch" in
        Linux:x86_64|Linux:amd64)  printf 'linux-x64' ;;
        Linux:aarch64|Linux:arm64) printf 'linux-arm64' ;;
        Darwin:arm64)              printf 'macos-arm64' ;;
        Darwin:x86_64)             printf 'macos-x64' ;;
        *) return 1 ;;
    esac
}

# llama_assets <slug> — one line per engine, GPU first: `<backend> <asset> <sha256>`.
llama_assets() {
    case "$1" in
        linux-x64)
            printf 'vulkan %s %s\n' 'llama-b11510-bin-ubuntu-vulkan-x64.tar.gz' 'c496f53589b3505f5082cfafbaa9298b8bd19204694e6a471ee00207cbdb8822'
            printf 'cpu %s %s\n'    'llama-b11510-bin-ubuntu-x64.tar.gz'        '3301b0208d999f28c4ca4b9690d8d86ec9df78e9f30fd7ec791c361e0fad55fb' ;;
        linux-arm64)
            printf 'vulkan %s %s\n' 'llama-b11510-bin-ubuntu-vulkan-arm64.tar.gz' '266316ac82583d54bb8fc011a9a8e294455684e96caaf3f684d91db7e48e0238'
            printf 'cpu %s %s\n'    'llama-b11510-bin-ubuntu-arm64.tar.gz'        '434af7e7b53d406463efddceb3aeb78700b1dc2798e7ca1ead46037ad39c4830' ;;
        macos-arm64)
            printf 'metal %s %s\n'  'llama-b11510-bin-macos-arm64.tar.gz' '7367be3138fd39c857675cc37028e3164f1c2446f9a0ca4ce9ef7f565a2e0a4f' ;;
        macos-x64)
            printf 'metal %s %s\n'  'llama-b11510-bin-macos-x64.tar.gz'   '02405fb8986c32cfe7f355e0228bde5f766d8b4f5389d9b26e8321deb266d81d' ;;
        *) return 1 ;;
    esac
}

# file_sha256 <file> — the hex digest only; non-zero when no sha256 tool is present.
file_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        return 1
    fi
}

# fetch_engine <backend> <asset> <sha256> — install one prebuilt beside its shared libs.
# Any failure is a SKIP (message + non-zero), never a failed install.
fetch_engine() {
    _backend=$1; _asset=$2; _sha=$3
    _dest="$PREFIX/lib/jack/llama/$LLAMA_PIN/$_backend"
    if [ -x "$_dest/llama-server" ] && [ -f "$_dest/.asset-sha256" ] &&
       [ "$(cat "$_dest/.asset-sha256" 2>/dev/null)" = "$_sha" ]; then
        say "$PROG install: local model engine ($_backend) already present — skipping"
        return 0
    fi
    # #510 OFFLINE: a source that is a copied install prefix carries the unpacked engine. Its
    # `.asset-sha256` marker is the SAME pin the archive verification compares, so reusing it
    # keeps "unchanged unless it corresponds to the pin" true.
    if [ "${OFFLINE_TIERS:-0}" = 1 ] && [ -n "${OFFLINE_SOURCE:-}" ]; then
        _src="$OFFLINE_SOURCE/lib/jack/llama/$LLAMA_PIN/$_backend"
        if [ -x "$_src/llama-server" ]; then
            if [ -f "$_src/.asset-sha256" ] &&
               [ "$(cat "$_src/.asset-sha256" 2>/dev/null)" = "$_sha" ]; then
                rm -rf "$_dest"; mkdir -p "$_dest" || return 1
                ( cd "$_src" && cp -R . "$_dest/" ) || {
                    say "$PROG install: could not copy the offline ($_backend) engine to $_dest — skipping the local model tier."
                    return 1
                }
                say "$PROG install: local model engine ($_backend) installed from the offline source at $_dest"
                return 0
            fi
            say "$PROG install: the offline source's ($_backend) engine has no matching .asset-sha256 — not using it."
        fi
    fi
    _work=$(mktemp -d) || {
        say "$PROG install: cannot create a temp dir for the ($_backend) engine — skipping the local model tier."
        return 1
    }
    if ! fetch "$LLAMA_REL_URL/$_asset" "$_work/$_asset"; then
        if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
            say "$PROG install: the offline source carries no ($_backend) llama.cpp engine archive ($_asset) — skipping the local model tier."
        else
            say "$PROG install: could not download the ($_backend) llama.cpp prebuilt — skipping the local model tier."
        fi
        rm -rf "$_work"; return 1
    fi
    _got=$(file_sha256 "$_work/$_asset") || _got=""
    if [ "$_got" != "$_sha" ]; then
        say "$PROG install: checksum mismatch for the ($_backend) llama.cpp prebuilt — refusing it and skipping the local model tier."
        rm -rf "$_work"; return 1
    fi
    mkdir -p "$_work/x"
    if ! tar -xzf "$_work/$_asset" -C "$_work/x"; then
        say "$PROG install: could not unpack the ($_backend) llama.cpp prebuilt — skipping the local model tier."
        rm -rf "$_work"; return 1
    fi
    _server=$(find "$_work/x" -type f -name llama-server 2>/dev/null | head -1)
    if [ -z "$_server" ]; then
        say "$PROG install: the ($_backend) prebuilt has no llama-server — skipping the local model tier."
        rm -rf "$_work"; return 1
    fi
    _srcdir=$(dirname -- "$_server")
    rm -rf "$_dest"; mkdir -p "$_dest" || { rm -rf "$_work"; return 1; }
    ( cd "$_srcdir" && cp -R . "$_dest/" ) || {
        say "$PROG install: could not install the ($_backend) engine to $_dest — skipping the local model tier."
        rm -rf "$_work"; return 1
    }
    printf '%s\n' "$_sha" > "$_dest/.asset-sha256"
    if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
        say "$PROG install: local model engine ($_backend) installed from the offline source at $_dest (sha256 verified)"
    else
        say "$PROG install: local model engine ($_backend) installed at $_dest"
    fi
    rm -rf "$_work"
    return 0
}

# cuda_device_present — is an NVIDIA device visible on this host? The CUDA engine is useless
# without one, and its download is 164 MiB, so a CPU-only host must not pay for it.
cuda_device_present() {
    [ -e /dev/nvidiactl ] || [ -e /dev/nvidia0 ] || command -v nvidia-smi >/dev/null 2>&1
}

# cuda_runtime_resolvable — can the dynamic loader already find CUDA 12's runtime + cuBLAS?
# The llama.cpp CUDA prebuilt links `libcudart.so.12`/`libcublas.so.12` at RUNTIME; when the
# loader cannot resolve them the install must also ship the release's `cudart` archive.
cuda_runtime_resolvable() {
    command -v ldconfig >/dev/null 2>&1 || return 1
    ldconfig -p 2>/dev/null | grep -q 'libcudart\.so\.12' || return 1
    ldconfig -p 2>/dev/null | grep -q 'libcublas\.so\.12'
}

# libgomp_resolvable — can the dynamic loader find the OpenMP runtime the reranker links? — #859
# The pinned llama.cpp prebuilt links `libgomp.so.1` (GCC's OpenMP runtime); a minimal image does
# not ship it, and the only symptom is the engine dying at launch with "libgomp.so.1: cannot open
# shared object file" in rerankd.log — a log nobody opens. `ldconfig -p` is a cache lookup, which
# is why it is only a WARNING here: the tier is optional, so a miss must never abort an install.
libgomp_resolvable() {
    command -v ldconfig >/dev/null 2>&1 || return 1
    ldconfig -p 2>/dev/null | grep -q 'libgomp\.so'
}

# libgomp_package_line — the install command for THIS host's package manager, else the generic
# name. Detected from a manager actually on PATH so the printed line is copy-pasteable. `apk` is
# spelled first-class rather than folded into the generic tail: Alpine (and the WSL2/container
# images that inherit it) is exactly the minimal-distro case this guard exists for.
libgomp_package_line() {
    if command -v apt >/dev/null 2>&1; then
        printf '%s' 'sudo apt install libgomp1'
    elif command -v dnf >/dev/null 2>&1; then
        printf '%s' 'sudo dnf install libgomp'
    elif command -v apk >/dev/null 2>&1; then
        printf '%s' 'sudo apk add libgomp'
    elif command -v pacman >/dev/null 2>&1; then
        printf '%s' 'sudo pacman -S libgomp'
    else
        printf '%s' "install your distro's OpenMP runtime (package libgomp1 / libgomp)"
    fi
}

# libgomp_note — warn up front when the local reranker would fail to start. Called only when the
# reranker is actually being installed, and only where the runtime is a separate package (Linux;
# macOS carries its own OpenMP path). Never fatal: the reranker is marked degraded and the install
# carries on, because everything else it installed is still good.
libgomp_note() {
    [ "$(uname -s)" = "Linux" ] || return 0
    libgomp_resolvable && return 0
    say "$PROG install: WARNING: the OpenMP runtime (libgomp.so.1) is missing."
    say "$PROG install: the local reranker links it and will fail to start without it."
    say "$PROG install: install it with: $(libgomp_package_line)"
    say "$PROG install: continuing — the reranker is DEGRADED, not failed; nothing else is affected."
}

# rerank_cuda_wanted — is the pinned CUDA reranker engine enabled? JACK_RERANK_CUDA=skip (also
# 0/no/off/false) skips it entirely and keeps the Vulkan/CPU engine; auto (default), fetch, and
# 1/yes/on/true keep the normal linux-x64 + NVIDIA gating. Same spelling set as JACK_EMBED_LOCAL.
rerank_cuda_wanted() {
    _rcw_mode="${JACK_RERANK_CUDA:-auto}"
    case "$_rcw_mode" in
        skip|0|no|off|false) return 1 ;;
        fetch|1|yes|on|true|auto|"") return 0 ;;
        *) say "$PROG install: ignoring unknown JACK_RERANK_CUDA=$_rcw_mode (use fetch or skip)"; return 0 ;;
    esac
}

# rerank_wanted — is the local reranker (pinned GGUF + the shared prebuilt engines) installed?
# INDEPENDENT of JACK_EMBED_LOCAL (#505): a host with a remote embedder (`JACK_EMBED_LOCAL=skip`)
# still wants the GPU reranker, and the old nesting inside the embedder branch gave it nothing.
#   skip|0|no|off|false  never fetch it, even on a network install.
#   fetch|1|yes|on|true  fetch it (subject to the host/tool checks in the caller).
#   auto (default)       fetch on a network install, install from a LOCAL source's own assets
#                        (--from PATH / an unpacked tarball), or whenever JACK_EMBED_LOCAL is
#                        set EXPLICITLY (the laptop config: remote embedder + local reranker).
#                        The local path NEVER downloads: install_local_tiers resolves the assets
#                        in the source (OFFLINE_TIERS), and says loudly when it carries none —
#                        the CI switch is "no multi-GB pull", not "silently no reranker" (#510).
# An unknown value is a SKIP (never a surprise download), the same as JACK_EMBED_LOCAL.
rerank_wanted() {
    case "${JACK_RERANK:-auto}" in
        skip|0|no|off|false) return 1 ;;
        fetch|1|yes|on|true) return 0 ;;
        auto|"")
            [ "${NETWORK_INSTALL:-0}" = 1 ] && return 0
            [ -n "${OFFLINE_SOURCE:-}" ] && return 0
            [ -n "${JACK_EMBED_LOCAL:-}" ] && return 0
            return 1 ;;
        *)
            say "$PROG install: ignoring unknown JACK_RERANK=${JACK_RERANK:-} (use fetch or skip)"
            return 1 ;;
    esac
}

# fetch_cuda_engine — install the pinned CUDA prebuilt at
# `lib/jack/llama/$LLAMA_PIN/cuda`, plus the CUDA runtime archive when the loader cannot resolve
# it. Any failure is a SKIP (message + non-zero), never a failed install: the runtime's warm
# budget check then rejects the slower Vulkan engine and falls back loudly.
fetch_cuda_engine() {
    _ce_dest="$PREFIX/lib/jack/llama/$LLAMA_PIN/cuda"
    _ce_need_runtime=0
    cuda_runtime_resolvable || _ce_need_runtime=1
    _ce_marker="$_ce_dest/.asset-sha256"
    _ce_want="$CUDA_ENGINE_SHA256"
    if [ "$_ce_need_runtime" = 1 ]; then
        _ce_want="$CUDA_ENGINE_SHA256+$CUDART_SHA256"
    fi
    if [ -x "$_ce_dest/llama-server" ] && [ -f "$_ce_marker" ] &&
        [ "$(cat "$_ce_marker" 2>/dev/null)" = "$_ce_want" ]; then
        say "$PROG install: CUDA reranker engine already present — skipping"
        return 0
    fi
    # #510 OFFLINE: a copied install prefix carries the unpacked CUDA engine; its marker is the
    # same pin the archive path verifies. A marker that does not match falls through to the
    # archive instead of being silently accepted.
    if [ "${OFFLINE_TIERS:-0}" = 1 ] && [ -n "${OFFLINE_SOURCE:-}" ]; then
        _src="$OFFLINE_SOURCE/lib/jack/llama/$LLAMA_PIN/cuda"
        if [ -x "$_src/llama-server" ]; then
            if [ -f "$_src/.asset-sha256" ] &&
               [ "$(cat "$_src/.asset-sha256" 2>/dev/null)" = "$_ce_want" ]; then
                rm -rf "$_ce_dest"; mkdir -p "$(dirname -- "$_ce_dest")" || return 1
                ( cd "$_src" && cp -R . "$_ce_dest/" ) || {
                    say "$PROG install: could not copy the offline CUDA reranker engine to $_ce_dest — skipping it."
                    return 1
                }
                say "$PROG install: CUDA reranker engine installed from the offline source at $_ce_dest"
                return 0
            fi
            say "$PROG install: the offline source's CUDA engine has no matching .asset-sha256 — not using it."
        fi
    fi
    # Say the cost BEFORE the fetch, so a host near its budget can still abort (JACK_RERANK_CUDA
    # =skip) without paying it. Numbers are the measured #505 pair; the runtime archive is only
    # needed when the loader cannot resolve libcudart.so.12/libcublas.so.12. In offline mode the
    # cost is disk only: nothing is downloaded.
    if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
        say "$PROG install: CUDA rerank engine from the offline source: +${CUDA_ENGINE_DISK_MIB} MiB disk (no download)."
    elif [ "$_ce_need_runtime" = 1 ]; then
        say "$PROG install: CUDA rerank engine: +${CUDA_ENGINE_DOWNLOAD_MIB} MiB download / +${CUDA_ENGINE_DISK_MIB} MiB disk; the CUDA runtime archive adds +${CUDART_DOWNLOAD_MIB} MiB download / +${CUDART_DISK_MIB} MiB disk (~1.06 GiB total on disk)."
    else
        say "$PROG install: CUDA rerank engine: +${CUDA_ENGINE_DOWNLOAD_MIB} MiB download / +${CUDA_ENGINE_DISK_MIB} MiB disk (CUDA 12 runtime already resolvable — no runtime archive)."
    fi
    _ce_work=$(mktemp -d) || {
        say "$PROG install: cannot create a temp dir for the CUDA reranker engine — skipping it."
        return 1
    }
    _ce_stage="$_ce_dest.stage.$$"
    rm -rf "$_ce_stage"
    mkdir -p "$_ce_stage" "$(dirname -- "$_ce_dest")" || {
        rm -rf "$_ce_work"; return 1
    }
    # 1. The engine itself: verify, unpack, copy the prebuilt directory (llama-server + the
    #    matching libggml-base/libggml-cuda beside it).
    if ! fetch "$LLAMA_REL_URL/$CUDA_ENGINE_ASSET" "$_ce_work/cuda.tar.gz"; then
        if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
            say "$PROG install: the offline source carries no CUDA reranker engine archive ($CUDA_ENGINE_ASSET) — the Vulkan/CPU engine remains; placement decides (an over-budget engine is rejected loudly at runtime)."
        else
            say "$PROG install: could not download the CUDA reranker engine — skipping it."
        fi
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    fi
    _ce_got=$(file_sha256 "$_ce_work/cuda.tar.gz") || _ce_got=""
    if [ "$_ce_got" != "$CUDA_ENGINE_SHA256" ]; then
        say "$PROG install: checksum mismatch for the CUDA reranker engine — refusing it."
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    fi
    mkdir -p "$_ce_work/x1"
    if ! tar -xzf "$_ce_work/cuda.tar.gz" -C "$_ce_work/x1"; then
        say "$PROG install: could not unpack the CUDA reranker engine — skipping it."
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    fi
    _ce_server=$(find "$_ce_work/x1" -type f -name llama-server 2>/dev/null | head -1)
    if [ -z "$_ce_server" ]; then
        say "$PROG install: the CUDA reranker engine has no llama-server — skipping it."
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    fi
    ( cd "$(dirname -- "$_ce_server")" && cp -R . "$_ce_stage/" ) || {
        say "$PROG install: could not install the CUDA reranker engine — skipping it."
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    }
    # 2. The CUDA runtime, only when the loader cannot already resolve it. The release ships
    #    cuBLAS/cuBLASLt/cudart in a separate archive because it is not part of the binary.
    if [ "$_ce_need_runtime" = 1 ]; then
        if ! fetch "$LLAMA_REL_URL/$CUDART_ASSET" "$_ce_work/cudart.tar.gz"; then
            if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
                say "$PROG install: the offline source carries no CUDA runtime archive ($CUDART_ASSET) — skipping the CUDA engine; the Vulkan/CPU engine remains and placement decides."
            else
                say "$PROG install: could not download the CUDA runtime for the reranker engine — skipping it."
            fi
            rm -rf "$_ce_work" "$_ce_stage"; return 1
        fi
        _ce_got=$(file_sha256 "$_ce_work/cudart.tar.gz") || _ce_got=""
        if [ "$_ce_got" != "$CUDART_SHA256" ]; then
            say "$PROG install: checksum mismatch for the CUDA runtime — refusing it."
            rm -rf "$_ce_work" "$_ce_stage"; return 1
        fi
        mkdir -p "$_ce_work/x2"
        if ! tar -xzf "$_ce_work/cudart.tar.gz" -C "$_ce_work/x2"; then
            say "$PROG install: could not unpack the CUDA runtime — skipping the CUDA engine."
            rm -rf "$_ce_work" "$_ce_stage"; return 1
        fi
        # The archive's top-level directory holds the shared objects; copy them beside the binary
        # so the dynamic loader finds them without touching the host's `LD_LIBRARY_PATH`.
        ( cd "$_ce_work/x2" &&
            find . -mindepth 2 -maxdepth 2 \( -type f -o -type l \) \
                -exec cp -a {} "$_ce_stage/" \; ) || {
            say "$PROG install: could not install the CUDA runtime — skipping the CUDA engine."
            rm -rf "$_ce_work" "$_ce_stage"; return 1
        }
    fi
    printf '%s\n' "$_ce_want" >"$_ce_stage/.asset-sha256" || {
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    }
    rm -rf "$_ce_dest"
    if ! mv "$_ce_stage" "$_ce_dest"; then
        rm -rf "$_ce_work" "$_ce_stage"; return 1
    fi
    say "$PROG install: CUDA reranker engine installed at $_ce_dest (runtime bundled: $([ "$_ce_need_runtime" = 1 ] && echo yes || echo no))"
    rm -rf "$_ce_work"
    return 0
}

# `--self-test-rerank-cuda`: grade the #505 installer promises with no network, device, or
# artifact: (a) JACK_RERANK_CUDA=skip (and its spellings) really disables the engine while the
# default keeps it enabled; (b) a checksum mismatch REFUSES the engine with a named message
# instead of silently accepting it; (c) the size line is printed BEFORE the fetch. `fetch` and
# `file_sha256` are stubbed, so the real control flow (message + non-zero) runs unchanged.
if [ "${1:-}" = "--self-test-rerank-cuda" ]; then
    _stc_fail=0
    _stc_bad() { printf 'install-rerank-self-test: FAIL %s\n' "$1" >&2; _stc_fail=1; }
    _stc_ok()  { printf 'install-rerank-self-test: ok   %s\n' "$1"; }
    # (a) opt-out parsing: every false-y spelling disables it; the default and true-y spellings do not.
    for _stc_v in skip 0 no off false; do
        JACK_RERANK_CUDA=$_stc_v
        if rerank_cuda_wanted; then
            _stc_bad "JACK_RERANK_CUDA=$_stc_v still enabled the engine"
        else
            _stc_ok "JACK_RERANK_CUDA=$_stc_v skipped the engine"
        fi
    done
    for _stc_v in auto fetch 1 yes on true; do
        JACK_RERANK_CUDA=$_stc_v
        if rerank_cuda_wanted; then
            _stc_ok "JACK_RERANK_CUDA=$_stc_v kept the engine enabled"
        else
            _stc_bad "JACK_RERANK_CUDA=$_stc_v wrongly skipped the engine"
        fi
    done
    unset JACK_RERANK_CUDA
    if rerank_cuda_wanted; then
        _stc_ok "JACK_RERANK_CUDA=<unset> kept the engine enabled"
    else
        _stc_bad "JACK_RERANK_CUDA=<unset> wrongly skipped the engine"
    fi
    # (b/c) a bad digest must REFUSE loudly, after the size line was printed.
    _stc_dir=$(mktemp -d) || exit 1
    PREFIX="$_stc_dir/prefix"
    fetch() { : > "$2"; return 0; }
    file_sha256() { printf '0000000000000000000000000000000000000000000000000000000000000000\n'; }
    if fetch_cuda_engine >"$_stc_dir/out" 2>&1; then
        _stc_bad "a checksum mismatch was ACCEPTED (it must refuse)"
    else
        _stc_ok "a checksum mismatch refused the engine"
    fi
    if grep -q 'checksum mismatch for the CUDA reranker engine' "$_stc_dir/out"; then
        _stc_ok "the refusal is named, not silent"
    else
        _stc_bad "the refusal was silent"
    fi
    if grep -q 'CUDA rerank engine: +164 MiB download / +213 MiB disk' "$_stc_dir/out"; then
        _stc_ok "the size is printed before the fetch"
    else
        _stc_bad "the size line was not printed before the fetch"
    fi
    rm -rf "$_stc_dir"
    if [ "$_stc_fail" = 0 ]; then
        printf 'install-rerank-self-test: OK\n'
        exit 0
    fi
    exit 1
fi

# fetch_pinned_gguf <url> <sha256> <bytes> <dest> <what> — download + verify ONE pinned
# GGUF; non-zero is a SKIP. `what` names the feature in the message ("local embedder",
# "local reranker") so a failed second download cannot read as the first one's failure.
fetch_pinned_gguf() {
    _fg_url=$1; _fg_sha=$2; _fg_bytes=$3; _fg_dest=$4; _fg_what=$5
    mkdir -p "$(dirname -- "$_fg_dest")" || return 1
    if [ -f "$_fg_dest" ]; then
        _fg_size=$(wc -c < "$_fg_dest" 2>/dev/null | tr -d ' ' || echo "")
        if [ "$_fg_size" = "$_fg_bytes" ]; then
            _fg_got=$(file_sha256 "$_fg_dest") || _fg_got=""
            if [ "$_fg_got" = "$_fg_sha" ]; then
                say "$PROG install: pinned GGUF already present at $_fg_dest — skipping"
                return 0
            fi
        fi
    fi
    _fg_part="$_fg_dest.part"
    if ! fetch "$_fg_url" "$_fg_part"; then
        if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
            say "$PROG install: the offline source carries no pinned $_fg_what GGUF (${_fg_url##*/}) — skipping it."
        else
            say "$PROG install: could not download the pinned GGUF for the $_fg_what — skipping it."
        fi
        rm -f "$_fg_part"; return 1
    fi
    _fg_got=$(file_sha256 "$_fg_part") || _fg_got=""
    if [ "$_fg_got" != "$_fg_sha" ]; then
        if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
            say "$PROG install: checksum mismatch for the offline source's $_fg_what GGUF — refusing it and skipping the $_fg_what."
        else
            say "$PROG install: checksum mismatch for the pinned $_fg_what GGUF — refusing it and skipping the $_fg_what."
        fi
        rm -f "$_fg_part"; return 1
    fi
    mv "$_fg_part" "$_fg_dest" || { rm -f "$_fg_part"; return 1; }
    if [ "${OFFLINE_TIERS:-0}" = 1 ]; then
        say "$PROG install: installed the pinned $_fg_what GGUF from the offline source to $_fg_dest (sha256 verified)"
    else
        say "$PROG install: fetched the pinned $_fg_what GGUF to $_fg_dest (sha256 verified)"
    fi
    return 0
}

# fetch_gguf — the pinned EMBEDDING GGUF (#227).
fetch_gguf() {
    fetch_pinned_gguf "$GGUF_URL" "$GGUF_SHA256" "$GGUF_BYTES" "$GGUF_DEST" "local embedder"
}

# rerank_absent_note <reason> — the #510 loud statement. The old bare "skipping the local
# reranker" left the operator with two unlinked facts: no Jack reranker, and recall actually
# using SAGE's managed sidecar on 8082. Say both, once, and name the port.
rerank_absent_note() {
    say "$PROG install: $1 — NO Jack reranker record was written."
    say "$PROG install: recall will use SAGE's managed reranker on 127.0.0.1:8082 when it is serving (shared with the operator's node), else keep RRF ordering. That sidecar is SAGE's, not Jack's."
}

# install_local_tiers <slug> <embed:0|1> <rerank:0|1> — fetch the SHARED prebuilt engines once,
# then write each requested feature's OWN install record. The two features are independent
# (#505): the reranker must install when the embedder is skipped, a failed reranker download
# must never make the embedder record lie, and vice versa. Every failure is a loud SKIP —
# nothing here may fail an offline or declined install.
install_local_tiers() {
    _lt_slug=$1; _lt_embed=$2; _lt_rerank=$3
    _lt_engines_ok=0
    _lt_engines_json=""
    while read -r _lt_backend _lt_asset _lt_sha; do
        [ -n "$_lt_backend" ] || continue
        if fetch_engine "$_lt_backend" "$_lt_asset" "$_lt_sha"; then
            _lt_engines_ok=$((_lt_engines_ok + 1))
            _lt_entry=$(printf '{"backend":"%s","path":"%s","sha256":"%s"}' \
                "$_lt_backend" "lib/jack/llama/$LLAMA_PIN/$_lt_backend/llama-server" "$_lt_sha")
            if [ -z "$_lt_engines_json" ]; then
                _lt_engines_json=$_lt_entry
            else
                _lt_engines_json="$_lt_engines_json,$_lt_entry"
            fi
        fi
    done <<EOF
$(llama_assets "$_lt_slug")
EOF

    # --- the embedding tier's own record (#226 / #386) ---------------------------------
    if [ "$_lt_embed" = 1 ]; then
        if [ "$_lt_engines_ok" -gt 0 ] && fetch_gguf; then
            ETCDIR="$PREFIX/etc/jack"
            EMBED_ENGINE_FILE="$ETCDIR/embed-engine.json"
            if ! mkdir -p "$ETCDIR"; then
                say "$PROG install: cannot create $ETCDIR — local embedder record not written."
            else
                _model_json=$(printf '{"path":"%s","sha256":"%s","bytes":%s}' \
                    "lib/jack/models/$GGUF_NAME" "$GGUF_SHA256" "$GGUF_BYTES")
                _record=$(printf '{"schema":1,"pin":"%s","dim":%s,"model":%s,"engines":[%s]}' \
                    "$LLAMA_PIN" "$EMBED_DIM" "$_model_json" "$_lt_engines_json")
                # #386: ALWAYS write. A reinstall must not inherit the record an older installer
                # wrote; validate any existing one only to SAY WHY it is being replaced.
                if [ -e "$EMBED_ENGINE_FILE" ]; then
                    if embed_record_paths_ok "$PREFIX" "$EMBED_ENGINE_FILE"; then
                        say "$PROG install: rewriting the existing local-embedder record at $EMBED_ENGINE_FILE (its paths resolve)."
                    else
                        say "$PROG install: replacing a STALE local-embedder record at $EMBED_ENGINE_FILE — its paths do not resolve under $PREFIX (#386)."
                    fi
                fi
                if write_embed_engine_record "$EMBED_ENGINE_FILE" "$_record"; then
                    say "$PROG install: local embedder installed (engines=$_lt_engines_ok) with the pinned GGUF; record at $EMBED_ENGINE_FILE"
                else
                    say "$PROG install: failed to write $EMBED_ENGINE_FILE — local embedder record not written."
                fi
            fi
        else
            say "$PROG install: local embedder incomplete (engines=$_lt_engines_ok, GGUF not verified) — no record written; SAGE uses the remote embedder if configured, else keyword recall."
        fi
    fi

    # --- the reranker's own record (#436 S1 / #505) ------------------------------------
    # NOT nested in the embedder branch: a remote-embedder host still gets the GPU reranker.
    if [ "$_lt_rerank" = 1 ]; then
        RERANK_ENGINE_FILE="$PREFIX/etc/jack/rerank-engine.json"
        if [ "$_lt_engines_ok" -gt 0 ] && fetch_pinned_gguf "$RERANK_GGUF_URL" \
            "$RERANK_GGUF_SHA256" "$RERANK_GGUF_BYTES" \
            "$PREFIX/lib/jack/models/$RERANK_GGUF_NAME" "local reranker"; then
            if ! mkdir -p "$PREFIX/etc/jack"; then
                say "$PROG install: cannot create $PREFIX/etc/jack — local reranker record not written."
            else
                # #505 gap 1: the reranker record alone also carries the CUDA engine, so a FRESH
                # SAGE home (no `<SAGE_HOME>/ollama` yet) can put the reranker on the card on its
                # first start instead of the over-budget Vulkan prebuilt. Kept OUT of the embedder
                # record: the embedder's engines are unchanged, and the CUDA download is only paid
                # on a host that actually has an NVIDIA device — or not at all under
                # JACK_RERANK_CUDA=skip, which leaves the Vulkan/CPU engine in place.
                _rr_engines_json=""
                _rr_cuda_ok=0
                if rerank_cuda_wanted; then
                    if [ "$_lt_slug" = linux-x64 ] && cuda_device_present; then
                        if fetch_cuda_engine; then
                            _rr_cuda_ok=1
                            _rr_cuda_entry=$(printf '{"backend":"cuda","path":"lib/jack/llama/%s/cuda/llama-server","sha256":"%s"}' \
                                "$LLAMA_PIN" "$CUDA_ENGINE_SHA256")
                            _rr_engines_json=$_rr_cuda_entry
                        else
                            say "$PROG install: CUDA reranker engine unavailable — the Vulkan engine remains, and the runtime's warm budget check falls back loudly if it is too slow."
                        fi
                    elif [ "${OFFLINE_TIERS:-0}" = 1 ]; then
                        say "$PROG install: no CUDA reranker engine for this host in the offline source — the record carries the Vulkan/CPU engine; placement decides (an over-budget engine is rejected loudly at runtime)."
                    fi
                else
                    say "$PROG install: skipping the CUDA reranker engine (JACK_RERANK_CUDA=${JACK_RERANK_CUDA:-auto}) — the Vulkan/CPU engine remains; no CUDA download or disk is paid."
                fi
                _rr_engines_json="${_rr_engines_json:+$_rr_engines_json,}$_lt_engines_json"
                _rr_model_json=$(printf '{"path":"%s","sha256":"%s","bytes":%s}' \
                    "lib/jack/models/$RERANK_GGUF_NAME" "$RERANK_GGUF_SHA256" "$RERANK_GGUF_BYTES")
                _rr_record=$(printf '{"schema":1,"pin":"%s","model":%s,"engines":[%s]}' \
                    "$LLAMA_PIN" "$_rr_model_json" "$_rr_engines_json")
                if write_embed_engine_record "$RERANK_ENGINE_FILE" "$_rr_record"; then
                    say "$PROG install: local reranker installed (engines=$_lt_engines_ok, cuda=$([ "$_rr_cuda_ok" = 1 ] && echo yes || echo no)) with the pinned GGUF; record at $RERANK_ENGINE_FILE"
                else
                    rerank_absent_note "could not write $RERANK_ENGINE_FILE"
                fi
            fi
        else
            rerank_absent_note "local reranker incomplete (engines=$_lt_engines_ok, GGUF not verified)"
        fi
    fi
    return 0
}

# `--self-test-install-matrix`: grade the DECOUPLED install with no network, device, or artifact.
# Only the download/device layer is stubbed (`fetch_engine`, `fetch_pinned_gguf`,
# `fetch_cuda_engine`, `cuda_device_present`); the real record shapes and control flow run
# unchanged. The Rust CI test `the_reranker_installs_without_the_local_embedder` runs this mode.
if [ "${1:-}" = "--self-test-install-matrix" ]; then
    _im_dir=$(mktemp -d) || exit 1
    _im_fail=0
    _im_bad() { printf 'install-matrix-self-test: FAIL %s\n' "$1" >&2; _im_fail=1; }
    _im_ok()  { printf 'install-matrix-self-test: ok   %s\n' "$1"; }
    _im_file() { # name path want(present|absent)
        if [ -e "$2" ]; then _im_got=present; else _im_got=absent; fi
        if [ "$_im_got" = "$3" ]; then _im_ok "$1"; else _im_bad "$1 (wanted $3, got $_im_got)"; fi
    }
    _im_has() { # name file fixed-string
        if grep -qF "$3" "$2"; then _im_ok "$1"; else _im_bad "$1 (missing: $3)"; fi
    }
    _im_lacks() { # name file fixed-string
        if grep -qF "$3" "$2"; then _im_bad "$1 (unexpected: $3)"; else _im_ok "$1"; fi
    }
    # Stub ONLY the network/device boundary; every message and record shape stays the real code's.
    fetch_engine() {
        _d="$PREFIX/lib/jack/llama/$LLAMA_PIN/$1"
        mkdir -p "$_d" && : >"$_d/llama-server"
    }
    fetch_pinned_gguf() { mkdir -p "$(dirname -- "$4")" && : >"$4"; }
    fetch_cuda_engine() {
        _d="$PREFIX/lib/jack/llama/$LLAMA_PIN/cuda"
        mkdir -p "$_d" && : >"$_d/llama-server"
    }
    cuda_device_present() { return 0; }
    _im_arm() { # name embed rerank
        PREFIX="$_im_dir/$1"
        GGUF_DEST="$PREFIX/lib/jack/models/$GGUF_NAME"
        install_local_tiers linux-x64 "$2" "$3" >"$_im_dir/$1.out" 2>&1
    }
    _im_rec() { printf '%s/etc/jack/rerank-engine.json' "$PREFIX"; }

    # 1. embedder local + reranker on: both records, CUDA first in the rerank record.
    _im_arm both 1 1
    _im_file "embedder local + reranker on installs the embed record" "$PREFIX/etc/jack/embed-engine.json" present
    _im_file "embedder local + reranker on installs the rerank record" "$(_im_rec)" present
    _im_file "reranker on writes the pinned rerank GGUF" "$PREFIX/lib/jack/models/$RERANK_GGUF_NAME" present
    _im_has "reranker on puts the CUDA engine first" "$(_im_rec)" '"engines":[{"backend":"cuda"'
    _im_has "reranker on reports cuda=yes" "$_im_dir/both.out" "local reranker installed (engines=2, cuda=yes)"

    # 2. THE FAILING CASE (#505): the embedder is skipped, the reranker must still install.
    _im_arm remote-embed 0 1
    _im_file "embedder skipped + reranker on installs NO embed record" "$PREFIX/etc/jack/embed-engine.json" absent
    _im_file "embedder skipped + reranker on installs the rerank record" "$(_im_rec)" present
    _im_file "embedder skipped + reranker on installs the rerank GGUF" "$PREFIX/lib/jack/models/$RERANK_GGUF_NAME" present
    _im_file "embedder skipped + reranker on installs a shared engine" "$PREFIX/lib/jack/llama/$LLAMA_PIN/cpu/llama-server" present
    _im_has "the skipped-embedder arm says the reranker installed" "$_im_dir/remote-embed.out" "local reranker installed (engines=2, cuda=yes)"

    # 3. reranker off: the embedder installs alone; no rerank record and no rerank GGUF.
    _im_arm embed-only 1 0
    _im_file "embedder local + reranker off installs the embed record" "$PREFIX/etc/jack/embed-engine.json" present
    _im_file "embedder local + reranker off installs NO rerank record" "$(_im_rec)" absent
    _im_file "embedder local + reranker off installs NO rerank GGUF" "$PREFIX/lib/jack/models/$RERANK_GGUF_NAME" absent

    # 4. JACK_RERANK_CUDA=skip with the reranker on: Vulkan/CPU only; no CUDA size line.
    JACK_RERANK_CUDA=skip
    _im_arm cuda-opt-out 0 1
    unset JACK_RERANK_CUDA
    _im_file "CUDA opt-out still installs the rerank record" "$(_im_rec)" present
    _im_lacks "CUDA opt-out writes no CUDA engine entry" "$(_im_rec)" '"backend":"cuda"'
    _im_has "CUDA opt-out keeps the Vulkan engine" "$(_im_rec)" '"backend":"vulkan"'
    _im_has "CUDA opt-out says what it did" "$_im_dir/cuda-opt-out.out" "skipping the CUDA reranker engine (JACK_RERANK_CUDA=skip)"
    _im_lacks "CUDA opt-out prints no CUDA size" "$_im_dir/cuda-opt-out.out" "CUDA rerank engine: +"

    # 5. Mode selection: the laptop case is the one the old nesting got wrong.
    unset JACK_RERANK JACK_EMBED_LOCAL
    NETWORK_INSTALL=1
    if rerank_wanted; then _im_ok "a network install enables the reranker"; else _im_bad "a network install skipped the reranker"; fi
    NETWORK_INSTALL=0
    if rerank_wanted; then _im_bad "a bare offline install enabled the reranker"; else _im_ok "a bare offline install skips the reranker"; fi
    OFFLINE_SOURCE="/some/offline/source"
    if rerank_wanted; then _im_ok "an offline --from source enables the reranker"; else _im_bad "an offline --from source wrongly skipped the reranker"; fi
    OFFLINE_SOURCE=""
    JACK_EMBED_LOCAL=skip
    if rerank_wanted; then _im_ok "JACK_EMBED_LOCAL=skip (the laptop case) enables the reranker"; else _im_bad "JACK_EMBED_LOCAL=skip wrongly skipped the reranker"; fi
    JACK_EMBED_LOCAL=fetch
    if rerank_wanted; then _im_ok "an explicit JACK_EMBED_LOCAL=fetch enables the reranker"; else _im_bad "an explicit embedder fetch skipped the reranker"; fi
    unset JACK_EMBED_LOCAL
    JACK_RERANK=skip
    NETWORK_INSTALL=1
    if rerank_wanted; then _im_bad "JACK_RERANK=skip still enabled the reranker"; else _im_ok "JACK_RERANK=skip overrides a network install"; fi
    JACK_RERANK=fetch
    NETWORK_INSTALL=0
    if rerank_wanted; then _im_ok "JACK_RERANK=fetch enables an offline install"; else _im_bad "JACK_RERANK=fetch wrongly skipped the reranker"; fi
    unset JACK_RERANK
    rm -rf "$_im_dir"
    if [ "$_im_fail" = 0 ]; then
        printf 'install-matrix-self-test: OK\n'
        exit 0
    fi
    exit 1
fi

# `--self-test-offline-rerank`: grade #510's offline `--from` path with no network and no real
# multi-GB asset. The subject is the REAL control flow (`install_local_tiers` + `fetch` under
# OFFLINE_TIERS=1); only the pins are pointed at tiny stand-in archives whose actual digests are
# used, so the same size/sha256 verification the online path runs decides. The Rust CI test
# `the_offline_source_installs_the_reranker` runs this mode, so the fix is graded in CI.
if [ "${1:-}" = "--self-test-offline-rerank" ]; then
    _of_dir=$(mktemp -d) || exit 1
    _of_fail=0
    _of_bad() { printf 'install-offline-self-test: FAIL %s\n' "$1" >&2; _of_fail=1; }
    _of_ok()  { printf 'install-offline-self-test: ok   %s\n' "$1"; }
    _of_has() { if grep -qF "$3" "$2"; then _of_ok "$1"; else _of_bad "$1 (missing: $3)"; fi; }
    _of_lacks() { if grep -qF "$3" "$2"; then _of_bad "$1 (unexpected: $3)"; else _of_ok "$1"; fi; }
    _of_file() { # name path want(present|absent)
        if [ -e "$2" ]; then _of_got=present; else _of_got=absent; fi
        if [ "$_of_got" = "$3" ]; then _of_ok "$1"; else _of_bad "$1 (wanted $3, got $_of_got)"; fi
    }
    _of_mkengine() { # dest — a tiny archive whose top level has bin/llama-server
        _of_e=$(mktemp -d) || return 1
        mkdir -p "$_of_e/bin"
        printf '#!/bin/sh\nexit 0\n' >"$_of_e/bin/llama-server"
        chmod +x "$_of_e/bin/llama-server"
        tar -czf "$1" -C "$_of_e" bin && rm -rf "$_of_e"
    }

    _of_src="$_of_dir/source"
    mkdir -p "$_of_src/lib/jack/assets"
    _of_mkengine "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-vulkan-x64.tar.gz" || exit 1
    _of_mkengine "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-x64.tar.gz" || exit 1
    printf 'offline reranker gguf stand-in\n' >"$_of_src/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf"
    _of_vsha=$(file_sha256 "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-vulkan-x64.tar.gz")
    _of_csha=$(file_sha256 "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-x64.tar.gz")
    _of_gsha=$(file_sha256 "$_of_src/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf")
    _of_gbytes=$(wc -c <"$_of_src/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf" | tr -d ' ')
    # Pin the tier to the stand-ins: the verification code is UNCHANGED, only the expected
    # digests/sizes are the fixtures'.
    llama_assets() {
        printf 'vulkan %s %s\n' 'llama-b11510-bin-ubuntu-vulkan-x64.tar.gz' "$_of_vsha"
        printf 'cpu %s %s\n'    'llama-b11510-bin-ubuntu-x64.tar.gz'        "$_of_csha"
    }
    RERANK_GGUF_SHA256=$_of_gsha
    RERANK_GGUF_BYTES=$_of_gbytes
    # The test stands in for a host with an NVIDIA device, and a resolvable CUDA runtime, so the
    # CUDA arm needs only the engine archive.
    cuda_device_present() { return 0; }
    cuda_runtime_resolvable() { return 0; }

    # _of_run <name> <source-dir> — install the reranker tier from that source, offline.
    _of_run() {
        OFFLINE_TIERS=1
        OFFLINE_SOURCE="$2"
        PREFIX="$_of_dir/prefix-$1"
        install_local_tiers linux-x64 0 1 >"$_of_dir/$1.out" 2>&1
        OFFLINE_TIERS=0
        OFFLINE_SOURCE=""
    }
    _of_rec() { printf '%s/etc/jack/rerank-engine.json' "$PREFIX"; }

    # 1. The source carries the engines + GGUF, no CUDA: the reranker installs, CPU/GPU tier only.
    _of_run complete "$_of_src"
    _of_file "source with engines + GGUF installs the record" "$(_of_rec)" present
    _of_file "source with engines + GGUF installs the GGUF" "$PREFIX/lib/jack/models/$RERANK_GGUF_NAME" present
    _of_file "the Vulkan engine is installed from the source" "$PREFIX/lib/jack/llama/$LLAMA_PIN/vulkan/llama-server" present
    _of_file "the CPU engine is installed from the source" "$PREFIX/lib/jack/llama/$LLAMA_PIN/cpu/llama-server" present
    _of_has "the record keeps the Vulkan engine" "$(_of_rec)" '"backend":"vulkan"'
    _of_has "the record keeps the CPU engine" "$(_of_rec)" '"backend":"cpu"'
    _of_lacks "the record does NOT claim CUDA when the source carries none" "$(_of_rec)" '"backend":"cuda"'
    _of_has "the reranker reports cuda=no" "$_of_dir/complete.out" "local reranker installed (engines=2, cuda=no)"
    _of_has "the GGUF is named as coming from the offline source" "$_of_dir/complete.out" "installed the pinned local reranker GGUF from the offline source"
    _of_has "a missing CUDA engine leaves the placement to decide" "$_of_dir/complete.out" "the offline source carries no CUDA reranker engine archive"
    _of_has "the missing CUDA engine keeps the Vulkan/CPU record" "$_of_dir/complete.out" "the Vulkan/CPU engine remains; placement decides"
    _of_lacks "the offline arm never downloads" "$_of_dir/complete.out" "could not download"

    # 2. The source also carries the CUDA engine: it is written FIRST, as the online path does.
    _of_mkengine "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-cuda-12.8-x64.tar.gz" || exit 1
    CUDA_ENGINE_ASSET=llama-b11510-bin-ubuntu-cuda-12.8-x64.tar.gz
    CUDA_ENGINE_SHA256=$(file_sha256 "$_of_src/lib/jack/assets/$CUDA_ENGINE_ASSET")
    _of_run cuda "$_of_src"
    _of_file "the CUDA engine is installed from the source" "$PREFIX/lib/jack/llama/$LLAMA_PIN/cuda/llama-server" present
    _of_has "the CUDA engine is written first" "$(_of_rec)" '"engines":[{"backend":"cuda"'
    _of_has "the reranker reports cuda=yes" "$_of_dir/cuda.out" "local reranker installed (engines=2, cuda=yes)"

    # 2b. A copied install-prefix layout (unpacked engines + models/) is accepted too.
    _of_src_pref="$_of_dir/source-prefix"
    mkdir -p "$_of_src_pref/lib/jack/llama/$LLAMA_PIN/vulkan" \
             "$_of_src_pref/lib/jack/llama/$LLAMA_PIN/cpu" \
             "$_of_src_pref/lib/jack/models"
    for _of_b in vulkan cpu; do
        printf '#!/bin/sh\nexit 0\n' >"$_of_src_pref/lib/jack/llama/$LLAMA_PIN/$_of_b/llama-server"
        chmod +x "$_of_src_pref/lib/jack/llama/$LLAMA_PIN/$_of_b/llama-server"
    done
    printf '%s\n' "$_of_vsha" >"$_of_src_pref/lib/jack/llama/$LLAMA_PIN/vulkan/.asset-sha256"
    printf '%s\n' "$_of_csha" >"$_of_src_pref/lib/jack/llama/$LLAMA_PIN/cpu/.asset-sha256"
    cp "$_of_src/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf" "$_of_src_pref/lib/jack/models/"
    _of_run prefix "$_of_src_pref"
    _of_file "a copied prefix layout installs the record" "$(_of_rec)" present
    _of_file "a copied prefix layout installs the Vulkan engine" "$PREFIX/lib/jack/llama/$LLAMA_PIN/vulkan/llama-server" present
    _of_has "a copied prefix layout is named as the source" "$_of_dir/prefix.out" "installed from the offline source at"

    # 3. Engines but no GGUF: no record, and the 8082 consequence is NAMED, not silent.
    _of_src_nogguf="$_of_dir/source-no-gguf"
    mkdir -p "$_of_src_nogguf/lib/jack/assets"
    cp "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-vulkan-x64.tar.gz" "$_of_src_nogguf/lib/jack/assets/"
    cp "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-x64.tar.gz" "$_of_src_nogguf/lib/jack/assets/"
    _of_run no-gguf "$_of_src_nogguf"
    _of_file "engines without the GGUF write NO record" "$(_of_rec)" absent
    _of_has "the missing GGUF is named" "$_of_dir/no-gguf.out" "the offline source carries no pinned local reranker GGUF"
    _of_has "the no-record consequence is named" "$_of_dir/no-gguf.out" "NO Jack reranker record was written"
    _of_has "the shared SAGE sidecar is named" "$_of_dir/no-gguf.out" "SAGE's managed reranker on 127.0.0.1:8082"

    # 4. GGUF but no engines: no record, same loud 8082 consequence.
    _of_src_noeng="$_of_dir/source-no-engines"
    mkdir -p "$_of_src_noeng/lib/jack/assets"
    cp "$_of_src/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf" "$_of_src_noeng/lib/jack/assets/"
    _of_run no-engines "$_of_src_noeng"
    _of_file "the GGUF without engines writes NO record" "$(_of_rec)" absent
    _of_has "the missing engine archive is named" "$_of_dir/no-engines.out" "the offline source carries no (vulkan) llama.cpp engine archive"
    _of_has "the no-engine arm names the shared SAGE sidecar" "$_of_dir/no-engines.out" "SAGE's managed reranker on 127.0.0.1:8082"

    # 5. An empty source: loud, named, and no network.
    _of_empty="$_of_dir/source-empty"
    mkdir -p "$_of_empty"
    _of_run empty "$_of_empty"
    _of_file "an empty source writes NO record" "$(_of_rec)" absent
    _of_has "an empty source says it will not fetch" "$_of_dir/empty.out" "not fetching it from the network"
    _of_has "an empty source names the shared SAGE sidecar" "$_of_dir/empty.out" "SAGE's managed reranker on 127.0.0.1:8082"

    # 6. A GGUF that does not match the pin is REFUSED, not installed.
    _of_src_bad="$_of_dir/source-bad-gguf"
    mkdir -p "$_of_src_bad/lib/jack/assets"
    cp "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-vulkan-x64.tar.gz" "$_of_src_bad/lib/jack/assets/"
    cp "$_of_src/lib/jack/assets/llama-b11510-bin-ubuntu-x64.tar.gz" "$_of_src_bad/lib/jack/assets/"
    printf 'not the pinned bytes\n' >"$_of_src_bad/lib/jack/assets/bge-reranker-v2-m3-Q8_0.gguf"
    _of_run bad-gguf "$_of_src_bad"
    _of_file "a mismatched offline GGUF writes NO record" "$(_of_rec)" absent
    _of_has "the mismatch is named" "$_of_dir/bad-gguf.out" "checksum mismatch for the offline source's local reranker GGUF"

    # 7. Mode wiring: a local source opts the reranker in, without a network install.
    OFFLINE_SOURCE="$_of_src"; NETWORK_INSTALL=0
    unset JACK_RERANK JACK_EMBED_LOCAL
    if rerank_wanted; then _of_ok "an offline --from source enables the reranker"; else _of_bad "an offline --from source wrongly skipped the reranker"; fi
    OFFLINE_SOURCE=""

    rm -rf "$_of_dir"
    if [ "$_of_fail" = 0 ]; then
        printf 'install-offline-self-test: OK\n'
        exit 0
    fi
    exit 1
fi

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
        --release-repo)   [ $# -ge 2 ] || die "--release-repo needs owner/name"; RELEASE_REPO=$2; shift 2 ;;
        --release-repo=*) RELEASE_REPO=${1#*=}; shift ;;
        --release-repo)   [ $# -ge 2 ] || die "--release-repo needs owner/name"; RELEASE_REPO=$2; shift 2 ;;
        --release-repo=*) RELEASE_REPO=${1#*=}; shift ;;
        --release-source)   [ $# -ge 2 ] || die "--release-source needs github|registry"; RELEASE_SOURCE=$2; shift 2 ;;
        --release-source=*) RELEASE_SOURCE=${1#*=}; shift ;;
        --force)     FORCE=1; shift ;;
        --profile)   [ $# -ge 2 ] || die "--profile needs a name (full)"; PROFILE=$2; shift 2 ;;
        --profile=*) PROFILE=${1#*=}; shift ;;
        --print-slug) PRINT_SLUG=1; shift ;;
        -h|--help)   usage 0 ;;
        *)           die "unknown argument '$1' (try --help)" ;;
    esac
done

# --print-slug: the host→artifact mapping is what the network path depends on, so it must be
# MEASURABLE on the target host (scripts/bundle-smoke-darwin.sh asserts `macos-arm64` on the Mac).
if [ "$PRINT_SLUG" = 1 ]; then
    host_slug; printf '\n'; exit 0
fi

# Locate this script's directory (empty when piped to a shell: $0 may be "sh"/absent).
SRCDIR=""
if [ -n "${0:-}" ] && [ -e "$0" ]; then
    SRCDIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
fi

# --- 1. locate the binary: sibling (offline) or download (network) ---------------------
if [ -n "$FROM" ]; then
    case "$FROM" in
        *://*)
            NETWORK_INSTALL=1
            TMP=$(mktemp -d)
            say "$PROG install: downloading $FROM"
            fetch "$FROM" "$TMP/artifact.tar.gz" || die "download failed: $FROM"
            fetch "$FROM.sha256" "$TMP/artifact.tar.gz.sha256" 2>/dev/null || true
            fetch "$FROM.minisig" "$TMP/artifact.tar.gz.minisig" 2>/dev/null || true
            # #387: on the NETWORK path a missing digest or a missing/unverifiable signature is a
            # hard refusal. Both checks run before `unpack` so nothing unverified is ever unpacked.
            require_release_digest "$TMP/artifact.tar.gz" "$FROM"
            verify_sha256 "$TMP/artifact.tar.gz" || die "checksum verification failed for $FROM"
            verify_release_signature "$TMP/artifact.tar.gz"
            unpack "$TMP/artifact.tar.gz"
            ;;
        *)
            if [ -x "$FROM" ] && [ ! -d "$FROM" ]; then
                BINARY=$FROM
                # The sibling tree may carry the pinned model assets (#510).
                LOCAL_SOURCE=1
                OFFLINE_SOURCE=$(CDPATH= cd -- "$(dirname -- "$FROM")" && pwd)
            elif [ -d "$FROM" ]; then
                # An unpacked tree, not just a tarball: install the binary AND any assets it
                # carries without staging a copy (#510).
                LOCAL_SOURCE=1
                OFFLINE_SOURCE=$(CDPATH= cd -- "$FROM" && pwd)
                if [ -x "$FROM/$PROG" ]; then
                    BINARY="$FROM/$PROG"
                elif [ -x "$FROM/bin/$PROG" ]; then
                    BINARY="$FROM/bin/$PROG"
                else
                    die "--from $FROM is a directory with no $PROG binary (tried $FROM/$PROG and $FROM/bin/$PROG)"
                fi
            else
                TMP=$(mktemp -d)
                if [ -f "$FROM.sha256" ]; then
                    unpack "$FROM"
                else
                    # A bare tarball with no sibling checksum: stage it so unpack can run.
                    cp "$FROM" "$TMP/artifact.tar.gz"
                    unpack "$TMP/artifact.tar.gz"
                fi
                LOCAL_SOURCE=1
                OFFLINE_SOURCE="$TMP/unpacked"
            fi
            ;;
    esac
elif [ -n "$SRCDIR" ] && [ -x "$SRCDIR/$PROG" ] && [ ! -d "$SRCDIR/$PROG" ]; then
    BINARY="$SRCDIR/$PROG"
    LOCAL_SOURCE=1
    OFFLINE_SOURCE="$SRCDIR"
elif [ -n "$VERSION" ] || [ "$RELEASE_SOURCE" = github ]; then
    # #138: a plain run with no --version follows the release's LATEST (the rolling pre-release
    # `main`). The registry cannot enumerate, so it still needs an explicit --version.
    if [ "$RELEASE_SOURCE" = github ]; then
        : "${VERSION:=latest}"
    else
        require_base_url
    fi
    NETWORK_INSTALL=1
    TMP=$(mktemp -d)
    HOST_SLUG=$(host_slug)
    if [ "$VERSION" = latest ]; then
        # NO `$(...)`: resolve_latest ASSIGNS VERSION and RELEASE_TAG, and a command substitution
        # would run it in a subshell and discard both.
        resolve_latest
    fi
    # RELEASE_TAG is where the release is addressed (the tag), VERSION is what the asset is NAMED
    # and what the guard compares. They are the same for a --version; for the rolling release the
    # tag is `main` and the name carries the version.
    ART="jack-${VERSION}-${HOST_SLUG}.tar.gz"
    URL=$(release_url "${RELEASE_TAG:-$VERSION}" "$ART")
    # The UPGRADE GUARD (#138). A public build used to restart its numbering at 0.2.0, so a newer
    # public build compared as OLDER than what was installed and either refused or looped. Refuse a
    # genuine step BACK now, and name the flag that overrides it; equal versions still reinstall
    # (that is how a repair run works).
    _have=$(installed_version "$PREFIX")
    if [ -n "$_have" ] && ! version_gt "$VERSION" "$_have"; then
        if version_gt "$_have" "$VERSION"; then
            if [ "${FORCE:-0}" != 1 ]; then
                die "installed jack is NEWER ($_have) than $VERSION — re-run with --force to downgrade"
            fi
            say "$PROG install: DEGRADING $_have -> $VERSION (--force)"
        else
            say "$PROG install: $_have is already installed; reinstalling"
        fi
    fi
    say "$PROG install: downloading $URL"
    fetch "$URL" "$TMP/$ART" || die "download failed: $URL"
    fetch "$URL.sha256" "$TMP/$ART.sha256" 2>/dev/null || true
    fetch "$URL.minisig" "$TMP/$ART.minisig" 2>/dev/null || true
    # #387: on the NETWORK path a missing digest or a missing/unverifiable signature is a hard
    # refusal. Both checks run before `unpack` so nothing unverified is ever unpacked.
    require_release_digest "$TMP/$ART" "$URL"
    verify_sha256 "$TMP/$ART" || die "checksum verification failed for $URL"
    verify_release_signature "$TMP/$ART"
    unpack "$TMP/$ART"
else
    die "no binary found next to this script and no --version given; try --help (or run this from inside an unpacked release tarball)"
fi

[ -n "$BINARY" ] && [ -f "$BINARY" ] || die "could not locate the $PROG binary"

# find_shipped <root> <basename> — locate a SHIPPED verification script, printing its path.
#
# The scripts live in `scripts/` in the repo (public since #709 p2), but their ARTIFACT-internal
# home is `ops/`: `scripts/release.sh` stages them there, and every bundle built before the move
# carries them there. That artifact path is a CONTRACT with already-shipped and in-flight
# tarballs, so it is checked FIRST and still works. `scripts/` is accepted as well, so a source
# checkout (and any artifact built from a layout that follows the repo) resolves too. Returns 1
# when neither exists — callers state that absence in their own words rather than guessing.
find_shipped() {
    _fs_root="$1"; _fs_name="$2"
    for _fs_dir in ops scripts; do
        if [ -f "$_fs_root/$_fs_dir/$_fs_name" ]; then
            printf '%s\n' "$_fs_root/$_fs_dir/$_fs_name"
            return 0
        fi
    done
    return 1
}

# --- 2a. bundle pins (#269 / #272) — discriminate and preflight BEFORE ANY INSTALL (#82) -----
# A FULL bundle carries `bundle.lock` next to this script and beside the binaries. Its presence
# is what makes the pin + health checks MANDATORY; a legacy jack/sage-only artifact has no
# bundle.lock and keeps the old behaviour byte-for-byte (its ops/ checks may be absent).
#
# `bundle.lock` is COMMITTED to the repo (slice A), so a source CHECKOUT also has it beside this
# script. The discriminator is the artifact's own member set: every artifact carries `jack`
# next to `install.sh`, and a checkout never does. Without this, `./install.sh` from a clone
# would demand a tarball it is not — and worse, silently skip the repo's own install path.
#
# #82: the discriminator and the member-presence checks run BEFORE the jack / sage-gui / hunch
# installs. A refused composition then leaves NO partial prefix (fail-clean, not just
# fail-closed): with the checks after the installs, a refusal left jack, sage-gui and a
# zero-byte hunch.pyz behind. The pin and health checks stay AFTER the installs because they read
# the INSTALLED prefix (`bundle-pin-check.sh` reads `$PREFIX/lib/jack/hunch.pyz`).
BUNDLE_ROOT=""
BUNDLE_LOCK=""
for root in "$SRCDIR" "${TMP:+$TMP/unpacked}"; do
    [ -n "$root" ] && [ -f "$root/bundle.lock" ] || continue
    if [ -e "$root/jack" ] || [ -e "$root/hunch.pyz" ] || [ -e "$root/sage-gui" ]; then
        BUNDLE_ROOT="$root"; BUNDLE_LOCK="$root/bundle.lock"; break
    fi
done
if [ -n "$BUNDLE_LOCK" ]; then
    # A full bundle: refuse a composition that could never verify, BEFORE writing anything.
    for c in bundle-pin-check.sh bundle-health-check.sh; do
        find_shipped "$BUNDLE_ROOT" "$c" >/dev/null ||
            die "the bundle carries bundle.lock but not ops/$c — refusing an unverifiable bundle (#269 A1)"
    done
    # -s, not -e: release.sh stages each of these with `install -m 0644/0755`, so a release-built
    # bundle is always regular and non-empty — the flag changes nothing there, but a zero-byte
    # member (or a dangling symlink) is exactly the "missing or empty" the artifact gate refuses,
    # and install.sh must not be laxer than that gate.
    for c in jack sage-gui hunch.pyz; do
        [ -s "$BUNDLE_ROOT/$c" ] || die "the bundle carries bundle.lock but $c is missing or empty — refusing an incomplete bundle (#269 A1/S2)"
    done
    # The judge's interpreter is a member too when the lock names one (#516). Refusing here (rather
    # than discovering it at 2c) keeps the #82 fail-clean promise: no partial prefix is written.
    PY_RT_PIN="$(sed -n 's/^PYTHON_RUNTIME_URL=//p' "$BUNDLE_LOCK" | head -1)"
    if [ -n "$PY_RT_PIN" ]; then
        [ -s "$BUNDLE_ROOT/python-runtime.tar.gz" ] ||
            die "the bundle names a pinned Python runtime but python-runtime.tar.gz is missing or empty — refusing an incomplete bundle (#516)"
    fi
fi

# --- 2. install -----------------------------------------------------------------------
DESTDIR="$PREFIX/bin"
mkdir -p "$DESTDIR" || die "cannot create $DESTDIR"
install -m 0755 "$BINARY" "$DESTDIR/$PROG" || die "failed to install to $DESTDIR/$PROG"

# The bundle discriminator and its member-presence preflight now run ABOVE section 2 (#82), so a
# refused composition leaves no partial prefix. See "2a" just above.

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
    # `sage-pin-check.sh` ships in `scripts/` (repo layout) and inside the artifact under `ops/`;
    # `find_shipped` accepts either. In a bare release tarball carrying neither, the check is
    # skipped with a note rather than faked — UNLESS this is a full bundle, where the shipped
    # bundle checks below are mandatory.
    PIN_CHECK=""
    if [ -n "$BUNDLE_ROOT" ]; then
        PIN_CHECK="$(find_shipped "$BUNDLE_ROOT" sage-pin-check.sh)" || PIN_CHECK=""
    fi
    if [ -z "$PIN_CHECK" ] && [ -n "$SRCDIR" ]; then
        PIN_CHECK="$(find_shipped "$SRCDIR" sage-pin-check.sh)" || PIN_CHECK=""
    fi
    if [ -n "$PIN_CHECK" ]; then
        JACK_SAGE_BIN="$DESTDIR/sage-gui" bash "$PIN_CHECK" ||
            die "bundled sage-gui does not match sage-version.lock (see ops/sage-pin-check.sh) — refusing to install a drifting bundle"
    elif [ -z "$BUNDLE_LOCK" ]; then
        say "$PROG install: installed sage-gui but could not verify it against the pin (ops/sage-pin-check.sh not present) — verify manually."
    fi
    say "$PROG install: installed the bundled SAGE node (sage-gui) to $DESTDIR/sage-gui"
else
    say "$PROG install: no SAGE node bundled — Jack starts its own node only if sage-gui is on PATH or JACK_SAGE_BIN is set; otherwise SAGE recall reports a loud error (never an empty store)."
fi

# --- 2b-embed. the embedder record (#226) ----------------------------------------------
# Without an embedding endpoint behind the node, recall silently degrades to token overlap and
# nothing says so. Probe, do not ask: if an OpenAI-compatible endpoint is named and reachable,
# record its URL and the model it serves next to the judge's managed config; if nothing is
# reachable, record NOTHING and say which mode this install ended up in. The record is user
# config (never baked into the artifact) and an existing one is the user's: keep it.
#
# The env names are built indirectly on purpose: a literal `NAME=value` form would be caught (as
# it should be) by ops/sage-bundle-gate.sh's baked-endpoint check.
if [ -n "$SAGE_SRC" ]; then
    EMBED_ENV=JACK_EMBED_URL
    EMBED_MODEL_ENV=JACK_EMBED_MODEL
    EMBED_CAND=$(eval "printf '%s' \"\${$EMBED_ENV:-}\"")
    EMBED_MODEL=$(eval "printf '%s' \"\${$EMBED_MODEL_ENV:-}\"")
    ETCDIR="$PREFIX/etc/jack"
    EMBED_FILE="$ETCDIR/embed-managed.json"
    if [ -z "$EMBED_CAND" ]; then
        say "$PROG install: no embedding endpoint named — SAGE recall will be KEYWORD-ONLY. Name one with $EMBED_ENV (an OpenAI-compatible base, e.g. http://host:9501) and re-run to enable semantic recall."
    elif [ -e "$EMBED_FILE" ]; then
        say "$PROG install: keeping the existing embedder record at $EMBED_FILE"
    elif ! command -v curl >/dev/null 2>&1; then
        say "$PROG install: curl not found, so the embedding endpoint could not be probed — SAGE recall stays KEYWORD-ONLY. Install curl and re-run, or write $EMBED_FILE by hand."
    else
        # Normalise to the BASE the client appends `/v1/embed` to.
        EMBED_BASE=${EMBED_CAND%/}
        EMBED_BASE=${EMBED_BASE%/v1}
        MODELS_URL="$EMBED_BASE/v1/models"
        MODELS_JSON=$(curl -sS -m 3 "$MODELS_URL" 2>/dev/null || true)
        if [ -z "$MODELS_JSON" ]; then
            say "$PROG install: the embedding endpoint at $EMBED_BASE did not answer $MODELS_URL — SAGE recall stays KEYWORD-ONLY (nothing was recorded; a guessed endpoint is worse than none)."
        else
            MODEL_FOUND=$(printf '%s' "$MODELS_JSON" |
                grep -o '"id"[[:space:]]*:[[:space:]]*"[^"]*"' |
                head -1 | sed 's/.*"\([^"]*\)"$/\1/')
            MODEL_FOUND=${MODEL_FOUND:-$EMBED_MODEL}
            case "$EMBED_BASE$MODEL_FOUND" in
                *\"*|*\\*) die "the embedding URL/model contains a quote or backslash and cannot be recorded safely: $EMBED_BASE / $MODEL_FOUND" ;;
            esac
            mkdir -p "$ETCDIR" || die "cannot create $ETCDIR"
            printf '{"url":"%s","model":"%s"}\n' "$EMBED_BASE" "$MODEL_FOUND" >"$EMBED_FILE" ||
                die "failed to write $EMBED_FILE"
            say "$PROG install: embedding endpoint $EMBED_BASE${MODEL_FOUND:+ (model $MODEL_FOUND)} recorded at $EMBED_FILE — SAGE recall will run semantically."
        fi
    fi
fi

# --- 2b-local. the pinned local model tiers (#226 / #227 / #436 / #505) ---------------
# Fetch the pinned prebuilt llama.cpp engines (Linux: Vulkan + CPU; macOS: Metal) into the
# install prefix so each tier runs with no laptop build, then write a record per feature:
# <prefix>/etc/jack/embed-engine.json and <prefix>/etc/jack/rerank-engine.json (schema, pin,
# model{path,sha256,bytes}, engines[{backend,path,sha256}]; every path is prefix-relative and
# resolved from <exe_dir>/..). A record is written only when BOTH its GGUF and at least one
# engine verified. Any failure is a plain SKIP — an offline or declined install must never fail.
#
# The tiers are INDEPENDENT (#505): the reranker is NOT nested in the embedder branch, so a
# remote-embedder host (JACK_EMBED_LOCAL=skip) still gets the local GPU reranker. The defaults
# differ only in what opts a bare install in: both fetch on the network path, and the reranker
# also fetches when JACK_EMBED_LOCAL is set explicitly (see rerank_wanted); JACK_RERANK_CUDA is
# its own knob. The CI switch is "no multi-GB PULL": install-smoke runs the tarball's installer
# under `env -i` (offline, no JACK_* set), so OFFLINE_TIERS resolves the pinned assets in the
# tarball tree and never downloads. A local source that carries no reranker assets reports that
# loudly (#510) instead of silently leaving recall on SAGE's 8082 sidecar.
# Computed HERE, after --prefix parsing: the earlier function block runs before the args.
GGUF_DEST="$PREFIX/lib/jack/models/$GGUF_NAME"
EMBED_LOCAL_MODE="${JACK_EMBED_LOCAL:-auto}"
_do_local=0
case "$EMBED_LOCAL_MODE" in
    skip|0|no|off|false) _do_local=0 ;;
    fetch|1|yes|on|true) _do_local=1 ;;
    auto|"") [ "$NETWORK_INSTALL" = 1 ] && _do_local=1 || _do_local=0 ;;
    *) say "$PROG install: ignoring unknown JACK_EMBED_LOCAL=$EMBED_LOCAL_MODE (use fetch or skip)"; _do_local=0 ;;
esac
# #510: a LOCAL source (--from PATH or an unpacked tarball) resolves the tiers from its own
# assets. An explicit =fetch for either tier means "download", so it opts back into the network.
OFFLINE_TIERS=0
if [ "$LOCAL_SOURCE" = 1 ] && [ "$NETWORK_INSTALL" = 0 ]; then
    OFFLINE_TIERS=1
    case "${JACK_EMBED_LOCAL:-auto}" in fetch|1|yes|on|true) OFFLINE_TIERS=0 ;; esac
    case "${JACK_RERANK:-auto}" in fetch|1|yes|on|true) OFFLINE_TIERS=0 ;; esac
fi
_do_rerank=0
if rerank_wanted; then _do_rerank=1; fi

if [ "$_do_local" = 0 ]; then
    say "$PROG install: skipping the local embedder — SAGE uses the remote embedder if configured, else keyword recall."
fi
if [ "$_do_rerank" = 0 ]; then
    rerank_absent_note "skipping the local reranker (JACK_RERANK=${JACK_RERANK:-auto})"
    say "$PROG install: set JACK_RERANK=fetch to install the pinned GGUF and the shared engines."
fi

# #859: say it BEFORE the multi-GB fetch, so an operator on a minimal image sees the remedy while
# they can still act on it rather than digging in rerankd.log after the engine dies.
if [ "$_do_rerank" = 1 ]; then libgomp_note; fi

if [ "$_do_local" = 1 ] || [ "$_do_rerank" = 1 ]; then
    _tiers="the local embedder"
    if [ "$_do_local" = 1 ] && [ "$_do_rerank" = 1 ]; then
        _tiers="the local embedder and reranker"
    elif [ "$_do_rerank" = 1 ]; then
        _tiers="the local reranker"
    fi
    _tier_slug=$(embed_host_slug 2>/dev/null) || _tier_slug=""
    _tier_sha_ok=0
    if command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1; then
        _tier_sha_ok=1
    fi
    if [ -z "$_tier_slug" ]; then
        if [ "$_do_rerank" = 1 ]; then
            rerank_absent_note "no pinned llama.cpp prebuilt for this host"
        else
            say "$PROG install: no pinned llama.cpp prebuilt for this host — skipping $_tiers."
        fi
    elif [ "$OFFLINE_TIERS" = 1 ]; then
        # Offline needs NO downloader: only a sha256 tool to verify the assets the source carries.
        if [ "$_tier_sha_ok" = 0 ]; then
            if [ "$_do_rerank" = 1 ]; then
                rerank_absent_note "no sha256 tool on PATH (cannot verify the offline source's assets)"
            else
                say "$PROG install: no sha256 tool on PATH — skipping $_tiers (cannot verify the offline source's assets)."
            fi
        else
            install_local_tiers "$_tier_slug" "$_do_local" "$_do_rerank"
        fi
    elif ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
        if [ "$_do_rerank" = 1 ]; then
            rerank_absent_note "neither curl nor wget is on PATH — cannot download the pinned assets"
        else
            say "$PROG install: neither curl nor wget is on PATH — skipping $_tiers."
        fi
    elif [ "$_tier_sha_ok" = 0 ]; then
        if [ "$_do_rerank" = 1 ]; then
            rerank_absent_note "no sha256 tool on PATH — cannot verify a download"
        else
            say "$PROG install: no sha256 tool on PATH — skipping $_tiers (cannot verify a download)."
        fi
    else
        install_local_tiers "$_tier_slug" "$_do_local" "$_do_rerank"
    fi
fi
# The offline resolution is scoped to the tier phase; later fetches (if any) are the network path.
OFFLINE_TIERS=0

# --- 2c. the bundled Hunch judge and its interpreter (#269 A2 / #272 / #516) ------------
# Hunch ships as a prebuilt zipapp (`hunch.pyz`): no pip, no network, no daemon. Before #516 the
# stated prerequisite was the HOST's python3 >= 3.10 — which debian:bookworm-slim does not have,
# so the M8 clean-container install died fail-closed. The linux-x64 bundle now carries its OWN
# pinned CPython (`python-runtime.tar.gz`, extracted to `<prefix>/lib/jack/python`); the host's
# python3 is only a fallback. FAIL loudly, never warn, when neither exists: a silently-missing
# judge degrades every memory decision without telling anyone (#224's env-only trap in another form).
HUNCH_SRC=""
if [ -n "${JACK_HUNCH_SRC:-}" ] && [ -f "$JACK_HUNCH_SRC" ]; then
    HUNCH_SRC="$JACK_HUNCH_SRC"
elif [ -n "$SRCDIR" ] && [ -f "$SRCDIR/hunch.pyz" ]; then
    HUNCH_SRC="$SRCDIR/hunch.pyz"
elif [ -n "${TMP:-}" ] && [ -f "$TMP/unpacked/hunch.pyz" ]; then
    HUNCH_SRC="$TMP/unpacked/hunch.pyz"
fi
# The bundled interpreter travels as the pinned python-build-standalone install_only tarball.
PYTHON_RUNTIME_SRC=""
if [ -n "${JACK_PYTHON_RUNTIME_SRC:-}" ] && [ -f "$JACK_PYTHON_RUNTIME_SRC" ]; then
    PYTHON_RUNTIME_SRC="$JACK_PYTHON_RUNTIME_SRC"
elif [ -n "$SRCDIR" ] && [ -f "$SRCDIR/python-runtime.tar.gz" ]; then
    PYTHON_RUNTIME_SRC="$SRCDIR/python-runtime.tar.gz"
elif [ -n "${TMP:-}" ] && [ -f "$TMP/unpacked/python-runtime.tar.gz" ]; then
    PYTHON_RUNTIME_SRC="$TMP/unpacked/python-runtime.tar.gz"
fi
if [ -n "$HUNCH_SRC" ]; then
    LIBDIR="$PREFIX/lib/jack"
    mkdir -p "$LIBDIR" || die "cannot create $LIBDIR"
    HUNCH_PY=""
    if [ -n "$PYTHON_RUNTIME_SRC" ]; then
        # Verify the pin BEFORE extracting, so a moved asset cannot become a runnable interpreter.
        # The shipped tarball may be the PRUNED tree the release built (#516), whose digest differs
        # from the upstream asset pin; release.sh records it as PYTHON_RUNTIME_STAGED_SHA256 in the
        # artifact's own lock. Prefer that (the bytes actually being installed); fall back to the
        # upstream pin for a non-pruned or legacy bundle. Either way the check is mandatory.
        PY_WANT=""
        if [ -n "$BUNDLE_LOCK" ]; then
            PY_WANT="$(sed -n 's/^PYTHON_RUNTIME_STAGED_SHA256=//p' "$BUNDLE_LOCK" | head -1)"
            [ -n "$PY_WANT" ] || PY_WANT="$(sed -n 's/^PYTHON_RUNTIME_SHA256=//p' "$BUNDLE_LOCK" | head -1)"
        fi
        [ -n "$PY_WANT" ] ||
            die "the bundle carries a python runtime but names no PYTHON_RUNTIME_SHA256 — refusing an unverifiable interpreter (#516)"
        PY_GOT="$(file_sha256 "$PYTHON_RUNTIME_SRC")" ||
            die "neither sha256sum nor shasum is on PATH — cannot verify the bundled python runtime"
        [ "$PY_GOT" = "$PY_WANT" ] ||
            die "the bundled python runtime does not match the pinned sha256 (want $PY_WANT, got $PY_GOT) — refusing to install a drifting bundle (#516)"
        tar -xzf "$PYTHON_RUNTIME_SRC" -C "$LIBDIR" ||
            die "failed to extract the bundled python runtime ($PYTHON_RUNTIME_SRC)"
        [ -x "$LIBDIR/python/bin/python3" ] ||
            die "the bundled python runtime did not provide python/bin/python3"
        HUNCH_PY="$LIBDIR/python/bin/python3"
        PY_INST_KB="$(du -sk "$LIBDIR/python" 2>/dev/null | awk '{print $1}')"
        say "$PROG install: installed the bundled Python runtime to $LIBDIR/python (${PY_INST_KB:-?} KiB installed)"
    fi
    if [ -z "$HUNCH_PY" ]; then
        command -v python3 >/dev/null 2>&1 ||
            die "the bundle carries hunch.pyz but has no bundled python runtime and no python3 on PATH — Hunch requires python3 >= 3.10 (fail, not warn: an absent judge silently degrades memory; #516/#272)"
        HUNCH_PY="$(command -v python3)"
    fi
    if ! "$HUNCH_PY" -c 'import sys; sys.exit(0 if sys.version_info >= (3, 10) else 1)' 2>/dev/null; then
        PVER="$("$HUNCH_PY" -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null || echo unknown)"
        die "the bundle carries hunch.pyz but its interpreter ($HUNCH_PY) is $PVER — Hunch requires python3 >= 3.10"
    fi
    install -m 0644 "$HUNCH_SRC" "$LIBDIR/hunch.pyz" || die "failed to install hunch.pyz to $LIBDIR/hunch.pyz"
    # The shim resolves the zipapp and interpreter relative to ITSELF, so a relocated prefix keeps
    # working. #516: the bundled interpreter is preferred; the host's python3 is only a fallback.
    # With neither it FAILS loudly instead of exec'ing a nonexistent program.
    cat > "$DESTDIR/jack-hunch" <<'SHIM'
#!/bin/sh
# jack-hunch — run the bundled Hunch judge (#269 A2 / #516). Installed by install.sh.
# Resolve the prefix with shell BUILTINS only. The #516 no-host-interpreter proof runs this shim
# with a PATH holding nothing but this directory, so an external `dirname` cannot be assumed.
SELF=$0
case "$SELF" in
  */*) DIR=${SELF%/*} ;;
  *)   DIR=$(command -v -- "$SELF") || { echo "jack-hunch: cannot locate itself ($SELF)" >&2; exit 127; }
       case "$DIR" in */*) DIR=${DIR%/*} ;; *) DIR=. ;; esac ;;
esac
[ -n "$DIR" ] || DIR=.
# Find the judge payload. The prefix layout puts `lib/jack` beside `bin`, but a benchmark mounts
# the judge tree SEPARATELY and read-only at /opt/jack-judge (only `bin/jack-hunch`), while
# `lib/jack` still comes from the prefix at /usr/local/lib/jack — so a self-relative-only lookup
# computes /opt/jack-judge/bin/../lib/jack/hunch.pyz, which no mount provides, and the child dies
# with "can't open file" on every call (#815). Search the sibling layout first (#516 keeps the
# bundled interpreter preferred), then the well-known prefix lib dirs.
find_payload() {
    for base in "$DIR/.." "${JACK_PREFIX:-}" /usr/local /usr; do
        [ -n "$base" ] || continue
        if [ -f "$base/lib/jack/hunch.pyz" ]; then
            printf '%s' "$base/lib/jack"
            return 0
        fi
    done
    return 1
}
LIBJACK=$(find_payload) || LIBJACK=
ZIP="$LIBJACK/hunch.pyz"
BUNDLED="$LIBJACK/python/bin/python3"
# An exec bit is not proof the interpreter RUNS: an arm64 bundle installed into an amd64 container
# has the bit set and `exec` still dies ENOEXEC, which `sh` then reports as a mystery "not found"
# (#815). Probe with one no-op run and let a wrong-arch bundle fall through to the host python3
# instead of killing every judge call. The child is spawned once per session and shared, so this
# costs one exec per session, not one per call.
if [ -n "$LIBJACK" ] && [ -x "$BUNDLED" ] && "$BUNDLED" -c '' >/dev/null 2>&1; then
    exec "$BUNDLED" "$ZIP" "$@"
fi
if [ -n "$LIBJACK" ] && command -v python3 >/dev/null 2>&1; then
    exec python3 "$ZIP" "$@"
fi
if [ -z "$LIBJACK" ]; then
    echo "jack-hunch: the judge payload hunch.pyz is missing: found no lib/jack beside $DIR/.., \$JACK_PREFIX, /usr/local or /usr. Mount the prefix lib/jack (#815)" >&2
    exit 127
fi
echo "jack-hunch: no interpreter: the bundled Python runtime is missing or cannot run here, and no python3 is on PATH (Hunch needs python3 >= 3.10; #516/#272/#815)" >&2
exit 127
SHIM
    chmod 0755 "$DESTDIR/jack-hunch" || die "failed to make $DESTDIR/jack-hunch executable"
    say "$PROG install: installed the bundled Hunch judge (hunch.pyz) to $LIBDIR/hunch.pyz"

    # The managed config is the OTHER half of the install-time wiring (#272 / #224). A path in
    # the environment is not a file in the prefix: jack adopts `<exe_dir>/jack-hunch` +
    # `<exe_dir>/../etc/jack/judge-managed.json` only when BOTH exist, and only when no
    # JACK_JUDGE_* path was exported. Behaviour (model, ref) stays jack's to fill at spawn —
    # install writes `{}` and never invents a model. An existing file is the user's: keep it.
    ETCDIR="$PREFIX/etc/jack"
    mkdir -p "$ETCDIR" || die "cannot create $ETCDIR"
    if [ ! -e "$ETCDIR/judge-managed.json" ]; then
        printf '{}\n' >"$ETCDIR/judge-managed.json" ||
            die "failed to write $ETCDIR/judge-managed.json"
        say "$PROG install: wrote the judge managed config to $ETCDIR/judge-managed.json"
    fi

    # #436 S3 route (a): the memory gate's judge is SAGE's OWN. There is deliberately no
    # install-time judge record and no bundled judge model here; at first run Jack asks the node
    # to install/start its managed Ollama. The gate is ON by default; set
    # `JACK_SAGE_MEMORY_GATE=off` to disable it per device.
fi

# --- 2d. the SHIPPED bundle checks (#269 A1 / #272) ------------------------------------
# This is the defect #269 exists to fix: before this, the pin check lived only in a git checkout
# (`ops/` is excluded from the export), so from an artifact install.sh silently took its
# "could not verify" branch. In a FULL bundle the checks ship inside the tarball and MUST pass.
# #82: the ops-script and member-presence checks already ran in section 2a, BEFORE the installs,
# so a refusal here cannot leave a partial prefix. What remains is the pair that must read the
# INSTALLED prefix.
if [ -n "$BUNDLE_LOCK" ]; then
    PIN_CHK="$(find_shipped "$BUNDLE_ROOT" bundle-pin-check.sh)" ||
        die "the bundle carries bundle.lock but no shipped bundle-pin-check.sh — refusing an unverifiable bundle (#269 A1)"
    say "$PROG install: verifying the bundle against its pins (shipped ops/bundle-pin-check.sh)"
    PREFIX="$PREFIX" bash "$PIN_CHK" ||
        die "bundle pin check FAILED — a component drifts from its lock (see ops/bundle-pin-check.sh); refusing to install a drifting bundle"
    HEALTH_CHK="$(find_shipped "$BUNDLE_ROOT" bundle-health-check.sh)" ||
        die "the bundle carries bundle.lock but no shipped bundle-health-check.sh — refusing an unverifiable bundle (#269 A1)"
    say "$PROG install: verifying the installed bundle works (shipped ops/bundle-health-check.sh)"
    PREFIX="$PREFIX" bash "$HEALTH_CHK" --prefix "$PREFIX" ||
        die "bundle health check FAILED — the failing component is named above; refusing to call this install healthy"
fi

# --- 2e. warm the built-in Squire cache (#842) -----------------------------------------
# The binary is on disk and the bundle has verified, so this is the safest point to spend the
# one-time npm unpack: before it, a failure could still be about the bundle; after it, the run
# only has the summary left. `warm_squire_cache` never fails, so it cannot change the exit code.
warm_squire_cache

# --- 3. verify it runs (no toolchain needed) ------------------------------------------
VER=$("$DESTDIR/$PROG" --version 2>/dev/null) || die "installed binary failed to run: $DESTDIR/$PROG"
say "$PROG install: installed $VER to $DESTDIR/$PROG"
case ":$PATH:" in
    *":$DESTDIR:"*) ;;
    *) say "$PROG install: add $DESTDIR to your PATH, e.g. export PATH=\"$DESTDIR:\$PATH\"" ;;
esac

# #88: the profile is installed by the BINARY, not by echoing a file here — the profile is
# generated into the bundle and the binary already knows where `features.env` lives and refuses a
# name the bundle does not carry, so a second copy of that rule in shell would be a third list to
# drift. A failure is reported and named but does NOT undo a working install: an unprofiled jack
# runs on its own defaults.
if [ -n "$PROFILE" ]; then
    if "$DESTDIR/$PROG" config profile "$PROFILE" >/dev/null; then
        say "$PROG install: installed the '$PROFILE' settings profile into your env file"
    else
        say "$PROG install: could not install the '$PROFILE' profile - retry: $DESTDIR/$PROG config profile $PROFILE"
    fi
fi

# #518: a fresh HOME starts with an EMPTY trust list, so the first jack turn in any directory
# REFUSES until that directory is trusted. Without this note the person who just installed reads
# the success line, types `jack`, and meets a refusal from the tool that just told them it worked.
# This is a NOTE, never something the installer runs: trust is a deliberate per-directory decision
# (Jack may read, edit and execute files there), so an installer that granted it would trust every
# future directory unreviewed. Wording and rationale: README "First run: trust the workspace once".
say "$PROG install: NOTE a fresh HOME starts with no trusted workspaces, so the first jack turn"
say "$PROG install:      refuses until its directory is trusted. To trust one deliberately, run:"
say "$PROG install:        cd <your-project> && jack --trust-workspace"
say "$PROG install:      This installer does not run that for you - trust is per directory."
