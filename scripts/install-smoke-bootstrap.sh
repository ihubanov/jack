#!/usr/bin/env bash
# install-smoke: the local-registry bootstrap half of the `install-smoke` CI job (#113, #119).
#
# Serves a built release artifact over loopback in the generic-package registry layout
# (<root>/jack/<tag>/jack-<tag>-linux-x64.tar.gz[.sha256]) and runs the operator-facing
# `bootstrap.sh` against it: build URL -> download -> verify digest -> unpack -> install.
# The offline/sibling path is proven elsewhere in the job; this script owns the network-facing one.
#
# #119 — the failure that cost two red pipelines and named no cause:
#   * the server's stdout+stderr are KEPT (captured to a file, echoed on any failure) instead of
#     being sent to `>/dev/null 2>&1`, where a bind error or interpreter traceback vanished;
#   * readiness is POLLED (up to ~15s) instead of assumed by `sleep 1`, so a slow start and a dead
#     server are distinguishable; when it never comes up the script fails with a DISTINCT message
#     and a distinct status (70) rather than surfacing later as `curl: (7) Failed to connect`;
#   * the port is derived from $CI_JOB_ID (overridable with $JACK_SMOKE_PORT) instead of a fixed
#     8731, so concurrent jobs on a shared runner do not contend for one address.
#
# What this script does NOT do is claim the intermittent is fixed. The underlying cause is still
# unknown; the point is that the next occurrence will name its own cause in the job log.
#
# Usage:
#   scripts/install-smoke-bootstrap.sh <artifact.tar.gz> [--prefix DIR]
#   scripts/install-smoke-bootstrap.sh --self-test
#
# Env: CI_JOB_ID (seeds the port; optional), JACK_SMOKE_PORT (explicit port override)
# Exit: 0 success; 70 the local registry server did not come up; 1 any other failure.

set -u

PROG=install-smoke
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)

# #387: `bootstrap.sh` now REFUSES an artifact it cannot verify on the network path, so this
# harness must serve a SIGNED artifact or it would measure a refusal instead of an install.
# CI holds no release secret — signing uses the committed TEST-ONLY fixture keypair the Rust
# updater tests already ship, and the copy of `bootstrap.sh` this harness runs has its
# `RELEASE_PUBKEY` literal swapped to the matching fixture pubkey. The shipped script's literal
# is never edited here, and there is no environment override for the key (which would be a
# bypass of exactly the check #387 adds).
FIXTURE_KEY="$REPO_ROOT/crates/jack-cli/tests/fixtures/update/jack-update-fixture.key"
FIXTURE_PUB="$REPO_ROOT/crates/jack-cli/tests/fixtures/update/jack-update-fixture.pub"
SIGNER="$SCRIPT_DIR/minisign-fixture-sign.py"

# sign_artifact <artifact> <out.minisig> — a real pre-hashed minisign signature (ED), stdlib only.
sign_artifact() {
    python3 "$SIGNER" "$FIXTURE_KEY" "$1" "$2" \
        || die "could not sign $1 with the fixture key — nothing verifiable to install"
}

# bootstrap_under_test <dir> — write a copy of bootstrap.sh whose RELEASE_PUBKEY literal is the
# fixture pubkey, and print its path. The swap is a LITERAL replacement of the shipped constant;
# the signed artifact and the key are a matched pair, so a verification that always passes (or
# always fails) is not possible.
bootstrap_under_test() {
    local dir="$1" pub copy
    pub=$(sed -n '2p' "$FIXTURE_PUB" | tr -d '[:space:]')
    [ -n "$pub" ] || die "the fixture pubkey file has no key line: $FIXTURE_PUB"
    copy="$dir/bootstrap-under-test.sh"
    sed -E "s|^RELEASE_PUBKEY=\"[^\"]*\"|RELEASE_PUBKEY=\"$pub\"|" "$REPO_ROOT/bootstrap.sh" > "$copy"
    grep -q "RELEASE_PUBKEY=\"$pub\"" "$copy" \
        || die "could not swap RELEASE_PUBKEY in the bootstrap.sh copy (the literal moved?)"
    printf '%s' "$copy"
}

