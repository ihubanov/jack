#!/usr/bin/env bash
# PostToolUse (Bash): a lane MR created WITHOUT `by-jack` is LABELLED. Nothing is ever armed.
#
# Operator rule (#712, superseding the #477 decline): the supervisor reviews and MERGES every MR in
# this repo, so lane auto-merge has no legitimate use left. There is no `merge_when_pipeline_succeeds`
# write anywhere in this file, and there is no arming step to remember — `ops/arm-eligible-mrs.sh`
# and its scheduled `arm-mrs` CI job are DELETED rather than made smarter.
#
# What this hook still does is close the hole the arm used to leave open. A lane can create an MR by
# paths that silently drop the label — `curl -X POST`, `git push -o merge_request.create`,
# `glab mr create` (the last two exit 0 without sending one). An unlabelled MR sits outside the
# supervisor's review path, and once a reconciler picked it up it merged on green with no review:
# that is how !1446 and !1785 landed. So the safe default is to ADD the label, not to hope.
#
# A failure here must be VISIBLE, never silent. If the label cannot be added (no credential, no API
# route, a 4xx) the hook says so on stderr and tells the reader to label it by hand; it never
# reports success it did not achieve. The earlier version of this file declined invisibly for a
# whole sweep, which is the defect its own header warned about.
#
# The token reaches curl on STDIN (`-K -`), never on argv and never in a temp file (#486).
set -euo pipefail

MODE="hook"
PAYLOAD=""
if [ "${1:-}" = "--self-test" ]; then
  MODE="self-test"
else
  PAYLOAD="$(cat)"
fi

exec python3 - "$MODE" "$PAYLOAD" <<'PY'
import json, os, re, subprocess, sys

MODE, PAYLOAD = sys.argv[1], sys.argv[2]

PROJECT = "13"
LABEL = "by-jack"


def _credentials():
    """(api_base, token) from the environment, else from ~/.git-credentials. Never printed."""
    api = (os.environ.get("GITLAB_API") or os.environ.get("CI_API_V4_URL") or "").rstrip("/")
    tok = os.environ.get("GITLAB_TOKEN") or ""
    host = ""
    try:
        for line in open(os.path.expanduser("~/.git-credentials")):
            line = line.strip()
            if "://" not in line or "@" not in line:
                continue
            h = line.split("@", 1)[1].split("/", 1)[0]
            if "gitlab" in h or h.startswith("gl-"):
                cred = line.split("://", 1)[1].split("@", 1)[0]
                host = h
                tok = tok or (cred.split(":", 1)[1] if ":" in cred else cred).strip()
    except Exception:
        pass
    if not api and host:
        api = "https://%s/api/v4" % host
    return api, tok


def http(method, path, data=None):
    """One API call. Returns (json-or-None, ok). The token rides on stdin, never argv."""
    api, tok = _credentials()
    if not api or not tok:
        return None, False
    args = ["curl", "-sk", "-K", "-", "-X", method, api + path]
    if data:
        args += ["--data", data]
    try:
        out = subprocess.run(args, input='header = "PRIVATE-TOKEN: %s"\n' % tok,
                             capture_output=True, text=True, timeout=20)
    except Exception:
        return None, False
    if out.returncode != 0:
        return None, False
    try:
        return json.loads(out.stdout or "null"), True
    except Exception:
        return None, False


def looks_like_create(cmd):
    return bool(
        (re.search(r'/merge_requests\b', cmd) and re.search(r'-X\s*POST|--request[= ]*POST', cmd))
        or (re.search(r'\bgit\s+push\b', cmd) and 'merge_request.create' in cmd)
        or re.search(r'\bglab\s+mr\s+create\b', cmd)
    )


def iid_of(text):
    m = re.search(r'"iid"\s*:\s*(\d+)', text) or re.search(r'/merge_requests/(\d+)', text)
    return m.group(1) if m else None


