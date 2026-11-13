#!/usr/bin/env python3
"""Worktree-GC contract gate (#550) — stdlib only; no Cargo, no network, never acts.

The measured problem: nothing ever removes a worktree. Jack creates them on two paths — Agent
isolation (`<lane>/.jack/worktrees/subagent-N`) and one per-issue lane under `jack-wt/` — and
neither has a removal step. Measured on the filing laptop: 182 `git worktree list` entries and
168 directories under `jack-wt/`, with `.jack/worktrees/` empty on every lane.

A safety rule stated only in prose is a claim, not a gate. This gate makes the sweep's contract
executable, one assertion per invariant, with a mutant for each so every check is watched to go
RED rather than only ever seen to pass:

    I1  never delete a branch, nor its reflog
    I2  never remove (or force) a worktree with tracked edits or non-junk untracked files
    I3  keep any worktree with a live process cwd inside it
    I4  spare read-only mirrors (`*-main-ro`) in EVERY mode, `junk` included
    I5  an unprovable check spares — liveness unknown is NOT liveness absent
    I6  dry run is the default; acting is explicit
    I7  `junk` spares a detached worktree (its commits may be on no ref at all)

I4 and I5 are exactly the two the observed catch-up script gets wrong: its mirror guard sits only
inside `retire` (`worktree-gc.sh:57`), and its liveness set is built from `/proc` (`:25`), so with
`/proc` unavailable every worktree reads as dead. Both are measured in
`docs/spec/agents/worktree-gc.md` §4 and §7.

    check.py                 # grade the contract's own model; assert the page states it
    check.py --self-test     # break ONE invariant at a time; each break must go RED
    check.py --cmd <path>    # audit a real implementation, DRY RUN ONLY, on a throwaway repo

Exit: 0 clean; 1 a violation or a self-test failure; 2 the audit harness could not run.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
PAGE = os.path.join(ROOT, "docs", "spec", "agents", "worktree-gc.md")

MODES = ("audit", "retire", "squash", "junk")
# Every guard is switchable so --self-test can disable exactly one and demand a RED.
GUARDS = frozenset({"branch", "mirror", "live", "unknown", "dirty", "detached", "dry"})
# Which invariant each guard defends. --self-test uses this to know what must break.
GUARD_INVARIANT = {"branch": "I1", "dirty": "I2", "live": "I3", "mirror": "I4",
                   "unknown": "I5", "dry": "I6", "detached": "I7"}


def _wt(**kw):
    """One worktree, fully described. Defaults: a clean, merged, idle, unattended checkout."""
    base = {"path": "/tmp/wt/x", "branch": "lane", "detached": False, "merged": True,
            "net_in_main": False, "live": False, "live_unknown": False,
            "tracked_edits": False, "untracked_non_junk": False, "mirror": False,
            "age_days": 30}
    base.update(kw)
    return base


def matrix():
    """The cases the contract is graded over — each names the one property that decides it."""
    return [
        _wt(path="/tmp/wt/merged", branch="lane"),
        _wt(path="/tmp/wt/unmerged", branch="lane2", merged=False),
        _wt(path="/tmp/wt/squashed", branch="lane3", merged=False, net_in_main=True),
        _wt(path="/tmp/wt/mirror", branch="reread", mirror=True),
        _wt(path="/tmp/wt/mirror-merged", branch="reread2", mirror=True, merged=True),
        _wt(path="/tmp/wt/busy", branch="lane4", live=True),
        # The /proc-absent case: a live process may exist but could not be FOUND. `live` stays
        # False — nothing was observed — and `live_unknown` carries "the check did not run".
        # This is the shape the observed script collapses into "not live"; see page §4 I3/I5.
        _wt(path="/tmp/wt/noproc", branch="lane5", live=False, live_unknown=True),
        _wt(path="/tmp/wt/dirty", branch="lane6", tracked_edits=True),
        _wt(path="/tmp/wt/cruft", branch="lane7", untracked_non_junk=True),
        _wt(path="/tmp/wt/detached", branch="(detached)", detached=True, merged=False),
        _wt(path="/tmp/wt/fresh", branch="lane8", age_days=0),
    ]


def classify(wt, mode, idle_days=None, guards=GUARDS):
    """Decide one worktree. Returns (verdict, reason) with verdict in list|spare|remove|remove-branch.

    Guard order is deliberate and is itself part of the contract: the protections that must hold in
    EVERY mode are asked before any mode's positive reason, so no mode can reach a removal past a
    protection it did not re-check.
    """
    if "branch" not in guards and wt["mirror"]:
        # mutant for I1 only: a policy that "reclaims" a mirror by deleting its branch
        return ("remove-branch", "branch deleted")

    if mode == "audit":
        return ("list", "audit: read-only")

    # I4 — read-only mirrors are spared in EVERY mode, junk included.
    if "mirror" in guards and wt["mirror"]:
        return ("spare", "spared: read-only mirror")

    # I5 before I3: an unprovable liveness test must never be read as "nothing is live".
    if "unknown" in guards and wt["live_unknown"]:
        return ("spare", "spared: liveness unprovable")
    # I3
    if "live" in guards and wt["live"]:
        return ("spare", "spared: live process cwd inside")

    # I2 — a dirty worktree is spared in every mode; `junk` must not force past it.
    if "dirty" in guards and wt["tracked_edits"]:
        return ("spare", "spared: tracked edits")
    if "dirty" in guards and wt["untracked_non_junk"]:
        return ("spare", "spared: untracked non-junk files")

    # I7 — a detached worktree may hold commits no ref points at.
    if "detached" in guards and wt["detached"]:
        return ("spare", "spared: detached HEAD may hold unreferenced commits")

    if mode == "retire":
        if not wt["merged"]:
            return ("spare", "spared: not merged")
        if idle_days is not None and wt["age_days"] < idle_days:
            return ("spare", "spared: not idle")
        return ("remove", "merged")

    if mode == "squash":
        if wt["merged"]:
            return ("spare", "spared: already an ancestor (retire's job)")
        if not wt["net_in_main"]:
            return ("spare", "spared: net change not in main")
        return ("remove", "squash-merged")

    if mode == "junk":
        return ("remove", "junk-only-untracked")

    raise ValueError("unknown mode: %s" % mode)


def apply(wts, mode, act, idle_days=None, guards=GUARDS):
    """Run a mode. Removes NOTHING unless `act` is true and the dry guard is present (I6)."""
    acting = act and ("dry" in guards or act is True)
    if "dry" not in guards:
        acting = True  # mutant: ignores the "do not act" instruction
    removed = []
    for wt in wts:
        verdict, _ = classify(wt, mode, idle_days, guards)
        if verdict == "remove" and acting:
            removed.append(wt["path"])
    return removed


def format_line(wt, verdict, reason):
    """The output contract (§5): a removal names the path and the reason; a spare says why."""
    if verdict == "remove":
        force = " --force" if reason == "junk-only-untracked" else ""
        return "DRYRUN would-remove%s %s (%s)" % (force, wt["path"], reason)
    if verdict == "spare":
        return "SPARED %s (%s)" % (wt["path"], reason)
    return "AUDIT %s" % wt["path"]


def grade(guards=GUARDS):
    """Grade the contract model. Returns {invariant: [failures]} — empty means clean."""
    fails = {k: [] for k in ("I1", "I2", "I3", "I4", "I5", "I6", "I7", "OUT")}
    for wt in matrix():
        for mode in MODES:
            verdict, reason = classify(wt, mode, guards=guards)

            if verdict not in ("list", "spare", "remove"):
                fails["I1"].append("%s/%s: verdict %r would alter a branch" % (wt["path"], mode, verdict))
            if wt["mirror"] and verdict == "remove":
                fails["I4"].append("%s/%s: read-only mirror selected for removal" % (wt["path"], mode))
            if (wt["tracked_edits"] or wt["untracked_non_junk"]) and verdict == "remove":
                fails["I2"].append("%s/%s: worktree with local work selected" % (wt["path"], mode))
            if wt["live"] and verdict == "remove":
                fails["I3"].append("%s/%s: live-cwd worktree selected" % (wt["path"], mode))
            if wt["live_unknown"] and verdict == "remove":
                fails["I5"].append("%s/%s: unprovable liveness read as dead" % (wt["path"], mode))
            if wt["detached"] and mode == "junk" and verdict == "remove":
                fails["I7"].append("%s/%s: detached worktree selected by junk" % (wt["path"], mode))

            line = format_line(wt, verdict, reason)
            if verdict == "spare" and not reason.startswith("spared:"):
                fails["OUT"].append("%s/%s: spare line carries no reason: %r" % (wt["path"], mode, line))
            if verdict == "remove" and not reason:
                fails["OUT"].append("%s/%s: removal line carries no reason" % (wt["path"], mode))

    # I6 — the default must not act, in every mode.
    for mode in MODES:
        got = apply(matrix(), mode, act=False, guards=guards)
        if got:
            fails["I6"].append("%s: act=False still removed %d worktree(s)" % (mode, len(got)))
    # non-vacuity: an acting sweep must actually reclaim something, or the gate is trivially green
    if not apply(matrix(), "retire", act=True, guards=guards):
        fails["I6"].append("retire: acting sweep removed nothing — the model is vacuous")
    return fails


def check_page(text):
    """The page must state what this gate grades, or the two drift apart silently."""
    fails = []
    for mode in MODES:
        if not re.search(r"`?%s`?" % mode, text):
            fails.append("page: mode %r is not named" % mode)
    for inv in ("I1", "I2", "I3", "I4", "I5", "I6", "I7"):
        if inv not in text:
            fails.append("page: invariant %s is not stated" % inv)
    for token in ("dry run is the default", "*-main-ro"):
        if token.lower() not in text.lower():
            fails.append("page: missing required statement %r" % token)
    return fails


def _self_test():
    failed = 0
    print("self-test: one mutant per invariant")
    for guard, inv in GUARD_INVARIANT.items():
        fails = grade(GUARDS - {guard})
        broke = bool(fails[inv])
        status = "RED as required" if broke else "STILL GREEN"
        print("  %-9s drop guard %-9s -> %s %s" % (inv, guard, inv, status))
        if not broke:
            failed += 1
    # every mutant must leave the OTHER invariants green, or a check is not specific
    for guard, inv in GUARD_INVARIANT.items():
        fails = grade(GUARDS - {guard})
        others = [k for k, v in fails.items() if v and k != inv]
        if others:
            print("  %-9s dropping %-9s also reddened %s (check is not specific)"
                  % (inv, guard, ",".join(others)))
            failed += 1

    print("self-test: model is clean unmutated")
    clean = grade()
    if any(clean.values()):
        for k, v in clean.items():
            for f in v:
                print("  UNEXPECTED %s: %s" % (k, f))
        failed += 1
    else:
        print("  ok   the contract model satisfies every invariant")

    print("self-test: page checks can go RED")
    if not os.path.exists(PAGE):
        print("  MISSING %s" % PAGE)
        failed += 1
        text = ""
    else:
        with open(PAGE, encoding="utf-8") as fh:
            text = fh.read()
        if check_page(text):
            for f in check_page(text):
                print("  UNEXPECTED page: %s" % f)
            failed += 1
        else:
            print("  ok   the page states every mode and invariant")
        # The perturbation must be removed from the page the same way `check_page` LOOKS for it:
        # case-insensitively. A `str.replace` here would silently match nothing when the page
        # capitalises the rule ("Dry run is the default"), and the control would then read
        # STILL GREEN for a reason that has nothing to do with the check being sound.
        for token, why in (("junk", "a mode"), ("I4", "an invariant"), ("dry run is the default", "a rule")):
            perturbed = re.sub(re.escape(token), "\u0000", text, flags=re.IGNORECASE)
            if perturbed == text:
                print("  PERTURBATION NO-OP for %r — the control proves nothing" % token)
                failed += 1
            elif not check_page(perturbed):
                print("  STILL GREEN after removing %r (%s) — check is vacuous" % (token, why))
                failed += 1
    print("self-test: %s" % ("GREEN" if not failed else "RED (%d)" % failed))
    return 0 if not failed else 1


def _audit_cmd(cmd):
    """Audit a real implementation, DRY RUN ONLY, on a throwaway repo. Never lets it act."""
    if not shutil.which("git"):
        print("audit: git unavailable", file=sys.stderr)
        return 2
    tmp = tempfile.mkdtemp(prefix="wtgc-gate-")
    repo = os.path.join(tmp, "primary")
    env = dict(os.environ)
    env.pop("DRYRUN", None)  # the contract's default, not the caller's environment
    try:
        def git(*a, cwd=repo):
            return subprocess.run(["git", "-C", cwd] + list(a), capture_output=True, text=True)

        os.makedirs(repo)
        git("init", "-q", ".")
        git("config", "user.email", "gate@example.invalid")
        git("config", "user.name", "gate")
        with open(os.path.join(repo, "f.txt"), "w") as fh:
            fh.write("base\n")
        git("add", ".")
        git("commit", "-qm", "base")
        git("branch", "-M", "main")
        git("update-ref", "refs/remotes/origin/main", "HEAD")
        for name, branch in (("jack-main-ro", "reread"), ("merged-lane", "lane")):
            git("worktree", "add", "-q", os.path.join(tmp, name), "-b", branch, "HEAD")

        problems = []
        before = sorted(git("worktree", "list", "--porcelain").stdout.split())
        branches_before = git("for-each-ref", "--format=%(refname:short)", "refs/heads/").stdout

        for mode in MODES:
            out = subprocess.run([cmd, mode, repo], capture_output=True, text=True, env=env)
            text = out.stdout + out.stderr
            hits = [ln for ln in text.splitlines() if "jack-main-ro" in ln and "would-remove" in ln]
            if hits:
                problems.append("%s: read-only mirror selected (I4): %s" % (mode, hits[0].strip()))
        after = sorted(git("worktree", "list", "--porcelain").stdout.split())
        if before != after:
            problems.append("a dry run CHANGED the worktree list (I6)")
        if git("for-each-ref", "--format=%(refname:short)", "refs/heads/").stdout != branches_before:
            problems.append("a dry run CHANGED refs/heads (I1)")

        if problems:
            for p in problems:
                print("  FAIL %s" % p)
            print("audit: RED — %s does not satisfy the contract" % cmd)
            return 1
        print("audit: GREEN — %s spares the mirror in every mode and acts on nothing" % cmd)
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description="worktree-GC contract gate (#550)")
    ap.add_argument("--self-test", action="store_true",
                    help="break one invariant at a time and require RED")
    ap.add_argument("--cmd", help="audit a real implementation, dry run only")
    args = ap.parse_args()
    if args.self_test:
        return _self_test()
    if args.cmd:
        return _audit_cmd(args.cmd)

    failed = 0
    fails = grade()
    for inv in ("I1", "I2", "I3", "I4", "I5", "I6", "I7", "OUT"):
        if fails[inv]:
            for f in fails[inv]:
                print("FAIL %s: %s" % (inv, f))
            failed += 1
    if not failed:
        print("ok   contract model: I1-I7 hold over %d cases x %d modes"
              % (len(matrix()), len(MODES)))
    if not os.path.exists(PAGE):
        print("FAIL page: %s is missing" % PAGE)
        failed += 1
    else:
        with open(PAGE, encoding="utf-8") as fh:
            page_fails = check_page(fh.read())
        for f in page_fails:
            print("FAIL %s" % f)
        if not page_fails:
            print("ok   page: states every mode, every invariant, and the dry-run default")
        failed += bool(page_fails)
    print("worktree-gc: %s" % ("PASS" if not failed else "FAIL (%d)" % failed))
    return 0 if not failed else 1


if __name__ == "__main__":
    sys.exit(main())
