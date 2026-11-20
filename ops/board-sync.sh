#!/usr/bin/env bash
# Keep the "Jack Flow" issue board true, by code, on every run (operator ask 2026-11-18).
#
# Why this exists: MRs say "Relates to #N" (closing keywords are banned so a multi-MR issue is not
# closed by its first MR), so GitLab never moves or closes an issue on its own and the board
# rots — on 2026-11-18 ten finished issues were still open and ~20 had no state:: label at all.
# A reconciler cannot forget: each run recomputes every open issue's state from the MRs.
#
# Rules (deterministic, idempotent):
#   R1  exactly one state:: label per open issue (none -> state::ready; several -> the most
#       advanced: in-review > in-progress > blocked > needs-spec > ready).
#   R2  an OPEN MR that references #N (title or description) -> #N is state::in-review.
#   R3  a MERGED MR whose description has the trailer `Completes #N` -> close #N, state::done,
#       with a note naming the MR. `Completes` is NOT a GitLab closing keyword, so nothing closes
#       unless an MR says so explicitly.
#   R4  #N was in-review, no open MR references it any more, not completed -> state::in-progress.
#   R5  closed issues carry state::done (cosmetic, keeps the Done column honest).
#   R6  an EPIC (type::epic) carries NO state:: label: it is a container, never work in flight. It
#       lives in its own board list. (2026-11-20: R1 put six freshly split epics back into Ready.)
#   R7  work in flight is derived, not hand-set: #N is state::in-progress exactly while a remote
#       branch named `<anything>/<N>-...` has a commit newer than FRESH_DAYS and no open MR
#       references #N. No such branch and no MR -> back to state::ready. So the column cannot rot.
#   Never touches: state::blocked set by a human (R2/R4/R7 do not override blocked), needs-operator-ruling.
#
#   ops/board-sync.sh             # apply
#   ops/board-sync.sh --dry-run   # print what it WOULD change
#   ops/board-sync.sh --self-test # prove the rules on fixtures, no network
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 - "$@" <<'PY'
import sys, json, re, subprocess, urllib.parse
sys.path.insert(0, "ops")

DRY = "--dry-run" in sys.argv
STATES = ["state::in-review", "state::in-progress", "state::blocked", "state::needs-spec",
          "state::ready", "state::done", "state::dropped"]
ORDER = {s: i for i, s in enumerate(STATES)}
REF = re.compile(r"(?<![\w!/])#(\d+)\b")
COMPLETES = re.compile(r"(?im)^\s*Completes:?\s*((?:#\d+[\s,]*)+)")


def refs(mr):
    return {int(n) for n in REF.findall((mr.get("title") or "") + "\n" + (mr.get("description") or ""))}


def completes(mr):
    out = set()
    for grp in COMPLETES.findall(mr.get("description") or ""):
        out |= {int(n) for n in re.findall(r"#(\d+)", grp)}
    return out


def plan(issues, open_mrs, merged_mrs, working=frozenset()):
    """Pure: return a list of actions (iid, op, arg). op in {set, close, clear}.
    `working` = issue numbers with a fresh lane branch (R7)."""
    acts = []
    in_review = set().union(*[refs(m) for m in open_mrs]) if open_mrs else set()
    done_by = {}
    for m in merged_mrs:
        for n in completes(m):
            done_by.setdefault(n, m["iid"])
    for i in issues:
        n, labels, state = i["iid"], i.get("labels") or [], i["state"]
        cur = sorted([l for l in labels if l in ORDER], key=ORDER.get)
        if state == "closed":
            if "state::done" not in labels and "state::dropped" not in labels:
                acts.append((n, "set", "state::done"))
            continue
        if n in done_by and n not in in_review:
            acts.append((n, "close", done_by[n]))
            continue
        if "type::epic" in labels:                # R6: a container, never a card in a state column
            if cur:
                acts.append((n, "clear", ""))
            continue
        if "state::blocked" in cur:
            want = "state::blocked"
        elif n in in_review:
            want = "state::in-review"
        elif n in working:
            want = "state::in-progress"          # R7: a fresh lane branch, no MR yet
        elif cur and cur[0] in ("state::in-review", "state::in-progress"):
            want = "state::ready"                # R4/R7: no MR and no fresh branch -> not in flight
        elif cur:
            want = cur[0]
        else:
            want = "state::ready"
        if cur != [want]:
            acts.append((n, "set", want))
    return acts


