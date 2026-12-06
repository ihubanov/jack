#!/usr/bin/env bash
# Point cargo at the runner's SHARED cache dirs, never inside the job workspace (#709 item 5).
#
# WHY: the self-hosted runner WIPES the workspace after every job, so a `$GITHUB_WORKSPACE/.cargo`
# registry and a workspace `target/` are thrown away each time and every job re-downloads the
# whole registry. Both live under $RUNNER_ROOT/cache instead, which the runner's housekeeping
# hooks own and prune (see gh-housekeep.sh on the host: cargo-home is capped by size, target is
# dropped when stale or over cap), and which survives the wipe.
#
# HOW THE PATHS REACH THE JOB: `RUNNER_ROOT` is in the runner's .env, so it is in every step's
# environment — but GitHub does not expand `$VAR` inside a workflow `env:` block, so
# `CARGO_HOME: ${{ env.RUNNER_ROOT }}/...` would resolve to the literal empty string. The values
# are therefore computed here, at step time, and appended to $GITHUB_ENV so every LATER step
# sees them.
#
# THE `target` SYMLINK is load-bearing, not a convenience: about fifty places in this workflow
# (and `scripts/release.sh`'s `target/$TRIPLE/release/jack`) name `$CI_PROJECT_DIR/target` by
# absolute path. Redirecting CARGO_TARGET_DIR away without a link would leave every one of them
# looking at a directory that no longer exists. The link is re-made each job because the
# workspace it sits in is re-created each job.
#
# This is a no-op on a host with no RUNNER_ROOT: cargo then falls back to its own defaults
# (workspace-local), which is the old behaviour rather than a broken one.
set -eu

echo "CI_JOB_STARTED_AT=$(date -u +%Y-%m-%dT%H:%M:%S).000Z" >>"$GITHUB_ENV"

if [ -z "${RUNNER_ROOT:-}" ]; then
    echo "runner-env: RUNNER_ROOT is unset — leaving cargo on workspace-local defaults" >&2
    exit 0
fi

CACHE="$RUNNER_ROOT/cache"
mkdir -p "$CACHE/cargo-home" "$CACHE/target"

{
    echo "CARGO_HOME=$CACHE/cargo-home"
    echo "CARGO_TARGET_DIR=$CACHE/target"
} >>"$GITHUB_ENV"

# The workspace `target` must point at the shared one, so absolute `target/...` paths resolve.
# `-n` keeps a pre-existing link from nesting a second one inside it.
ln -sfn "$CACHE/target" "$GITHUB_WORKSPACE/target"

# --- x86_64 emulation (#709 round 5) ---------------------------------------------------------
# `build` emits an `x86_64-unknown-linux-musl` artifact (see its comment: the artifact stays
# x86_64 on purpose), and the artifact jobs then EXECUTE it — `jack --version`, `install.sh`'s
# smoke, `jack-hunch`, the conformance probes. But every self-hosted runner here is an ARM64
# Jetson, so without a binfmt handler the kernel cannot run that binary at all: run 47683887922
# died across ~15 jobs with `OSError: [Errno 8] Exec format error` and `Syntax error: "("
# unexpected` (the shell reporting through a binary it had already failed to exec), each job
# naming its own symptom and none naming the shared cause.
#
# A cross-COMPILED artifact is not proof of cross-RUNNABLE, and only this step knows both.
# Deliberately NOT fatal: a job that never touches the artifact (lint, docs, most unit tests)
# must not go red because emulation is absent, so an unregisterable host gets a warning and the
# jobs that do need it fail on their own terms.
if [ "$(uname -m)" = "aarch64" ] && [ -d /proc/sys/fs/binfmt_misc ]; then
    if [ -f /proc/sys/fs/binfmt_misc/qemu-x86_64 ]; then
        echo "runner-env: x86_64 emulation already registered"
    elif command -v qemu-x86_64-static >/dev/null 2>&1; then
        # Register directly: the handler binary is already installed, so this is the cheap path
        # and it needs no package manager round-trip on the hot job path.
        printf '%s\n' \
          ':qemu-x86_64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-x86_64-static:CF' \
          | sudo -n tee /proc/sys/fs/binfmt_misc/register >/dev/null 2>&1 \
          && echo "runner-env: registered x86_64 emulation" \
          || echo "runner-env: WARNING could not register x86_64 emulation" >&2
    elif command -v apt-get >/dev/null 2>&1; then
        # qemu-user-static's postinst does the registration, so installing IS the fix when the
        # handler is missing entirely.
        if sudo -n DEBIAN_FRONTEND=noninteractive apt-get install -y -qq qemu-user-static >/dev/null 2>&1 \
            && [ -f /proc/sys/fs/binfmt_misc/qemu-x86_64 ]; then
            echo "runner-env: installed and registered x86_64 emulation"
        else
            echo "runner-env: WARNING no x86_64 emulation — artifact jobs will fail to exec" >&2
        fi
    else
        echo "runner-env: WARNING no x86_64 emulation — artifact jobs will fail to exec" >&2
    fi
fi
