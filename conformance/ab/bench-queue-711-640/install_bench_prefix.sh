#!/usr/bin/env bash
# Install a CI-built jack bundle into a PREFIX on the bench host, then prove it with the bundle's
# own pin and health checks (#728).
#
# Why this exists:
#   The #711/#640 bench queue used to bind-mount one binary at /usr/local/bin/jack. The valid #698
#   run did not: it installed the CI linux-x64 bundle into a prefix inside a linux/amd64 container,
#   so `jack` sat beside `sage-gui` (the managed memory node) and `hunch.pyz` (the library judge),
#   and bundle-pin-check / bundle-health-check passed against that tree. With only the binary both
#   arms run without a node and without a judge -- not production, and not comparable to #698,
#   because the companion's S2 memory duty and the verify gate both touch memory.
#
#   This script reproduces the #698 install the supervisor can run without hand steps. It is the
#   "install the main build into a prefix" step the queue's render_jobs.py then mounts.
#
# What it does, in order:
#   1. obtain the bundle (a local tarball, a URL, or a CI job id to fetch with glab/curl);
#   2. verify its .sha256 sidecar when one came with it, and refuse on a mismatch;
#   3. run the bundle's OWN install.sh inside a linux/amd64 container with the prefix bind-mounted
#      at /usr/local -- the adapter's INSTALL_PREFIX (bench/tbench2-adapter/jack_agent.py:112);
#   4. run bundle-pin-check.sh and bundle-health-check.sh against that prefix, IN the container,
#      so a bundle that installed but cannot answer is caught here rather than at trial time;
#   5. prove on the HOST that the prefix is a mountable tree (bin/jack + bin/sage-gui readable).
#
# Usage (on the bench host; this is the only host where the prefix lives):
#   scripts/install_bench_prefix.sh --bundle ~/Downloads/jack-0.2.0-linux-x64.tar.gz \
#                                   --prefix ~/jack592/prefix-<sha256>
#   scripts/install_bench_prefix.sh --ci-job 304765 --prefix ~/jack592/prefix-<sha256>
#   scripts/install_bench_prefix.sh --url https://.../jack-0.2.0-linux-x64.tar.gz --prefix DIR
#
# Env: DOCKER (default docker), JACK_BUNDLE_PLATFORM (default: the HOST arch)
# Exit: 0 prefix installed and both checks passed; 1 a named step failed; 2 usage.
set -euo pipefail

PROG=install_bench_prefix
say()  { printf '%s: %s\n' "$PROG" "$*" >&2; }
die()  { printf '%s: %s\n' "$PROG" "$*" >&2; exit 2; }

DOCKER="${DOCKER:-docker}"
# #815: the platform used to be pinned to linux/amd64 whatever the host was. On an arm64 mac that
# ran the install in an emulated amd64 container while the CI bundle was linux-arm64, so the
# bundle's own bundled CPython could not be exec'd: `-x` passed, `exec` died ENOEXEC, `sh` reported
# the corpse as "not found", and the judge child exited non-zero on EVERY call -- 112 trials of a
# benchmark with no verdict came from this one default. Follow the host unless told otherwise; a
# JACK_BUNDLE_PLATFORM still wins, so a deliberately cross-built bundle can be pinned.
host_platform() {
    case "$(uname -m)" in
        arm64|aarch64) printf 'linux/arm64' ;;
        x86_64|amd64)  printf 'linux/amd64' ;;
        *)             printf 'linux/amd64' ;;
    esac
}
PLATFORM="${JACK_BUNDLE_PLATFORM:-$(host_platform)}"
BUNDLE=""; URL=""; CI_JOB=""; PREFIX=""; KEEP=0
STATE=""; MAIN_SHA=""

usage() {
    sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --bundle)   [ $# -ge 2 ] || die "--bundle needs a path"; BUNDLE=$2; shift 2 ;;
        --bundle=*) BUNDLE=${1#*=}; shift ;;
        --url)      [ $# -ge 2 ] || die "--url needs a URL"; URL=$2; shift 2 ;;
        --url=*)    URL=${1#*=}; shift ;;
        --ci-job)   [ $# -ge 2 ] || die "--ci-job needs a job id"; CI_JOB=$2; shift 2 ;;
        --ci-job=*) CI_JOB=${1#*=}; shift ;;
        --prefix)   [ $# -ge 2 ] || die "--prefix needs a directory"; PREFIX=$2; shift 2 ;;
        --prefix=*) PREFIX=${1#*=}; shift ;;
        --state)    [ $# -ge 2 ] || die "--state needs a directory"; STATE=$2; shift 2 ;;
        --state=*)  STATE=${1#*=}; shift ;;
        --main-sha) [ $# -ge 2 ] || die "--main-sha needs a commit id"; MAIN_SHA=$2; shift 2 ;;
        --main-sha=*) MAIN_SHA=${1#*=}; shift ;;
        --keep)     KEEP=1; shift ;;
        -h|--help)  usage ;;
        *)          die "unknown argument '$1'" ;;
    esac
