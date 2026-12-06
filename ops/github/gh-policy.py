#!/usr/bin/env python3
"""Two supervisor PR refusals that the merge gate alone does not cover (#709 phase 3).

    python3 ops/github/gh-policy.py <number> --repo `ihubanov/jack-internal`
    python3 ops/github/gh-policy.py --self-test

Read-only: this tool merges nothing, cancels nothing, writes nothing.

RULE 1 — CLOSING KEYWORDS. GitHub closes an issue on merge when the TITLE, the BODY or ANY COMMIT
MESSAGE on the PR carries a closing keyword before `#N`, and it is case-insensitive and matches
anywhere. Closure is the architect's (§10), so a closing keyword on a supervisor PR takes it out of
their hands. Every occurrence is reported with its SOURCE and the matched text — title, body, and
each commit by oid — because "a keyword somewhere" is not actionable on a 30-commit PR. The correct
title form is `Relates to #N`, which carries no keyword and must not fire. The spellings that DO
fire include the bare verb (`closes #N`), the colon form (`Fixes: #N`), the past tense
(`resolved #N`) and the paren form (`fix(#N)`). `ghlib`'s own `CLOSING` covers all but the colon
form (`Fixes: #N` puts `:` between the verb and the `#`), so this tool carries its own expression
that allows the optional separator, and says so rather than silently depending on the other one.

RULE 2 — THE TUI CHECKS MUST HAVE RUN. A PR touching a TUI path must show BOTH the `feature-tui`
and the `tui-parity` checks on its head, each concluded SUCCESS. Anything less is a refusal, and
"skipped" most of all: `tui-parity:` and `feature-tui:` in `.github/workflows/internal.yml` are
`if:`-gated on the `changes` job's `g45`/`g42` outputs, so a change the glob does not match leaves
the job ABSENT from the rollup entirely — the same "green job that executed nothing" shape that
`conformance/gates/gate-wiring/tui-pty-coverage.sh` exists for (its header: the pty suite once
executed only as a side effect of one line elsewhere, so a naming job was wired and a meta-check
keeps it named). A missing check is therefore named as MISSING, not as absent-and-fine. A SKIPPED
or NEUTRAL conclusion is refused too: neither measured anything. A PR touching no TUI path is not
affected by this rule at all.

TUI paths are `crates/jack-tui/**` and `crates/jack-cli/tests/tui_pty.rs` — the second is a
DIFFERENT package from `-p jack-tui` and is the suite the `feature-tui` job names.

NEVER THE PUBLIC REPO. `--repo` is REQUIRED: this checkout's git remote is the GitLab fleet, so a
bare PR number resolves through the wrong remote and must be refused rather than defaulted. Whatever
`--repo` says is normalised (case, `%2F`, `.git`, URL, slashes) and must come out as
`ihubanov/jack-internal`; `ihubanov/jack` is a hard error however it is spelled. Normalisation is
`ghlib.require_internal`, the same function the merge gate uses (the #483 technique on the GitLab
side: every spelling folds to one string before any comparison, or a guard is walked around with a
character).

Exit codes: 0 clean | 1 closing-keyword refusal | 3 TUI-check refusal | 2 input error
            5 gh failed (or a refused repo)
"""
import copy
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import ghlib as G                                                    # noqa: E402

EXIT_CLOSING = 1
EXIT_INPUT = 2
EXIT_TUI = 3

# `ghlib.CLOSING` plus the `:` separator. `Fixes: #N` is a spelling GitHub honours and that
# expression misses, so the reference is refused HERE instead of falling through both.
CLOSING = r"(?i)\b(close[sd]?|fix(?:e[sd])?|resolve[sd]?)(?:[ \t]*:)?[ \t]*\(?#\d+"

# The literal spec, kept for the report so a reader is not asked to infer it from code.
TUI_PATHS = ("crates/jack-tui/**", "crates/jack-cli/tests/tui_pty.rs")
TUI_PTY = "crates/jack-cli/tests/tui_pty.rs"
TUI_CRATE = "crates/jack-tui/"
REQUIRED_TUI_JOBS = ("feature-tui", "tui-parity")

# Fields read here. `commits` is on the read because rule 1 covers every commit message, not just
# the headline the merge gate reads.
FIELDS = G.PR_FIELDS + ",commits"


def is_tui_path(path):
    """True for a TUI path. Prefix/interior match on the crate, exact match on the pty suite (its
    neighbour `crates/jack-cli/tests/*.rs` is not TUI)."""
    p = (path or "").strip().lstrip("/")
    return p == TUI_PTY or p.startswith(TUI_CRATE)


