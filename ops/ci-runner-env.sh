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

# --- x86_64 emulation: a PROVISIONED HOST PREREQUISITE (#709 round 5) ------------------------
# `build` emits an `x86_64-unknown-linux-musl` artifact (see its comment: the artifact stays
# x86_64 on purpose, one artifact for every install target), and the artifact jobs then EXECUTE
# it — `jack --version`, `install.sh`'s smoke, `jack-hunch`, the conformance probes. But every
# self-hosted runner here is an ARM64 Jetson, so without a qemu-x86_64 binfmt handler the kernel
# cannot run that binary at all: run 47683887922 died across ~15 jobs with
# `OSError: [Errno 8] Exec format error` and `Syntax error: "(" unexpected` (the shell reporting
# through a binary it had already failed to exec), each job naming its own symptom and none
# naming the shared cause.
#
# A cross-COMPILED artifact is not proof of cross-RUNNABLE, and only this step knows both.
#
# The handler is a PROPERTY OF THE HOST, not of the job: these ARM64 runners are provisioned
# with it once, by hand, and CI never changes the host as root. So this step only CHECKS for it
# — no registration into /proc, no package manager — and when the handler is absent it names the
# one-time provisioning command for a human instead of running it. Prerequisite page:
# docs/ci/709-x86_64-emulation-prerequisite.md.
#
# FATAL ONLY WHERE IT MATTERS, and the workspace says where that is. A job that never touches the
# artifact (lint, docs, most unit tests) must not go red for emulation, so an unprovisioned host is
# only a warning there. But an artifact job comes back later reporting `Exec format error` from
# some line in its own script — the symptom, three steps after the cause — and the run reads as an
# unrelated breakage. This step already knows the cause; it must be allowed to say it.
#
# The evidence is already on disk: every artifact job's `fetch the build artifact` step runs BEFORE
# this one, so the tarball is present exactly when the job is about to exec a binary it cannot run.
# No job gained a step and no marker file is threaded between them.
#
# ABSENT IS NOT THE SAME AS MISSING. If the job fetched the `build-artifacts` artifact and it holds
# no `jack-*-linux-x64.tar.gz`, the artifact job's own `<job> produced no artifact` message is the
# true one and this step stays quiet — naming emulation there would be a wrong cause.
if [ "$(uname -m)" = "aarch64" ]; then
    if [ -f /proc/sys/fs/binfmt_misc/qemu-x86_64 ]; then
        echo "runner-env: x86_64 emulation registered"
    elif [ -d "$GITHUB_WORKSPACE/dist" ] \
        && compgen -G "$GITHUB_WORKSPACE/dist/*-linux-x64.tar.gz" >/dev/null; then
        # This job has the x86_64 artifact in hand and will exec it: say the cause, once, and stop
        # here rather than letting it die at a later line with the symptom alone.
        echo "runner-env: NO x86_64 EMULATION — this ARM64 runner has no qemu-x86_64 binfmt handler, so build's x86_64-unknown-linux-musl artifact cannot be exec'd here. Provision this host ONCE by hand: sudo apt-get install -y qemu-user-static" >&2
        echo "runner-env: FAILING this job here, because it fetched that artifact and would exec it." >&2
        exit 1
    else
        echo "runner-env: NO x86_64 EMULATION — this ARM64 runner has no qemu-x86_64 binfmt handler, so build's x86_64-unknown-linux-musl artifact cannot be exec'd here. Provision this host ONCE by hand: sudo apt-get install -y qemu-user-static" >&2
        echo "runner-env: not fatal for this job — it fetched no x86_64 artifact." >&2
    fi
fi
