#!/usr/bin/env bash
# Launch a Jack dev session.
#  - names it (CLAUDE_CODE_SESSION_NAME + --name) so /peers and herdr show the role
#  - gives it its OWN SAGE principal via BEAST_SAGE_ROLE. Without this every session in this
#    folder signs as the default 'orchestrator' (recipeClientFromAppState.ts:72), so all five
#    share ONE signing lane and contend on the fence ("Signing key temporarily held").
#  - attaches to the already-running shared SAGE node instead of booting its own
#    (BEAST_SAGE_AUTOSTART=0) when JACK_SHARED_SAGE=1 and a node is up.
# Usage: ./run-jack-session.sh <session-name>   e.g. ./run-jack-session.sh jack-core
set -euo pipefail
NAME="${1:?usage: ./run-jack-session.sh <session-name>   (e.g. jack-architect, jack-core)}"; shift || true
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CLAUDE_LOCAL_RUN="${CLAUDE_LOCAL_RUN:-$ROOT/../claude-local/run.sh}"

# Worktree isolation (plan section 11): each coding session gets its OWN git worktree so
# five agents never share one working tree and branch. Without this, one session's
# `git checkout -b` switches the branch for everyone and they clobber each other.
# jack-architect intentionally stays in the main tree - it works the board, not the code.
WT="$ROOT/../jack-wt/$NAME"
if [ -d "$WT" ]; then
  cd "$WT"
  export JACK_WORKTREE="$WT"
  # Refuse a legacy `wt/` branch (plan section 11): it is hundreds of commits behind and editing
  # there produces a merge that silently reverts the default branch (it destroyed a commit once).
  # Work on a feature branch under the session's own identity: jack-<role>/<issue>-<slug>.
  _br="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo '')"
  case "$_br" in
    wt/*)
      echo "run-jack-session: REFUSING to start on legacy branch '$_br' (hundreds behind; editing here reverts the default branch)." >&2
      echo "  Branch off the default branch first, e.g.:  git checkout -b $NAME/<issue>-<slug>" >&2
      exit 1 ;;
  esac
fi

export CLAUDE_CODE_SESSION_NAME="$NAME"
export BEAST_SAGE_ROLE="$NAME"          # distinct SAGE principal => own signing lane
export JACK_SESSION="$NAME"
export BEAST_SAGE_MSG_BUS=1
# NORMALIZED on purpose. This used to be "$ROOT/../claude-local", which expands to
# .../tools/jack/../claude-local — a path with `..` still in it. clean-room-guard.sh compares
# it to the tool's path with a literal startswith(), so no real path ever matched and the guard
# was INERT for as long as this line has existed: a session could Read the reference source and
# nothing stopped it. The guard now re-normalizes defensively too, but a hook should not be
# handed a path shape it has to repair. Verified 2026-10-12 by negative control.
export JACK_REFERENCE_TREE="${JACK_REFERENCE_TREE:-$(cd "$ROOT/../claude-local" && pwd)}"

# The #106 redaction externalised the GitLab host out of ops/jack_ops.py. run.sh is a CONSUMER:
# supply GITLAB_API here (derived from the unpublished credential file) so the ops tooling never
# falls back to the placeholder. RULE (plan): every value a redaction externalises must be named
# with its consumer and that consumer proven to still run.
if [ -z "${GITLAB_API:-}" ]; then
  _gl_host="$(grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null | sed 's/^@//' \
              | grep -E 'gitlab|^gl-' | head -1)"
  [ -n "$_gl_host" ] && export GITLAB_API="https://${_gl_host}/api/v4"
fi

# Attach to a shared node if one is already listening (avoids 5x `sage serve`).
if [[ "${JACK_SHARED_SAGE:-1}" == "1" ]] && curl -sf -m 2 http://127.0.0.1:8099/health >/dev/null 2>&1; then
  export BEAST_SAGE_AUTOSTART=0
fi

# Operator decision (2026-10-04): the fleet runs unattended and stalled on permission prompts
# for routine read-only commands. JACK_SKIP_PERMS=0 restores prompting.
# Verified: PreToolUse hooks run BEFORE the permission check (toolExecution.ts:811 vs :937),
# so the clean-room guard and main-protect STILL fire under this flag.
PERM_ARGS=()
if [[ "${JACK_SKIP_PERMS:-1}" == "1" ]]; then
  PERM_ARGS+=(--dangerously-skip-permissions)
fi

# Cross-tree scope: a session in its own worktree still needs the main tree (plan, ops) and its
# siblings (coordination). Those are outside its project root — a gate separate from
# --dangerously-skip-permissions — so without --add-dir each such read stalls.
exec "$CLAUDE_LOCAL_RUN" --beast-sage \
  --plugin-dir "$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev" \
  --name "$NAME" \
  --add-dir "$ROOT" "$ROOT/../jack-wt" \
  "${PERM_ARGS[@]}" \
  "$@"
