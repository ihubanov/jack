#!/usr/bin/env bash
# Supervisor PR watcher, GitHub mirror of ops/ci-watch.py (#709 phase 3).
#
#   ops/github/gh-watch.sh              # poll until told to stop; one line per actionable event
#   ops/github/gh-watch.sh --once       # a single pass (what a scheduled task runs)
#   ops/github/gh-watch.sh --self-test  # every event kind and every silence, offline
#
# THE EVENTS, and why each exists:
#   READY <n>:<sha>   the merge gate (gh-merge-pr.sh) would PASS right now. The line carries the
#                     head sha, so the supervisor merges EXACTLY the commit that was judged —
#                     re-reading the sha later is how an unchecked commit gets merged.
#   PR-NEW <n>:<sha>  a PR the previous poll did not see, so a board change cannot pass silently.
#   PR-DRAFT <n>      a PR flipped to or from draft: a draft is invisible to the merge gate.
#   UNLABELLED <n>    no `by-jack` label — outside the supervisor's review path.
#   AUTO-MERGE <n>    `autoMergeRequest` is set. The operator's rule is that the supervisor merges,
#                     so an armed PR is reported rather than trusted.
#   PR-GONE <n>       the PR left the open list (closed or merged).
#   CLEAN             nothing actionable this poll.
#
# A refused READY says WHY on the same line, so "why is it not ready" needs no second command.
# Events are deduped across polls by (kind, number[, sha]) — a still-failing check does not re-print
# every interval — and each poll ends with a POLL summary counting the CURRENT state, because a
# deduped stream alone reads as "all clear" once its events have been printed (#477 on the GitLab
# side, same defect).
#
# Read-only: this script merges nothing. It never writes, so it is safe to run anywhere.
#
# Exit codes: 0 nothing actionable | 3 actionable event(s) | 4 fetch failed (state UNKNOWN)
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 - "$HERE" "$@" <<'PY'
import copy, sys, time

HERE = sys.argv[1]
sys.path.insert(0, HERE)
import ghlib as G


def judge(pr, commits, base_files, base_tip, say):
    """-> (ready?, reason). Reuses the merge gate's own checklist, so READY cannot mean something
    weaker than 'the merge would go through'."""
    if not pr.get("headRefOid"):
        return False, "head sha missing from the list read"
    verdict, detail = G.checklist(pr.get("number"), pr.get("headRefOid"), pr,
                                  commits, base_files, base_tip, say)
    return verdict == "ready", ("%s: %s" % (verdict, detail) if detail else "")