def commit_messages(raw):
    """(oid, message) per commit: headline AND body, since either can carry the keyword."""
    out = []
    for c in raw or []:
        if not isinstance(c, dict):
            continue
        text = "\n".join(x for x in (c.get("messageHeadline"), c.get("messageBody")) if x)
        out.append((c.get("oid") or "?", text))
    return out


def occurrences(title, body, commits):
    """Every closing-keyword hit, as (source, matched text), in title / body / commit order."""
    found = []
    for source, text in [("title", title), ("body", body)] + \
            [("commit %s" % oid[:12], text) for oid, text in commits]:
        for m in re.finditer(CLOSING, text or ""):
            found.append((source, m.group(0)))
    return found


def tui_refusal(checks):
    """None when both TUI jobs ran and succeeded, else the reason they did not.

    Stricter than `ghlib.bucket`: NEUTRAL is not SUCCESS here, because neither TUI job is a check
    that can legitimately read neutral.
    """
    problems = []
    for job in REQUIRED_TUI_JOBS:
        same = [c for c in checks if G.check_name(c) == job]
        if not same:
            problems.append("`%s` is MISSING from the head rollup — it did not even get scheduled "
                            "(the `changes` path filter did not match, or the job was dropped)"
                            % job)
            continue
        oks = [c for c in same
               if ((c.get("conclusion") or "").upper() == "SUCCESS"
                   or (not c.get("conclusion") and (c.get("state") or "").upper() == "SUCCESS"))]
        if oks:
            continue
        c = same[-1]
        state = ((c.get("conclusion") or c.get("state") or c.get("status") or "?"))
        why = {
            "SKIPPED": "SKIPPED — the job existed but executed nothing",
            "NEUTRAL": "NEUTRAL — nothing was measured",
            "CANCELLED": "CANCELLED",
            "FAILURE": "FAILURE",
            "IN_PROGRESS": "not concluded yet",
            "QUEUED": "not concluded yet",
            "PENDING": "not concluded yet",
            "": "not concluded yet",
        }.get(state.upper(), "not SUCCESS")
        problems.append("`%s` did not pass (conclusion=%r: %s)" % (job, state, why))
    if not problems:
        return None
    return ("the PR touches %s, so both TUI checks must have RUN and passed: %s"
            % (" / ".join(TUI_PATHS), "; ".join(problems)))


def policy(pr, commits):
    """-> (refusals, tui_files). `refusals` is a list of (kind, text); empty means clean.

    Both rules are always evaluated, so one run reports everything rather than one reason at a
    time. Pure: the self-test drives it with a decoded fixture.
    """
    refusals = []
    hits = occurrences(pr.get("title"), pr.get("body"), commits)
    if hits:
        refusals.append(("closing", "closing keyword(s) make GitHub auto-close on merge: %s — use "
                                    "'Relates to #N'"
                         % ", ".join("%s: %r" % (src, txt) for src, txt in hits)))
    files = [(f.get("path") if isinstance(f, dict) else f) for f in (pr.get("files") or [])]
    tui = sorted(p for p in files if is_tui_path(p))
    if tui:
        why = tui_refusal(pr.get("statusCheckRollup") or [])
        if why:
            refusals.append(("tui", "%s (TUI path(s) touched: %s)" % (why, ", ".join(tui))))
    return refusals, tui


def run(number, repo, fixture=None, say=print):
    """Read the PR, report, and return the exit code. Nothing is written, so there is no dry run."""
    if repo is None:
        raise G.GhError("no --repo given: a bare PR number resolves through this checkout's git "
                        "remote (the GitLab fleet), not the internal repo — pass --repo %s"
                        % G.INTERNAL_REPO)
    gh = G.Gh(fixture=fixture, repo=repo)
    pr = gh._pr_json(["pr", "view", str(number), "--json", FIELDS], "pr", dict)
    commits = commit_messages(pr.get("commits"))
    refusals, tui = policy(pr, commits)

    say("PR #%s %s at %s (%d file(s), %d commit(s), %d TUI path(s))"
        % (pr.get("number", number), repr(pr.get("title")), (pr.get("headRefOid") or "?")[:12],
           len(pr.get("files") or []), len(commits), len(tui)))
    say("  target %s" % gh.repo)
    for src, txt in occurrences(pr.get("title"), pr.get("body"), commits):
        say("  keyword %-14s %r" % (src, txt))
    if not refusals:
        say("PASS: no closing keyword; no TUI path (or both TUI checks ran and passed).")
        return G.EXIT_OK
    code = G.EXIT_OK
    for kind, text in refusals:
        say("REFUSED [%s]: %s" % (kind, text))
        code = EXIT_CLOSING if kind == "closing" else (EXIT_TUI if code == G.EXIT_OK else code)
    return code