done

[ -n "$PREFIX" ] || die "--prefix is required (the directory render_jobs.py will mount)"
command -v "$DOCKER" >/dev/null 2>&1 || die "no '$DOCKER' on PATH -- the bundle is linux/amd64 and must install in a container"
[ -n "$BUNDLE$URL$CI_JOB" ] || die "give one of --bundle, --url or --ci-job"

work="$(mktemp -d "${TMPDIR:-/tmp}/jack-prefix.XXXXXX")"
cleanup() { [ "$KEEP" -eq 1 ] || rm -rf "$work"; }
trap cleanup EXIT

# --- 1. obtain the bundle ------------------------------------------------------------------
tarball=""
if [ -n "$BUNDLE" ]; then
    [ -f "$BUNDLE" ] || die "--bundle: no file at $BUNDLE"
    tarball="$BUNDLE"
elif [ -n "$URL" ]; then
    tarball="$work/bundle.tar.gz"
    say "fetching $URL"
    curl -LsSf "$URL" -o "$tarball" || die "--url: download failed"
elif [ -n "$CI_JOB" ]; then
    # The CI `build` job publishes one artifact. `glab` is preferred because it carries the token;
    # curl with a bare-url fallback keeps this usable on a host without glab.
    tarball="$work/bundle.tar.gz"
    say "fetching artifacts for CI job $CI_JOB"
    if command -v glab >/dev/null 2>&1; then
        glab api "projects/13/jobs/$CI_JOB/artifacts" > "$work/artifacts.zip" 2>/dev/null ||
            die "--ci-job: glab could not fetch job $CI_JOB"
        ( cd "$work" && unzip -qo artifacts.zip ) || die "--ci-job: could not unzip the artifact"
        found="$(find "$work" -maxdepth 2 -name 'jack-*-linux-x64.tar.gz' | head -1)"
        [ -n "$found" ] || die "--ci-job: the artifact carries no jack-*-linux-x64.tar.gz"
        tarball="$found"
    else
        die "--ci-job: glab is not installed; use --url or --bundle instead"
    fi
fi

# --- 2. verify the sidecar when present ----------------------------------------------------
if [ -f "$tarball.sha256" ]; then
    say "verifying $(basename "$tarball") against its .sha256"
    ( cd "$(dirname "$tarball")" && shasum -a 256 -c "$(basename "$tarball").sha256" ) ||
        die "sha256 MISMATCH -- the artifact is not the one its sidecar names"
else
    say "note: no .sha256 sidecar beside $(basename "$tarball"); provenance is unverified"
fi

# --- 3-4. install + prove, inside a linux/amd64 container ----------------------------------
mkdir -p "$PREFIX"
prefix_abs="$(cd "$PREFIX" && pwd)"
say "installing into $prefix_abs (mounted at /usr/local)"

# The container gets the bundle read-only at /bundle and the prefix writable at /usr/local.
# install.sh's own pin checks run as part of the install; the two checks after it are what prove
# the RESULT, which is the #698 acceptance ("bundle-pin-check / bundle-health-check PASS").
"$DOCKER" run --rm \
    --platform "$PLATFORM" \
    -v "$(cd "$(dirname "$tarball")" && pwd)/$(basename "$tarball")":/bundle.tar.gz:ro \
    -v "$prefix_abs":/usr/local \
    -w /tmp \
    debian:bookworm-slim \
    bash -eu -c '
        set -o pipefail
        mkdir -p /tmp/bundle
        tar -xzf /bundle.tar.gz -C /tmp/bundle
        echo "install_bench_prefix: bundle members:"
        ls -1 /tmp/bundle | sed "s/^/  /"
        if [ ! -f /tmp/bundle/install.sh ]; then
            echo "install_bench_prefix: FAIL: the bundle carries no install.sh; it is a'\
' binary-only artifact and cannot produce a PREFIX (#728)" >&2
            exit 1
        fi
        # The two skip knobs match the adapter own install command: no local embedder, no rerank.
        JACK_EMBED_LOCAL=skip JACK_RERANK=skip sh /tmp/bundle/install.sh --prefix /usr/local
        echo "install_bench_prefix: install.sh completed"

        # Pin + health, from the bundle own ops/ copies, against the PREFIX just written.
        rc=0
        if [ -x /tmp/bundle/ops/bundle-pin-check.sh ]; then
            PREFIX=/usr/local bash /tmp/bundle/ops/bundle-pin-check.sh || rc=1
        else
            echo "install_bench_prefix: FAIL: the bundle carries no ops/bundle-pin-check.sh" >&2
            rc=1
        fi
        if [ -x /tmp/bundle/ops/bundle-health-check.sh ]; then
            bash /tmp/bundle/ops/bundle-health-check.sh --prefix /usr/local || rc=1
        else
            echo "install_bench_prefix: FAIL: the bundle carries no ops/bundle-health-check.sh" >&2
            rc=1
        fi
        exit "$rc"
    ' || die "install or a bundle check FAILED inside the container (see above)"

