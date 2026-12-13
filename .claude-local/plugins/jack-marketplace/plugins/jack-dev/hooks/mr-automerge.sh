#!/usr/bin/env bash
# PostToolUse (Bash): a lane PR created WITHOUT `by-jack` is LABELLED. Nothing is ever armed.
#
# Operator rule (#712, superseding the #477 decline): the supervisor reviews and MERGES every PR in
# this repo, so lane auto-merge has no legitimate use left. There is no arming step to remember.
#
# WHAT CHANGED (#215): GitLab is retired, so this speaks `gh` now instead of the GitLab REST API.
# The defect it guards did NOT retire with it — a lane can still create a PR by a path that drops
# the label (`gh pr create` without `--label`, `git push -o merge_request.create`, a hand-rolled
# API POST), the label silently does not stick, and the PR sits outside the supervisor's review
# path looking perfectly normal. So the safe default is still to ADD the label, not to hope.
#
# A failure here must be VISIBLE, never silent. If the label cannot be added (no auth, no `gh`, a
# 4xx) the hook says so on stderr and tells the reader to label it by hand; it never reports
# success it did not achieve. The earlier version of this file declined invisibly for a whole
# sweep, which is the defect its own header warned about.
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

LABEL = "by-jack"


def gh(args, timeout=20):
    """Run one `gh` call. Returns (stdout, ok). Auth is gh's own — nothing secret rides on argv."""
    try:
        out = subprocess.run(["gh"] + args, capture_output=True, text=True, timeout=timeout)
    except Exception:
        return "", False
    return out.stdout, out.returncode == 0


def looks_like_create(cmd):
    return bool(
        re.search(r'\bgh\s+pr\s+create\b', cmd)
        or (re.search(r'/pulls\b', cmd) and re.search(r'-X\s*POST|--request[= ]*POST', cmd))
        or (re.search(r'\bgit\s+push\b', cmd) and 'merge_request.create' in cmd)
        or re.search(r'\bglab\s+mr\s+create\b', cmd)
    )


def number_of(text):
    """A PR number off the create's output: the gh URL form first, then the older shapes."""
    m = (re.search(r'/pull/(\d+)', text)
         or re.search(r'/merge_requests/(\d+)', text)
         or re.search(r'"number"\s*:\s*(\d+)', text)
         or re.search(r'"iid"\s*:\s*(\d+)', text))
    return m.group(1) if m else None


def hook(data):
    if data.get("tool_name") != "Bash":
        return 0
    cmd = str((data.get("tool_input") or {}).get("command", ""))
    if not looks_like_create(cmd):
        return 0  # not a PR-creating command — stay silent; most Bash calls are not
    resp = data.get("tool_response")
    text = (resp if isinstance(resp, str) else json.dumps(resp)).replace('\\"', '"')
    num = number_of(text)
    if not num:
        print("mr-automerge: this command appears to CREATE a PR but no number was found in its "
              "result — label it `by-jack` by hand so the supervisor sees it.",
              file=sys.stderr)
        return 0
    out, ok = gh(["pr", "view", num, "--json", "labels", "--jq", ".labels[].name"])
    if not ok:
        print("mr-automerge: PR #%s was created but its labels could not be read — label it "
              "`by-jack` by hand so the supervisor sees it." % num, file=sys.stderr)
        return 0
    if LABEL in (out or "").split():
        print("mr-automerge: PR #%s already carries `by-jack`; left alone." % num, file=sys.stderr)
        return 0
    _, edit_ok = gh(["pr", "edit", num, "--add-label", LABEL])
    if edit_ok:
        print("mr-automerge: PR #%s was created WITHOUT `by-jack` — label ADDED. It is now in the "
              "supervisor's review path." % num, file=sys.stderr)
    else:
        print("mr-automerge: PR #%s lacks `by-jack` and the label could NOT be added — add it by "
              "hand so the supervisor sees it." % num, file=sys.stderr)
    return 0


