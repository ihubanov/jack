#!/usr/bin/env bash
# REMOVED on purpose — GitLab is retired, GitHub is the only forge now (#215).
#
# This used to be the ONE way a Jack lane opened an MR: it POSTed to GitLab, then GET-fed the MR
# back and refused to report success unless the `by-jack` label was really stored. Both halves
# still matter, so the replacement is not "call gh instead" but the same two steps:
#
#   gh pr create --base main --title "Relates to #N: what changed" --body-file /tmp/pr-body.md \
#                --label by-jack
#   gh pr view <number> --json labels --jq '.labels[].name'      # must print by-jack
#
# The read-back is what proves the label landed. `gh pr create` exits 0 even when the label did
# not stick, so trusting the exit code reintroduces exactly the silent failure this script was
# written for after 2026-11-18.
#
# WHY A HARD FAIL rather than a shim. A shim would have to re-parse `--source-branch`,
# `--description-file`, `--target-branch` and `--project`, and would then be a second
# near-copy of a command that is already one line — two ways to do one thing, drifting. Failing
# loudly means a lane with `ops/mr-create.sh` in muscle memory is told, once, at the moment it
# matters, instead of silently opening a PR nobody labelled.
#
# Exit code 78 (EX_CONFIG) — a distinct code, so a caller can tell "this tool is retired" from
# any failure of the thing it now names.
set -euo pipefail

cat >&2 <<'EOF'
mr-create: retired — GitLab is gone, this opens no MR (exit 78).

Open the PR with gh, and prove the label with a read-back:

  gh pr create --base main --title "Relates to #N: <what changed>" \
               --body-file /tmp/pr-body.md --label by-jack
  gh pr view <number> --json labels --jq '.labels[].name'

The read-back must print `by-jack`. Quote it when you report the PR open — `gh pr create` exits 0
even when the label does not stick, so its exit code is not evidence. Empty read-back:
`gh pr edit <number> --add-label by-jack`, then read it back again.

Use `Relates to #N` in title, body and commits; never `Closes #N`. Push once. Do not merge.
EOF
exit 78
