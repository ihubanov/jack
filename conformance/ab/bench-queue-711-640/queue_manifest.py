"""The bench queue: which sets run, in what order, against which ONE bundle.

`arms.py` says what an arm sets and `render_jobs.py` turns that into yamls, but neither says
anything about a *queue* -- the thing an operator actually spends on the bench host. This module is
that missing layer, and it exists because the failure it prevents is not a wrong arm definition but
a wrong RUN:

  * two sets sharing a bundle that was built from different commits, so their numbers describe two
    different systems and get compared anyway;
  * a set launched before its activation smoke said ACTIVE, which is the exact mistake that cost
    two spent A/Bs on this repository -- a treatment that was never armed scores identically to one
    that was armed and did nothing;
  * two sets in flight at once, contending for the single model endpoint so that per-trial latency
    -- which the deadline rules read -- becomes a function of the other set rather than of the task;
  * and, after the fact, a result nobody can date: a yaml re-rendered, a task list edited, an arm
    definition changed, and the numbers no longer attributable to what was launched.

So the queue has three pieces of state and one rule each:

1. **One prefix per queue, pinned to a main sha.** :func:`check_prefix` refuses unless the prefix
   record on disk says the bundle was installed from the sha the launcher was told, and that the
   bundle's own pin and health checks passed. A pin nobody compares is a comment (#562).
2. **A FREEZE record per set, written BEFORE the set starts** (:func:`freeze_payload`). It carries
   the bundle sha, the yaml shas, the task-list sha and the arms sha, plus this module's own sha --
   so a later reader can tell whether the tree that produced a table is the tree in front of them.
   Writing it before the launch rather than after is the whole point: a freeze written afterwards
   records what was left, not what was started.
3. **A recorded ACTIVE per set.** :func:`check_smoke` reads a record `smoke.py --record` wrote and
   refuses unless it says ACTIVE *and* the arms sha it ran against is still the arms sha on disk.
   An ACTIVE for arm definitions that have since changed is not evidence about these arms.

Nothing here launches anything. `queue_run.sh` is the launcher; this file is the plan it is
refused permission to deviate from, and the same code answers both, so a dry run cannot print one
plan and the launcher follow another.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]

#: The order the queue runs its sets in. Control-first is not possible across sets (each set has
#: its own control), so the order is by cost: the cheapest set that settles the most.
#:
#: 640 before 680 before 606 because their trial costs differ by orders of magnitude -- #640 spends
#: a live turn per trial, #680 spends none at all (`--dump-tools --json`), and #606 deliberately
#: WASTES its clock with `sleep 10` to reach the 2/3 fire point. A queue that ran #606 first would
#: leave the endpoint warm and busy for the two sets that read latency.
QUEUE: tuple[str, ...] = ("640", "680", "606")

#: Sets the queue expects but that are not defined yet. Named rather than merely absent so that
#: "the architect has not landed it" is a recorded decision and not an oversight, and so
#: :func:`queue_errors` can tell the two apart.
PENDING: dict[str, str] = {}

#: Sets that exist in `arms.ARMS` and are deliberately NOT in this queue. Same reason as PENDING in
#: reverse: without this, a set added to `arms.py` would be silently unqueued, and a set already
#: measured would be silently re-spent.
EXCLUDED: dict[str, str] = {
    "711": "measured in the #698 r2 block; this queue does not re-spend it",
    # Not a member of the SERIAL queue, and deliberately not "pending" either -- it is landed and
    # runnable. It runs as a standalone diagnostic AFTER the A/B block: one arm, 40 tasks, one
    # trial each, read by analysis.py's last-window report rather than by a paired difference.
    # Putting it in QUEUE would make the launcher interleave a 40-task diagnostic into an A/B
    # block whose whole point is that the arms run back to back on one endpoint.
    "diag680": "diagnostic cell, run standalone after the A/B block (not a pair)",
}

TASKS_FILE = ROOT / "bench" / "tbench2-holdout" / "tasks.txt"
ARMS_FILE = HERE / "arms.py"
RENDERER = HERE / "render_jobs.py"

#: The state directory's own layout. Fixed here so the launcher, the freeze writer and the
#: dry-run cannot disagree about where a record lives.
PREFIX_RECORD = "prefix.json"
QUEUE_LOCK = "queue.lock"
YAML_DIR = "yamls"
LOG_DIR = "logs"
FREEZE_DIR = "freeze"


def sha256_file(path: Path) -> str:
    """The digest of one file's bytes, or "" when it does not exist.

    Local rather than imported: `arms.py` deliberately exports only arm definitions, and a
    provenance helper living there would invite the arm table to grow dependencies it does not
    need. Empty-for-missing (never a digest of nothing) is what lets the freeze record a yaml as
    absent instead of inventing a hash for it.
    """
    try:
        return hashlib.sha256(Path(path).read_bytes()).hexdigest()
    except OSError:
        return ""


def smoke_record_name(set_name: str) -> str:
    return f"smoke-{set_name}.json"


def _now() -> str:
    return _dt.datetime.now(_dt.timezone.utc).isoformat(timespec="seconds")


def freeze_path(state: Path, set_name: str) -> Path:
    return state / FREEZE_DIR / f"FREEZE-{set_name}.json"


def set_yamls(set_name: str) -> list[str]:
    """The rendered yaml file names for one set, one per arm, in `arms.py`'s order.

    Derived from `arms.ARMS` rather than listed, so a set that grows an arm cannot freeze a record
    describing fewer arms than it launched. Same rule `gate.sh` already applies to the render count.
    """
    if set_name not in arms.ARMS:
        return []
    return [f"job-{set_name}-{arm}.yaml" for arm in arms.ARMS[set_name]]


def queue_errors() -> list[str]:
    """Everything wrong with the queue ORDER itself, independent of any host's filesystem.

    This is the check `gate.sh` can run with no binary, no prefix and no model -- and it is the one
    that catches the drift that matters: a set defined in `arms.py` and neither queued, pending,
    nor explicitly excluded.
    """
    errs: list[str] = []

    if len(set(QUEUE)) != len(QUEUE):
        dupes = sorted({n for n in QUEUE if QUEUE.count(n) > 1})
        errs.append(f"QUEUE lists {dupes} more than once")

    for name in QUEUE:
        if name in PENDING:
            errs.append(f"{name}: queued but also listed PENDING -- one or the other")
        if name not in arms.ARMS:
            errs.append(f"{name}: queued but arms.ARMS does not define it")

    for name in arms.ARMS:
        if name in QUEUE:
            continue
        if name in PENDING:
            errs.append(
                f"{name}: arms.ARMS now defines it, so remove it from PENDING "
                f"(was: {PENDING[name]})"
            )
            continue
        if name in EXCLUDED:
            continue
        errs.append(
            f"{name}: defined in arms.ARMS but neither queued, PENDING nor EXCLUDED. "
            f"Add it to QUEUE, or record why it is not being run."
        )

    for name in PENDING:
        if name not in arms.ARMS and name in QUEUE:
            errs.append(f"{name}: is PENDING and queued")

    for name in EXCLUDED:
        if name in QUEUE:
            errs.append(f"{name}: both EXCLUDED and queued")
        if name not in arms.ARMS:
            errs.append(f"{name}: EXCLUDED but arms.ARMS does not define it")

    # Every queued set must be runnable at all: a set whose evidence is read from a debug sink
    # needs that sink armed in every arm, and a set with no prompt would spend a trial asking
    # nothing. Both are cheap to assert here and expensive to discover on the bench host.
    for name in QUEUE:
        if name in arms.ARMS and arms.EVIDENCE.get(name) is None:
            errs.append(f"{name}: arms.EVIDENCE names no evidence source for this set")

    return errs


def check_prefix(*, state: Path, prefix: str | None, main_sha: str) -> list[str]:
    """Reasons the prefix may not be used for this queue. Empty means it may.

    Three separate claims, and none of them is implied by the others:

      * the directory exists and is an installed bundle (`bin/jack`, `bin/sage-gui`) -- the #728
        rule, because a binary-only mount runs both arms without the managed memory node and the
        library judge, which is a different system;
      * a record on disk says the bundle's OWN `bundle-pin-check.sh` and `bundle-health-check.sh`
        passed against it -- "it installed" and "it can answer" are different facts;
      * that record's sha is the sha this launcher was told to spend. This is the one that catches
        the #562 failure: a prefix built from an older main, health-check green, quietly compared
        against a task list from a newer one.
    """
    msgs: list[str] = []
    if not main_sha or len(main_sha) < 7:
        msgs.append(f"--main-sha {main_sha!r} is not a commit id")
    if not prefix:
        msgs.append("no --prefix given")
        return msgs
    p = Path(prefix).expanduser()
    if not p.is_dir():
        msgs.append(f"prefix {p} is not a directory")
        return msgs
    missing = [rel for rel in ("bin/jack", "bin/sage-gui") if not (p / rel).exists()]
    if missing:
        msgs.append(
            f"prefix {p} is not an installed bundle: missing {', '.join(missing)} "
            f"(install_bench_prefix.sh makes both)"
        )

    record = state / PREFIX_RECORD
    if not record.is_file():
        msgs.append(
            f"no prefix record at {record}. install_bench_prefix.sh writes one; without it the "
            f"pin and health checks were never recorded and there is nothing to compare {main_sha} "
            f"against."
        )
        return msgs
    try:
        rec = json.loads(record.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        msgs.append(f"prefix record {record} is unreadable: {exc}")
        return msgs

    if not rec.get("pin_ok"):
        msgs.append(f"prefix record {record} does not say the bundle pin check passed")
    if not rec.get("health_ok"):
        msgs.append(f"prefix record {record} does not say the bundle health check passed")
    recorded_sha = str(rec.get("main_sha") or "")
    if not recorded_sha:
        msgs.append(f"prefix record {record} names no main sha, so the pin cannot be compared")
    elif not (recorded_sha.startswith(main_sha) or main_sha.startswith(recorded_sha)):
        msgs.append(
            f"prefix was installed from {recorded_sha}, but this queue was told {main_sha}. "
            f"Re-install the prefix for the sha being spent (#562)."
        )
    rec_prefix = str(rec.get("prefix") or "")
    if rec_prefix and Path(rec_prefix).expanduser().resolve() != p.resolve():
        msgs.append(f"prefix record describes {rec_prefix}, but --prefix is {p}")
    return msgs


def check_smoke(*, state: Path, set_name: str) -> list[str]:
    """Reasons this set may not be started. Empty means its activation gate says ACTIVE.

    The record is written by `smoke.py --record`, so the ACTIVE claim is tied to the run that
    produced it rather than to an operator's memory of one. It must also still be about the SAME
    arm definitions: an ACTIVE recorded before `arms.py` changed says nothing about the arms that
    will actually be launched, which is precisely the "armed but inert" confusion in a new spelling.
    """
    msgs: list[str] = []
    record = state / smoke_record_name(set_name)
    if not record.is_file():
        msgs.append(
            f"no activation record at {record}. Run "
            f"`smoke.py --set {set_name} --jack <binary> --record {record}` on a host with a live "
            f"endpoint and an ACTIVE result before spending this set."
        )
        return msgs
    try:
        rec = json.loads(record.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        msgs.append(f"activation record {record} is unreadable: {exc}")
        return msgs

    if rec.get("set") != set_name:
        msgs.append(f"activation record {record} is for set {rec.get('set')!r}, not {set_name!r}")
    if rec.get("active") is not True or int(rec.get("rc", 1)) != 0:
        msgs.append(
            f"activation record {record} does not say ACTIVE (active={rec.get('active')!r}, "
            f"rc={rec.get('rc')!r}). A set is not spent on an unresolved activation gate."
        )
    current = sha256_file(ARMS_FILE)
    recorded = str(rec.get("arms_sha256") or "")
    if not recorded:
        msgs.append(f"activation record {record} names no arms sha, so its ACTIVE cannot be dated")
    elif recorded != current:
        msgs.append(
            f"activation record {record} was taken against arms.py {recorded[:12]}, but arms.py is "
            f"now {current[:12]}. Re-run the smoke: an ACTIVE for different arms is not evidence "
            f"about these arms."
        )
    return msgs


def freeze_payload(
    *,
    set_name: str,
    state: Path,
    prefix: Path,
    jobs_dir: Path,
    main_sha: str,
    bundle_sha256: str | None,
) -> dict:
    """The record written immediately BEFORE a set is started.

    Every field answers one question a later reader would otherwise have to guess: which system
    (bundle, prefix), which arms (`arms.py`), which tasks, which rendered yaml, which queue order.
    Absent values stay `None` rather than being filled with a plausible default -- a freeze that
    invented its own provenance would be worse than one that admits a gap.
    """
    yamls = []
    for name in set_yamls(set_name):
        path = state / YAML_DIR / name
        yamls.append(
            {
                "file": name,
                "sha256": sha256_file(path) if path.is_file() else None,
            }
        )

    return {
        "set": set_name,
        "written_at": _now(),
        "main_sha": main_sha,
        "bundle_sha256": bundle_sha256,
        "prefix": str(prefix),
        "jobs_dir": str(jobs_dir),
        "arms": {"path": str(ARMS_FILE), "sha256": sha256_file(ARMS_FILE)},
        "queue_manifest": {"path": str(Path(__file__).resolve()),
                           "sha256": sha256_file(Path(__file__).resolve())},
        "renderer": {"path": str(RENDERER), "sha256": sha256_file(RENDERER)},
        "tasks": {"path": str(TASKS_FILE),
                  "sha256": sha256_file(TASKS_FILE) if TASKS_FILE.is_file() else None,
                  "count": len(_task_names())},
        "yamls": yamls,
        "queue_order": list(QUEUE),
        "arm_env": {arm: arms.arm_env(set_name, arm) for arm in arms.ARMS[set_name]},
    }


def _task_names() -> list[str]:
    if not TASKS_FILE.is_file():
        return []
    out: list[str] = []
    for line in TASKS_FILE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            out.append(line)
    return out


def plan(*, state: Path, prefix: str | None, jobs_dir: str, main_sha: str,
         sets: tuple[str, ...] = QUEUE,
         requested: tuple[str, ...] | None = None) -> tuple[int, list[str]]:
    """The dry run: every check, in the order the launcher applies it, and a verdict.

    Returns `(rc, lines)` with rc 0 when the whole queue would run and 3 when any set would be
    refused. The launcher calls this SAME function before it starts anything, so "the dry run said
    it would work" and "the launcher ran it" cannot diverge.
    """
    lines: list[str] = []
    rc = 0

    lines.append(f"queue manifest {sha256_file(Path(__file__).resolve())[:12]}")
    lines.append(f"main sha     {main_sha}")
    lines.append(f"prefix       {prefix}")
    lines.append(f"jobs dir     {jobs_dir}")
    lines.append(f"state        {state}")
    lines.append(f"order        {' -> '.join(QUEUE)}")
    # Compared against what the CALLER asked for, not against the normalised `sets`: `main()`
    # already maps the request into QUEUE order, so a reordered request arrives here equal to the
    # queue and the note below would never print -- the one case it exists for.
    asked = requested if requested is not None else sets
    if sets != QUEUE:
        # Printed as the order they WILL run, because `--sets 606,680,640` runs 640 first. The
        # order is not cosmetic: it is by cost, and #606 leaves the endpoint warm for the sets that
        # read latency, so a caller-supplied reorder is deliberately not honoured. Saying so here is
        # the difference between a documented rule and a surprise on the bench host.
        lines.append(f"this run     {' -> '.join(sets)} (a SUBSET of the queue order)")
    # Separately from the subset note: a request for EVERY set in a different order normalises to
    # QUEUE exactly, so the subset branch above cannot catch it -- and that is the one case where
    # the caller most needs to be told their order was not used.
    if tuple(asked) != tuple(sets):
        lines.append(f"asked for    {' -> '.join(asked)}")
        lines.append("reorder      ignored: --sets SELECTS, it does not reorder (the order is by cost)")
    lines.append("")

    order_errs = queue_errors()
    if order_errs:
        rc = 3
        lines.append("QUEUE ORDER: FAIL")
        lines += [f"  - {e}" for e in order_errs]
    else:
        pending = ", ".join(f"{n} ({why})" for n, why in PENDING.items()) or "none"
        lines.append(f"QUEUE ORDER: ok ({len(QUEUE)} set(s) queued; pending: {pending})")
    lines.append("")

    prefix_errs = check_prefix(state=state, prefix=prefix, main_sha=main_sha)
    if prefix_errs:
        rc = 3
        lines.append("PREFIX: FAIL")
        lines += [f"  - {e}" for e in prefix_errs]
    else:
        lines.append("PREFIX: ok (installed bundle, pin + health recorded, sha matches the pin)")
    lines.append("")

    for name in sets:
        if name not in arms.ARMS:
            rc = 3
            lines.append(f"set {name}: REFUSED -- not defined in arms.ARMS")
            lines.append("")
            continue
        smoke_errs = check_smoke(state=state, set_name=name)
        logged = ""
        if smoke_errs:
            rc = 3
            lines.append(f"set {name}: REFUSED")
            lines += [f"  - {e}" for e in smoke_errs]
        else:
            rec = json.loads((state / smoke_record_name(name)).read_text(encoding="utf-8"))
            logged = f" (smoke ACTIVE recorded {rec.get('at', 'at an unstated time')})"
            lines.append(f"set {name}: ok{logged}")
        lines.append(f"  freeze -> {freeze_path(state, name)}")
        lines.append(f"  log    -> {state / LOG_DIR / (name + '.log')}")
        for yname in set_yamls(name):
            path = state / YAML_DIR / yname
            state_s = "present" if path.is_file() else "NOT RENDERED"
            lines.append(f"  yaml   {yname}: {state_s}")
        lines.append("")

    lines.append("no set is started by this plan; queue_run.sh launches, and it re-checks each "
                 "set immediately before starting it.")
    lines.append("DRY RUN OK" if rc == 0 else "DRY RUN WOULD REFUSE")
    return rc, lines


def _selftest() -> int:
    """Prove the refusals fire, with no binary, no prefix and no model.

    A plan that can only say ok is not a check. Each case below builds the smallest state that
    reaches one refusal and requires it, including the two that cost spent A/Bs: a stale smoke and
    a prefix pinned to a different sha.
    """
    import tempfile

    fails: list[str] = []

    def eq(label: str, got, want) -> None:
        if got != want:
            fails.append(f"{label}: got {got!r}, want {want!r}")
        else:
            print(f"ok   {label}")

    def refuses(label: str, msgs: list[str], needle: str) -> None:
        if not any(needle in m for m in msgs):
            fails.append(f"{label}: no refusal mentioning {needle!r} in {msgs!r}")
        else:
            print(f"ok   {label}")

    # 1. The queue order is coherent as committed, and every set it names is defined.
    eq("committed queue is coherent", queue_errors(), [])
    eq("queue is non-empty and ordered", QUEUE, tuple(dict.fromkeys(QUEUE)))

    # 2. A set defined but unqueued is caught -- the drift this check exists for.
    saved_arms = dict(arms.ARMS)
    try:
        arms.ARMS["999"] = {"off": {}, "on": {"JACK_X": "1"}}
        refuses("an unqueued set is caught", queue_errors(), "999")
    finally:
        arms.ARMS.clear()
        arms.ARMS.update(saved_arms)

    # 3. A PENDING set that lands in arms.ARMS must be moved out of PENDING, not left doubly named.
    saved_arms = dict(arms.ARMS)
    saved_pending = dict(PENDING)
    try:
        # FABRICATE the pending entry rather than borrowing a real one. The rule under test is
        # "a set that is both pending and defined is refused", and it must stay testable when
        # PENDING is legitimately empty -- otherwise the day the last pending set lands, its own
        # regression test silently degrades to asserting nothing.
        PENDING["999-pending"] = "fabricated for this test"
        arms.ARMS["999-pending"] = {"off": {}}
        PENDING_NOT_IN_ARMS = "999-still-pending"
        PENDING[PENDING_NOT_IN_ARMS] = "fabricated for this test"
        refuses("a landed PENDING set is caught", queue_errors(), "remove it from PENDING")
        # ... and the opposite case, so the rule is not just "any PENDING entry is an error":
        # a set that is pending and NOT defined is exactly what PENDING is for.
        eq("a set still pending and undefined is not an error",
           [e for e in queue_errors() if PENDING_NOT_IN_ARMS in e], [])
    finally:
        arms.ARMS.clear()
        arms.ARMS.update(saved_arms)
        PENDING.clear()
        PENDING.update(saved_pending)

    with tempfile.TemporaryDirectory(prefix="queue-manifest-selftest-") as raw:
        state = Path(raw) / "state"
        state.mkdir()
        prefix_dir = Path(raw) / "prefix"
        (prefix_dir / "bin").mkdir(parents=True)

        # 4. No prefix at all: named, not silently accepted.
        refuses("a missing prefix is refused",
                check_prefix(state=state, prefix=str(Path(raw) / "nope"), main_sha="abc1234"),
                "not a directory")

        # 5. A directory that is not an installed bundle (#728's brainless mount).
        refuses("a binary-less prefix is refused",
                check_prefix(state=state, prefix=str(prefix_dir), main_sha="abc1234"),
                "bin/jack")

        for b in ("jack", "sage-gui"):
            (prefix_dir / "bin" / b).write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

        # 6. Installed but no record: the pin and health were never recorded.
        refuses("an unrecorded prefix is refused",
                check_prefix(state=state, prefix=str(prefix_dir), main_sha="abc1234"),
                "no prefix record")

        # 7. Recorded, healthy, but pinned to a DIFFERENT main sha -- the #562 failure.
        (state / PREFIX_RECORD).write_text(json.dumps({
            "prefix": str(prefix_dir), "main_sha": "ffffffff", "pin_ok": True,
            "health_ok": True, "bundle_sha256": "0" * 64,
        }), encoding="utf-8")
        refuses("a prefix pinned to another sha is refused",
                check_prefix(state=state, prefix=str(prefix_dir), main_sha="abc1234"),
                "Re-install the prefix")

        # 8. And it passes once the sha agrees. The record is REWRITTEN first: case 7 left a
        #    prefix pinned to ffffffff, and asserting a pass without re-pinning would be asserting
        #    that a refusal is a pass.
        (state / PREFIX_RECORD).write_text(json.dumps({
            "prefix": str(prefix_dir), "main_sha": "abc1234", "pin_ok": True,
            "health_ok": True, "bundle_sha256": "0" * 64,
        }), encoding="utf-8")
        eq("a matching pin passes",
           check_prefix(state=state, prefix=str(prefix_dir), main_sha="abc1234"), [])

        # 9. A failed health check is a refusal even with the right sha.
        (state / PREFIX_RECORD).write_text(json.dumps({
            "prefix": str(prefix_dir), "main_sha": "abc1234", "pin_ok": True,
            "health_ok": False,
        }), encoding="utf-8")
        refuses("a failed health check is refused",
                check_prefix(state=state, prefix=str(prefix_dir), main_sha="abc1234"),
                "health check")

        (state / PREFIX_RECORD).write_text(json.dumps({
            "prefix": str(prefix_dir), "main_sha": "abc1234", "pin_ok": True,
            "health_ok": True, "bundle_sha256": "0" * 64,
        }), encoding="utf-8")

        target = QUEUE[0]
        current = sha256_file(ARMS_FILE)

        # 10. No activation record: refused, and the message says how to make one.
        refuses("a set with no smoke record is refused",
                check_smoke(state=state, set_name=target), "no activation record")

        # 11. A recorded INCONCLUSIVE (rc 3) is not ACTIVE.
        (state / smoke_record_name(target)).write_text(json.dumps({
            "set": target, "active": False, "rc": 3, "at": _now(), "arms_sha256": current,
        }), encoding="utf-8")
        refuses("an INCONCLUSIVE smoke is refused",
                check_smoke(state=state, set_name=target), "does not say ACTIVE")

        # 12. ACTIVE, but recorded against different arms -- stale, so not evidence about these.
        (state / smoke_record_name(target)).write_text(json.dumps({
            "set": target, "active": True, "rc": 0, "at": _now(), "arms_sha256": "0" * 64,
        }), encoding="utf-8")
        refuses("an ACTIVE taken against other arms is refused",
                check_smoke(state=state, set_name=target), "Re-run the smoke")

        # 13. ACTIVE for a DIFFERENT set is not this set's ACTIVE.
        (state / smoke_record_name(target)).write_text(json.dumps({
            "set": "somebody-else", "active": True, "rc": 0, "at": _now(),
            "arms_sha256": current,
        }), encoding="utf-8")
        refuses("another set's record is refused",
                check_smoke(state=state, set_name=target), "not ")

        # 14. A current ACTIVE passes, and the dry run then reaches rc 0 for that subset.
        (state / smoke_record_name(target)).write_text(json.dumps({
            "set": target, "active": True, "rc": 0, "at": _now(), "arms_sha256": current,
        }), encoding="utf-8")
        eq("a current ACTIVE passes", check_smoke(state=state, set_name=target), [])

        for name in QUEUE:
            (state / smoke_record_name(name)).write_text(json.dumps({
                "set": name, "active": True, "rc": 0, "at": _now(), "arms_sha256": current,
            }), encoding="utf-8")
        rc, lines = plan(state=state, prefix=str(prefix_dir), jobs_dir=str(Path(raw) / "jobs"),
                         main_sha="abc1234")
        eq("the dry run passes with every record current", rc, 0)
        if not any("DRY RUN OK" in line for line in lines):
            fails.append("the dry run did not print its verdict line")
        else:
            print("ok   the dry run prints its verdict")

        # 15. One stale set makes the WHOLE dry run refuse, and names that set.
        (state / smoke_record_name(QUEUE[-1])).unlink()
        rc, lines = plan(state=state, prefix=str(prefix_dir), jobs_dir=str(Path(raw) / "jobs"),
                         main_sha="abc1234")
        eq("one missing record refuses the queue", rc, 3)
        if not any(QUEUE[-1] in line and "REFUSED" in line for line in lines):
            fails.append("the refusal does not name the offending set")
        else:
            print("ok   the refusal names the offending set")

        # 16. The freeze records what it claims, and late files are recorded as absent rather
        #     than invented.
        payload = freeze_payload(
            set_name=target, state=state, prefix=prefix_dir, jobs_dir=Path(raw) / "jobs",
            main_sha="abc1234", bundle_sha256="0" * 64,
        )
        eq("freeze names the set", payload["set"], target)
        eq("freeze names the pin", payload["main_sha"], "abc1234")
        eq("freeze carries the arms sha", payload["arms"]["sha256"], current)
        eq("freeze lists one yaml per arm",
           len(payload["yamls"]), len(arms.ARMS[target]))
        if any(y["sha256"] is not None for y in payload["yamls"]):
            fails.append("freeze invented a yaml sha for a file that does not exist")
        else:
            print("ok   freeze records an unrendered yaml as absent, not as a hash")
        eq("freeze counts the tasks", payload["tasks"]["count"], len(_task_names()))
        eq("freeze records the whole arm env",
           set(payload["arm_env"]), set(arms.ARMS[target]))

    print()
    if fails:
        for f in fails:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("queue_manifest selftest: all checks passed")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=False)

    def common(p: argparse.ArgumentParser) -> None:
        p.add_argument("--state", required=True, help="the queue's state directory")
        p.add_argument("--prefix", default=None, help="the one installed bundle prefix")
        p.add_argument("--jobs-dir", default="", help="where harbor writes the trials")
        p.add_argument("--main-sha", required=True, help="the main commit the prefix was built from")

    p_plan = sub.add_parser("plan", help="dry run: print the plan and every check")
    common(p_plan)
    p_plan.add_argument("--sets", default=None,
                        help="comma-separated subset, in queue order (default: the whole queue)")

    p_verify = sub.add_parser("verify", help="checks for ONE set; exit 3 when it must not start")
    common(p_verify)
    p_verify.add_argument("--set", dest="set_name", required=True)

    p_freeze = sub.add_parser("freeze", help="write the FREEZE record for one set")
    common(p_freeze)
    p_freeze.add_argument("--set", dest="set_name", required=True)
    p_freeze.add_argument("--bundle-sha256", default=None)

    ap.add_argument("--self-test", action="store_true",
                    help="prove every refusal fires; needs no binary, prefix or model")
    args = ap.parse_args()

    if args.self_test or args.cmd is None:
        return _selftest()

    state = Path(args.state).expanduser()
    state.mkdir(parents=True, exist_ok=True)

    if args.cmd == "plan":
        sets = QUEUE
        requested = None
        if args.sets:
            requested = tuple(s.strip() for s in args.sets.split(",") if s.strip())
            bad = [s for s in requested if s not in QUEUE]
            if bad:
                raise SystemExit(f"--sets names {bad}, which the queue does not run")
            sets = tuple(s for s in QUEUE if s in requested)
        rc, lines = plan(state=state, prefix=args.prefix, jobs_dir=args.jobs_dir,
                         main_sha=args.main_sha, sets=sets, requested=requested)
        for line in lines:
            print(line)
        return rc

    if args.set_name not in QUEUE:
        raise SystemExit(f"--set {args.set_name!r} is not in the queue {QUEUE}")

    if args.cmd == "verify":
        errs = check_prefix(state=state, prefix=args.prefix, main_sha=args.main_sha)
        errs += check_smoke(state=state, set_name=args.set_name)
        if errs:
            print(f"REFUSED set {args.set_name}:", file=sys.stderr)
            for e in errs:
                print(f"  - {e}", file=sys.stderr)
            return 3
        print(f"ok set {args.set_name}: prefix pinned and activation ACTIVE")
        return 0

    if args.cmd == "freeze":
        if not args.prefix:
            raise SystemExit("freeze needs --prefix")
        payload = freeze_payload(
            set_name=args.set_name, state=state, prefix=Path(args.prefix).expanduser(),
            jobs_dir=Path(args.jobs_dir).expanduser() if args.jobs_dir else Path("."),
            main_sha=args.main_sha, bundle_sha256=args.bundle_sha256,
        )
        out = freeze_path(state, args.set_name)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {out}")
        return 0

    raise SystemExit(f"unknown command {args.cmd!r}")


if __name__ == "__main__":
    raise SystemExit(main())
