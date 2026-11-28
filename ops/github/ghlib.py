"""Shared helpers for the ops/github/ supervisor tools (#709 phase 3).

GitHub mirror of the GitLab supervisor path. Everything here is offline-testable: the tools talk to
`gh` through `Gh`, and `Gh` is replaced by a recorded-fixture reader under --self-test, so no test
needs a network or a token.

Auth is `gh`'s own: whatever the caller's `gh auth status` already holds. No token is written to a
file, and none is passed on a command line.
"""
import json
import os
import re
import subprocess

EXIT_OK = 0
EXIT_CHECKLIST = 1
EXIT_STALE_SHA = 2
EXIT_NEEDS_UPDATE = 3
EXIT_NOT_MERGEABLE = 4
EXIT_GH = 5

# GitHub auto-closes from the PR TITLE, BODY and every commit subject on merge, and its pattern is
# case-insensitive and matches anywhere — the same hazard as the GitLab guard (§10). The supervisor
# gave this exact expression; it is used verbatim so both tools agree.
CLOSING = re.compile(r"(?i)\b(close[sd]?|fix(e[sd])?|resolve[sd]?)(\s+|\()#\d+")

FIXTURES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures")

# The PR fields every read asks for. `mergeable`/`mergeStateStatus` are what GitHub computes
# asynchronously, which is why the merge gate RETRIES instead of trusting the first read.
PR_FIELDS = ("number,state,isDraft,labels,headRefOid,baseRefName,baseRefOid,title,body,"
             "mergeable,mergeStateStatus,statusCheckRollup,files,autoMergeRequest,mergedAt")

# The same fields for a LIST read. `mergedAt` and `state` are included so a closed PR that the API
# returns anyway is spotted from the payload rather than trusted to have been filtered.
LIST_FIELDS = ("number,state,isDraft,labels,headRefOid,baseRefName,baseRefOid,title,body,"
               "mergeable,mergeStateStatus,statusCheckRollup,files,autoMergeRequest,updatedAt")


class GhError(RuntimeError):
    """gh itself failed, or the fixture has no such key. Never coerced into a pass."""


def closing_hits(text):
    """Every closing-keyword match in `text`, as the matched spans' text."""
    return [m.group(0) for m in CLOSING.finditer(text or "")]


class Gh:
    """One `gh` surface. With `fixture` set nothing touches the network.

    In fixture mode a key maps to a recorded value, or to a LIST of values consumed in order (so a
    retry can be driven by playback: first read UNKNOWN, second MERGEABLE). An exhausted list keeps
    replaying its last entry, which is what a real read does once GitHub settles.
    """

    def __init__(self, fixture=None, log=None):
        self.fixture = fixture
        self.log = log

    # -- transport -------------------------------------------------------------------------------
    def _call(self, args, key):
        """One logical gh call: in fixture mode log the same argv shape a real call would use and
        serve `key`, so a test's call-log is the real trace."""
        if self.log is not None:
            self.log.append(tuple(args))
        if self.fixture is not None:
            return self._key(key)
        return self._exec(*args)

    def _exec(self, *args):
        if self.fixture is not None:
            raise AssertionError("fixture mode must be driven by key")
        try:
            # `-R` is never passed: the tools run in the repo they supervise, exactly like the
            # GitLab ones do with project 13.
            out = subprocess.run(["gh"] + list(args), capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.SubprocessError) as exc:
            raise GhError("gh %s failed: %s" % (" ".join(args), exc))
        if out.returncode != 0:
            raise GhError("gh %s exited %d: %s"
                          % (" ".join(args), out.returncode, (out.stderr or "").strip()[:400]))
        return out.stdout

    def _key(self, key):
        """The fixture value, verbatim. Retry steps use DISTINCT keys (pr_retry_1, …) rather than a
        playback list, so a list here always means 'the value is a list' (commits, checks, files)."""
        if key not in self.fixture:
            raise GhError("fixture has no key %r" % key)
        return self.fixture[key]

    # -- reads -----------------------------------------------------------------------------------
    def list_open(self, key="prs"):
        """Every OPEN PR. The state filter is explicit: a closed PR must not be judged READY."""
        return self._call(["pr", "list", "--state", "open", "--limit", "200",
                           "--json", LIST_FIELDS], key)

    def pr(self, number, key="pr"):
        return self._call(["pr", "view", str(number), "--json", PR_FIELDS], key)

    def commits(self, number, key="commits"):
        """Commit subjects. GitHub truncates at 100; the cap is reported, never silently assumed
        complete."""
        raw = self._call(["pr", "view", str(number), "--json", "commits"], key)
        return [((c.get("messageHeadline") or "")) for c in raw]

    def base_tip(self, pr, key="base_tip"):
        """The base branch's CURRENT tip — the 'did the base move under us' side."""
        out = self._call(["api", "repos/{owner}/{repo}/branches/%s" % pr["baseRefName"]], key)
        return (out.get("commit") or {}).get("sha")

    def base_files(self, pr, key="base_files"):
        """Files the BASE gained since this PR was opened (compare from the PR's recorded
        baseRefOid to the base head) — the half of the overlap that came from the other side."""
        out = self._call(["api", "repos/{owner}/{repo}/compare/%s...%s"
                          % (pr["baseRefOid"], pr["baseRefName"])], key)
        return [f.get("filename") for f in out.get("files") or []]

    # -- writes ----------------------------------------------------------------------------------
    def update_branch(self, number):
        return self._call(["pr", "update-branch", str(number)], "update_branch")

    def merge(self, number, sha):
        """The pinned merge. `--match-head-commit` is GitHub's `expected_head_sha`: the merge is
        refused if the head moved, rather than merging a sha nobody checked."""
        return self._call(["pr", "merge", str(number), "--merge", "--match-head-commit", sha],
                          "merge")

    def merged_pr(self, number, key="after"):
        """Re-read after the merge: the transport is the only proof the merge happened."""
        return self._call(["pr", "view", str(number), "--json", "state,mergedAt,headRefOid,"
                           "mergeCommit"], key)


