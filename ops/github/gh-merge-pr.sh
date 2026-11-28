#!/usr/bin/env bash
# Supervisor PR merge, GitHub mirror of the GitLab MR merge (#709 phase 3).
#
#   ops/github/gh-merge-pr.sh <number> <full-head-sha>   # run the checklist, then merge PINNED
#   ops/github/gh-merge-pr.sh --self-test                # both branches of every check, offline
#
# WHY THE SHA IS AN ARGUMENT: GitHub computes `mergeable` asynchronously, so anything read at time T
# is already stale by the time a merge is sent. The merge therefore carries
# `--match-head-commit <sha>` (GitHub's spelling of GitLab's `expected_head_sha`): if the head moved
# the merge is REFUSED rather than merging a commit whose checks nobody saw.
#
# The checklist is the operator's, unchanged from GitLab:
#   1. the `by-jack` label is present            — only the supervisor merges these
#   2. the PR is not a draft
#   3. the head is the sha we were given          (else: STALE, re-run against the new head)
#   4. every check at that sha is green           — a skipped/cancelled check is NOT green (#217)
#   5. no closing keyword in the title, the body, or any commit subject — GitHub auto-closes on all
#      three, bypassing architect-only closure (§10). The title/body check is case-insensitive and
#      matches anywhere; the same expression as the GitLab guard, so the two agree
#   6. the base has not moved under us with overlapping files — if it has, UPDATE THE BRANCH first
#      and re-run, because the fusing of two later commits has never been tested
# Mergeability is then RETRIED while GitHub still reports UNKNOWN; retrying is the normal case, not
# an error (the GitLab side needs no such wait because it computes mergeability on demand).
#
# Exit codes: 0 merged | 1 checklist failure | 2 head moved | 3 update-branch needed
#             4 not mergeable | 5 gh failed
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 - "$HERE" "$@" <<'PY'
import copy, sys, time

HERE = sys.argv[1]
sys.path.insert(0, HERE)
import ghlib as G


