#!/usr/bin/env bash
# PreToolUse (Bash): block authoring the AUTO-CLOSE trigger — EXCEPT the one narrow, deliberate
# form that the team's PR convention depends on.
#
# Both forges match closing keywords case-insensitively ANYWHERE in a PR description, a commit
# message, or a merge-commit message (GitHub: PR description and commit messages into the default
# branch; the original failure was GitLab's instance-wide pattern, #215 moved the trigger, not the
# hazard). So prose like "...the architect's
# independent re-run is authoritative and closes #78/M5" auto-closed #78 (via !138) even though
# the author linked it correctly with "Relates to #78" — defeating architect-only closure (§10).
# The merge-commit template is NOT the cause (project merge_commit_template is unset); the
# instance pattern is. Until it is neutralised instance-side, this guard refuses a commit/MR
# command whose text carries a closing keyword + an issue ref, so the trigger can't be authored
# inline. (Text passed via `-F file` or `--data @file` isn't visible here — scrub those too.)
#
# AMENDMENT (supervisor ruling — narrowing the §10 guard, NOT an operator decision):
#   Every new PR must carry `Closes #N` on its own line in the PR DESCRIPTION so the board
#   actually moves. This guard therefore ALLOWS a closing keyword ONLY when it sits on its own
#   line, in the exact form ^Closes #N( #N)*$, inside an MR *description* payload
#   (`gh pr create|edit --body|-b`, the glab --description|-d forms, or the "description" field of
#   a merge_requests API body). It keeps DENYING a closing keyword EVERYWHERE ELSE — prose inside the description, an
#   MR title, a `git commit`/`git merge` message, or any other text — preserving the #138/#78
#   guard. The allow is case-sensitive and exact: `closes #78` in prose still denies.
set -euo pipefail
input="$(cat)"
python3 - "$input" <<'PY'
import sys, json, re
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', ''))

# closing keyword + issue ref, anywhere (case-insensitive) — the auto-close trigger.
closing = re.compile(r'(?i)\b(close[sd]?|closing|fix(?:e[sd]|ing)?|resolve[sd]?|resolving)\b\s*:?\s*#\d+')

# the ONE exact standalone form the amendment permits, and ONLY inside an MR description.
allow_line = re.compile(r'^Closes #\d+(?: #\d+)*$')

# Only these author the auto-close trigger. `gh pr edit`/`glab mr update` set a description too.
authored = re.search(
    r'\bgit\s+(commit|merge)\b|merge_requests|glab\s+mr\s+(create|update)\b|gh\s+pr\s+(create|edit)',
    cmd)
if not authored:
    sys.exit(0)

# --- extract MR-description payloads: only THESE may carry an allowed closing line ---
desc_vals = []
q = r'(\'[^\']*\'|"(?:[^"\\]|\\.)*"|\S+)'
flag_patterns = [rf'--description={q}', rf'--description\s+{q}',
                 rf'--body={q}', rf'--body\s+{q}']
# `-d`/`-b` are the glab/gh short forms — match them only in an MR-CLI context, never bare curl.
if re.search(r'\bglab\s+mr\b|\bgh\s+pr\b', cmd):
    flag_patterns.append(rf'(?:^|\s)-d\s+{q}')
    flag_patterns.append(rf'(?:^|\s)-b\s+{q}')
for pat in flag_patterns:
    for m in re.finditer(pat, cmd):
        v = m.group(1)
        if len(v) >= 2 and v[0] in ("'", '"') and v[-1] == v[0]:
            v = v[1:-1]
        desc_vals.append(v)
# JSON "description":"..." — the merge_requests API body form.
for m in re.finditer(r'"description"\s*:\s*"((?:[^"\\]|\\.)*)"', cmd):
    desc_vals.append(re.sub(r'\\(.)', r'\1', m.group(1)))

# a description is allowed to carry closing lines ONLY as exact standalone `Closes #N` lines.
desc_residual = "\n".join(
    l for v in desc_vals for l in v.splitlines() if not allow_line.match(l.strip()))
# everything OUTSIDE a description payload (MR title, prose, git message) must carry no closing ref.
rest = cmd
for v in desc_vals:
    if v:
        rest = rest.replace(v, "")

if closing.search(desc_residual) or closing.search(rest):
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": (
            "no-closing-keywords: a closing keyword + issue ref (even in prose) AUTO-CLOSES the "
            "issue on merge and bypasses architect-only closure (#138 closed #78 exactly this way). "
            "The ONLY permitted form is a standalone line `Closes #N` (exact, case-sensitive) in a "
            "PR DESCRIPTION. Anywhere else — a PR title, a git commit/merge message, or prose — use "
            "'Relates to #N' and never write close/fix/resolve + #N. If the text lives in a -F/@ "
            "file, scrub it there.")}}))
sys.exit(0)
PY