# seed_port — a port unlikely to collide across jobs, still overridable for local runs.
seed_port() {
    if [ -n "${JACK_SMOKE_PORT:-}" ]; then
        printf '%s' "$JACK_SMOKE_PORT"
    else
        printf '%s' "$(( 20000 + ( ${CI_JOB_ID:-$$} % 20000 ) ))"
    fi
}

# serve_and_install <artifact> <prefix> — the whole network-facing path. Runs from $REPO_ROOT so
# the real `bootstrap.sh` is the subject under test.
serve_and_install() {
    art=$1
    prefix=$2

    [ -f "$art" ] || die "artifact not found: $art"

    tag=$(basename -- "$art" | sed -E 's/^jack-(.*)-linux-x64\.tar\.gz$/\1/')
    [ "$tag" != "$(basename -- "$art")" ] || die "cannot derive <tag> from artifact name: $art"

    port=$(seed_port)
    root=$(mktemp -d)
    log=$(mktemp)
    srv=""

    cleanup() {
        if [ -n "$srv" ] && kill -0 "$srv" 2>/dev/null; then
            kill "$srv" 2>/dev/null || true
            wait "$srv" 2>/dev/null || true
        fi
        rm -rf "$root" "$log"
    }
    trap cleanup EXIT INT TERM

    mkdir -p "$root/jack/$tag"
    cp "$art" "$root/jack/$tag/"
    if [ -f "$art.sha256" ]; then cp "$art.sha256" "$root/jack/$tag/"; fi
    # #387: the network path now requires a `.minisig`. Sign the staged copy with the fixture key
    # so the served layout is exactly what a real release publishes (tarball + .sha256 + .minisig).
    sign_artifact "$root/jack/$tag/$(basename -- "$art")" \
        "$root/jack/$tag/$(basename -- "$art").minisig"
    boot=$(bootstrap_under_test "$root")
    served="jack/$tag/$(basename -- "$art")"

    # Output CAPTURED, never discarded — a bind error or traceback must survive to be printed.
    python3 -m http.server "$port" --directory "$root" >"$log" 2>&1 &
    srv=$!

    # Poll for readiness instead of `sleep 1`: 60 x 0.25s ~= 15s.
    ready=0
    i=0
    while [ "$i" -lt 60 ]; do
        if command -v curl >/dev/null 2>&1; then
            if curl -fsS -o /dev/null "http://127.0.0.1:$port/$served" 2>/dev/null; then
                ready=1; break
            fi
        elif (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
            ready=1; break
        fi
        # A server that has already exited will never become ready; stop early and report.
        if ! kill -0 "$srv" 2>/dev/null; then break; fi
        i=$(( i + 1 ))
        sleep 0.25
    done

    if [ "$ready" -ne 1 ]; then
        say "the local registry server did not come up"
        say "  port $port, directory $root; server output follows:"
        sed 's/^/  | /' "$log" >&2 2>/dev/null || true
        exit 70
    fi

    say "local registry up on 127.0.0.1:$port serving jack/$tag"

    if ! env -i PATH=/usr/bin:/bin HOME="$BOOT_TMP" sh "$boot" \
            --base-url "http://127.0.0.1:$port/jack" --version "$tag" --prefix "$prefix"; then
        say "bootstrap.sh failed against the (live) local registry; server output follows:"
        sed 's/^/  | /' "$log" >&2 2>/dev/null || true
        exit 1
    fi
    if ! env -i PATH=/usr/bin:/bin HOME="$BOOT_TMP" "$prefix/bin/jack" --version; then
        say "the installed binary did not run: $prefix/bin/jack --version"
        exit 1
    fi
    say "bootstrap.sh fetched+verified+installed the published-layout artifact"
}

# ---------------------------------------------------------------------------------------
# --self-test: exercise the positive flow and the DEAD-SERVER flow on a fabricated artifact,
# so CI proves the readiness/observability logic is not vacuous. No network beyond loopback.
# ---------------------------------------------------------------------------------------
self_test() {
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT INT TERM

    mkdir -p "$tmp/tree"
    cat > "$tmp/tree/install.sh" <<'STUB'
#!/bin/sh
set -eu
PREFIX="${HOME:-/root}/.local"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)   PREFIX=$2; shift 2 ;;
        --prefix=*) PREFIX=${1#*=}; shift ;;
        *)          shift ;;
    esac