FAKE_GH = r'''#!/usr/bin/env bash
echo "$*" >> "$FAKE_LOG"
if [ "$1 $2" = "pr view" ]; then
  [ "${FAKE_VIEW:-}" = "FAIL" ] && exit 1
  printf '%s\n' ${FAKE_LABELS:-}
  exit 0
fi
if [ "$1 $2" = "pr edit" ]; then
  [ "${FAKE_EDIT:-}" = "FAIL" ] && exit 22
  exit 0
fi
exit 0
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
    fake = os.path.join(fakebin, "gh")
    with open(fake, "w") as fh:
        fh.write(FAKE_GH)
    os.chmod(fake, 0o755)

    saved_env = dict(os.environ)

    def run(payload, labels="", view="ok", edit="ok"):
        open(log, "w").close()
        os.environ.clear()
        os.environ.update(saved_env)
        os.environ.update({
            "PATH": fakebin + ":" + saved_env.get("PATH", "/usr/bin:/bin"),
            "FAKE_LOG": log, "FAKE_LABELS": labels, "FAKE_VIEW": view, "FAKE_EDIT": edit,
        })
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            hook(payload)
        lines = [l for l in open(log).read().splitlines() if l]
        return lines, err.getvalue()

    URL = "https://github.com/o/r/pull/77"
    CREATE = {"tool_name": "Bash",
              "tool_input": {"command": "gh pr create --fill --title x"},
              "tool_response": URL}

    # 1. THE FIX, both halves at once: an unlabelled PR is LABELLED, and nothing is ARMED.
    lines, err = run(CREATE)
    edits = [l for l in lines if l.startswith("pr edit")]
    check("unlabelled PR created by gh pr create is LABELLED",
          len(edits) == 1 and "--add-label by-jack" in edits[0], detail=str(lines))
    check("NOT ARMED: no call carries an arm/merge flag",
          all("--auto" not in l and "merge" not in l for l in lines), detail=str(lines))
    check("the review path is announced, not silent",
          "label ADDED" in err and "Nothing" not in err, detail=err)

    # 2. A PR that already carries the label is left alone.
    lines, err = run(CREATE, labels="by-jack")
    check("already-labelled PR is not touched",
          not any(l.startswith("pr edit") for l in lines), detail=str(lines))

    # 3. A non-creating command is silent and makes no gh call at all.
    lines, err = run({"tool_name": "Bash", "tool_input": {"command": "ls -la"},
                      "tool_response": ""})
    check("non-creating command is silent", lines == [] and err == "", detail=str(lines) + err)

    # 4. A creation we cannot identify warns VISIBLY instead of pretending.
    lines, err = run({"tool_name": "Bash", "tool_input": CREATE["tool_input"],
                      "tool_response": "no number in here"})
    check("creation with no PR number warns visibly and adds nothing",
          lines == [] and "by hand" in err, detail=err)

    # 5. A failed label write is reported, never claimed as success.
    lines, err = run(CREATE, edit="FAIL")
    check("a label write that fails is reported as a hand-fix, not a success",
          "could NOT be added" in err, detail=err)

    # 6. A read-back that fails is reported, never read as "already labelled".
    lines, err = run(CREATE, view="FAIL")
    check("a failed read-back warns rather than assuming the label is present",
          "could not be read" in err and not any(l.startswith("pr edit") for l in lines),
          detail=err)

    # 7. The other creation shapes are recognised, so the label is not limited to `gh pr create`.
    for name, cmd, resp in (("git push -o merge_request.create",
                             "git push -o merge_request.create origin HEAD", URL),
                            ("glab mr create", "glab mr create --fill",
                             "https://host/o/r/-/merge_requests/91"),
                            ("curl POST to /pulls",
                             "curl -X POST https://api/repos/o/r/pulls -d title=x", URL)):
        lines, _ = run({"tool_name": "Bash", "tool_input": {"command": cmd},
                        "tool_response": resp})
        check("recognised creation shape: %s" % name,
              any(l.startswith("pr edit") for l in lines), detail=str(lines))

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
