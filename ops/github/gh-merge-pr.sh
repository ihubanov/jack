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
# Both of GitHub's ASYNCHRONOUS answers — uncomputed mergeability, and a check rollup still running —
# are RETRIED on a backoff and bounded; retrying is the normal case, not an error. A FAILED check is
# final at that sha and is not retried.
#
# NEVER THE PUBLIC REPO: every call names `ihubanov/jack-internal` explicitly (rule 3 in ghlib). A
# bare PR number would otherwise resolve through this checkout's git remote, which is the GitLab
# fleet — and `ihubanov/jack` is a hard error however it is spelled (encoded, cased, `.git`, URL).
# `--repo` exists so a caller can prove the refusal.
#
# Exit codes: 0 merged | 1 checklist failure | 2 head moved | 3 update-branch needed
#             4 not mergeable | 5 gh failed
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 - "$HERE" "$@" <<'PY'
import copy, os, sys, time

HERE = sys.argv[1]
sys.path.insert(0, HERE)
import ghlib as G


def run(number, sha, fixture=None, log=None, retries=6, delay=0.0, say=print,
        repo=G.INTERNAL_REPO):
    """Bounded retry while the answer is not yet available, then act or stop.

    TWO things are retried, for the same reason — GitHub reports both asynchronously and neither
    answer is final at the first read:
      * `unknown`        mergeability has not been computed yet (a normal wait, not an error);
      * `pending-checks` checks are still running. A FAILED check is NOT retried: it is final at
                         this sha, so waiting cannot change it.
    The delay BACKS OFF (base * 2**attempt) and the loop is bounded by `retries`; on exhaustion the
    tool STOPS and says so rather than merging on a stale reading. The merge itself always carries
    `sha` (`--match-head-commit`), so even a head that moved mid-wait cannot be merged unchecked.

    NOTE the read is re-done each attempt rather than reusing the first: the checks and the base
    tip are what the retry is waiting on, and a cached copy would retry the same stale answer.
    """
    gh = G.Gh(fixture=fixture, log=log, repo=repo)
    detail = "no attempt"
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

        retryable = verdict in ("unknown", "pending-checks")
        if retryable and attempt + 1 < retries:
            say("%s — retrying %d/%d"
                % (detail, attempt + 1, retries))
            if delay:
                time.sleep(delay * (2 ** attempt))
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
        if retryable:
            # Out of attempts on something that never settled. A pending rollup is a checklist
            # failure (it will pass later); uncomputed mergeability is a not-mergeable one.
            say("REFUSED: %s — never settled after %d attempt(s); NOT merged"
                % (detail, retries))
            return (G.EXIT_NOT_MERGEABLE if verdict == "unknown" else G.EXIT_CHECKLIST), detail

        # Every check passed against `sha`; the merge pins that same sha.
        gh.merge(number, sha)
        after = gh.merged_pr(number)
        if (after.get("state") or "") != "MERGED":
            say("MERGE SENT but the PR reads %r — NOT confirmed merged" % (after.get("state"),))
            return G.EXIT_GH, "merge not confirmed"
        say("MERGED #%s at %s (merge commit %s)"
            % (number, sha[:12], (after.get("mergeCommit") or {}).get("oid", "?")[:12]))
        return G.EXIT_OK, ""
    return G.EXIT_NOT_MERGEABLE, detail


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
    # The colon form: GitHub closes on `Fixes: #N` too. The gate shipped without it once (the
    # policy tool had it, this shared expression did not), so it is pinned carrier by carrier.
    for label, p, commits, carrier in [
            ("BODY", dict(body="Fixes: #12"), subs("x"), "BODY"),
            ("TITLE", dict(title="Closes: #709: x"), subs("x"), "TITLE"),
            ("Commit SUBJECT", {}, subs("Relates to #709: x", "Resolved: #12"), "commit subject")]:
        code, out, _ = go(fixture(pr=pr(**p), commits=commits, merge={}))
        check("the COLON form in the %s refuses" % label,
              code == 1 and carrier in out[-1], " | ".join(out))
    check("closing_hits agrees with itself on every separator",
          all(G.closing_hits(t) for t in ("fixes #1", "Fixes: #1", "fix(#1)", "closed #1",
                                          "Resolved: #1")), "")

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

    # ---- rule 2: JSON from `gh api` can carry raw control chars; the parse must survive them
    RAW = open(os.path.join(G.FIXTURES, "pr-control-char.json")).read()
    try:
        parsed = G.parse_json(RAW, "pr view 7")
        check("a body carrying raw control chars parses", parsed.get("number") == 7, repr(parsed)[:200])
    except Exception as exc:                                   # noqa: BLE001
        check("a body carrying raw control chars parses", False, "%s: %s" % (type(exc).__name__, exc))
    try:
        parsed = G.parse_json('{"body": "a \x01 b", "n": 1}', "pr view 8")
        check("a control char inside a string survives intact",
              parsed.get("body") == "a \x01 b", repr(parsed)[:120])
    except Exception as exc:                                   # noqa: BLE001
        check("a control char inside a string survives intact", False,
              "%s: %s" % (type(exc).__name__, exc))
    try:
        G.parse_json('{"a": 1,, "b": 2}', "pr view 9")
        check("broken JSON raises GhError, not JSONDecodeError", False, "no exception")
    except G.GhError as exc:
        msg = str(exc)
        check("broken JSON raises GhError, not JSONDecodeError", True)
        check("the parse error reports the offending shape (offset + excerpt)",
              "offset" in msg and "pr view 9" in msg, msg)
    except Exception as exc:                                   # noqa: BLE001
        check("broken JSON raises GhError, not JSONDecodeError", False, type(exc).__name__)
    try:
        G.parse_json('["not", "an", "object"]', "pr view 10", want=dict)
        check("a wrong top-level shape is reported", False, "no exception")
    except G.GhError as exc:
        check("a wrong top-level shape is reported", "list" in str(exc), str(exc))

    # ---- rule 3: never act on the public repo
    INTERNAL = "ihubanov/jack-internal"
    for spelling in (INTERNAL, "ihubanov%2Fjack-internal", "IHUBANOV/Jack-Internal",
                     " ihubanov/jack-internal ", "ihubanov/jack-internal.git", "/ihubanov/jack-internal/"):
        check("accepted target spelling %r" % spelling, G.require_internal(spelling) == INTERNAL,
              repr(G.require_internal(spelling)))
    for spelling in ("ihubanov/jack", "ihubanov%2Fjack", "ihubanov/jack.git", "IHUBANOV/JACK",
                     "someorg/thing", ""):
        try:
            G.require_internal(spelling)
            check("public/foreign target %r refuses" % spelling, False, "was accepted")
        except G.GhError as exc:
            check("public/foreign target %r refuses" % spelling, True)
            check("  ...and the refusal names both repos", "jack-internal" in str(exc),
                  str(exc))
    # A bare PR number must not resolve through the (wrong) git remote: every real call names the
    # repo, and the api paths spell it rather than using the {owner}/{repo} placeholder.
    default = G.Gh()
    check("the default target is the internal repo", default.repo == INTERNAL, default.repo)
    log = []
    gh = G.Gh(fixture={k: copy.deepcopy(RECORDED) for k in ("pr", "commits")} |
              {"commits": subs("x")}, log=log)
    gh.pr(7)
    check("a bare PR read still names the repo on argv (-R)",
          any(INTERNAL in a for a in log), str(log))
    log = []
    gh = G.Gh(fixture={"base_tip": TIP, "base_files": DISJOINT}, log=log)
    gh.base_tip(RECORDED)
    gh.base_files(RECORDED)
    check("api reads spell owner/repo instead of the {owner}/{repo} placeholder",
          all(not any("{owner}" in a for a in call) for call in log), str(log))
    check("api reads name the internal repo", all(any("ihubanov/jack-internal" in a for a in call)
                                                  for call in log), str(log))
    log = []
    try:
        # Refused at CONSTRUCTION, before any call — a foreign Gh cannot exist.
        G.Gh(repo="ihubanov/jack", fixture={"pr": copy.deepcopy(RECORDED)}, log=log)
        check("a foreign repo refuses in fixture mode too", False, "was accepted")
    except G.GhError:
        check("a foreign repo refuses in fixture mode too", True)
    check("a refused foreign call executes nothing", log == [], str(log))

    # ---- rule 1: checks still in progress are RETRIED (bounded), then stop without merging
    PENDING = G.load_fixture("pr-checks-pending")
    fx = fixture(pr=PENDING, commits=subs("x"), pr_retry_1=PENDING, pr_retry_2=pr(),
                 after={"state": "MERGED", "mergeCommit": {"oid": "c" * 40}}, merge={})
    code, out, log = go(fx)
    check("pending checks are retried until the rollup settles, then merge",
          code == 0 and any("pending" in l and "retrying" in l for l in out), " | ".join(out))
    check("the merge after a pending retry is still pinned",
          any("--match-head-commit" in a and SHA in a for a in log), str(log))
    code, out, log = go(fixture(pr=PENDING, commits=subs("x"), pr_retry_1=PENDING,
                                pr_retry_2=PENDING, merge={}), retries=3)
    check("pending checks that never finish STOP bounded (exit 1), never merge",
          code == 1 and "never settled" in out[-1] and "NOT merged" in out[-1], " | ".join(out))
    check("the bounded pending stop sends no merge", not any("merge" in a for a in log), str(log))
    code, out, _ = go(fixture(pr=PENDING, commits=subs("x"), pr_retry_1=pr(headRefOid="d" * 40),
                              merge={}))
    check("a head that moves during a pending retry is STALE, not merged under the old sha",
          code == 2, " | ".join(out))
    code, out, _ = go(fixture(pr=pr(statusCheckRollup=[{"name": "t", "conclusion": "FAILURE"}]),
                              commits=subs("x"), pr_retry_1=pr(), merge={}))
    check("a FAILED check is not retried (only pending is)", code == 1, " | ".join(out))

    # ---- rule 4: base moved AND file overlap, from the fixture files
    BASE_MOVED_OVERLAP = G.load_fixture("pr-base-moved-overlap")
    BASE_MOVED_DISJOINT = G.load_fixture("pr-base-moved-disjoint")
    COMPARE_OVERLAP = G.load_fixture("compare-base-moved-overlap")
    COMPARE_DISJOINT = G.load_fixture("compare-base-moved-disjoint")
    code, out, log = go(fixture(pr=BASE_MOVED_OVERLAP, commits=subs("x"), base_tip=MOVED,
                                base_files=COMPARE_OVERLAP, merge={}))
    check("base moved + overlap refuses (exit 3)", code == 3, " | ".join(out))
    check("the refusal NAMES the overlapping path", "a.rs" in out[-1], " | ".join(out))
    check("base moved + overlap sends no merge", not any("merge" in a for a in log), str(log))
    code, out, _ = go(fixture(pr=BASE_MOVED_DISJOINT, commits=subs("x"), base_tip=MOVED,
                              base_files=COMPARE_DISJOINT, merge={}))
    check("base moved WITHOUT overlap still merges", code == 0, " | ".join(out))

    # ---- rule 2 wired end to end: a merge driven by the control-char fixture lands
    CONTROL = G.load_fixture("pr-control-char")
    code, out, _ = go(fixture(pr=CONTROL, commits=subs("Relates to #709: x"),
                              after={"state": "MERGED", "mergeCommit": {"oid": "c" * 40}},
                              merge={}))
    check("a PR whose body carries control chars merges", code == 0, " | ".join(out))

    # ---- both `commits` shapes: this previously ran ONLY in fixture mode, which serves the bare
    # list, so it stayed green until the first live PR answered `{"commits": [...]}` and the
    # `want=list` shape check blew up. Both shapes are driven through the real `Gh.commits` path;
    # only the recorded payload differs.
    gh = G.Gh(fixture={})
    gh.fixture["wrapped"] = {"commits": [{"messageHeadline": "Relates to #73: live"}]}
    check("a LIVE wrapped {'commits': [...]} read unwraps to the subjects",
          gh.commits(7, key="wrapped") == ["Relates to #73: live"],
          repr(gh.fixture["wrapped"]))
    gh.fixture["bare"] = [{"messageHeadline": "Relates to #73: fixture"}]
    check("a FIXTURE bare list still reads the same subjects",
          gh.commits(7, key="bare") == ["Relates to #73: fixture"],
          repr(gh.fixture["bare"]))
    gh.fixture["empty-wrap"] = {"commits": []}
    check("an empty wrapped read is an empty list, not a crash",
          gh.commits(7, key="empty-wrap") == [], repr(gh.fixture["empty-wrap"]))
    gh.fixture["neither"] = {"something": "else"}
    try:
        gh.commits(7, key="neither")
        check("a dict with no `commits` key raises", False, "no GhError")
    except G.GhError as exc:
        check("a dict with no `commits` key raises rather than reading as no commits",
              "no `commits` key" in str(exc), str(exc))
    gh.fixture["commits-str"] = {"commits": "not-a-list"}
    try:
        gh.commits(7, key="commits-str")
        check("a non-list `commits` raises", False, "no GhError")
    except G.GhError as exc:
        check("a non-list `commits` raises naming the type", "str" in str(exc), str(exc))
    # `parse_json` must encode a non-str for ANY call, not only when `want` is passed: with `want`
    # unset the old guard skipped the encoding and the value reached the control-char regex as a
    # bare object.
    check("parse_json encodes a non-str with no `want` given",
          G.parse_json({"a": [1, "x"]}) == {"a": [1, "x"]})

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: label/draft/sha/check/closing-keyword/base-move all gate a merge; "
          "UNKNOWN mergeability retries and timeouts refuse; the merge pins the sha; "
          "both `commits` shapes read.")
    return 0


if __name__ == "__main__":
    argv = sys.argv[2:]
    if not argv or argv[0] in ("-h", "--help"):
        print("usage: gh-merge-pr.sh <number> <full-head-sha> [--repo R] | --self-test",
              file=sys.stderr)
        raise SystemExit(2)
    if argv[0] == "--self-test":
        raise SystemExit(self_test(HERE))
    repo = G.INTERNAL_REPO
    rest = []
    i = 0
    while i < len(argv):
        if argv[i] == "--repo":
            if i + 1 >= len(argv):
                print("gh-merge-pr: --repo needs a value", file=sys.stderr)
                raise SystemExit(2)
            repo = argv[i + 1]
            i += 2
        else:
            rest.append(argv[i])
            i += 1
    argv = rest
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
        code, _ = run(int(num), sha_arg, repo=repo)
    except G.GhError as exc:
        print("gh-merge-pr: %s" % exc, file=sys.stderr)
        raise SystemExit(G.EXIT_GH)
    raise SystemExit(code)
PY
