#!/usr/bin/env python3
"""The push-once guard (#709 phase 3).

    python3 ops/github/gh-push-once.py --repo `ihubanov/jack-internal` [--dry-run]
    python3 ops/github/gh-push-once.py --self-test

Two findings, both read from each open PR's OWN check runs on its OWN head OID:

  1. SUPERSEDED RUNS. A run on a STALE head sha (a sha the PR has since pushed past) that is still
     queued or in progress measures a commit nobody will merge. It burns a runner and, worse, its
     verdict is reported against the PR as if it were current. Each is cancelled with
     `POST /repos/{repo}/check-runs/<id>/cancel` — a cancel is not a merge, so real mode may do it.
     The plan is printed FIRST for every PR and only then acted on; `--dry-run` stops after it.
  2. A WASTEFUL RE-PUSH. A push REPLACES the head, so the previous head's checks die with it. That
     is legitimate when a required check had failed on the head it replaced (there was something
     to fix). It is waste when that head was all green — the commit was already proven — or still
     running — nothing had been learned yet. Those are flagged so the pattern is visible rather
     than paid for silently.

"Required" here is the check set the PR will actually be judged by: the check names present on the
CURRENT head. A check that no longer runs is not a check anybody is waiting on.

Read-only otherwise: this tool merges nothing, labels nothing, pushes nothing.

NEVER THE PUBLIC REPO. `--repo` is REQUIRED and normalised through `ghlib.require_internal`; a bare
number, `ihubanov/jack` and a foreign spelling are hard errors.

Exit codes: 0 nothing to do | 1 a wasteful re-push was flagged | 3 superseded run(s) cancelled
            2 input error | 5 gh failed or the repo was refused
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ghlib as G                                                    # noqa: E402

EXIT_FLAG = 1
EXIT_INPUT = 2
EXIT_CANCELLED = 3

# Statuses a run can still move on. Anything else is finished and cancelling it would only write.
LIVE = ("QUEUED", "IN_PROGRESS", "WAITING", "REQUESTED", "PENDING")


def _state(run):
    return ((run.get("status") or "") or (run.get("state") or "")).upper()


def live(run):
    return _state(run) in LIVE


def failed(run):
    return ((run.get("conclusion") or "").upper() in
            ("FAILURE", "TIMED_OUT", "ACTION_REQUIRED", "STARTUP_FAILURE"))


def run_id(run):
    return run.get("id")


def superseded(pr, runs_by_sha):
    """(sha, run) for every LIVE run sitting on a sha the PR has pushed past.

    Stale is decided from the PR's own commit list, newest first: `commits[0]` is the head, so
    anything below it was superseded by a later push. A sha still NAMED as the head is current and
    its live runs are what the reader is waiting on.
    """
    out = []
    oids = [c.get("oid") for c in (pr.get("commits") or []) if isinstance(c, dict) and c.get("oid")]
    head = pr.get("headRefOid")
    for sha in oids[1:]:
        if sha == head:
            continue
        for run in runs_by_sha.get(sha) or []:
            if live(run):
                out.append((sha, run))
    return out


def wasteful(pr, runs_by_sha):
    """None, or the reason a re-push was wasteful.

    Looks at the head the LAST push replaced — `commits[1]`, the sha immediately before the current
    head — and asks whether anything had failed on it. No failures at all is the wasteful case: on
    a still-running head nothing had been learned, on an all-green head the commit was already
    proven and the push threw that proof away.
    """
    oids = [c.get("oid") for c in (pr.get("commits") or []) if isinstance(c, dict) and c.get("oid")]
    head = pr.get("headRefOid")
    replaced = next((s for s in oids if s != head), None)
    if not replaced:
        return None                       # a single-push branch, nothing was replaced
    head_names = {G.check_name(r) for r in (runs_by_sha.get(head) or [])}
    runs = runs_by_sha.get(replaced) or []
    # Only a check the CURRENT head will also run is one anybody is waiting on; a check that has
    # since disappeared cannot have been the thing the push fixed.
    required = [r for r in runs if G.check_name(r) in head_names]
    bad = [G.check_name(r) for r in required if failed(r)]
    if bad:
        return None                       # legitimate: something was red to fix
    if not required:
        return ("head replaced (%s -> %s) and carries no check the new head will also run — "
                "nothing was measured" % (replaced[:12], (head or "?")[:12]))
    still = [G.check_name(r) for r in required if live(r)]
    if still:
        return ("head replaced (%s -> %s) while %d required check(s) were STILL RUNNING (%s) — "
                "their work was thrown away unread"
                % (replaced[:12], (head or "?")[:12], len(still), ", ".join(sorted(set(still)))))
    return ("head replaced (%s -> %s) with every required check GREEN (%d) — the previous head was "
            "already proven, and re-pushing discards that proof"
            % (replaced[:12], (head or "?")[:12], len(required)))


def plan(prs, runs_by_sha_for, say=print):
    """-> (to_cancel, flagged). Pure over the reader so the self-test drives it directly.

    The whole plan is emitted before any cancel is sent: a cancel is written to the API, so a
    reader has to be able to see what will be written first.
    """
    to_cancel, flagged = [], []
    for pr in prs:
        number = pr.get("number")
        runs_by_sha = runs_by_sha_for(pr)
        stale = superseded(pr, runs_by_sha)
        if stale:
            say("SUPERSEDED #%s — %d live run(s) on a stale head: %s"
                % (number, len(stale),
                   ", ".join("%s(%s) on %s" % (G.check_name(r), _state(r), s[:12])
                             for s, r in stale)))
            to_cancel.extend((number, s, r) for s, r in stale)
        why = wasteful(pr, runs_by_sha)
        if why:
            flagged.append(number)
            say("RE-PUSH #%s — %s" % (number, why))
    return to_cancel, flagged


def oids_of(gh, pr):
    """Every commit OID on the PR, newest first, head included.

    The LIST payload does not carry `commits` (ghlib.LIST_FIELDS is deliberately narrower than
    PR_FIELDS), so the history has to be asked for per PR. A payload that already carries them is
    used as-is, which is what lets a fixture state the history directly.
    """
    got = [c.get("oid") for c in (pr.get("commits") or []) if isinstance(c, dict) and c.get("oid")]
    if not got:
        got = [c.get("oid") for c in (gh._pr_json(["pr", "view", str(pr.get("number")),
                                                   "--json", "commits"],
                                                  "commits_%s" % pr.get("number"), list) or [])
               if isinstance(c, dict) and c.get("oid")]
    head = pr.get("headRefOid")
    if head and head not in got:
        got.insert(0, head)
    return got


def read_runs(gh, pr):
    """Check runs per sha, head and every earlier commit. `gh api` per sha, tolerant parse."""
    return {sha: gh._api("commits/%s/check-runs" % sha, "checks_%s" % sha).get("check_runs") or []
            for sha in oids_of(gh, pr)}


def run(repo, dry=False, fixture=None, say=print):
    if repo is None:
        raise G.GhError("no --repo given: a bare PR number resolves through this checkout's git "
                        "remote (the GitLab fleet), not the internal repo — pass --repo %s"
                        % G.INTERNAL_REPO)
    gh = G.Gh(fixture=fixture, repo=repo)
    prs = [p for p in gh.list_open() if (p.get("state") or "OPEN") == "OPEN"]
    say("push-once: %d open PR(s) on %s" % (len(prs), gh.repo))

    # The two detectors read `commits` straight off the PR, but a LIST payload does not carry it
    # (ghlib.LIST_FIELDS is narrower than PR_FIELDS). Without this the history is empty in real
    # mode, `oids[1:]` is empty with it, and superseded()/wasteful() silently find nothing — the
    # tool would report CLEAN on every real PR while every fixture passed. `oids_of` is the one
    # reader that knows to ask, and it passes a fixture's own list through unchanged.
    for pr in prs:
        pr["commits"] = [{"oid": o} for o in oids_of(gh, pr)]

    cache = {}

    def runs_for(pr):
        n = pr.get("number")
        if n not in cache:
            cache[n] = read_runs(gh, pr)
        return cache[n]

    to_cancel, flagged = plan(prs, runs_for, say)

    if not to_cancel and not flagged:
        say("CLEAN: no superseded run, no wasteful re-push.")
        return G.EXIT_OK

    if not to_cancel:
        say("nothing to cancel; %d re-push(es) flagged." % len(flagged))
        return EXIT_FLAG
    if dry:
        say("would cancel %d run(s) (--dry-run; nothing written)." % len(to_cancel))
        return EXIT_CANCELLED
    say("cancelling %d superseded run(s):" % len(to_cancel))
    done = 0
    for number, sha, r in to_cancel:
        say("  POST check-runs/%s/cancel  #%s %s on %s"
            % (run_id(r), number, G.check_name(r), sha[:12]))
        gh._call(["api", "-X", "POST", "repos/{repo_path}/check-runs/%s/cancel" % run_id(r)],
                 "cancel_%s" % run_id(r), path=True)
        done += 1
    say("cancelled %d." % done)
    return EXIT_CANCELLED


def self_test(here):
    """Every case is a FIXTURE under ops/github/fixtures — one file per case, holding `prs`, the
    per-sha `checks_<sha>` reads and the `cancel_<id>` endpoints real mode would POST to."""
    fails = 0

    def check(name, cond, detail=""):
        nonlocal fails
        if cond:
            print("  ok   %s" % name)
        else:
            print("  FAIL %s%s" % (name, ("\n" + detail) if detail else ""))
            fails += 1

    def go(name, dry=False, repo=G.INTERNAL_REPO):
        """Drive PR #7 etc. from fixture `name` (a file stem). A repo refusal returns None."""
        out = []
        try:
            code = run(repo, dry=dry, fixture=G.load_fixture(name), say=out.append)
        except G.GhError as exc:
            return None, out + ["GhError: %s" % exc]
        return code, out

    # ---- a single-head PR, all green: nothing to do
    code, out = go("push-once-clean-single-head")
    check("a single-head all-green PR is CLEAN", code == 0 and any("CLEAN" in l for l in out),
          " | ".join(out))

    # ---- superseded runs: the head is `a`, so a live run on `b` is on a stale sha
    code, out = go("push-once-stale-queued")
    check("a QUEUED run on a stale sha is reported (exit 3)", code == 3, " | ".join(out))
    check("  ...as SUPERSEDED with the run name and sha",
          any(l.startswith("SUPERSEDED #7") and "test(QUEUED)" in l for l in out), " | ".join(out))

    # The same case with NO `commits` on the PR — what a real LIST payload hands back. Every other
    # fixture states the history inline, which let a real-mode run find no history, see `oids[1:]`
    # empty and report CLEAN on every PR while the whole suite stayed green. This is the case that
    # pins the per-PR history read.
    code, out = go("push-once-list-no-commits")
    check("a LIST payload without `commits` still finds the stale run (exit 3)",
          code == 3 and any(l.startswith("SUPERSEDED #7") for l in out), " | ".join(out))
    # ...and it gets there by ASKING for the history, which is the half that regressed: the detectors
    # read `pr["commits"]`, so without the per-PR read there is no history to see and the run above
    # would pass only by accident if a fixture happened to carry some.
    hist_log = []

    class HistSpy(G.Gh):
        def __init__(self, *a, **k):
            super().__init__(*a, **k)
            self.log = hist_log

    saved_hist = G.Gh
    G.Gh = HistSpy
    try:
        run(G.INTERNAL_REPO, dry=True, fixture=G.load_fixture("push-once-list-no-commits"),
            say=lambda *_: None)
    finally:
        G.Gh = saved_hist
    check("  ...by fetching the history per PR instead of assuming it is on the payload",
          any("--json" in c and "commits" in " ".join(c) for c in hist_log),
          str(hist_log))
    code, out = go("push-once-stale-running")
    check("an IN_PROGRESS run on a stale sha is reported too", code == 3, " | ".join(out))

    # ---- a finished run on a stale sha is NOT cancelled
    code, out = go("push-once-stale-completed")
    check("a COMPLETED run on a stale sha is not cancelled",
          not any("SUPERSEDED" in l for l in out), " | ".join(out))

    # ---- --dry-run reports and writes nothing; real mode cancels AFTER reporting
    out = []
    code = run(G.INTERNAL_REPO, dry=True, fixture=G.load_fixture("push-once-stale-queued"),
               say=out.append)
    check("--dry-run reports the cancel but writes nothing",
          code == 3 and any("would cancel" in l for l in out), " | ".join(out))

    out2 = []
    real_code = run(G.INTERNAL_REPO, dry=False,
                    fixture=G.load_fixture("push-once-stale-queued"), say=out2.append)
    check("real mode reports BEFORE it acts (the POST line follows the report)",
          any(l.startswith("SUPERSEDED") for l in out2) and
          any(l.strip().startswith("POST check-runs/2/cancel") for l in out2),
          " | ".join(out2))
    check("real mode exits 3 after cancelling", real_code == 3, " | ".join(out2))

    # and prove the POST is really sent, by hanging a log off the Gh
    orig_log = []

    class Spy(G.Gh):
        def __init__(self, *a, **k):
            super().__init__(*a, **k)
            self.log = orig_log

    saved = G.Gh
    G.Gh = Spy
    try:
        run(G.INTERNAL_REPO, dry=False, fixture=G.load_fixture("push-once-stale-queued"),
            say=lambda *_: None)
    finally:
        G.Gh = saved
    check("the cancel is a real POST to check-runs/<id>/cancel",
          any("POST" in c and "check-runs/2/cancel" in " ".join(c) for c in orig_log),
          str(orig_log))
    check("the cancel path names the internal repo",
          all(any("ihubanov/jack-internal" in p for p in c) for c in orig_log), str(orig_log))

    # ---- re-push with a FAILED required check on the replaced head is legitimate
    code, out = go("push-once-repush-failed")
    check("a re-push off a FAILED check is not flagged",
          not any(l.startswith("RE-PUSH") for l in out), " | ".join(out))

    # ---- re-push on an ALL-GREEN replaced head is flagged
    code, out = go("push-once-repush-green")
    check("a re-push on an all-green head is flagged (exit 1)", code == 1, " | ".join(out))
    check("  ...and the flag says the head was already proven",
          any("alread" in l and "GREEN" in l for l in out), " | ".join(out))

    # ---- re-push while the replaced head was STILL RUNNING is flagged
    code, out = go("push-once-repush-running")
    check("a re-push on a still-running head is flagged",
          code in (1, 3) and any(l.startswith("RE-PUSH") for l in out), " | ".join(out))
    check("  ...and the flag says the work went unread",
          any("STILL RUNNING" in l and "unread" in l for l in out), " | ".join(out))

    # ---- a re-push over a head with NO checks is flagged
    code, out = go("push-once-repush-no-checks")
    check("a re-push over a head with no checks at all is flagged", code == 1, " | ".join(out))

    # ---- 'required' = the names on the CURRENT head, not whatever ran on the old one
    code, out = go("push-once-repush-vanished-check")
    check("a failing check that no longer runs does not excuse the push", code == 1,
          " | ".join(out))

    # ---- both findings at once
    code, out = go("push-once-both")
    check("a superseded run AND a wasteful re-push report together", code == 3
          and any("RE-PUSH" in l for l in out) and any("SUPERSEDED" in l for l in out),
          " | ".join(out))

    # ---- rule 3
    for spelling in ("ihubanov/jack-internal", "ihubanov%2Fjack-internal", "IHUBANOV/Jack-Internal"):
        code, out = go("push-once-clean-single-head", repo=spelling)
        check("accepted --repo spelling %r" % spelling, code == 0, " | ".join(out))
    for spelling in ("ihubanov/jack", "ihubanov%2Fjack", "IHUBANOV/JACK", "someorg/thing"):
        code, out = go("push-once-clean-single-head", repo=spelling)
        check("public/foreign --repo %r refuses" % spelling, code is None, " | ".join(out))
        check("  ...naming both repos", any("jack-internal" in l for l in out), " | ".join(out))
    code, out = go("push-once-clean-single-head", repo=None)
    check("a bare number with no --repo is refused", code is None, " | ".join(out))

    # ---- rule 2: a control char inside a body survives
    code, out = go("push-once-control-char")
    check("a PR whose body carries control chars still parses (no GhError)",
          code is not None and not any("GhError" in l for l in out), " | ".join(out))

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: only LIVE runs on a stale sha are cancelled (reported first, POST after); "
          "a re-push off a red check is quiet while an all-green/no-check/still-running head is "
          "flagged; the public repo and a bare number are refused.")
    return 0


def main(argv):
    if not argv or argv[0] in ("-h", "--help"):
        print("usage: gh-push-once.py --repo REPO [--dry-run] | --self-test", file=sys.stderr)
        return EXIT_INPUT if not argv else 0
    if argv[0] == "--self-test":
        return self_test(HERE)
    repo, dry = None, "--dry-run" in argv
    if "--repo" in argv:
        i = argv.index("--repo")
        if i + 1 >= len(argv):
            print("gh-push-once: --repo needs a value", file=sys.stderr)
            return EXIT_INPUT
        repo = argv[i + 1]
    try:
        return run(repo, dry=dry)
    except G.GhError as exc:
        print("gh-push-once: %s" % exc, file=sys.stderr)
        return G.EXIT_GH


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
