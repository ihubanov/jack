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
import urllib.parse

EXIT_OK = 0
EXIT_CHECKLIST = 1
EXIT_STALE_SHA = 2
EXIT_NEEDS_UPDATE = 3
EXIT_NOT_MERGEABLE = 4
EXIT_GH = 5

# --- rule 3: the ONLY repo the supervisor acts on -------------------------------------------------
# `ihubanov/jack` is the public mirror: it has no checks the fleet trusts, no `by-jack` labels and,
# crucially, no relation to this checkout's git remote (which is the GitLab fleet). A bare `gh pr
# view 7` resolves through whatever remote the cwd happens to carry, so it is refused, and every
# call names this repo explicitly instead.
INTERNAL_REPO = "ihubanov/jack-internal"
PUBLIC_REPO = "ihubanov/jack"

# GitHub auto-closes from the PR TITLE, BODY and every commit subject on merge, and its pattern is
# case-insensitive and matches anywhere — the same hazard as the GitLab guard (§10). The separator
# may be WHITESPACE, a COLON or an opening PAREN: `fixes #1`, `Fixes: #1` and `fix(#1)` all close,
# and a pattern that dropped the colon silently let `Fixes: #N` merge. Built from parts so the colon
# cannot be lost from one tool but not the other.
CLOSING = re.compile(r"(?i)\b(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)(?:[ \t]*:)?[ \t]*\(?#\d+")

# A raw control character (all C0 and DEL). `json.loads` rejects these with strict=True, which is
# the default, and `gh api` really does emit them: an MR body pasted with a tab or an ESC crash-landed
# the GitLab watcher on 2026-11-28. Rule 2.
_CTRL = re.compile(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]")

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


def normalize_repo(ref):
    """Canonical `owner/repo` spelling of a repo reference, or "" for an unusable one.

    Every spelling of the same repo must fold to ONE string before any comparison, or a guard is
    walked around with a character (the #483 technique on the GitLab side, and the reason the
    guard's own `normalize()`/`norm_ref()` exist): `ihubanov%2Fjack`, `IHUBANOV/Jack`, a trailing
    `.git`, a `https://github.com/…` URL, and surrounding slashes/whitespace are all the same repo.
    Percent-decoding runs TWICE because `%252F` is a valid spelling of `/`.
    """
    if not ref:
        return ""
    s = ref.strip().strip("\"'")
    s = urllib.parse.unquote(urllib.parse.unquote(s)).strip()
    s = s.strip("/")
    m = re.match(r"(?i)^(?:https?://(?:[^@/]*@)?github\.com/|(?:git@)?github\.com[:/])?([^/\s]+/[^/\s]+?)/?$", s)
    if not m:
        return ""
    s = m.group(1).strip("/").lower()
    if s.endswith(".git"):
        s = s[:-4]
    return s


def require_internal(ref):
    """The canonical internal repo, or a GhError naming both repos.

    Hard error, not a bool: every caller wants the canonical spelling back, and a caller that
    forgets to check a bool is how the public repo gets acted on.
    """
    norm = normalize_repo(ref)
    if norm == INTERNAL_REPO:
        return INTERNAL_REPO
    if norm == PUBLIC_REPO:
        raise GhError("refusing %r: that is the PUBLIC repo — the supervisor only acts on %s"
                      % (ref, INTERNAL_REPO))
    if not norm:
        raise GhError("refusing %r: a bare PR number / empty target resolves through the git "
                      "remote (the GitLab fleet), not the internal repo — spell %s"
                      % (ref, INTERNAL_REPO))
    raise GhError("refusing %r: not %s (nor the public %s)" % (ref, INTERNAL_REPO, PUBLIC_REPO))


