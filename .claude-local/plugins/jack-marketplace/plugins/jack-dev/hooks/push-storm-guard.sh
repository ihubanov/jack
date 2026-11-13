#!/usr/bin/env bash
# PostToolUse (Bash): warn when one branch is being pushed in a storm.
#
# #563 item 3. A push to this repo restarts a 73-job pipeline on a THROTTLED runner, so a lane that
# pushes four times in fifteen minutes pays four full builds and queues everyone behind them. The
# overnight fleet did exactly that.
#
# This hook WARNS, it does not deny: a second push inside the window is sometimes right (a red
# pipeline needs its fix pushed, and waiting helps nobody). The point is that the lane learns the
# cost at the moment it spends it, rather than after review.
#
# Declared limits, so nobody trusts it for more than it does:
#   - It reads the COMMAND LINE, so a push behind a wrapper script name it does not know is invisible
#     to it (same limit as `no-local-build.sh`).
#   - It does NOT query the pipeline. Whether a build is still running is not known here — the time
#     window stands in for it. That is deliberate: a hook must not block a session on a network call.
#   - State is per-worktree, in the git dir the push happened in.
#
# Window and threshold are env-tunable: JACK_PUSH_WINDOW_SECS (default 600), JACK_PUSH_MAX (default 1,
# i.e. warn from the 2nd push inside the window).
set -euo pipefail

input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, os, re, subprocess, time

try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)

if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', ''))
# Only a real `git push` counts. `git push --dry-run` does not build anything, so it does not count.
if not re.search(r'\bgit\s+push\b', cmd) or '--dry-run' in cmd:
    sys.exit(0)


def git(*args):
    try:
        return subprocess.run(['git', *args], capture_output=True, text=True,
                              timeout=5).stdout.strip()
    except Exception:
        return ''


git_dir = git('rev-parse', '--git-dir')
if not git_dir:
    sys.exit(0)
branch = git('rev-parse', '--abbrev-ref', 'HEAD') or '?'

try:
    window = max(0, int(os.environ.get('JACK_PUSH_WINDOW_SECS', '600')))
    limit = max(1, int(os.environ.get('JACK_PUSH_MAX', '1')))
except ValueError:
    window, limit = 600, 1

state_path = os.path.join(git_dir, 'jack-push-guard.json')
now = time.time()
try:
    with open(state_path) as fh:
        state = json.load(fh)
    if not isinstance(state, dict):
        state = {}
except Exception:
    state = {}

stamps = [t for t in state.get(branch, []) if isinstance(t, (int, float)) and now - t <= window]
stamps.append(now)
state[branch] = stamps
try:
    os.makedirs(os.path.dirname(state_path), exist_ok=True)
    with open(state_path, 'w') as fh:
        json.dump(state, fh)
except Exception:
    # A guard that cannot record must not fail the push it is watching.
    pass

recent = len(stamps) - 1  # pushes before this one, inside the window
if recent < limit:
    sys.exit(0)

minutes = window // 60
print(json.dumps({"hookSpecificOutput": {
    "hookEventName": "PostToolUse",
    "additionalContext": (
        "push-storm guard: this is push #%d to `%s` in the last %d min. Each push restarts the "
        "full CI pipeline on a throttled shared runner and queues every other lane behind it. Batch "
        "the remaining fixes into ONE push and wait for the current pipeline's verdict first "
        "(python3 ops/ci-watch.py --pipeline <id>) rather than pushing again to catch a red you have "
        "not read yet." % (len(stamps), branch, minutes))}}))
sys.exit(0)
PY
