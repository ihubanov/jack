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
import subprocess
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
#:
#: `661-budget` sits beside the two #680 lever cells for the same cost reason: it spends ONE real
#: `-p` turn per trial against `wire_gateway.py`'s scripted server, so a process and a transport but
#: no model token. Like them it must run BEFORE #606, whose `sleep 10` would otherwise leave the
#: endpoint warm for a set that never touches it.
QUEUE: tuple[str, ...] = ("640", "680", "680-maxout", "680-think", "661-budget", "606", "592")

#: Sets the queue expects but that are not defined yet. Named rather than merely absent so that
#: "the architect has not landed it" is a recorded decision and not an oversight, and so
#: :func:`queue_errors` can tell the two apart.
#:
#: EMPTY, and the two #680 lever cells that used to be here are now RUN. Both reasons were
#: resolved, and each is a fact about the tree rather than a preference:
#:
#: * `680-maxout` -- lever A (`JACK_MAX_OUTPUT_TOKENS`, MR !1883) is MERGED to main, so a pinned
#:   main prefix arms it. It is in `QUEUE`.
#: * `680-think` -- lever B (`JACK_THINK_POLICY=adaptive`, MR !1884) is merged, AND the missing
#:   witness kind now exists: `wire_gateway.py` is a scripted Anthropic-Messages server that
#:   records the request bodies, `arms.EVIDENCE` names it `"wire"`, and `smoke._judge_wire` reads
#:   `max_tokens` and the per-round `thinking` mode off those bodies. It is in `QUEUE`.
#:
#: The entries are kept as a COMMENT rather than deleted so the next reader can tell "these were
#: once blocked and are now runnable" from "these were never considered".
#:
#: Why the two lever cells are queued before #606 rather than after it: both spend ONE real
#: `--print` turn per trial against a SCRIPTED gateway, so they cost a process but no model token,
#: while #606 deliberately wastes 30 s of clock per trial to cross its steer's fire point. A queue
#: that ran #606 first would leave the endpoint warm and busy for two sets that never touch it.
#:
#: (The two bullets that used to sit here said `680-maxout` was unlandable because the
#: switch was not on main, and `680-think` was unwitnessable. Both are now false; the
#: evidence for that is the two QUEUE entries above and `arms.EVIDENCE`'s `"wire"`.)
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


#: The adapter harbor imports, relative to the repository root. The rendered yaml names it as
#: `import_path: "jack_agent:JackAgent"`, which is a MODULE name, not a path -- so the agent that
#: actually scores a trial is whatever `jack_agent` Python resolves on sys.path, and that need not
#: be this file. #711 spent seven trials on exactly that: a copy at the harbor root, dated
#: 2026-11-26, was imported in place of the repo's adapter, and the run was stopped only because
#: the debug log the current adapter arms never appeared.
ADAPTER_REL = Path("bench") / "tbench2-adapter" / "jack_agent.py"


def _env_pythonpath() -> list[str]:
    return [p for p in os.environ.get("PYTHONPATH", "").split(os.pathsep) if p]


def resolve_adapter(harbor_root: Path | None,
                    search_path: list[str] | None = None) -> Path | None:
    """The `jack_agent` module Python would import for a harbor run from `harbor_root`.

    Mirrors the launcher instead of guessing at it: `queue_run.sh` runs harbor with cwd = the
    harbor root and PYTHONPATH extended by that same root, so the harbor root is searched FIRST
    and the inherited PYTHONPATH entries follow in order. The first match wins, which is the
    shadowing rule that let a stale copy beat the repo's.
    """
    roots: list[Path] = []
    if harbor_root is not None:
        roots.append(Path(harbor_root).expanduser())
    for entry in (search_path if search_path is not None else _env_pythonpath()):
        if entry:
            roots.append(Path(entry).expanduser())
    for root in roots:
        module = root / "jack_agent.py"
        if module.is_file():
            return module
        package = root / "jack_agent" / "__init__.py"
        if package.is_file():
            return package
    return None