def self_test(here):
    """Every case is a FIXTURE under ops/github/fixtures — one file per case, so the case is
    reviewable as data and not only as code. Nothing here mutates a payload in flight."""
    fails = 0

    def check(name, cond, detail=""):
        nonlocal fails
        if cond:
            print("  ok   %s" % name)
        else:
            print("  FAIL %s%s" % (name, ("\n" + detail) if detail else ""))
            fails += 1

    def go(name, repo=G.INTERNAL_REPO):
        """Read PR #7 from fixture `name` (a file stem) and report. A repo refusal returns None."""
        out = []
        try:
            code = run(7, repo, fixture={"pr": G.load_fixture(name)}, say=out.append)
        except G.GhError as exc:
            return None, out + ["GhError: %s" % exc]
        return code, out

    # ---- the clean case: no keyword, no TUI path
    code, out = go("pr-clean")
    check("a clean 'Relates to #N' PR with no TUI path passes",
          code == 0 and any("PASS" in l for l in out), " | ".join(out))
    check("the clean PR prints target, sha and counts before its verdict",
          any(l.startswith("PR #7") for l in out) and any("ihubanov/jack-internal" in l
                                                          for l in out), " | ".join(out))

    # ---- rule 1, one carrier per fixture, and every spelling the issue names
    for name, label, want_src, want_txt in [
        ("pr-closing-title", "a closing keyword in the TITLE", "title", "Closes #12"),
        ("pr-closing-body", "a closing keyword in the BODY", "body", "closes #12"),
        ("pr-closing-fix-paren", "the `fix(#N)` paren form", "body", "fix(#12"),
        ("pr-closing-fixes-colon", "the `Fixes: #N` colon form", "body", "Fixes: #12"),
        ("pr-closing-resolved", "the `resolved #N` past tense", "body", "resolved #4"),
        ("pr-closing-commit", "a closing keyword in a COMMIT message", "commit", "fixes #12"),
        ("pr-closing-commit-body", "a closing keyword in a COMMIT BODY", "commit", "closes #12"),
    ]:
        code, out = go(name)
        check("%s refuses (exit 1)" % label, code == 1, " | ".join(out))
        check("  ...and the report names the source %r" % want_src,
              any(("keyword %s" % want_src) in l for l in out), " | ".join(out))
        check("  ...and quotes the matched text %r" % want_txt,
              any(want_txt in l for l in out), " | ".join(out))

    # ---- 'Relates to #N' must NOT fire, in any carrier
    code, out = go("pr-relates-many")
    check("'Relates to #N' in title, body AND commits does not fire", code == 0, " | ".join(out))

    # ---- a reference with no keyword does not fire
    code, out = go("pr-bare-ref")
    check("a bare '#N' reference with no keyword does not fire", code == 0, " | ".join(out))

    # ---- EVERY occurrence is reported, not just the first
    code, out = go("pr-closing-many")
    check("every offending occurrence is reported (4)",
          sum(1 for l in out if l.startswith("  keyword")) == 4, " | ".join(out))
    check("  ...across every carrier", {"title", "body", "commit"}
          == {l.split()[1] for l in out if l.startswith("  keyword")}, " | ".join(out))

    # ---- rule 2: the TUI checks, one refusal reason per fixture
    code, out = go("pr-tui-clean")
    check("a TUI PR with both checks SUCCESS passes", code == 0, " | ".join(out))
    for name, label, want in [
        ("pr-tui-skipped", "SKIPPED tui-parity", "SKIPPED"),
        ("pr-tui-neutral", "NEUTRAL feature-tui", "NEUTRAL"),
        ("pr-tui-missing", "a missing tui-parity", "MISSING"),
        ("pr-tui-pending", "a still-running tui-parity", "not concluded"),
        ("pr-tui-failed", "a FAILED tui-parity", "FAILURE"),
        ("pr-tui-cancelled", "a CANCELLED tui-parity", "CANCELLED"),
        ("pr-tui-empty-rollup", "an EMPTY rollup", "MISSING"),
    ]:
        code, out = go(name)
        check("%s refuses (exit 3)" % label, code == 3, " | ".join(out))
        check("  ...and the report says %r" % want, any(want in l for l in out), " | ".join(out))
        check("  ...and names the TUI path it reacted to",
              any("crates/jack-tui/src/status.rs" in l for l in out), " | ".join(out))

    # ---- a skipped check must not read as a pass in EITHER job (the sibling case above skips
    # tui-parity; this one skips feature-tui while its partner is green)
    code, out = go("pr-tui-feature-skipped")
    check("SKIPPED is not a pass (feature-tui side), exit 3", code == 3, " | ".join(out))
    check("  ...and the report names feature-tui",
          any("feature-tui" in l and "SKIPPED" in l for l in out), " | ".join(out))

    # ---- the OTHER TUI path, as an exact file
    code, out = go("pr-tui-pty-empty")
    check("crates/jack-cli/tests/tui_pty.rs is a TUI path too", code == 3, " | ".join(out))
    code, out = go("pr-tui-pty-path")
    check("  ...and passes with both checks SUCCESS", code == 0, " | ".join(out))

    # ---- a NON-TUI PR is unaffected by rule 2 even with no checks at all
    code, out = go("pr-nontui")
    check("a non-TUI PR with an empty rollup is unaffected (rule 2 only)", code == 0,
          " | ".join(out))
    code, out = go("pr-nontui-other-test")
    check("a jack-cli TEST that is not the pty suite is not a TUI path", code == 0,
          " | ".join(out))

    # ---- both refusals at once are both reported; closing wins the exit code
    code, out = go("pr-both-refusals")
    check("both rules firing reports both", code == 1 and "REFUSED [closing]" in " ".join(out)
          and "REFUSED [tui]" in " ".join(out), " | ".join(out))

    # ---- rule 3: never the public repo, and a bare number without --repo is refused
    for spelling in ("ihubanov/jack-internal", "ihubanov%2Fjack-internal", "IHUBANOV/Jack-Internal",
                     " ihubanov/jack-internal ", "ihubanov/jack-internal.git",
                     "https://github.com/ihubanov/jack-internal",
                     "/ihubanov/jack-internal/"):
        check("accepted --repo spelling %r" % spelling,
              G.require_internal(spelling) == G.INTERNAL_REPO, spelling)
    for spelling in ("ihubanov/jack", "ihubanov%2Fjack", "ihubanov/jack.git", "IHUBANOV/JACK",
                     "https://github.com/ihubanov/jack"):
        code, out = go("pr-clean", repo=spelling)
        check("public --repo spelling %r refuses, and reads nothing" % spelling,
              code is None and not [l for l in out if l.startswith("PR #")], " | ".join(out))
        check("  ...and the refusal names both repos",
              any("jack-internal" in l and "PUBLIC" in l for l in out), " | ".join(out))
    code, out = go("pr-clean", repo=None)
    check("a bare PR number with no --repo is refused", code is None, " | ".join(out))
    check("  ...and the refusal says the remote is the wrong one",
          any("remote" in l for l in out), " | ".join(out))

    # ---- rule: a control char in the body must not crash the read
    code, out = go("pr-control-char")
    check("a body with raw control chars still parses and passes",
          code == 0 and not any("GhError" in l for l in out), " | ".join(out))

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: every closing-keyword carrier and spelling refuses (incl. fix(#N), "
          "Fixes: #N, closes #N, resolved #N) while 'Relates to #N' does not; a TUI PR needs both "
          "checks present and SUCCESS (SKIPPED/NEUTRAL/missing refuse); a non-TUI PR is unaffected; "
          "the public repo and a bare number are refused.")
    return 0


def copy_deep(obj):
    return copy.deepcopy(obj)


def main(argv):
    if not argv:
        print("usage: gh-policy.py <number> --repo REPO | --self-test", file=sys.stderr)
        return EXIT_INPUT
    if argv[0] == "--self-test":
        return self_test(HERE)
    number, repo, rest = None, None, list(argv)
    i = 0
    while i < len(rest):
        if rest[i] == "--repo":
            if i + 1 >= len(rest):
                print("gh-policy: --repo needs a value", file=sys.stderr)
                return EXIT_INPUT
            repo = rest[i + 1]
            i += 2
            continue
        if number is None:
            number = rest[i]
        i += 1
    if number is None or not number.isdigit():
        print("gh-policy: need a PR number (got %r)" % (number,), file=sys.stderr)
        return EXIT_INPUT
    try:
        return run(int(number), repo)
    except G.GhError as exc:
        print("gh-policy: %s" % exc, file=sys.stderr)
        return G.EXIT_GH


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
