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
python3 - "$input" <<'PY'
import sys, json, re, subprocess, time, os
try:
    data = json.loads(sys.argv[1])
except Exception:
    sys.exit(0)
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
tok = ''
try:
    for line in open(os.path.expanduser('~/.git-credentials')):
        if 'gl-dcnf-rwn' in line:
            tok = line.split('://', 1)[1].split('@')[0].split(':', 1)[1].strip()
            break
except Exception:
    pass
if not tok:
    print(f"mr-automerge: MR !{iid} detected, but no API token in ~/.git-credentials — the reconciler will arm it.",
          file=sys.stderr)
    sys.exit(0)
API = 'https://gl-dcnf-rwn.infosec-consult.com/api/v4/projects/13'
armed, msg = False, ''
for _ in range(3):
    r = subprocess.run(['curl', '-sk', '-X', 'PUT', '-H', f'PRIVATE-TOKEN: {tok}',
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