def self_test():
    I = lambda n, labels=(), st="opened": {"iid": n, "labels": list(labels), "state": st}
    M = lambda n, t="", d="": {"iid": n, "title": t, "description": d}
    issues = [I(1), I(2, ["state::ready", "state::in-progress"]), I(3, ["state::ready"]),
              I(4, ["state::in-review"]), I(5, ["state::blocked"]), I(6, ["state::ready"]),
              I(7, [], "closed"), I(8, ["state::in-progress"])]
    open_mrs = [M(100, "Relates to #3: x"), M(101, "Relates to #5: y")]
    merged = [M(90, "Relates to #6", "body\nCompletes #6"), M(91, "Relates to #8", "fix(#8) Relates to #8")]
    issues += [I(9, ["state::ready", "type::epic"]), I(10, ["type::epic"]), I(11, ["state::ready"]),
               I(12, ["state::in-progress"]), I(13, ["state::blocked"])]
    got = sorted(plan(issues, open_mrs, merged, working={8, 11, 13}))
    want = sorted([(1, "set", "state::ready"), (2, "set", "state::ready"),
                   (3, "set", "state::in-review"), (4, "set", "state::ready"),
                   (6, "close", 90), (7, "set", "state::done"),
                   (9, "clear", ""), (11, "set", "state::in-progress"), (12, "set", "state::ready")])
    # 5 stays blocked although an MR references it; 8 is NOT closed (no Completes trailer) and stays
    # in-progress because its branch is fresh; 2 and 12 claimed in-progress with no branch -> ready;
    # 9 loses its state label and 10 is left alone (epics); 13 stays blocked despite a branch.
    if got != want:
        print("SELF-TEST FAILED\n got: %s\nwant: %s" % (got, want)); sys.exit(1)
    print("self-test ok: %d actions, blocked kept, no close without 'Completes #N'" % len(got))


if "--self-test" in sys.argv:
    self_test(); sys.exit(0)

import jack_ops as j


def pages(path):
    out, page = [], 1
    while True:
        sep = "&" if "?" in path else "?"
        r = j.gl(f"{path}{sep}per_page=100&page={page}")
        if r is None:
            # Say WHY (host, HTTP code, curl error; never the token or proxy credentials).
            d = j.curl(["-m", "25", "-sS", "-o", "/dev/null", "-w", "%{http_code}",
                        f"{j.API}/projects/{j.PROJECT}{path}"])
            print(f"diag: api_host={j.API_HOST} configured={j.API_CONFIGURED} "
                  f"token_set={bool(j.token())} http={d.stdout.strip()!r} rc={d.returncode} "
                  f"err={d.stderr.strip()[:200]!r}", file=sys.stderr)
            sys.exit(f"ERROR: fetch failed for {path} — refusing to act on a partial view")
        out += r
        if len(r) < 100:
            return out
        page += 1


FAILED = []


def write(verb, path, body):
    """A write that does not land is a FAILURE, not a warning: curl exits 0 on an HTTP 401/403,
    so the status code is checked (the first live run reported 124 changes and applied none)."""
    r = j.curl(["-m", "25", "-sS", "-o", "/dev/null", "-w", "%{http_code}", "-X", verb,
                "-H", "Content-Type: application/json", "--data", json.dumps(body),
                f"{j.API}/projects/{j.PROJECT}{path}"])
    code = r.stdout.strip()
    if r.returncode != 0 or not code.startswith("2"):
        FAILED.append(f"{verb} {path} http={code!r} rc={r.returncode} err={r.stderr.strip()[:120]!r}")


issues = pages("/issues?state=opened") + pages("/issues?state=closed&updated_after=" +
                                              urllib.parse.quote("2026-11-01T00:00:00Z"))
open_mrs = pages("/merge_requests?state=opened")
merged = pages("/merge_requests?state=merged&order_by=updated_at&sort=desc&updated_after=" +
               urllib.parse.quote("2026-11-11T00:00:00Z"))
import datetime
FRESH_DAYS = 3
BRANCH_ISSUE = re.compile(r"(?:^|/)(\d+)-")
cutoff = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=FRESH_DAYS)
working = set()
for b in pages("/repository/branches"):
    m = BRANCH_ISSUE.search(b.get("name") or "")
    when = ((b.get("commit") or {}).get("committed_date") or "").replace("Z", "+00:00")
    try:
        fresh = bool(when) and datetime.datetime.fromisoformat(when) >= cutoff
    except ValueError:
        fresh = False
    if m and fresh and not b.get("merged"):
        working.add(int(m.group(1)))
acts = plan(issues, open_mrs, merged, working)
for n, op, arg in acts:
    print(("DRY " if DRY else "") + f"#{n} {op} {arg}")
    if DRY:
        continue
    if op == "set":
        write("PUT", f"/issues/{n}", {"add_labels": arg,
              "remove_labels": ",".join(s for s in STATES if s != arg)})
    elif op == "clear":
        write("PUT", f"/issues/{n}", {"remove_labels": ",".join(STATES)})
    else:
        write("POST", f"/issues/{n}/notes", {"body": f"board-sync: closed — !{arg} says `Completes #{n}`."})
        write("PUT", f"/issues/{n}", {"state_event": "close", "add_labels": "state::done",
              "remove_labels": ",".join(s for s in STATES if s != "state::done")})
print(f"board-sync: {len(acts)} change(s){' (dry run)' if DRY else ''}, {len(FAILED)} write(s) failed")
for f in FAILED[:10]:
    print("FAILED: " + f, file=sys.stderr)
if FAILED:
    sys.exit(1)
PY
