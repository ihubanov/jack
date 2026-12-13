#!/usr/bin/env bash
# Launch a Jack dev session.
#
# TWO ARMS (#533), selected PER LANE by JACK_LANE_LAUNCHER:
#   jack          DEFAULT since #49: every lane runs on the JACK BINARY itself — Jack's own
#                 permission flag (#143), the lane's own worktree as cwd,
#                 --name/--plugin-dir/--add-dir, and a trusted workspace (#188). The dogfood
#                 condition this issue is done by ("all dev lanes run on Jack") is met by
#                 default, not only by a launcher that remembers to opt in.
#   claude-local  The pre-#49 invocation, byte-identical to before #533. Stays as the rollback:
#                 one variable moves a lane back, so the flip is reversible by construction
#                 rather than by a cleanup step.
#
# Move ONE lane back onto claude-local (the flag is per invocation, and one invocation is one lane):
#   JACK_LANE_LAUNCHER=claude-local ./run-jack-session.sh jack-core
#
# Dry run - print the fully resolved command and exit WITHOUT executing it (no model turn, no
# network, no terminal):
#   JACK_LAUNCH_DRY_RUN=1 ./run-jack-session.sh jack-core
# Offline self-check of BOTH arms through that same dry run (runs in CI, see .gitlab-ci.yml):
#   ./run-jack-session.sh --self-test
#
#  - names it (CLAUDE_CODE_SESSION_NAME + --name) so /peers and herdr show the role
#  - gives it its OWN SAGE principal via JACK_SAGE_ROLE. Without this every session in this
#    folder signs as the default 'orchestrator' (recipeClientFromAppState.ts:72), so all five
#    share ONE signing lane and contend on the fence ("Signing key temporarily held").
#  - attaches to the already-running shared SAGE node instead of booting its own
#    (BEAST_SAGE_AUTOSTART=0) when JACK_SHARED_SAGE=1 and a node is up. *** claude-local arm
#    only: BEAST_SAGE_* is a claude-local-only env family and must not leak into the Jack arm.
# Usage: ./run-jack-session.sh <session-name>   e.g. ./run-jack-session.sh jack-core
set -euo pipefail

SELF="${BASH_SOURCE[0]}"
ROOT="$(cd "$(dirname "$SELF")" && pwd)"
SELF="$ROOT/$(basename "$SELF")"

# #538: the worktree FAMILY is the directory that HOLDS the lane worktrees. `$ROOT/../jack-wt`
# is only correct when this script runs from the main tree. Run from a sibling worktree (e.g.
# jack-wt/jack-main-ro, which carries its own copy) and that expression becomes
# jack-wt/jack-wt/<name> - a directory that does not exist, so the lane silently ran in the
# sibling tree instead (the shared-tree clobber the isolation note below exists to prevent).
# Derive it structurally instead of repeating a fixed relative path: if ROOT already sits inside
# a directory named `jack-wt`, that directory IS the family; otherwise it is the main tree's
# sibling `jack-wt`. No machine-specific path is hard-coded, and nothing here touches the disk.
_parent="$(dirname "$ROOT")"
if [[ "$(basename "$_parent")" == "jack-wt" ]]; then
  WT_FAMILY="$_parent"
else
  WT_FAMILY="$_parent/jack-wt"
fi