def parse_json(raw, what="response", want=None):
    """Tolerant JSON parse of `gh` output (rule 2).

    `gh api` passes bodies through verbatim, so a control character inside a string (a tab or an
    ESC pasted into a PR body) arrives raw and strict `json.loads` dies on it. Raw control chars are
    escaped first — never stripped — so the string keeps its bytes, and so does a tab, which strict
    JSON also rejects but which is far more common than the C0 range.

    Anything still unparseable raises GhError with the SHAPE of the offence (the offset, and the
    bytes around it) rather than the bare JSONDecodeError: a decoder message names no call and
    reads as a bug in the caller. `want` pins the expected top-level type, because a dict read as a
    list is the same class of surprise and equally fatal a few lines later.
    """
    if not isinstance(raw, str):
        raw = json.dumps(raw)
    text = _escape_raw_controls(raw if isinstance(raw, str) else str(raw))
    try:
        out = json.loads(text, strict=False)
    except ValueError as exc:
        pos = getattr(exc, "pos", None) or 0
        raise GhError("%s: unparseable JSON at offset %d (%s) — near %r"
                      % (what, pos, exc, text[max(0, pos - 30):pos + 30]))
    if want is not None and not isinstance(out, want):
        raise GhError("%s: expected a JSON %s, got %s (%r)"
                      % (what, want.__name__, type(out).__name__, text[:120]))
    return out


def _escape_raw_controls(text):
    """Escape raw C0/DEL bytes that sit INSIDE the JSON, leaving tabs/CR/LF alone.

    Tab, CR and LF are legal JSON whitespace, so escaping them everywhere is also correct — but
    leaving them lets a multi-line payload stay readable in an error excerpt. Only the bytes strict
    JSON rejects are rewritten, and `strict=False` then covers the tab-in-string case that the
    escape would misplace.
    """
    return _CTRL.sub(lambda m: "\\u%04x" % ord(m.group(0)), text)


def closing_hits(text):
    """Every closing-keyword match in `text`, as the matched spans' text."""
    return [m.group(0) for m in CLOSING.finditer(text or "")]


