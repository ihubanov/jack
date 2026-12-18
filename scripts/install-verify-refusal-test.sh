#!/usr/bin/env bash
# install-verify-refusal-test: the NETWORK install path must REFUSE an artifact it cannot verify (#387).
#
# Stages mock release directories over loopback, each holding a VALID, unpackable tarball, and runs
# the operator-facing installer against them on the network path (the `--version ${TAG}` + base-URL
# path, not `--from <path>`). Two arms, so neither check can hide behind the other:
#
#   no-digest       no `.sha256` and no `.minisig` beside the tarball
#                   -> must refuse, naming the digest
#   wrong-signer    a CORRECT `.sha256` (so the digest check passes) and a `.minisig` that is a
#                   real signature by the committed TEST fixture key — not the release key
#                   -> must refuse, naming the signature. This is the arm that proves the
#                      signature check itself is wired and rejects: with only the first arm a
#                      broken signature check would still show a refusal, from the digest.
#
# Before the #387 fix `install.sh` and `bootstrap.sh` printed "no .sha256 alongside artifact —
# skipping checksum" and installed the artifact anyway (exit 0). This asserts the opposite: the
# installer exits non-zero and names the reason. Because the staged tarball is REAL, the pre-fix
# installer succeeds — so this test cannot pass by the tarball being malformed.
#
# Usage:
#   scripts/install-verify-refusal-test.sh [install.sh|bootstrap.sh]
#
# Env: JACK_SMOKE_PORT (explicit port), CI_JOB_ID (seeds the port)
# Exit: 0 both arms refused; 1 an arm did not; 70 the loopback server did not come up.

set -u

PROG=install-verify-refusal
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
die() { say "$1"; exit "${2:-1}"; }

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)

installer=${1:-install.sh}
FIXTURE_KEY="$REPO_ROOT/crates/jack-cli/tests/fixtures/update/jack-update-fixture.key"
SIGNER="$SCRIPT_DIR/minisign-fixture-sign.py"

# seed_port — a port unlikely to collide across jobs, still overridable for local runs.
if [ -n "${JACK_SMOKE_PORT:-}" ]; then
    port=$JACK_SMOKE_PORT
else
    port=$(( 24000 + ( ${CI_JOB_ID:-$$} % 20000 ) ))
fi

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

[ -f "$REPO_ROOT/$installer" ] || die "no such installer: $installer"

# check_key_pin — the three installers must carry the SAME release key the updater compiles in, so
# the two can never drift (#387). Reads crates/jack-cli/src/update.rs as the single source of
# truth rather than comparing the scripts to each other: a script that agrees with its siblings
# but not with update.rs would verify releases that `jack --update` itself refuses.
check_key_pin() {
    local src key f body
    src="$REPO_ROOT/crates/jack-cli/src/update.rs"
    [ -f "$src" ] || die "key-pin: update.rs not found at $src" 70
    key=$(sed -n 's/.*pub const PUBLIC_KEY: &str = "\([^"]*\)".*/\1/p' "$src" | head -1)
    [ -n "$key" ] || die "key-pin: could not read PUBLIC_KEY from $src"
    case "$key" in
        PLACEHOLDER*) die "key-pin: update.rs PUBLIC_KEY is the placeholder — refusing to grade against it" ;;
    esac
    for f in install.sh bootstrap.sh install.ps1; do
        body="$REPO_ROOT/$f"
        [ -f "$body" ] || die "key-pin: $f not found at $body" 70
        grep -qF "$key" "$body" \
            || die "key-pin: $f does not carry update.rs's release key — the installer and the updater would disagree on what a genuine release is (#387)"
        # A key reachable from the environment is a bypass of exactly this check.
        if grep -qE 'RELEASE_PUBKEY="?[$]|\$ReleasePubKey[[:space:]]*=[[:space:]]*\$env' "$body"; then
            die "key-pin: $f takes its release key from the environment — that is a bypass (#387)"
        fi
    done
    say "arm key-pin: OK — install.sh, bootstrap.sh and install.ps1 all carry update.rs's PUBLIC_KEY, as a literal"
}

check_key_pin