# ---------------------------------------------------------------------------------------------
# #533 item 3: the launcher's own offline assertion. Drives BOTH arms through the SAME dry run -
# opt-in unset, then opt-in set for the same lane name - and exits non-zero unless each resolves
# to its expected shape. No model turn, no network, no terminal, no worktree: it only exercises
# argument resolution, so it is safe in CI and costs nothing.
# ---------------------------------------------------------------------------------------------
if [[ "${1:-}" == "--self-test" ]]; then
  shift
  checks=0
  failures=0
  ok()   { checks=$((checks + 1)); printf 'self-test ok   %s\n' "$1"; }
  fail() { checks=$((checks + 1)); failures=$((failures + 1)); printf 'self-test FAIL %s\n' "$1" >&2; }
  # Substring assertions over the dry-run text. A shape check must be able to FAIL, so each arm
  # is asserted for what it MUST carry and for what it must NOT.
  has()   { case "$2" in *"$3"*) ok "$1" ;; *) fail "$1 (missing: $3)" ;; esac; }
  lacks() { case "$2" in *"$3"*) fail "$1 (unexpected: $3)" ;; *) ok "$1" ;; esac; }

  lane='zz-self-test-lane'
  other='zz-self-test-other-lane'
  # A fixed binary path, so the expected first token does not depend on what PATH holds.
  test_bin='/nonexistent/self-test/jack'

  # #538: every invocation below runs a COPY of this script placed in a throwaway tree that
  # mirrors the real layout, so the worktree assertions need no real Jack build and cannot touch
  # a real lane checkout:
  #   <tmp>/tools/jack/                    <- main tree (this script's copy)
  #   <tmp>/tools/jack-wt/<lane>, <other>  <- the worktree family (real directories)
  #   <tmp>/tools/jack-wt/jack-sibling/    <- a sibling worktree (this script's copy)
  # `cd ... && pwd` normalizes the temp root so `# cwd:` matches on macOS too (/private/var).
  tmp="$(cd "$(mktemp -d)" && pwd)"
  trap 'rm -rf "$tmp"' EXIT
  family="$tmp/tools/jack-wt"
  main_root="$tmp/tools/jack"
  sibling_root="$family/jack-sibling"
  mkdir -p "$main_root" "$sibling_root" "$family/$lane" "$family/$other"
  cp "$SELF" "$main_root/run-jack-session.sh"
  cp "$SELF" "$sibling_root/run-jack-session.sh"
  launcher="$main_root/run-jack-session.sh"

  # #49: the DEFAULT arm is now Jack. `JACK_LANE_LAUNCHER=` (empty) and a bare invocation both
  # resolve to it, so "closed by default" is asserted rather than assumed.
  default_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_LANE_LAUNCHER= JACK_BIN="$test_bin" bash "$launcher" "$lane")"
  jack_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_LANE_LAUNCHER=jack JACK_BIN="$test_bin" bash "$launcher" "$lane")"
  claude_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_LANE_LAUNCHER=claude-local bash "$launcher" "$lane")"
  other_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_BIN="$test_bin" bash "$launcher" "$other")"

  # --- default arm: Jack, and indistinguishable from asking for Jack by name ---------------------
  if [[ "$default_out" == "$jack_out" ]]; then
    ok 'a bare invocation resolves to the Jack arm (the #49 default)'
  else
    fail 'a bare invocation resolves to the Jack arm (the #49 default)'
  fi
  has   'default arm resolves the Jack binary'         "$default_out" "$test_bin"
  has   'default arm carries Jack permission flag'     "$default_out" '--no-guardrails'
  has   'default arm trusts the workspace first'       "$default_out" '# pre:'
  lacks 'default arm carries no --beast-sage'          "$default_out" '--beast-sage'
  lacks 'default arm carries no --dangerously-skip-permissions' "$default_out" '--dangerously-skip-permissions'
  lacks 'default arm leaks no CLAUDE_CODE_SESSION_NAME' "$default_out" 'CLAUDE_CODE_SESSION_NAME'
  has   'a second lane with no variable is Jack too'   "$other_out" '--no-guardrails'

  # --- jack arm: Jack's own surface -------------------------------------------------------------
  has   'jack arm resolves the Jack binary'            "$jack_out" "$test_bin"
  has   'jack arm carries Jack permission flag'        "$jack_out" '--no-guardrails'
  has   'jack arm carries --name'                      "$jack_out" '--name'
  has   'jack arm carries --plugin-dir'                "$jack_out" '--plugin-dir'
  has   'jack arm carries --add-dir'                   "$jack_out" '--add-dir'
  has   'jack arm trusts the workspace first'          "$jack_out" '# pre:'
  lacks 'jack arm carries no --beast-sage'             "$jack_out" '--beast-sage'
  lacks 'jack arm carries no --dangerously-skip-permissions' "$jack_out" '--dangerously-skip-permissions'
  lacks 'jack arm leaks no CLAUDE_CODE_SESSION_NAME'   "$jack_out" 'CLAUDE_CODE_SESSION_NAME'
  lacks 'jack arm leaks no BEAST_SAGE_*'               "$jack_out" 'BEAST_SAGE_'

  # --- claude-local arm: still reachable, so the flip is reversible ------------------------------
  has   'claude-local rollback resolves the claude-local runner' "$claude_out" 'claude-local/run.sh'
  has   'claude-local rollback keeps --beast-sage'     "$claude_out" '--beast-sage'
  has   'claude-local rollback keeps --dangerously-skip-permissions' "$claude_out" '--dangerously-skip-permissions'
  has   'claude-local rollback keeps --name/--plugin-dir/--add-dir'  "$claude_out" '--add-dir'
  lacks 'claude-local rollback carries no Jack permission flag' "$claude_out" '--no-guardrails'
  lacks 'claude-local rollback carries no trust pre-step' "$claude_out" '# pre:'
  has   'claude-local rollback keeps the claude-local env family' "$claude_out" 'CLAUDE_CODE_SESSION_NAME'

  # --- the two arms stay distinct ---------------------------------------------------------------
  if [[ "$claude_out" == "$jack_out" ]]; then
    fail 'the two arms resolve to DIFFERENT commands'
  else
    ok 'the two arms resolve to DIFFERENT commands'
  fi

  # --- #538: the lane worktree resolves correctly from BOTH invocation roots -------------------
  # (a) main tree: family is $ROOT/../jack-wt, so the lane must resolve to that same directory.
  # `|| true`: a resolution regression must FAIL a named check below, not abort the harness on
  # `set -e` before the diagnostics print (the missing-lane test in (c) captures status instead).
  main_out="$(JACK_LAUNCH_DRY_RUN=1 bash "$launcher" "$lane" || true)"
  has   'main tree resolves the lane worktree'          "$main_out" "# cwd: $family/$lane"
  lacks 'main tree does not resolve jack-wt/jack-wt'    "$main_out" "$family/jack-wt/"
  # (b) jack-wt/<worktree> checkout: family is $ROOT/.., the SAME directory as (a). This is the
  # #538 defect: the old fixed expression resolved to jack-wt/jack-wt/<name> and ran in place.
  sibling_out="$(JACK_LAUNCH_DRY_RUN=1 bash "$sibling_root/run-jack-session.sh" "$lane" || true)"
  has   'sibling worktree resolves the lane worktree'   "$sibling_out" "# cwd: $family/$lane"
  lacks 'sibling worktree does not resolve jack-wt/jack-wt' "$sibling_out" "$family/jack-wt/"
  # (c) a missing lane worktree must REFUSE, naming the resolved WT and the invocation root -
  # never fall through and run in the invocation directory.
  if missing_err="$(JACK_LAUNCH_DRY_RUN=1 bash "$launcher" 'zz-missing-lane' 2>&1 >/dev/null)"; then
    fail 'missing lane worktree refuses (exit non-zero)'
  else
    ok 'missing lane worktree refuses (exit non-zero)'
  fi
  has   'the refusal names the resolved worktree'       "$missing_err" "$family/zz-missing-lane"
  has   'the refusal names the invocation root'        "$missing_err" "$main_root"
  # (d) --add-dir names the lane's OWN worktree, in BOTH arms and from either root.
  #
  # #574: these assertions used to require `--add-dir <root> <whole-family>`. That scope is what
  # made a broad Grep walk 22 GB of sibling checkouts and their `.cargo-target` caches, so the
  # expected shape is now the narrow one — asserted for what it MUST carry and for the family-wide
  # scope it must NOT. The sibling-lane directory exists in this harness, so a regression back to
  # `$WT_FAMILY` would match the old substring and be caught here.
  jack_main_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_LANE_LAUNCHER=jack JACK_BIN="$test_bin" bash "$launcher" "$lane" || true)"
  jack_sibling_out="$(JACK_LAUNCH_DRY_RUN=1 JACK_LANE_LAUNCHER=jack JACK_BIN="$test_bin" bash "$sibling_root/run-jack-session.sh" "$lane" || true)"
  has   'main tree --add-dir names the lane worktree (claude-local)' "$main_out" "--add-dir $main_root $family/$lane"
  has   'sibling worktree --add-dir names the lane worktree (claude-local)' "$sibling_out" "--add-dir $sibling_root $family/$lane"
  has   'main tree --add-dir names the lane worktree (jack)'   "$jack_main_out" "--add-dir $main_root $family/$lane"
  has   'sibling worktree --add-dir names the lane worktree (jack)' "$jack_sibling_out" "--add-dir $sibling_root $family/$lane"
  # The #574 regression guard: the WHOLE family must never be the scope again. `$family` followed by
  # a space would only appear if a bare `$WT_FAMILY` argument were passed; the lane path always
  # continues with `/<lane>`.
  lacks 'no arm grants the whole worktree family (claude-local)' "$main_out" "--add-dir $family "
  lacks 'no arm grants the whole worktree family (jack)'         "$jack_main_out" "--add-dir $family "
  # Any OTHER lane's checkout must not be readable: `$other` is a real directory in this harness.
  lacks 'no arm grants a sibling lane (claude-local)'            "$main_out" "$family/$other"
  lacks 'no arm grants a sibling lane (jack)'                    "$jack_main_out" "$family/$other"

  if [[ "$failures" -ne 0 ]]; then
    printf 'SELF-TEST FAIL - %d of %d checks failed\n' "$failures" "$checks" >&2
    exit 1
  fi
  printf 'SELF-TEST ok - %d checks\n' "$checks"
  exit 0