def poll(gh, seen, reported, say):
    """One poll. `seen` is the cross-poll PR set, `reported` the cross-poll event set. Both are
    mutated here and must live across polls."""
    prs = gh.list_open()
    if not isinstance(prs, list):
        raise G.GhError("pr list did not return a list")
    now = {}
    for pr in prs:
        now[pr["number"]] = pr

    actionable = 0

    # ---- PR list changes
    for number in sorted(set(now) - set(seen)):
        pr = now[number]
        key = ("PR-NEW", number, pr.get("headRefOid"))
        if key not in reported:
            reported.add(key)
            say("PR-NEW %s:%s — %r (%s)"
                % (number, (pr.get("headRefOid") or "?")[:12], pr.get("title"), pr.get("state")))
    for number in sorted(set(seen) - set(now)):
        key = ("PR-GONE", number)
        if key not in reported:
            reported.add(key)
            say("PR-GONE %s" % number)

    for number, pr in sorted(now.items()):
        was = seen.get(number)
        if was is not None and bool(was.get("isDraft")) != bool(pr.get("isDraft")):
            key = ("PR-DRAFT", number, bool(pr.get("isDraft")))
            if key not in reported:
                reported.add(key)
                say("PR-DRAFT %s — draft is now %s"
                    % (number, "ON (invisible to the merge gate)" if pr.get("isDraft") else "OFF"))

    # ---- unlabelled and armed, both state facts restated every time they change
    for number, pr in sorted(now.items()):
        names = [l.get("name") if isinstance(l, dict) else l for l in (pr.get("labels") or [])]
        if "by-jack" not in names:
            key = ("UNLABELLED", number)
            if key not in reported:
                reported.add(key)
                say("UNLABELLED %s — no `by-jack` label; outside the supervisor's review path "
                    "(labels=%r)" % (number, names))
            actionable += 1
        else:
            reported.discard(("UNLABELLED", number))
        if pr.get("autoMergeRequest"):
            key = ("AUTO-MERGE", number)
            if key not in reported:
                reported.add(key)
                say("AUTO-MERGE %s — autoMergeRequest is set; the supervisor merge rule says it "
                    "should not be" % number)
            actionable += 1
        else:
            reported.discard(("AUTO-MERGE", number))

    # ---- readiness, which needs the per-PR reads the list does not carry
    ready_now = set()
    for number, pr in sorted(now.items()):
        if pr.get("isDraft") or pr.get("state") != "OPEN":
            continue
        names = [l.get("name") if isinstance(l, dict) else l for l in (pr.get("labels") or [])]
        if "by-jack" not in names:
            continue                    # an unlabelled PR is not the supervisor's to merge yet
        commits = gh.commits(number)
        base_tip = gh.base_tip(pr)
        base_files = gh.base_files(pr) if base_tip else []
        ready, why = judge(pr, commits, base_files, base_tip, say)
        sha = pr.get("headRefOid") or "?"
        if ready:
            ready_now.add(number)
            key = ("READY", number, sha)
            if key not in reported:
                reported.add(key)
                say("READY %s:%s — every checklist item passes at this sha; merging anything else "
                    "is a merge of an unchecked commit" % (number, sha))
            actionable += 1
        else:
            key = ("REFUSED", number, sha)
            if key not in reported and why:
                reported.add(key)
                say("            %s not ready — %s" % (number, why))
        if ready:
            reported.discard(("REFUSED", number, (pr.get("headRefOid") or "?")))
        for stale in [k for k in reported if k[0] == "READY" and k[1] == number and k[2] != sha]:
            reported.discard(stale)

    seen.clear()
    seen.update(now)
    say("POLL %d open PR(s), %d actionable, %d ready at head, %d unlabelled, "
        "%d armed with auto-merge at %s"
        % (len(now), actionable, len(ready_now),
           sum(1 for p in now.values()
               if not [l for l in (p.get("labels") or [])
                       if (l.get("name") if isinstance(l, dict) else l) == "by-jack"]),
           sum(1 for p in now.values() if p.get("autoMergeRequest")),
           time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())))
    return actionable