class Gh:
    """One `gh` surface. With `fixture` set nothing touches the network.

    In fixture mode a key maps to a recorded value, or to a LIST of values consumed in order (so a
    retry can be driven by playback: first read UNKNOWN, second MERGEABLE). An exhausted list keeps
    replaying its last entry, which is what a real read does once GitHub settles.

    `repo` is validated HERE, in both modes, so a tool can never act on the public repo even when
    a fixture masks the transport (rule 3). It defaults to the internal repo: a bare PR number is
    exactly the case that would otherwise resolve through the git remote, which for this checkout
    is the GitLab fleet.
    """

    def __init__(self, fixture=None, log=None, repo=INTERNAL_REPO):
        self.repo = require_internal(repo)
        self.fixture = fixture
        self.log = log

    # -- transport -------------------------------------------------------------------------------
    def _call(self, args, key, path=False):
        """One logical gh call: in fixture mode log the same argv shape a real call would use and
        serve `key`, so a test's call-log is the real trace.

        `path` marks an `api` endpoint. `gh api` has no `-R`, so the repo is spelled INTO the path
        there; every other subcommand carries `-R`. Both mean the same thing and both name the
        repo, which is what stops a bare number resolving off the remote.

        A caller may name its OWN repo (import reads the PUBLIC one). `-R` is then NOT appended
        again: gh takes the LAST `-R`, so a silently duplicated flag would retarget the call to the
        internal repo and drop exactly the cross-repo read import exists for.
        """
        args = list(args)
        if path:
            args = [a.replace("{repo_path}", self.repo) for a in args]
        elif self.repo and "-R" not in args:
            args += ["-R", self.repo]
        if self.log is not None:
            self.log.append(tuple(args))
        if self.fixture is not None:
            return self._key(key)
        return self._exec(*args)

    def _exec(self, *args):
        if self.fixture is not None:
            raise AssertionError("fixture mode must be driven by key")
        try:
            # `-R` is carried explicitly: the tools run next to a GitLab remote, so the GitHub
            # remote is not what a bare call would resolve. (See INTERNAL_REPO.)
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
    def _api(self, path, key):
        """One `api` read. Tolerant parse (rule 2) and the repo spelled into the path (rule 3)."""
        return parse_json(self._call(["api", "repos/{repo_path}/" + path.lstrip("/")], key,
                                     path=True),
                          "api " + path, want=dict)

    def _pr_json(self, args, key, want):
        """One `pr --json` read: the SAME tolerant parse and shape check real `gh` output needs.

        `gh` prints `--json` output as text, so a parse that only runs in a caller would let every
        read hand back a bare string in real mode while the fixtures (already decoded) look fine.
        The parse lives here, once, so both modes hand back the same types.
        """
        return parse_json(self._call(args, key), "gh " + " ".join(args), want=want)

    def list_open(self, key="prs"):
        """Every OPEN PR. The state filter is explicit: a closed PR must not be judged READY."""
        return self._pr_json(["pr", "list", "--state", "open", "--limit", "200",
                              "--json", LIST_FIELDS], key, list)

    def pr(self, number, key="pr"):
        return self._pr_json(["pr", "view", str(number), "--json", PR_FIELDS], key, dict)

    def commits(self, number, key="commits"):
        """Commit subjects. GitHub truncates at 100; the cap is reported, never silently assumed
        complete.

        Real `gh pr view --json commits` wraps the list as `{"commits": [...]}` even when `commits`
        is the ONLY field asked for, but fixture mode serves the bare list — so the two modes
        disagreed on the top-level type and `want=list` failed the moment this ran against a live
        PR (found merging #194: "expected a JSON list, got dict"). Accept both shapes and unwrap.
        The entries themselves are the same objects in either mode, so the subjects below are
        unaffected.
        """
        raw = self._pr_json(["pr", "view", str(number), "--json", "commits"], key, None)
        if isinstance(raw, dict):
            # The key must BE there. Falling back to `[]` on any dict would read a payload that
            # never carried commits as "this PR has none", which is a silent empty checklist.
            if "commits" not in raw:
                raise GhError("gh pr view %s --json commits: the object has no `commits` key "
                              "(keys: %s)" % (number, ", ".join(sorted(raw)[:6]) or "none"))
            raw = raw["commits"] or []
        if not isinstance(raw, list):
            raise GhError("gh pr view %s --json commits: expected a list or a "
                          "{\"commits\": [...]} object, got %s"
                          % (number, type(raw).__name__))
        return [((c.get("messageHeadline") or "")) for c in raw]

    def base_tip(self, pr, key="base_tip"):
        """The base branch's CURRENT tip — the 'did the base move under us' side."""
        out = self._api("branches/%s" % urllib.parse.quote(pr["baseRefName"], safe=""), key)
        return (out.get("commit") or {}).get("sha")

    def base_files(self, pr, key="base_files"):
        """Files the BASE gained since this PR was opened (compare from the PR's recorded
        baseRefOid to the base head) — the half of the overlap that came from the other side."""
        out = self._api("compare/%s...%s" % (pr["baseRefOid"],
                                             urllib.parse.quote(pr["baseRefName"], safe="")), key)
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
        return self._pr_json(["pr", "view", str(number), "--json", "state,mergedAt,headRefOid,"
                              "mergeCommit"], key, dict)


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
        # Its OWN verdict, not `checklist`: a pending rollup is what the retry loop waits on. A
        # FAILED check is final at this sha, so it stays a plain refusal (retrying cannot help);
        # a pending one just has not reported yet.
        return "pending-checks", "checks still pending at this sha: %s" % ", ".join(pending)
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
    """A recorded payload, through the same tolerant parser real reads use — a fixture that could
    not arrive from `gh` would prove nothing about the parse layer."""
    with open(os.path.join(FIXTURES, name + ".json")) as fh:
        return parse_json(fh.read(), "fixture " + name)