fi

NAME="${1:?usage: ./run-jack-session.sh <session-name>   (e.g. jack-architect, jack-core)}"; shift || true
CLAUDE_LOCAL_RUN="${CLAUDE_LOCAL_RUN:-$ROOT/../claude-local/run.sh}"
JACK_BIN="${JACK_BIN:-jack}"

# Which program this lane launches (#533). Default is today's: claude-local.
LANE_LAUNCHER="${JACK_LANE_LAUNCHER:-jack}"
case "$LANE_LAUNCHER" in
  claude-local|jack) ;;
  *)
    echo "run-jack-session: unknown JACK_LANE_LAUNCHER '$LANE_LAUNCHER' (want 'claude-local' or 'jack')" >&2
    exit 1 ;;
esac
DRY_RUN="${JACK_LAUNCH_DRY_RUN:-0}"

# Worktree isolation (plan section 11): each coding session gets its OWN git worktree so
# five agents never share one working tree and branch. Without this, one session's
# `git checkout -b` switches the branch for everyone and they clobber each other.
# jack-architect intentionally stays in the main tree - it works the board, not the code.
WT="$WT_FAMILY/$NAME"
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
else
  # #538: do NOT fall through. Before this, a wrong or missing path left the lane running in
  # whatever tree the launcher was started from - one agent editing another lane's checkout.
  # Name BOTH resolved values so the caller can see which derivation produced the miss.
  echo "run-jack-session: no lane worktree at '$WT' (invocation root: '$ROOT')." >&2
  echo "  Resolved worktree family: '$WT_FAMILY'." >&2
  echo "  Refusing to start in '$PWD' - sharing the invocation tree is the clobber this isolates against." >&2
  echo "  Create it first, e.g.:  git -C '$ROOT' worktree add '$WT' -b '$NAME'/<issue>-<slug>" >&2
  exit 1
