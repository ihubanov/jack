#!/usr/bin/env bash
# Create the supervisor's GitHub label set (#709 phase 3): `by-jack` plus the `state::` ladder.
#
#   ops/github/gh-labels.sh            # create/repair every label
#   ops/github/gh-labels.sh --dry-run   # print what it would do, change nothing
#   ops/github/gh-labels.sh --self-test # every branch, offline
#
# `by-jack` is the label the merge gate reads: it marks a PR as the supervisor's to merge. The
# `state::` labels are the board ladder mirrored onto GitHub so a PR carries the same state a GitLab
# MR does.
#
# IDEMPOTENT BY DESIGN: `gh label create --force` overwrites colour and description but FAILS if the
# label already exists without it, so re-running a plain create is red on the second run. Each label
# is tried plainly first and only re-sent with --force on the "already exists" answer — a first-run
# label keeps whatever colour it got, and a second run is green.
#
# Colours are fixed, not random: a random colour per run makes the second run's diff meaningless.
# Distinct hues per state so the ladder is readable at a glance in the PR list.
#
# Repository: the repo the script runs in, like the other ops tools (`-R` is never hard-coded).
# Auth: the caller's own `gh` login; no token is read or written here.
#
# Exit codes: 0 all labels present | 1 a label could not be created | 5 gh failed outright
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec python3 - "$HERE" "$@" <<'PY'
import sys

HERE = sys.argv[1]
sys.path.insert(0, HERE)
import ghlib as G

# name, colour, description. `by-jack` is first: it is the one the merge gate depends on.
LABELS = [
    ("by-jack", "1D76DB", "Jack session-authored: the supervisor's to review and merge"),
    ("state::needs-spec", "C5DEF5", "Needs a spec page before implementation"),
    ("state::ready", "0E8A16", "Specified and ready to be picked up"),
    ("state::in-progress", "FBCA04", "Claimed and being worked"),
    ("state::blocked", "B60205", "Blocked on something outside the session"),
    ("state::in-review", "5319E7", "Implemented; awaiting review"),
    ("state::done", "006B75", "Accepted by the milestone gate"),
    ("state::dropped", "BFD4F2", "Abandoned, with the reason recorded"),
]


class Gh:
    """The one call this script makes. Split out so the self-test drives it with a stub."""

    def exists_code(self, name):
        return 0

    def create(self, name, colour, desc, force):
        raise NotImplementedError


def label_set():
    return [l[0] for l in LABELS]


def apply(gh, dry=False, say=print):
    """-> (created, repaired, failed). A plain create first; --force ONLY on 'already exists', so a
    first run does not overwrite a colour and a second run still succeeds."""
    made, fixed, failed = [], [], []
    for name, colour, desc in LABELS:
        if dry:
            say("would create %-20s #%s %s" % (name, colour, desc))
            continue
        try:
            gh.create(name, colour, desc, force=False)
            made.append(name)
        except G.GhError as exc:
            text = str(exc).lower()
            if "already exists" not in text:
                failed.append((name, str(exc)))
                say("FAILED %s — %s" % (name, exc))
                continue
            try:
                gh.create(name, colour, desc, force=True)
                fixed.append(name)
            except G.GhError as exc2:
                failed.append((name, str(exc2)))
                say("FAILED %s on repair — %s" % (name, exc2))
    if not dry:
        say("labels: %d created, %d repaired, %d failed, of %d"
            % (len(made), len(fixed), len(failed), len(LABELS)))
        for name in fixed:
            say("  repaired (already existed, colour/description refreshed): %s" % name)
    return made, fixed, failed


def live_gh(log=None):
    """A real gh. `gh label create` is the only write; its stderr says 'already exists'.

    `-R` is explicit: labels belong to the INTERNAL repo, and a bare call would resolve through
    this checkout's git remote, which is the GitLab fleet.
    """
    import subprocess

    class Live(Gh):
        def create(self, name, colour, desc, force):
            args = ["gh", "label", "create", name, "--color", colour, "--description", desc,
                    "-R", G.INTERNAL_REPO]
            if force:
                args.append("--force")
            if log is not None:
                log.append(tuple(args))
            out = subprocess.run(args, capture_output=True, text=True, timeout=60)
            if out.returncode != 0:
                raise G.GhError((out.stderr or "").strip()[:300] or "exit %d" % out.returncode)
            return out.stdout
    return Live()