# A REAL, unpackable artifact (a stub `jack` beside a stub installer). Staged on its own so each
# arm gets an identical tarball and only the sidecar files differ.
mkdir -p "$root/tree"
cat > "$root/tree/jack" <<'EOF'
#!/bin/sh
echo "jack 0.0.0-red"
EOF
chmod +x "$root/tree/jack"
cat > "$root/tree/install.sh" <<'EOF'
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
cp "$(dirname -- "$0")/jack" "$PREFIX/bin/jack"
chmod +x "$PREFIX/bin/jack"
EOF
chmod +x "$root/tree/install.sh"

# Ask the installer itself which slug it will request on THIS host (`--print-slug` when the script
# offers it; bootstrap.sh hardcodes linux-x64). Staging the wrong slug would make the pre-fix
# installer fail on a 404 instead of succeeding — a vacuous pass.
slug=""
if grep -q -- '--print-slug' "$REPO_ROOT/$installer" 2>/dev/null; then
    slug=$(cd "$REPO_ROOT" && sh "./$installer" --print-slug 2>/dev/null | tr -d '[:space:]') || true
fi
[ -n "$slug" ] || slug=linux-x64

# stage <tag> <with-sha256> <with-fixture-minisig> — print the staged directory's tag.
stage() {
    local tag="$1" with_sha="$2" with_sig="$3" dir art
    dir="$root/$tag"
    mkdir -p "$dir"
    art="jack-$tag-$slug.tar.gz"
    tar -czf "$dir/$art" -C "$root/tree" .
    if [ "$with_sha" = yes ]; then
        ( cd "$dir" && sha256sum "$art" > "$art.sha256" )
    fi
    if [ "$with_sig" = yes ]; then
        python3 "$SIGNER" "$FIXTURE_KEY" "$dir/$art" "$dir/$art.minisig" \
            || die "could not sign the $tag tarball with the fixture key" 70
    fi
}

TAG_NODIGEST=v0.0.0-nodigest
TAG_WRONGSIGNER=v0.0.0-wrongsigner
stage "$TAG_NODIGEST"    no  no
stage "$TAG_WRONGSIGNER" yes yes

python3 -m http.server "$port" --directory "$root" >"$log" 2>&1 &
srv=$!

ready=""
for _ in $(seq 1 60); do
    kill -0 "$srv" 2>/dev/null || die "loopback server died before serving: $(cat "$log")" 70
    if python3 - "$port" <<'PY' >/dev/null 2>&1
import sys, urllib.request
urllib.request.urlopen("http://127.0.0.1:%s/" % sys.argv[1], timeout=1).read()
PY
    then ready=1; break; fi
    sleep 0.25
done
[ -n "$ready" ] || die "loopback server did not come up on port $port: $(cat "$log")" 70

base="http://127.0.0.1:$port"

# run_arm <tag> <label> — run the installer on the network path and assert a named refusal.
# Prints the exit code; 0 means the arm FAILED (the installer accepted an unverifiable artifact).
run_arm() {
    local tag="$1" label="$2" out rc prefix
    prefix="$root/prefix-$tag"
    say "arm $label: staged a VALID tarball at $base/$tag/; running $installer --version $tag"
    out=$(
        cd "$REPO_ROOT" \
            && JACK_BASE_URL="$base" BASE_URL="$base" JACK_RELEASE_SOURCE=registry \
                JACK_EMBED_LOCAL=skip JACK_RERANK=skip JACK_SQUIRE_WARM=skip \
                bash "./$installer" --version "$tag" --prefix "$prefix" 2>&1
    )
    rc=$?
    printf '%s\n' "$out" >&2

    if [ "$rc" -eq 0 ]; then
        return 1
    fi
    case "$out" in
        *minisig*|*minisign*|*signature*|*Sign*|*sha256*|*checksum*) ;;
        *)
            say "arm $label: exited $rc but named no verification reason in its output"
            return 1
            ;;
    esac
    # A refusal must not have installed anything: the prefix must hold no binary.
    if [ -x "$prefix/bin/jack" ]; then
        say "arm $label: refused ($rc) but STILL installed $prefix/bin/jack"
        return 1
    fi
    say "arm $label: OK — $installer refused the unverifiable artifact (exit $rc)"
    return 0
}

fail=0
run_arm "$TAG_NODIGEST" "no-digest" || fail=1
run_arm "$TAG_WRONGSIGNER" "wrong-signer" || fail=1

if [ "$fail" -ne 0 ]; then
    die "REFUSED-TEST FAILED: $installer installed an artifact it could not verify"
fi

say "OK: $installer refused both unverifiable artifacts (no digest; signature by a non-release key)"