fi

# SAGE identity is common to both arms: it is what gives the lane its own signing principal.
export JACK_SAGE_ROLE="$NAME"          # distinct SAGE principal => own signing lane
export JACK_SESSION="$NAME"
ENV_NAMES=(JACK_SAGE_ROLE JACK_SESSION)
if [[ "$LANE_LAUNCHER" == "claude-local" ]]; then
  # claude-local-only env (#533 item 2): NEVER exported on the Jack arm.
  export CLAUDE_CODE_SESSION_NAME="$NAME"
  export BEAST_SAGE_MSG_BUS=1
  ENV_NAMES+=(CLAUDE_CODE_SESSION_NAME BEAST_SAGE_MSG_BUS)
fi

# NORMALIZED on purpose. This used to be "$ROOT/../claude-local", which expands to
# .../tools/jack/../claude-local - a path with `..` still in it. clean-room-guard.sh compares
# it to the tool's path with a literal startswith(), so no real path ever matched and the guard
# was INERT for as long as this line has existed: a session could Read the reference source and
# nothing stopped it. The guard now re-normalizes defensively too, but a hook should not be
# handed a path shape it has to repair. Verified 2026-10-12 by negative control.
#
# Guarded on existence (#533): the JACK arm must be launchable on a host with no claude-local
# checkout at all, so a missing reference tree is not a launch failure - there is then simply
# no tree for the clean-room guard to protect.
if [ -d "$ROOT/../claude-local" ]; then
  export JACK_REFERENCE_TREE="${JACK_REFERENCE_TREE:-$(cd "$ROOT/../claude-local" && pwd)}"
  ENV_NAMES+=(JACK_REFERENCE_TREE)