def run(number, sha, fixture=None, log=None, retries=6, delay=0.0, say=print):
    gh = G.Gh(fixture=fixture, log=log)
    for attempt in range(retries):
        if fixture is not None and attempt and ("pr_retry_%d" % attempt) in fixture:
            pr = gh.pr(number, key="pr_retry_%d" % attempt)
        else:
            pr = gh.pr(number)
        commits = gh.commits(number)
        if fixture is None or "base_tip" in fixture:
            base_tip = gh.base_tip(pr)
        else:
            base_tip = None
        if base_tip:
            base_files = gh.base_files(pr)
        else:
            base_files = []
        verdict, detail = G.checklist(number, sha, pr, commits, base_files, base_tip, say)

        if verdict == "unknown" and attempt + 1 < retries:
            say("mergeability not computed yet (%s) — retrying %d/%d"
                % (detail, attempt + 1, retries))
            if delay:
                time.sleep(delay)
            continue

        if verdict == "checklist":
            say("REFUSED: %s" % detail)
            return G.EXIT_CHECKLIST, detail
        if verdict == "stale":
            say("STALE: %s — re-run against the new head" % detail)
            return G.EXIT_STALE_SHA, detail
        if verdict == "not-mergeable":
            say("NOT MERGEABLE: %s" % detail)
            return G.EXIT_NOT_MERGEABLE, detail
        if verdict == "needs-update":
            say("UPDATE FIRST: %s" % detail)
            return G.EXIT_NEEDS_UPDATE, detail
        if verdict == "unknown":
            say("REFUSED: mergeability never settled after %d attempt(s) (%s) — NOT merged"
                % (retries, detail))
            return G.EXIT_NOT_MERGEABLE, detail

        # Every check passed against `sha`; the merge pins that same sha.
        gh.merge(number, sha)
        after = gh.merged_pr(number)
        if (after.get("state") or "") != "MERGED":
            say("MERGE SENT but the PR reads %r — NOT confirmed merged" % (after.get("state"),))
            return G.EXIT_GH, "merge not confirmed"
        say("MERGED #%s at %s (merge commit %s)"
            % (number, sha[:12], (after.get("mergeCommit") or {}).get("oid", "?")[:12]))
        return G.EXIT_OK, ""
    return G.EXIT_NOT_MERGEABLE, "retries exhausted"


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

    def subs(*lines):
        """Commit fixtures in the shape real `gh` returns (objects, not bare strings)."""
        return [{"messageHeadline": l} for l in lines]

    # Fixture files, not inline literals.
    AFTER = G.load_fixture("pr-after-merge")
    AFTER_OPEN = G.load_fixture("pr-after-open")
    TIP = G.load_fixture("branch-base-tip")
    MOVED = G.load_fixture("branch-base-moved")
    OVERLAP = G.load_fixture("compare-overlap")
    DISJOINT = G.load_fixture("compare-disjoint")

    def fixture(**over):
        base = dict(pr=None, commits=None, base_files=None, merge=None,
                    after=AFTER,
                    base_tip=None, pr_retry_1=None, pr_retry_2=None)
        base.update(over)
        return {k: v for k, v in base.items() if v is not None}

    # Every case starts from the RECORDED gh payload and mutates one field, so the fixture is what
    # is really driving the test rather than a hand-written object that only resembles gh output.
    RECORDED = G.load_fixture("pr-clean")

    def pr(**over):
        base = copy.deepcopy(RECORDED)
        base.update(over)
        return base

    def go(fx, **kw):
        log = []
        quiet = []
        code, _ = run(7, SHA, fixture=fx, log=log, delay=0, say=quiet.append, **kw)
        return code, quiet, log

    # ---- THE MERGE ITSELF, and that it pins the sha
    fx = fixture(pr=pr(), commits=subs("Relates to #709: x"),
                 after={"state": "MERGED", "mergeCommit": {"oid": "c" * 40}},
                 merge={"ok": True})
    code, out, log = go(fx)
    check("a clean checklist merges", code == 0, " | ".join(out))
    check("the merge PINS the sha (--match-head-commit), never an unpinned merge",
          any("--match-head-commit" in a and SHA in a for a in log), str(log))
    check("a successful merge re-reads the PR instead of assuming it landed",
          any("view" in a for a in log), str(log))

    # ---- the label
    code, out, log = go(fixture(pr=pr(labels=[]), commits=subs("x"), merge={}))
    check("no `by-jack` label refuses", code == 1 and "by-jack" in out[-1], " | ".join(out))
    check("a refusal sends no merge", not any("merge" in a for a in log), str(log))

    # ---- draft
    code, out, _ = go(fixture(pr=pr(isDraft=True), commits=subs("x"), merge={}))
    check("a draft refuses", code == 1 and "DRAFT" in out[-1], " | ".join(out))

    # ---- stale sha — the reason the sha is an argument at all
    code, out, log = go(fixture(pr=pr(headRefOid="d" * 40), commits=subs("x"), merge={}))
    check("a head that moved refuses as STALE (exit 2)", code == 2, " | ".join(out))
    check("a stale head sends no merge", not any("merge" in a for a in log), str(log))

    # ---- closing keywords, all three carriers
    code, out, _ = go(fixture(pr=pr(title="Closes #12 now"), commits=subs("x"), merge={}))
    check("a closing keyword in the TITLE refuses", code == 1 and "TITLE" in out[-1], " | ".join(out))
    code, out, _ = go(fixture(pr=pr(body="this fixes #12"), commits=subs("x"), merge={}))
    check("a closing keyword in the BODY refuses", code == 1 and "BODY" in out[-1], " | ".join(out))
    code, out, _ = go(fixture(pr=pr(), commits=subs("Relates to #709: x", "fixes #12"), merge={}))
    check("a closing keyword in a COMMIT SUBJECT refuses",
          code == 1 and "commit subject" in out[-1], " | ".join(out))
    code, out, _ = go(fixture(pr=pr(title="Relates to #709: x", body="see #12"),
                              commits=subs("Relates to #709: x"), merge={}))
    check("a bare 'Relates to #N' (no keyword) passes", code == 0, " | ".join(out))
    code, out, _ = go(fixture(pr=pr(body="resolve(#12)"), commits=subs("x"), merge={}))
    check("the parenthesised form the supervisor specified is caught",
          code == 1 and "BODY" in out[-1], " | ".join(out))

    # ---- checks
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[{"name": "test", "conclusion": "FAILURE"}]),
                              commits=subs("x"), merge={}))
    check("a failed check refuses", code == 1 and "test" in out[-1], " | ".join(out))
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[{"name": "test", "status": "IN_PROGRESS"}]),
                              commits=subs("x"), merge={}))
    check("a pending check refuses", code == 1 and "pending" in out[-1], " | ".join(out))
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[{"name": "g", "conclusion": "SKIPPED"}]),
                              commits=subs("x"), merge={}))
    check("#217: a SKIPPED check is not a pass — refuses", code == 1 and "never ran" in out[-1],
          " | ".join(out))
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[]), commits=subs("x"), merge={}))
    check("an empty rollup refuses (a failed read is not a pass)", code == 1, " | ".join(out))
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[
        {"name": "a", "state": "SUCCESS"}, {"name": "b", "state": "SUCCESS"}]), commits=subs("x"),
        merge={}))
    check("legacy state=SUCCESS checks pass", code == 0, " | ".join(out))

    # ---- mergeability: UNKNOWN is retried, CONFLICTING is not
    fx = fixture(pr=pr(mergeable="UNKNOWN", mergeStateStatus="UNKNOWN"), commits=subs("x"),
                 pr_retry_1=pr(mergeable="UNKNOWN"), pr_retry_2=pr(),
                 after={"state": "MERGED", "mergeCommit": {"oid": "c" * 40}}, merge={})
    code, out, log = go(fx)
    check("UNKNOWN mergeability is retried until it settles, then merges",
          code == 0 and any("retrying" in l for l in out), " | ".join(out))
    check("the retried merge is still pinned", any("--match-head-commit" in a for a in log), str(log))

    code, out, _ = go(fixture(pr=pr(mergeable="CONFLICTING"), commits=subs("x"), merge={}))
    check("CONFLICTING refuses as not-mergeable (exit 4), no retry",
          code == 4 and "CONFLICTING" in out[-1], " | ".join(out))

    code, out, _ = go(fixture(pr=pr(mergeable="UNKNOWN"), commits=subs("x"), pr_retry_1=pr(mergeable="UNKNOWN"),
                              merge={}), retries=3)
    check("mergeability that never settles refuses rather than merging",
          code == 4 and "never settled" in out[-1], " | ".join(out))

    # ---- base moved + overlap
    code, out, log = go(fixture(pr=pr(), commits=subs("x"), base_tip=MOVED,
                                base_files=OVERLAP, merge={}))
    check("base moved with an OVERLAPPING file demands update-branch (exit 3)",
          code == 3 and "update-branch" in out[-1], " | ".join(out))
    check("the update-branch demand sends no merge", not any("merge" in a for a in log), str(log))

    code, out, _ = go(fixture(pr=pr(), commits=subs("x"), base_tip=MOVED,
                              base_files=DISJOINT, merge={}))
    check("base moved with NO overlap still merges (nothing to reconcile)", code == 0,
          " | ".join(out))

    code, out, _ = go(fixture(pr=pr(baseRefOid="e" * 40), commits=subs("x"), base_tip=MOVED,
                              base_files=OVERLAP, merge={}))
    check("base has NOT moved since the PR's base -> no update-branch demanded", code == 0,
          " | ".join(out))

    # ---- the merge not landing is a failure, not a success
    code, out, _ = go(fixture(pr=pr(), commits=subs("x"), merge={}, after=AFTER_OPEN))
    check("a merge that did not take is exit 5, never 0", code == 5, " | ".join(out))

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: label/draft/sha/check/closing-keyword/base-move all gate a merge; "
          "UNKNOWN mergeability retries and timeouts refuse; the merge pins the sha.")
    return 0


if __name__ == "__main__":
    argv = sys.argv[2:]
    if not argv or argv[0] in ("-h", "--help"):
        print("usage: gh-merge-pr.sh <number> <full-head-sha> | --self-test", file=sys.stderr)
        raise SystemExit(2)
    if argv[0] == "--self-test":
        raise SystemExit(self_test(HERE))
    if len(argv) < 2:
        print("gh-merge-pr: need a PR number AND a full head sha", file=sys.stderr)
        raise SystemExit(2)
    num, sha_arg = argv[0], argv[1]
    if not num.isdigit():
        print("gh-merge-pr: %r is not a PR number" % num, file=sys.stderr)
        raise SystemExit(2)
    if len(sha_arg) != 40:
        print("gh-merge-pr: %r is not a FULL 40-char sha (a short sha cannot be pinned)"
              % sha_arg, file=sys.stderr)
        raise SystemExit(2)
    try:
        code, _ = run(int(num), sha_arg)
    except G.GhError as exc:
        print("gh-merge-pr: %s" % exc, file=sys.stderr)
        raise SystemExit(G.EXIT_GH)
    raise SystemExit(code)
PY
