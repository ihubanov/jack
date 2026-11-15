#!/usr/bin/env bash
# PostToolUse (Bash): MR creation is DETECTED and DECLINED, visibly.
#
# Nothing arms any more (operator rule, #477): the supervisor reviews and MERGES every MR in this
# repo, so a creation-time hook has no arm to perform. It stays registered because the DECLINE is
# the point — it recognises the common creation shapes (curl API POST,
# `git push -o merge_request.create`, `glab mr create`) and says on stderr that it is not arming.
#
# A decline must be VISIBLE: if the command looks like an MR creation but the hook says nothing, a
# reader cannot tell "declined on purpose" from "silently broken" — the defect this file's header
# has warned about since it declined four creation shapes for a whole sweep, invisibly.
#
# Why the arm was removed rather than guarded (#477): the `by-jack` label read was a HARD FILTER
# in front of the PUT, and it worked — but only for MRs that carried the label at creation. An MR
# created without it was armed and landed on green with no review, which is how four MRs
# (!1461 among them) merged themselves. A guard that protects only labelled MRs is not a rule, so
# the arming capability is gone instead of better guarded.
set -euo pipefail
input="$(cat)"
# No credential is read and no HTTP call is made: with the arm gone the hook needs no token at all,
# which satisfies #486 by construction — there is nothing to keep off argv or out of a temp file.
python3 - "$input" <<'PY'
import sys, json, re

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
          "not arming: supervisor merges (label the MR `by-jack` at creation).", file=sys.stderr)
    sys.exit(0)
iid = m.group(1)
print(f"mr-automerge: MR !{iid} detected — not arming: supervisor merges. "
      "Label it `by-jack` at creation; the supervisor reviews and merges.", file=sys.stderr)
sys.exit(0)
PY