done
mkdir -p "$PREFIX/bin"
cat > "$PREFIX/bin/jack" <<'JEOF'
#!/bin/sh
echo "jack self-test 0.0.0-selftest"
JEOF
chmod +x "$PREFIX/bin/jack"
STUB
    chmod +x "$tmp/tree/install.sh"
    art="$tmp/jack-v0.0.0-selftest-linux-x64.tar.gz"
    tar -czf "$art" -C "$tmp/tree" .
    ( cd "$tmp" && sha256sum "$(basename -- "$art")" > "$(basename -- "$art").sha256" )

    # Positive: the server comes up and the real bootstrap.sh installs from it.
    pfx="$tmp/prefix"
    if ! "$SCRIPT_DIR/$(basename -- "$0")" "$art" --prefix "$pfx" >"$tmp/pos.log" 2>&1; then
        say "self-test FAIL: positive flow exited non-zero"
        sed 's/^/  | /' "$tmp/pos.log" >&2
        exit 1
    fi
    [ -x "$pfx/bin/jack" ] || { say "self-test FAIL: positive flow installed no binary"; exit 1; }
    say "self-test: positive flow OK (server up, bootstrap install ran)"

    # Negative: hold the target port so python cannot bind; the script must exit 70 with the
    # distinct message AND the captured server output (the "Address already in use" line).
    busy=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')
    python3 -c 'import socket,sys,time
s=socket.socket(); s.bind(("127.0.0.1",int(sys.argv[1]))); s.listen(1); time.sleep(30)' "$busy" &
    holder=$!
    sleep 0.5
    JACK_SMOKE_PORT=$busy "$SCRIPT_DIR/$(basename -- "$0")" "$art" --prefix "$tmp/prefix2" \
        >"$tmp/neg.out" 2>&1
    rc=$?
    kill "$holder" 2>/dev/null || true
    wait "$holder" 2>/dev/null || true
    if [ "$rc" -ne 70 ]; then
        say "self-test FAIL: dead server exited $rc, expected 70"
        sed 's/^/  | /' "$tmp/neg.out" >&2
        exit 1
    fi
    if ! grep -q "the local registry server did not come up" "$tmp/neg.out"; then
        say "self-test FAIL: dead server did not print the distinct message"
        sed 's/^/  | /' "$tmp/neg.out" >&2
        exit 1
    fi
    if ! grep -qi "Address already in use" "$tmp/neg.out"; then
        say "self-test FAIL: dead server's captured output was not echoed (cause suppressed)"
        sed 's/^/  | /' "$tmp/neg.out" >&2
        exit 1
    fi
    say "self-test: dead server OK (exit 70, distinct message, captured cause echoed)"
    say "self-test: PASS"
}

if [ "${1:-}" = "--self-test" ]; then
    self_test
    exit 0
fi

art="${1:-}"
[ -n "$art" ] || die "usage: $0 <artifact.tar.gz> [--prefix DIR] | --self-test"
shift
# #644: honour TMPDIR. On hosts where `/tmp` IS the root filesystem, a bootstrap smoke that
# installs under a literal `/tmp/jack-boot` puts the whole installed tree on the partition that
# fills. `${TMPDIR:-/tmp}` is the deliberate fallback, not a hard-coded path.
BOOT_TMP="${TMPDIR:-/tmp}"
prefix="$BOOT_TMP/jack-boot"
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)   prefix="${2:?--prefix needs a value}"; shift 2 ;;
        --prefix=*) prefix="${1#*=}"; shift ;;
        *)          die "unknown argument '$1'" ;;
    esac
done

# Run from the repo root so `./bootstrap.sh` (the subject under test) resolves.
cd "$REPO_ROOT" || die "cannot cd to repo root: $REPO_ROOT"
serve_and_install "$art" "$prefix"
