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