# --- 5. prove the HOST sees a mountable prefix ---------------------------------------------
for rel in bin/jack bin/sage-gui lib/jack/hunch.pyz; do
    if [ ! -e "$prefix_abs/$rel" ]; then
        die "installed prefix is missing $rel -- the mount would be brainless"
    fi
done
say "host prefix is a full bundle tree: bin/jack, bin/sage-gui, lib/jack/hunch.pyz"

# --- 5b. PREFLIGHT the judge (#815) ---------------------------------------------------------
#
# A dead judge is not a visible failure at trial time: the library transport is fail-open, so every
# judged behaviour (done-check, stop-check, verify gate) simply goes quiet and the run still
# reports success. In the 2026-12-04 A/B that meant 112 trials with no verdict, published as if the
# judge had been running. #802 now records `judge_unavailable` per trial, but recording it still
# costs the whole run; this asks the question ONCE, here, before a single task starts.
#
# `--selftest` drives the real archive against its in-process stub, so it proves the child starts,
# the shim resolves an interpreter, and the zipapp runs -- without needing the gateway or a key.
# The layer that killed the field run was exactly this and nothing more: the child never got as far
# as a network call.
say "preflighting the judge child (arm64 host: bundled interpreter must be exec'able)"
# Same platform as the install container: proving the shim in a DIFFERENT architecture than the
# trials use would re-introduce the very mismatch this preflight is here to catch.
#
# RUN IT FROM THE MOUNT THE TRIALS USE (#815). The trials put the judge tree ALONE at
# /opt/jack-judge -- only `bin/jack-hunch`; `lib/jack` stays in the prefix at /usr/local/lib/jack
# (render_jobs.py:410-432 validates just that one file). Testing `/usr/local/bin/jack-hunch` asks
# the question about a layout the trials never use: there `lib` IS a sibling, so a payload path
# resolved relative to the shim works, and the 2026-12-04 run passed this preflight while every
# trial child died with `can't open file .../bin/../lib/jack/hunch.pyz`. Reproduce the real split
# here or the same false pass returns.
if ! "$DOCKER" run --rm --platform "$PLATFORM" \
        -v "$prefix_abs":/usr/local:ro \
        -v "$prefix_abs/bin/jack-hunch":/opt/jack-judge/bin/jack-hunch:ro \
        --entrypoint /opt/jack-judge/bin/jack-hunch \
        debian:bookworm-slim --selftest 2>&1 | tail -5; then
    die "the judge child cannot answer in a $PLATFORM container -- the run would be JUDGE-LESS \
on every trial (see the child's own words above; #815)"
fi
say "judge child answers its selftest from the /opt/jack-judge mount in a $PLATFORM container"
say "PASS: prefix ready at $prefix_abs"

# --- 6. record the pin + health result, for the queue launcher to compare -------------------
#
# The two checks above passed, but a pass that exists only in this terminal scrollback cannot be
# compared to anything later. `queue_manifest.py:check_prefix` reads THIS file and refuses the
# queue unless it says the pin and health checks passed AND that the bundle was built from the sha
# the queue was told (#562). Without a record, the launcher has no way to tell a prefix built from
# an older main -- health-check green, quietly compared against a newer task list -- from a correct
# one. So: write it always, and let the launcher be the thing that judges it.
if [ -n "$STATE" ]; then
    [ -n "$MAIN_SHA" ] || die "--state given without --main-sha: a record with no pin is not a pin"
    mkdir -p "$STATE"
    bundle_sha="$(shasum -a 256 "$tarball" | awk '{print $1}')"
    cat > "$STATE/prefix.json" <<JSON
{
  "prefix": "$prefix_abs",
  "main_sha": "$MAIN_SHA",
  "bundle_sha256": "$bundle_sha",
  "bundle_file": "$(basename "$tarball")",
  "pin_ok": true,
  "health_ok": true,
  "at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
}
JSON
    say "wrote $STATE/prefix.json (main_sha=$MAIN_SHA)"
else
    say "note: no --state, so no prefix record was written; queue_run.sh will refuse without one"
fi

say "next: python3 conformance/ab/bench-queue-711-640/render_jobs.py --prefix $prefix_abs --jobs-dir <jobs> --out <out>"