fi

# The #106 redaction externalised the GitLab host out of ops/jack_ops.py. run.sh is a CONSUMER:
# supply GITLAB_API here (derived from the unpublished credential file) so the ops tooling never
# falls back to the placeholder. RULE (plan): every value a redaction externalises must be named
# with its consumer and that consumer proven to still run.
#
# `|| true` is load-bearing (#533): this script runs under `set -euo pipefail`, and on a host with
# NO credential file the first `grep` exits 2. Under `pipefail` that makes the whole pipeline fail,
# the ASSIGNMENT then inherits the failure, and `errexit` kills the launcher before it prints a
# single line - a silent exit 1. It went unnoticed because every dev host has ~/.git-credentials;
# a CI runner does not, which is where the #533 self-test now runs. Behaviour is otherwise
# identical: with a credential file the same host is derived, and without one there is simply
# nothing to derive, which is what the `[ -n ]` below already expressed.
if [ -z "${GITLAB_API:-}" ]; then
  _gl_host="$( { grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null || true; } | sed 's/^@//' \
              | { grep -E 'gitlab|^gl-' || true; } | head -1 || true)"
  [ -n "$_gl_host" ] && export GITLAB_API="https://${_gl_host}/api/v4" || true
fi

# Attach to a shared node if one is already listening (avoids 5x `sage serve`). claude-local arm
# only: it sets a BEAST_SAGE_* variable, which item 2 forbids on the Jack arm.
#
# SKIPPED ON A DRY RUN (#533 item 3): this is a network probe, and the assertion must need no
# network. Its outcome is host state, not argument resolution, so a dry run omits it deliberately -
# `BEAST_SAGE_AUTOSTART` then does not appear in the printed env line.
if [[ "$LANE_LAUNCHER" == "claude-local" ]] \
   && [[ "$DRY_RUN" != "1" ]] \
   && [[ "${JACK_SHARED_SAGE:-1}" == "1" ]] \
   && curl -sf -m 2 http://127.0.0.1:8099/health >/dev/null 2>&1; then
  export BEAST_SAGE_AUTOSTART=0
  ENV_NAMES+=(BEAST_SAGE_AUTOSTART)
fi

