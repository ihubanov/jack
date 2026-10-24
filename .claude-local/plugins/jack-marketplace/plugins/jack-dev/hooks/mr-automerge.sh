#!/usr/bin/env bash
# PostToolUse (Bash): arm merge-when-pipeline-succeeds when an MR is CREATED.
#
# Best-effort at creation time. It recognises the common creation shapes — curl API POST,
# `git push -o merge_request.create`, `glab mr create` — and arms the new MR. But arming at
# creation only covers the paths a hook happens to enumerate: the ROBUST mechanism is the
# reconciler `ops/arm-eligible-mrs.sh` (scheduled, arms every non-draft/conflict-free/unarmed
# MR), which cannot miss. This hook is the fast path; the reconciler is the safety net.
#
# A decline must be VISIBLE: if the command looks like an MR creation but the hook cannot arm
# (no MR id in the result, or the API refuses), it says so on stderr — a hook that silently
# does nothing is the defect (it declined four creation shapes for a whole sweep, invisibly).
set -euo pipefail
input="$(cat)"
# The GitLab token must NEVER appear on a command line: `-H 'PRIVATE-TOKEN: …'` is visible in
# the process list to every local user. Build a mode-600 curl -K config from the credential
# file and delete it on exit (fleet rule; same shape as /tmp/jack-fleet/glapi). The python
# body receives the config's PATH only. No `exec` here — it would replace the shell and skip
# the trap, leaving the credential file on disk.
cfg=""
cleanup() { [ -n "$cfg" ] && rm -f "$cfg"; }
trap cleanup EXIT
tokline="$(grep -m1 'gl-dcnf-rwn' "$HOME/.git-credentials" 2>/dev/null || true)"
if [ -n "$tokline" ]; then
  rest="${tokline#*://}"
  userpass="${rest%@*}"
  cfg="$(mktemp)"
  chmod 600 "$cfg"
  printf 'header = "PRIVATE-TOKEN: %s"\n' "${userpass#*:}" > "$cfg"
fi
python3 - "$input" "$cfg" <<'PY'
import sys, json, re, subprocess, time, os
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
cfg = sys.argv[2] if len(sys.argv) > 2 else ''
if data.get('tool_name') != 'Bash':
    sys.exit(0)
cmd = str((data.get('tool_input') or {}).get('command', ''))
resp = data.get('tool_response')
text = resp if isinstance(resp, str) else json.dumps(resp)
text = text.replace('\\"', '"')  # unescape quotes when the MR JSON is nested inside a response dict

def curl_mr(c):
    return bool(re.search(r'/merge_requests\b', c)) and bool(re.search(r'-X\s*POST|--request[= ]*POST', c))

def push_mr(c):
    return bool(re.search(r'\bgit\s+push\b', c)) and 'merge_request.create' in c

def glab_mr(c):
    return bool(re.search(r'\bglab\s+mr\s+create\b', c))

if not (curl_mr(cmd) or push_mr(cmd) or glab_mr(cmd)):
    sys.exit(0)  # not an MR-creating command — stay silent; most Bash calls are not
# The new MR's id: JSON `"iid":N`, or a URL `.../merge_requests/N` (git-push/glab print URLs).
m = re.search(r'"iid"\s*:\s*(\d+)', text) or re.search(r'/merge_requests/(\d+)', text)
if not m:
    print("mr-automerge: this command appears to CREATE an MR, but no MR id was found in its result — "
          "arm it yourself, or the reconciler (ops/arm-eligible-mrs.sh, cron every 3 min) will arm it.",
          file=sys.stderr)
    sys.exit(0)
iid = m.group(1)
if not cfg:
    print(f"mr-automerge: MR !{iid} detected, but no API token in ~/.git-credentials — the reconciler will arm it.",
          file=sys.stderr)
    sys.exit(0)
API = 'https://gl-dcnf-rwn.infosec-consult.com/api/v4/projects/13'
# HARD FILTER, not a reminder (supervisor ruling 2026-10-24): an MR labeled `by-jack` is
# reviewed and merged by the supervisor ONLY — never by this hook, never by the reconciler,
# whatever its pipeline says. This hook is the path that armed !681 and !698 at creation.
# Fail CLOSED: if the label cannot be read, do not arm. A missed arm is recoverable (the
# reconciler retries); an unwanted merge is not.
r = subprocess.run(['curl', '-sk', '-K', cfg, f'{API}/merge_requests/{iid}'],
                   capture_output=True, text=True)
try:
    mr = json.loads(r.stdout or '{}')
except Exception:
    mr = {}
if 'labels' not in mr:
    print(f"mr-automerge: MR !{iid} created but its labels could not be read — NOT arming "
          "(fail closed; the reconciler will retry).", file=sys.stderr)
    sys.exit(0)
if 'by-jack' in (mr.get('labels') or []):
    print(f"mr-automerge: MR !{iid} is labeled by-jack — the supervisor reviews and merges it; "
          "NOT armed.", file=sys.stderr)
    sys.exit(0)
armed, msg = False, ''
for _ in range(3):
    r = subprocess.run(['curl', '-sk', '-K', cfg, '-X', 'PUT',
                        '--data', 'merge_when_pipeline_succeeds=true',
                        f'{API}/merge_requests/{iid}/merge'], capture_output=True, text=True)
    if '"merge_when_pipeline_succeeds":true' in r.stdout:
        armed = True
        break
    try:
        msg = json.loads(r.stdout or '{}').get('message', r.stdout.strip()[:60])
    except Exception:
        msg = r.stdout.strip()[:60]
    time.sleep(2)
if armed:
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PostToolUse",
        "additionalContext": (f"MR !{iid}: merge-when-pipeline-succeeds armed automatically — "
                              "it will land on green without waiting for a human.")}}))
else:
    print(f"mr-automerge: MR !{iid} created but could not be armed yet ({msg}) — the reconciler will retry.",
          file=sys.stderr)
sys.exit(0)
PY
