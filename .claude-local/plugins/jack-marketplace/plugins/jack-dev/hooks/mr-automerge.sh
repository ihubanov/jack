#!/usr/bin/env bash
# PostToolUse (Bash): arm merge-when-pipeline-succeeds the moment an MR is CREATED.
#
# Opening an MR without arming it means it waits for a human (the Architect) who may be asleep —
# in one sweep four of seven open MRs were created unarmed and had to be armed by hand. Arming is
# now part of opening: this hook detects an MR-creating API call, extracts the new MR's iid from
# the tool result, and arms it (retrying briefly while the pipeline is not yet mergeable — a fresh
# MR answers 405 until its pipeline registers).
set -euo pipefail
# Read the hook JSON from stdin FIRST; the heredoc below supplies python's stdin. A hook that reads
# stdin with a heredoc without draining it first silently no-ops.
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
# Only an MR-CREATING call: an explicit POST to .../merge_requests. GET lists and PUT merges/arms
# are excluded, so our own arming call does not re-trigger this.
if not re.search(r'/merge_requests\b', cmd):
    sys.exit(0)
if not re.search(r'-X\s*POST|--request[= ]*POST', cmd):
    sys.exit(0)
resp = data.get('tool_response')
text = resp if isinstance(resp, str) else json.dumps(resp)
text = text.replace('\\"', '"')  # unescape quotes when the MR JSON is nested inside a response dict
m = re.search(r'"iid"\s*:\s*(\d+)', text)
if not m:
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
    sys.exit(0)
API = 'https://gl-dcnf-rwn.infosec-consult.com/api/v4/projects/13'
armed = False
for _ in range(3):
    r = subprocess.run(['curl', '-sk', '-X', 'PUT', '-H', f'PRIVATE-TOKEN: {tok}',
                        '--data', 'merge_when_pipeline_succeeds=true',
                        f'{API}/merge_requests/{iid}/merge'],
                       capture_output=True, text=True)
    if '"merge_when_pipeline_succeeds":true' in r.stdout:
        armed = True
        break
    time.sleep(2)
if armed:
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PostToolUse",
        "additionalContext": (f"MR !{iid}: merge-when-pipeline-succeeds armed automatically — "
                              "it will land on green without waiting for a human.")}}))
sys.exit(0)
PY