def repo_adapter_sha(main_sha: str, *, repo_root: Path | None = None) -> tuple[str, str]:
    """The repo adapter's digest AS COMMITTED AT `main_sha`, plus an error string if unavailable.

    Read out of git rather than off the working tree on purpose: the freeze describes what was
    launched from a pinned sha, and a working tree that has drifted would make the comparison
    agree with itself while describing neither the pin nor the run.
    """
    if not main_sha or len(main_sha) < 7:
        return "", f"no pinned sha to read the adapter at ({main_sha!r})"
    root = repo_root or ROOT
    rel = ADAPTER_REL.as_posix()
    try:
        out = subprocess.run(["git", "-C", str(root), "show", f"{main_sha}:{rel}"],
                             capture_output=True, check=False)
    except OSError as exc:
        return "", f"cannot run git to read the adapter at {main_sha}: {exc}"
    if out.returncode != 0:
        detail = out.stderr.decode("utf-8", "replace").strip().splitlines()
        return "", (f"`git show {main_sha}:{rel}` failed "
                    f"({detail[-1] if detail else 'no message'}); the adapter cannot be compared "
                    f"against the pin, so the run cannot be attributed to it")
    return hashlib.sha256(out.stdout).hexdigest(), ""


def check_adapter(*, harbor_root: str | None, main_sha: str,
                  search_path: list[str] | None = None) -> list[str]:
    """Reasons the adapter harbor will import is not the one at the pinned sha. Empty means it is.

    This is a separate claim from `check_prefix`: the prefix is the BINARY under test, the adapter
    is the harness that drives it. A perfect prefix driven by a stale adapter yields numbers about
    an agent nobody merged -- the failure this refuses. Identical bytes at a copied path are fine
    (that is how the repo adapter reaches the harbor root); a different digest never is.
    """
    msgs: list[str] = []
    if not harbor_root:
        msgs.append(
            "no --harbor-root given, so the adapter harbor imports cannot be resolved. The yaml "
            "names it `jack_agent:JackAgent`, a module found on sys.path; without knowing the root "
            "harbor runs from, the check would be reading a different environment than the run."
        )
        return msgs
    root = Path(harbor_root).expanduser()
    if not root.is_dir():
        msgs.append(f"harbor root {root} is not a directory")
        return msgs

    resolved = resolve_adapter(root, search_path)
    if resolved is None:
        searched = ", ".join([str(root), *(search_path if search_path is not None
                                           else _env_pythonpath())])
        msgs.append(
            f"no jack_agent.py anywhere harbor would look (searched: {searched}). "
            f"`import_path: \"jack_agent:JackAgent\"` would fail to import and every trial would "
            f"error rather than score."
        )
        return msgs

    want, err = repo_adapter_sha(main_sha)
    if err:
        return [err]

    got = sha256_file(resolved)
    if got != want:
        msgs.append(
            f"harbor would import {resolved} (sha256 {got[:12]}), but {ADAPTER_REL.as_posix()} at "
            f"{main_sha} is {want[:12]}. A stale adapter scores a DIFFERENT agent under this "
            f"run's name -- #711 ran a copy from 2026-11-26 for seven trials this way. Replace "
            f"{resolved} with the repo adapter, or remove the path entry that shadows it."
        )
    return msgs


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
    harbor_root: Path | None = None,
) -> dict:
    """The record written immediately BEFORE a set is started.

    Every field answers one question a later reader would otherwise have to guess: which system
    (bundle, prefix), which arms (`arms.py`), which tasks, which rendered yaml, which queue order --
    and which ADAPTER drove it, which is a separate question from which binary it drove. #711's
    queue ran seven trials under a stale copied adapter before that was noticed, so the adapter is
    recorded by path and digest here rather than left to be inferred from the run's dates.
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

    resolved = resolve_adapter(harbor_root) if harbor_root is not None else None
    repo_sha, repo_err = repo_adapter_sha(main_sha)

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
        "adapter": {
            # The name the rendered yaml imports, then where that name RESOLVED -- the two differ
            # when a copy shadows the repo's, and only the second one scored the trials.
            "import_path": "jack_agent:JackAgent",
            "resolved": str(resolved) if resolved is not None else None,
            "sha256": sha256_file(resolved) if resolved is not None else None,
            "repo_path": ADAPTER_REL.as_posix(),
            "repo_sha256_at_pin": repo_sha or None,
            "repo_sha_error": repo_err or None,
        },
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
         requested: tuple[str, ...] | None = None,
         harbor_root: str | None = None) -> tuple[int, list[str]]:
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

    # The ADAPTER is checked separately from the PREFIX because they are different claims: the
    # prefix is the binary under test, the adapter is the harness driving it. A correct prefix
    # under a stale adapter scores a different agent under this run's name, which is what #711 hit
    # for seven trials before the missing debug log gave it away.
    adapter_errs = check_adapter(harbor_root=harbor_root, main_sha=main_sha)
    if adapter_errs:
        rc = 3
        lines.append("ADAPTER: FAIL")
        lines += [f"  - {e}" for e in adapter_errs]
    else:
        resolved = resolve_adapter(Path(harbor_root).expanduser())  # type: ignore[arg-type]
        lines.append(f"ADAPTER: ok (harbor imports {resolved}, which is the pinned sha's adapter)")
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

        # The ADAPTER fixture, read from git rather than from the working tree: `check_adapter`
        # compares against the adapter AT THE PIN, so a fixture read off a drifted tree would
        # agree with itself and test nothing. The dry-run cases below need it because a plan that
        # cannot resolve the adapter now REFUSES -- that is the new rule, and it means the passing
        # case has to supply a real adapter rather than omitting one.
        try:
            pin_sha = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                     capture_output=True, check=True).stdout.decode().strip()
            adapter_blob = subprocess.run(
                ["git", "-C", str(ROOT), "show", f"{pin_sha}:{ADAPTER_REL.as_posix()}"],
                capture_output=True, check=True).stdout
        except (OSError, subprocess.CalledProcessError) as exc:
            fails.append(f"cannot read the adapter at HEAD, so the adapter cases are untested: {exc}")
            pin_sha, adapter_blob = "", b""

        hroot = Path(raw) / "harbor"
        hroot.mkdir(exist_ok=True)
        if adapter_blob:
            (hroot / "jack_agent.py").write_bytes(adapter_blob)
            # Re-pin the prefix to the sha git actually has, since the dry run now checks the
            # adapter at that same sha. Cases 4-9 above deliberately use a made-up "abc1234" to
            # exercise the pin mismatch; from here the pin has to be real.
            (state / PREFIX_RECORD).write_text(json.dumps({
                "prefix": str(prefix_dir), "main_sha": pin_sha, "pin_ok": True,
                "health_ok": True, "bundle_sha256": "0" * 64,
            }), encoding="utf-8")

        # 14. A current ACTIVE passes, and the dry run then reaches rc 0 for that subset.
        (state / smoke_record_name(target)).write_text(json.dumps({
            "set": target, "active": True, "rc": 0, "at": _now(), "arms_sha256": current,
        }), encoding="utf-8")
        eq("a current ACTIVE passes", check_smoke(state=state, set_name=target), [])

        for name in QUEUE:
            (state / smoke_record_name(name)).write_text(json.dumps({
                "set": name, "active": True, "rc": 0, "at": _now(), "arms_sha256": current,
            }), encoding="utf-8")
        if adapter_blob:
            rc, lines = plan(state=state, prefix=str(prefix_dir),
                             jobs_dir=str(Path(raw) / "jobs"), main_sha=pin_sha,
                             harbor_root=str(hroot))
            eq("the dry run passes with every record current", rc, 0)
        if not any("DRY RUN OK" in line for line in lines):
            fails.append("the dry run did not print its verdict line")
        else:
            print("ok   the dry run prints its verdict")

        # 15. One stale set makes the WHOLE dry run refuse, and names that set.
        (state / smoke_record_name(QUEUE[-1])).unlink()
        rc, lines = plan(state=state, prefix=str(prefix_dir),
                         jobs_dir=str(Path(raw) / "jobs"), main_sha=pin_sha or "abc1234",
                         harbor_root=str(hroot))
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

        # 17-20. The ADAPTER. #711's queue imported a stale jack_agent.py from the harbor root
        # (dated 2026-11-26) instead of the repo's, and nothing noticed for seven trials -- the
        # rendered yaml names a MODULE (`import_path: "jack_agent:JackAgent"`), so the file that
        # scores a trial is whatever sys.path resolves, and a copy at the harbor root wins. These
        # cases pin the resolver's order and require the refusal that would have caught it before
        # the first trial was spent.
        #
        # The bytes come from git, not the working tree: the check under test compares against the
        # adapter AT THE PIN, so a fixture read off a drifted tree would agree with itself.
        try:
            head = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"],
                                  capture_output=True, check=True).stdout.decode().strip()
            blob = subprocess.run(["git", "-C", str(ROOT), "show",
                                   f"{head}:{ADAPTER_REL.as_posix()}"],
                                  capture_output=True, check=True).stdout
        except (OSError, subprocess.CalledProcessError) as exc:
            fails.append(f"cannot read the adapter at HEAD, so the resolver is untested: {exc}")
            head, blob = "", b""

        if head and blob:
            # `hroot` was created above for the dry-run cases; reuse it rather than shadowing the
            # name with a second mkdir, which collided.
            hroot = Path(raw) / "harbor"
            hroot.mkdir(exist_ok=True)
            (hroot / "jack_agent.py").write_bytes(blob)

            eq("the harbor root resolves its own jack_agent",
               resolve_adapter(hroot), hroot / "jack_agent.py")
            # A COPY of the right bytes is legitimate -- that is how the repo adapter reaches the
            # harbor root on the bench host. Only a different digest is a refusal.
            eq("an identical adapter at the harbor root passes",
               check_adapter(harbor_root=str(hroot), main_sha=head, search_path=[]), [])

            (hroot / "jack_agent.py").write_bytes(blob + b"\n# stale\n")
            refuses("a stale adapter at the harbor root is refused",
                    check_adapter(harbor_root=str(hroot), main_sha=head, search_path=[]),
                    "stale adapter")

            # The shadowing ORDER is the bug itself: the harbor root is searched before inherited
            # PYTHONPATH entries, which is precisely why the copy beat the repo's adapter.
            shadow = Path(raw) / "shadow"
            shadow.mkdir()
            (shadow / "jack_agent.py").write_bytes(blob + b"\n# other\n")
            eq("the harbor root is searched before inherited PYTHONPATH",
               resolve_adapter(hroot, [str(shadow)]), hroot / "jack_agent.py")

            empty = Path(raw) / "empty-harbor"
            empty.mkdir()
            refuses("a harbor root with no adapter is refused",
                    check_adapter(harbor_root=str(empty), main_sha=head, search_path=[]),
                    "no jack_agent.py")

            # A pin git cannot read must FAIL, not pass by omission: "could not compare" reading as
            # "compared and fine" is the silent-agreement bug this whole check exists to stop.
            refuses("an adapter that cannot be read at the pin is refused",
                    check_adapter(harbor_root=str(hroot), main_sha="deadbeef", search_path=[]),
                    "git show")

            # ... and the FREEZE dates the run to the adapter that actually scored it. `resolved`
            # and `repo_sha256_at_pin` are both recorded, because when they differ the numbers
            # describe an agent nobody merged.
            (hroot / "jack_agent.py").write_bytes(blob)
            adapted = freeze_payload(
                set_name=target, state=state, prefix=prefix_dir, jobs_dir=Path(raw) / "jobs",
                main_sha=head, bundle_sha256="0" * 64, harbor_root=hroot,
            )
            eq("freeze records the adapter harbor would import",
               adapted["adapter"]["resolved"], str(hroot / "jack_agent.py"))
            eq("freeze records the adapter digest at the pin",
               adapted["adapter"]["repo_sha256_at_pin"], hashlib.sha256(blob).hexdigest())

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
        p.add_argument("--harbor-root", default=None,
                       help="the directory harbor runs from; jack_agent is resolved against its "
                            "sys.path, so the adapter check needs it")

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
                         main_sha=args.main_sha, sets=sets, requested=requested,
                         harbor_root=args.harbor_root)
        for line in lines:
            print(line)
        return rc

    if args.set_name not in QUEUE:
        raise SystemExit(f"--set {args.set_name!r} is not in the queue {QUEUE}")

    if args.cmd == "verify":
        errs = check_prefix(state=state, prefix=args.prefix, main_sha=args.main_sha)
        errs += check_adapter(harbor_root=args.harbor_root, main_sha=args.main_sha)
        errs += check_smoke(state=state, set_name=args.set_name)
        if errs:
            print(f"REFUSED set {args.set_name}:", file=sys.stderr)
            for e in errs:
                print(f"  - {e}", file=sys.stderr)
            return 3
        print(f"ok set {args.set_name}: prefix pinned, adapter at the pin, activation ACTIVE")
        return 0

    if args.cmd == "freeze":
        if not args.prefix:
            raise SystemExit("freeze needs --prefix")
        payload = freeze_payload(
            set_name=args.set_name, state=state, prefix=Path(args.prefix).expanduser(),
            jobs_dir=Path(args.jobs_dir).expanduser() if args.jobs_dir else Path("."),
            main_sha=args.main_sha, bundle_sha256=args.bundle_sha256,
            harbor_root=Path(args.harbor_root).expanduser() if args.harbor_root else None,
        )
        out = freeze_path(state, args.set_name)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {out}")
        return 0

    raise SystemExit(f"unknown command {args.cmd!r}")


if __name__ == "__main__":
    raise SystemExit(main())