def hook(data):
    if data.get("tool_name") != "Bash":
        return 0
    cmd = str((data.get("tool_input") or {}).get("command", ""))
    if not looks_like_create(cmd):
        return 0  # not an MR-creating command — stay silent; most Bash calls are not
    resp = data.get("tool_response")
    text = (resp if isinstance(resp, str) else json.dumps(resp)).replace('\\"', '"')
    iid = iid_of(text)
    if not iid:
        print("mr-automerge: this command appears to CREATE an MR but no MR id was found in its "
              "result — label it `by-jack` by hand. Nothing was armed (nothing can arm).",
              file=sys.stderr)
        return 0
    mr, ok = http("GET", "/projects/%s/merge_requests/%s" % (PROJECT, iid))
    if not ok or not isinstance(mr, dict):
        print("mr-automerge: MR !%s was created but its labels could not be read — label it "
              "`by-jack` by hand. Nothing was armed." % iid, file=sys.stderr)
        return 0
    if LABEL in (mr.get("labels") or []):
        print("mr-automerge: MR !%s already carries `by-jack`; left alone. Nothing was armed."
              % iid, file=sys.stderr)
        return 0
    # `add_labels`, not `labels`: the latter REPLACES the set and would strip the lane's own labels.
    _, put_ok = http("PUT", "/projects/%s/merge_requests/%s" % (PROJECT, iid),
                     "add_labels=%s" % LABEL)
    if put_ok:
        print("mr-automerge: MR !%s was created WITHOUT `by-jack` — label ADDED. It is now in the "
              "supervisor's review path. Nothing was armed." % iid, file=sys.stderr)
    else:
        print("mr-automerge: MR !%s lacks `by-jack` and the label could NOT be added — add it by "
              "hand so the supervisor sees it. Nothing was armed." % iid, file=sys.stderr)
    return 0


FAKE_CURL = r'''#!/usr/bin/env bash
argv_all="$*"
method="GET"; url=""; data=""
while [ $# -gt 0 ]; do
  case "$1" in
    -X) method="$2"; shift 2 ;;
    --data) data="$2"; shift 2 ;;
    -K) shift ;;
    http*) url="$1"; shift ;;
    *) shift ;;
  esac
done
cfg="$(cat)"
stdintok="no"; case "$cfg" in *PRIVATE-TOKEN:*) stdintok="yes" ;; esac
argvtok="no"; case "$argv_all" in *tok-SECRET*) argvtok="yes" ;; esac
echo "$method $url data=$data stdintok=$stdintok argvtok=$argvtok" >> "$FAKE_LOG"
if [ "$method" = "PUT" ] && [ "${FAKE_PUT:-}" = "FAIL" ]; then exit 22; fi
if [ "$method" = "PUT" ]; then printf '%s' "${FAKE_PUT:-{\}}"; else printf '%s' "${FAKE_MR:-{\}}"; fi
'''