# Operator decision (2026-10-04): the fleet runs unattended and stalled on permission prompts
# for routine read-only commands. JACK_SKIP_PERMS=0 restores prompting.
# Verified: PreToolUse hooks run BEFORE the permission check (toolExecution.ts:811 vs :937),
# so the clean-room guard and main-protect STILL fire under this flag.
#
# The flag NAME differs per arm because the programs differ (#143): claude-local takes
# --dangerously-skip-permissions, Jack takes --no-guardrails. This is precisely why pointing
# CLAUDE_LOCAL_RUN at a Jack binary was never a Jack launch path.
PERM_ARGS=()
if [[ "${JACK_SKIP_PERMS:-1}" == "1" ]]; then
  if [[ "$LANE_LAUNCHER" == "jack" ]]; then
    PERM_ARGS+=(--no-guardrails)
  else
    PERM_ARGS+=(--dangerously-skip-permissions)
  fi
fi

# Cross-tree scope: a session in its own worktree still needs the main tree (plan, ops). Those are
# outside its project root - a gate separate from the permission bypass - so without --add-dir each
# such read stalls.
#
# #574: the list used to name the WHOLE worktree family (`$WT_FAMILY`), which on a working host is
# every lane's checkout plus every stale `.cargo-target` cache - 22 GB. A broad Grep/Glob/Read then
# walked it and one process reached 3.8 GB RSS. Scope is now the lane's OWN worktree, the
# invocation tree, and the read-only main worktree: the three things a lane actually reads.
# `jack-main-ro` is optional so a host without it still launches.
ADD_DIRS=("$ROOT" "$WT")
if [ -d "$WT_FAMILY/jack-main-ro" ]; then
  ADD_DIRS+=("$WT_FAMILY/jack-main-ro")
fi
PLUGIN_DIR="$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev"

ARGV=()
PRE=()
if [[ "$LANE_LAUNCHER" == "jack" ]]; then
  # #188: trust is a property of the DIRECTORY and is resolved strictly BEFORE any permission
  # flag, so the lane worktree must be trusted by a separate pre-step - it records the cwd and
  # exits, it does not start a session. Idempotent: an already-trusted worktree is unchanged.
  PRE=("$JACK_BIN" --trust-workspace)
  ARGV=("$JACK_BIN")
  ARGV+=("${PERM_ARGS[@]}")
  ARGV+=(--plugin-dir "$PLUGIN_DIR")
  # NOTE (#533, measured in the source, recorded here so nobody re-reads it as working): on an
  # INTERACTIVE launch (`cli.prompt.is_none()` without `--input-format stream-json`) Jack does
  # not carry `--name` into the session - `interactive::run_interactive` is not passed it
  # (crates/jack-cli/src/main.rs:1688-1707), the flag is announced as ignored (main.rs:1848),
  # and this launch binds no peer inbox (crates/jack-cli/src/interactive.rs:1182-1185). It is
  # passed anyway because the issue's Done-when names it and it is accepted; lane identity on
  # this arm today comes from JACK_SESSION/JACK_SAGE_ROLE, not from this flag.
  ARGV+=(--name "$NAME")
  ARGV+=(--add-dir "${ADD_DIRS[@]}")
  ARGV+=("$@")
else
  ARGV=("$CLAUDE_LOCAL_RUN" --beast-sage)
  ARGV+=(--plugin-dir "$PLUGIN_DIR")
  ARGV+=(--name "$NAME")
  ARGV+=(--add-dir "${ADD_DIRS[@]}")
  ARGV+=("${PERM_ARGS[@]}")
  ARGV+=("$@")
fi

# Dry run (#533 item 1): print the resolved command on stdout and execute nothing. cwd is printed
# because it IS part of the resolution (a worktree lane resolves to that worktree), and the env
# line prints NAMES only - never values - so the assertion can prove the claude-local env family
# does not leak into the Jack arm without echoing any secret.
if [[ "$DRY_RUN" == "1" ]]; then
  echo "# arm: $LANE_LAUNCHER"
  echo "# cwd: $(pwd)"
  echo "# env: ${ENV_NAMES[*]:-}"
  if [[ -n "${PRE[*]:-}" ]]; then
    echo "# pre: ${PRE[*]}"
  fi
  printf '%q ' "${ARGV[@]}"
  echo
  exit 0
fi

if [[ -n "${PRE[*]:-}" ]]; then
  "${PRE[@]}"
fi

exec "${ARGV[@]}"