def self_test(here):
    fails = 0

    def check(name, cond, detail=""):
        nonlocal fails
        if cond:
            print("  ok   %s" % name)
        else:
            print("  FAIL %s%s" % (name, ("\n" + detail) if detail else ""))
            fails += 1

    class Stub(Gh):
        def __init__(self, existing=(), broken=()):
            self.existing = set(existing)
            self.broken = set(broken)
            self.calls = []

        def create(self, name, colour, desc, force):
            self.calls.append((name, force))
            if name in self.broken:
                raise G.GhError("boom")
            if name in self.existing and not force:
                raise G.GhError("HTTP 422: Validation Failed (already exists)")
            self.existing.add(name)
            return ""

    quiet = []
    say = quiet.append

    # ---- the set itself
    names = label_set()
    check("every `state::` label the ladder names is covered",
          {"state::ready", "state::in-progress", "state::blocked", "state::in-review",
           "state::done", "state::dropped", "state::needs-spec"} <= set(names), str(names))
    check("`by-jack` is in the set (the merge gate reads it)", "by-jack" in names, str(names))
    check("no duplicate names", len(names) == len(set(names)), str(names))
    check("every colour is 6 hex digits",
          all(len(c) == 6 and all(ch in "0123456789ABCDEF" for ch in c) for _, c, _ in LABELS))
    check("colours are fixed, not absent (a random colour makes a re-run's diff meaningless)",
          all(c for _, c, _ in LABELS))
    check("every label has a description that says what it means",
          all(d.strip() for _, _, d in LABELS))

    # ---- fresh repo: plain creates only, no --force needed
    gh = Stub()
    made, fixed, failed = apply(gh, say=say)
    check("a fresh repo creates every label", len(made) == len(LABELS) and not failed,
          " | ".join(quiet))
    check("a fresh repo needs no --force (nothing is overwritten)",
          not any(f for _, f in gh.calls), str(gh.calls))

    # ---- re-run on a complete repo: green, and repaired only via --force
    gh2 = Stub(existing=names)
    quiet.clear()
    made2, fixed2, failed2 = apply(gh2, say=say)
    check("a second run succeeds (exit stays green)", not failed2, " | ".join(quiet))
    check("a second run repairs rather than failing", len(fixed2) == len(LABELS), " | ".join(quiet))
    # Each label is attempted plainly, then repaired. The REPAIR (the last call per label) carries
    # --force; the plain attempt before it does not, which is the point of the two-step.
    last = {}
    for name, force in gh2.calls:
        last[name] = force
    check("every repair is sent with --force", all(last.values()) and len(last) == len(LABELS),
          str(gh2.calls))

    # ---- a non-exists error is a real failure, not silently swallowed
    gh3 = Stub(broken={"state::ready"})
    quiet.clear()
    _, _, failed3 = apply(gh3, say=say)
    check("an unrelated gh error is reported as failed", len(failed3) == 1
          and failed3[0][0] == "state::ready", " | ".join(quiet))
    check("one broken label does not stop the rest", len(gh3.calls) == len(LABELS),
          str(len(gh3.calls)))

    # ---- dry run writes nothing
    gh4 = Stub()
    quiet.clear()
    made4, _, _ = apply(gh4, dry=True, say=say)
    check("--dry-run sends no gh call", gh4.calls == [], str(gh4.calls))
    check("--dry-run still prints every label", len(quiet) == len(LABELS), " | ".join(quiet))
    check("--dry-run reports nothing as made", made4 == [])

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: the full label set, fixed colours; first run plain, re-run repairs with "
          "--force, unrelated errors surface, --dry-run writes nothing.")
    return 0


if __name__ == "__main__":
    argv = sys.argv[2:]
    if argv and argv[0] in ("-h", "--help"):
        print("usage: gh-labels.sh [--dry-run] | --self-test", file=sys.stderr)
        raise SystemExit(0)
    if argv and argv[0] == "--self-test":
        raise SystemExit(self_test(HERE))
    log = []
    try:
        _, _, failed = apply(live_gh(log), dry="--dry-run" in argv)
    except G.GhError as exc:
        print("gh-labels: %s" % exc, file=sys.stderr)
        raise SystemExit(G.EXIT_GH)
    raise SystemExit(1 if failed else 0)
PY