def self_test(here):
    fails = 0

    def check(name, cond, detail=""):
        nonlocal fails
        if cond:
            print("  ok   %s" % name)
        else:
            print("  FAIL %s%s" % (name, ("\n" + detail) if detail else ""))
            fails += 1

    SHA = "a" * 40
    SHA2 = "f" * 40

    def subs(*l):
        return [{"messageHeadline": x} for x in l]

    # Cases start from the RECORDED gh payload and mutate one field, so the fixture file drives the
    # test rather than an object that merely resembles gh output.
    RECORDED = G.load_fixture("pr-clean")

    def pr(number=7, **over):
        base = copy.deepcopy(RECORDED)
        base["number"] = number
        base.update(over)
        return base

    TIP = G.load_fixture("branch-base-tip")
    DISJOINT = G.load_fixture("compare-disjoint")

    def fixture(**over):
        base = dict(prs=[], commits=subs("x"), base_tip=TIP, base_files=DISJOINT,
                    )
        base.update(over)
        return {k: v for k, v in base.items() if v is not None}

    def go(fx):
        gh = G.Gh(fixture=fx)
        seen, reported, out = {}, set(), []
        actionable = poll(gh, seen, reported, out.append)
        return actionable, out

    # ---- nothing open at all: silent but for the POLL line
    act, out = go(fixture(prs=[]))
    check("no PRs -> no events, exit 0", act == 0, " | ".join(out))

    # ---- a fully clean PR is READY, and the line carries the sha
    act, out = go(fixture(prs=[pr()]))
    check("a clean PR emits READY with its sha",
          any(l.startswith("READY 7:%s" % SHA) for l in out), " | ".join(out))
    check("READY says why the sha matters", any("unchecked commit" in l for l in out),
          " | ".join(out))
    check("a clean PR is actionable (exit 3)", act == 1, " | ".join(out))

    # ---- dedupe: the same state twice prints the events once
    gh = G.Gh(fixture=fixture(prs=[pr()]))
    seen, reported, out = {}, set(), []
    poll(gh, seen, reported, out.append)
    first = len(out)
    poll(gh, seen, reported, out.append)
    check("a second identical poll does not re-print READY",
          not any(l.startswith("READY") for l in out[first:]), " | ".join(out[first:]))
    check("the POLL summary still restates the count on the deduped poll (#477)",
          any("POLL 1 open PR(s), 1 actionable" in l for l in out[first:]), " | ".join(out[first:]))

    # ---- a new head re-emits READY at the NEW sha (a ready sha must not go stale silently)
    gh = G.Gh(fixture=fixture(prs=[pr()]))
    seen, reported, out = {}, set(), []
    poll(gh, seen, reported, out.append)
    gh.fixture["prs"] = [pr(headRefOid=SHA2)]
    poll(gh, seen, reported, out.append)
    check("a moved head emits READY again at the NEW sha",
          any(l.startswith("READY 7:%s" % SHA2) for l in out), " | ".join(out))

    # ---- unlabelled
    act, out = go(fixture(prs=[pr(labels=[])]))
    check("an unlabelled PR emits UNLABELLED and is actionable",
          act >= 1 and any(l.startswith("UNLABELLED 7") for l in out), " | ".join(out))
    check("an unlabelled PR is not called READY",
          not any(l.startswith("READY") for l in out), " | ".join(out))

    # ---- auto-merge armed
    act, out = go(fixture(prs=[pr(autoMergeRequest={"enabledAt": "x"})]))
    check("an armed PR emits AUTO-MERGE", any(l.startswith("AUTO-MERGE 7") for l in out),
          " | ".join(out))

    # ---- drafts
    act, out = go(fixture(prs=[pr(isDraft=True)]))
    check("a draft is not READY", not any(l.startswith("READY") for l in out), " | ".join(out))
    gh = G.Gh(fixture=fixture(prs=[pr(isDraft=True)]))
    seen, reported, out = {}, set(), []
    poll(gh, seen, reported, out.append)
    gh.fixture["prs"] = [pr()]
    poll(gh, seen, reported, out.append)
    check("a draft flipping OFF is reported", any("draft is now OFF" in l for l in out),
          " | ".join(out))

    # ---- new and gone
    gh = G.Gh(fixture=fixture(prs=[]))
    seen, reported, out = {}, set(), []
    poll(gh, seen, reported, out.append)
    gh.fixture["prs"] = [pr()]
    poll(gh, seen, reported, out.append)
    check("a new PR emits PR-NEW", any(l.startswith("PR-NEW 7:") for l in out), " | ".join(out))
    gh.fixture["prs"] = []
    poll(gh, seen, reported, out.append)
    check("a PR leaving the list emits PR-GONE", any(l.startswith("PR-GONE 7") for l in out),
          " | ".join(out))

    # ---- a blocked PR explains itself, offline
    act, out = go(fixture(prs=[pr(statusCheckRollup=[{"name": "test", "conclusion": "FAILURE"}])]))
    check("a failing check is not READY and the refusal names it",
          not any(l.startswith("READY") for l in out) and any("test" in l and "not ready" in l
                                                             for l in out), " | ".join(out))
    act, out = go(fixture(prs=[pr(statusCheckRollup=[{"name": "g", "conclusion": "SKIPPED"}])]))
    check("#217: a skipped check is not READY", not any(l.startswith("READY") for l in out),
          " | ".join(out))
    act, out = go(fixture(prs=[pr(title="Closes #12")]))
    check("a closing keyword blocks READY", not any(l.startswith("READY") for l in out),
          " | ".join(out))

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: READY carries the judged sha and re-emits on a new head; unlabelled, "
          "armed, draft, new and gone all reported; dedupe holds while POLL still counts.")
    return 0


def main(argv):
    once = "--once" in argv
    interval = 30
    for a in argv:
        if a.startswith("--interval="):
            interval = float(a.split("=", 1)[1])
    gh = G.Gh()
    seen, reported = {}, set()
    while True:
        try:
            act = poll(gh, seen, reported, print)
        except G.GhError as exc:
            print("FETCH-FAIL — %s" % exc)
            sys.stdout.flush()
            if once:
                print("NO STATE OBSERVED — the single poll failed; the PR list is UNKNOWN")
                return 4
            time.sleep(interval)
            continue
        sys.stdout.flush()
        if once:
            return 3 if act else 0
        time.sleep(interval)


if __name__ == "__main__":
    argv = sys.argv[2:]
    if argv and argv[0] in ("-h", "--help"):
        print("usage: gh-watch.sh [--once] [--interval=SECONDS] | --self-test", file=sys.stderr)
        raise SystemExit(0)
    if argv and argv[0] == "--self-test":
        raise SystemExit(self_test(HERE))
    raise SystemExit(main(argv))
PY