def bucket(check):
    """Normalise a statusCheckRollup entry to pass / fail / pending / notrun.

    `notrun` is kept apart from `pass` on purpose: a check that never measured anything must not
    read as a green one (#217 on the GitLab side).
    """
    status = (check.get("status") or "").upper()
    concl = (check.get("conclusion") or "").upper()
    state = (check.get("state") or "").upper()
    if concl:
        if concl in ("SUCCESS", "NEUTRAL"):
            return "pass"
        if concl == "SKIPPED":
            return "notrun"
        if concl in ("FAILURE", "TIMED_OUT", "ACTION_REQUIRED", "STARTUP_FAILURE"):
            return "fail"
        if concl == "CANCELLED":
            return "notrun"
    if state:
        if state == "SUCCESS":
            return "pass"
        if state in ("FAILURE", "ERROR"):
            return "fail"
        return "pending"
    if status:
        if status == "COMPLETED":
            return "pass"
        return "pending"
    return "pending"


def check_name(check):
    return check.get("name") or check.get("context") or "?"


def checklist(number, sha, pr, commits, base_files, base_tip, say):
    """-> (verdict, detail). Pure: every input is already read, so the self-test drives it directly."""
    labels = pr.get("labels") or []
    names = [l.get("name") if isinstance(l, dict) else l for l in labels]
    if "by-jack" not in names:
        return "checklist", "the `by-jack` label is absent (labels=%r) — this PR is not the " \
                            "supervisor's to merge" % (names,)
    if pr.get("isDraft"):
        return "checklist", "the PR is a DRAFT"
    if (pr.get("headRefOid") or "") != sha:
        return "stale", "head moved: checked %s, PR is at %s" % (sha[:12],
                                                                 (pr.get("headRefOid") or "?")[:12])
    if pr.get("state") != "OPEN":
        return "checklist", "the PR is %r, not OPEN" % (pr.get("state"),)

    hits = closing_hits(pr.get("title") or "")
    if hits:
        return "checklist", ("the TITLE carries a closing keyword (%s) — GitHub will auto-close "
                             "that issue; use 'Relates to #N'" % ", ".join(hits))
    hits = closing_hits(pr.get("body") or "")
    if hits:
        return "checklist", ("the BODY carries a closing keyword (%s) outside an allowed 'Closes #N' "
                             "line — GitHub matches case-insensitively and auto-closes" % ", ".join(hits))
    if len(commits) >= 100:
        say("note: 100 commit subjects read — GitHub's cap; a closing keyword past it is unseen")
    for subj in commits:
        hits = closing_hits(subj)
        if hits:
            return "checklist", ("commit subject %r carries a closing keyword (%s)"
                                 % (subj, ", ".join(hits)))

    checks = pr.get("statusCheckRollup") or []
    if not checks:
        return "checklist", "no checks on the head — an empty rollup is a failed read, not a pass"
    bad = [(check_name(c), bucket(c)) for c in checks]
    fails = [n for n, b in bad if b == "fail"]
    pending = [n for n, b in bad if b == "pending"]
    notrun = [n for n, b in bad if b == "notrun"]
    if fails:
        return "checklist", "checks failed at this sha: %s" % ", ".join(fails)
    if pending:
        return "checklist", "checks still pending at this sha: %s" % ", ".join(pending)
    if notrun:
        return "checklist", ("checks that never ran (not a pass, #217): %s" % ", ".join(notrun))

    mergeable = (pr.get("mergeable") or "").upper()
    if mergeable == "CONFLICTING":
        return "not-mergeable", ("mergeable=CONFLICTING (mergeStateStatus=%s)"
                                 % (pr.get("mergeStateStatus") or "?"))
    if mergeable != "MERGEABLE":
        return "unknown", "mergeable=%r" % (pr.get("mergeable"),)

    # The base moving under us is only a problem where the two sides touched the same files.
    if base_tip and (pr.get("baseRefOid") or "") != base_tip:
        mine = {f.get("path") if isinstance(f, dict) else f for f in (pr.get("files") or [])}
        theirs = set(base_files or [])
        overlap = sorted(f for f in (mine & theirs) if f)
        if overlap:
            return "needs-update", ("the base moved and both sides change %d file(s) (%s) — the "
                                    "combination is untested; run `gh pr update-branch %s` and re-run"
                                    % (len(overlap), ", ".join(overlap[:5]), number))
    return "ready", ""


def load_fixture(name):
    with open(os.path.join(FIXTURES, name + ".json")) as fh:
        return json.load(fh)