def self_test():
    import contextlib, io, shutil, tempfile
    fails = []

    def check(name, cond, detail=""):
        if cond:
            print("ok  — %s" % name)
        else:
            print("FAIL — %s %s" % (name, detail))
            fails.append(name)

    tmp = tempfile.mkdtemp(prefix="mr-automerge-selftest-")
    fakebin = os.path.join(tmp, "bin")
    os.makedirs(fakebin)
    log = os.path.join(tmp, "calls.log")
    fake = os.path.join(fakebin, "curl")
    with open(fake, "w") as fh:
        fh.write(FAKE_CURL)
    os.chmod(fake, 0o755)

    saved_env = dict(os.environ)

    def run(payload, mr_resp="{}", put_resp="{}"):
        open(log, "w").close()
        os.environ.clear()
        os.environ.update(saved_env)
        os.environ.update({
            "PATH": fakebin + ":" + saved_env.get("PATH", "/usr/bin:/bin"),
            "FAKE_LOG": log, "FAKE_MR": mr_resp, "FAKE_PUT": put_resp,
            "GITLAB_API": "https://stub/api/v4", "GITLAB_TOKEN": "tok-SECRET",
        })
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            hook(payload)
        lines = [l for l in open(log).read().splitlines() if l]
        return lines, err.getvalue()

    CREATE = {"tool_name": "Bash",
              "tool_input": {"command":
                             "curl -X POST https://api/projects/13/merge_requests -d title=x"},
              "tool_response": {"iid": 77, "labels": []}}

    # 1. THE FIX, both halves at once: an unlabelled MR is LABELLED, and nothing is ARMED.
    lines, err = run(CREATE, mr_resp='{"iid":77,"labels":[]}')
    puts = [l for l in lines if l.startswith("PUT ")]
    check("unlabelled MR created by a curl POST is LABELLED",
          len(puts) == 1 and "add_labels=by-jack" in puts[0], detail=str(lines))
    check("the label is ADDED, not REPLACED (add_labels, never a bare labels=)",
          bool(puts) and "add_labels=by-jack" in puts[0], detail=str(puts))
    check("NOT ARMED: no call carries merge_when_pipeline_succeeds",
          all("merge_when_pipeline_succeeds" not in l for l in lines), detail=str(lines))
    check("the review path is announced, not silent",
          "label ADDED" in err and "Nothing was armed" in err, detail=err)

    # 2. An MR that already carries the label is left alone.
    lines, err = run(CREATE, mr_resp='{"iid":77,"labels":["by-jack"]}')
    check("already-labelled MR is not touched",
          not any(l.startswith("PUT ") for l in lines), detail=str(lines))

    # 3. A non-creating command is silent and makes no HTTP call at all.
    lines, err = run({"tool_name": "Bash", "tool_input": {"command": "ls -la"},
                      "tool_response": ""})
    check("non-creating command is silent", lines == [] and err == "", detail=str(lines) + err)

    # 4. A creation we cannot identify warns VISIBLY instead of pretending.
    lines, err = run({"tool_name": "Bash", "tool_input": CREATE["tool_input"],
                      "tool_response": "no id in here"})
    check("creation with no MR id warns visibly and adds nothing",
          lines == [] and "by hand" in err, detail=err)

    # 5. A failed label write is reported, never claimed as success.
    lines, err = run(CREATE, mr_resp='{"iid":77,"labels":[]}', put_resp="FAIL")
    check("a label write that fails is reported as a hand-fix, not a success",
          "could NOT be added" in err, detail=err)

    # 6. #486 by construction: the token is on stdin in every call and never on argv.
    lines, _ = run(CREATE, mr_resp='{"iid":77,"labels":[]}')
    check("token never on argv", all("argvtok=no" in l for l in lines), detail=str(lines))
    check("token on stdin in every call", all("stdintok=yes" in l for l in lines),
          detail=str(lines))

    # 7. The other creation shapes are recognised, so the label is not limited to curl.
    for name, cmd in (("git push -o merge_request.create",
                       "git push -o merge_request.create origin HEAD"),
                      ("glab mr create", "glab mr create --fill")):
        lines, _ = run({"tool_name": "Bash", "tool_input": {"command": cmd},
                        "tool_response": "https://host/dreamteam/jack/-/merge_requests/91"},
                       mr_resp='{"iid":91,"labels":[]}')
        check("recognised creation shape: %s" % name,
              any(l.startswith("PUT ") for l in lines), detail=str(lines))

    os.environ.clear()
    os.environ.update(saved_env)
    shutil.rmtree(tmp, ignore_errors=True)
    print("%d case(s) failed" % len(fails) if fails else "all cases ok")
    return 1 if fails else 0


if MODE == "self-test":
    sys.exit(self_test())

try:
    payload = json.loads(PAYLOAD) if PAYLOAD.strip() else {}
except Exception:
    sys.exit(0)
sys.exit(hook(payload) if isinstance(payload, dict) else 0)
PY
