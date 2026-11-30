"""Score the #711 and #640 bench queues, per arm, with repeats aggregated per task.

What this prints and why it is shaped this way:

* **Per-arm counts** for every task, because a total hides which tasks moved. A queue of 25 that
  gains 3 is a different claim from one that gains 3 and loses 3.
* **Repeats aggregated per task, never a single trial picked.** #699 taught this the hard way: a
  scorer that takes one directory per task turned a real agreement into a spurious ANY-DIFF,
  because with two repeats per task a flake is not a result. So each task is reported as
  `pass_any` (at least one repeat passed) and `pass_all` (every repeat passed), and both are shown.
  Arming is the same argument: an arm that passes on one repeat and fails on the other is not a
  passing arm, and only `pass_all` says so.
* **No verdict about whether the feature helps.** This is the queue's arithmetic, not its
  interpretation: it prints counts, rates and the paired difference with a seeded bootstrap CI, and
  leaves the reading to the operator who pre-registered the run.

Reads harbor's trial layout, which is ``<jobs_dir>/<job_name>/<task>__<id>/result.json`` with the
agent's stream at ``agent/jack.txt``. Nothing here launches, builds, or fetches.

    python3 analysis.py --jobs-dir ~/Documents/jack698/tb/jobs \
        --set 640 --tasks ../../../bench/tbench2-holdout/tasks.txt
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import random
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402

#: The default bootstrap resample count and seed. Seeded so two readings of one queue agree; the
#: seed is printed with the interval so a reader can tell whether two tables came from one draw.
BOOTSTRAP_N = 5000
DEFAULT_SEED = 711


def task_order(path: Path) -> list[str]:
    """The fixed task order this queue runs, read from the same list the renderer uses."""
    names: list[str] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            names.append(line)
    return names


def trial_dirs(jobs_dir: Path, job_name: str, task: str) -> list[Path]:
    """Every trial directory for one task in one arm.

    Harbor names a trial ``<task>__<attempt-id>``, so the task name is matched up to the ``__``
    separator rather than by prefix: ``regex-log`` must not collect ``regex-log-2``'s trials.
    """
    pattern = os.path.join(jobs_dir, job_name, f"{task}__*")
    return sorted(Path(p) for p in glob.glob(pattern) if Path(p).is_dir())


def read_trial(path: Path) -> dict:
    """One trial's outcome: whether it scored, whether it passed, and its frame counters."""
    out = {"dir": path, "valid": False, "passed": None, "counters": {}, "result": None}
    rj = path / "result.json"
    if not rj.is_file():
        return out
    try:
        data = json.loads(rj.read_text())
    except (OSError, ValueError):
        return out
    # `reward_valid` false means the trial itself did not run to a scoring state (a broken
    # environment, a crashed verifier). It is NOT a failure of the switch, so it is excluded from
    # the rate and counted separately -- folding it in would charge the treatment for the runner.
    if data.get("reward_valid") is not True:
        return out
    out["valid"] = True
    reward = (data.get("verifier_result") or {}).get("rewards", {}).get("reward")
    out["passed"] = isinstance(reward, (int, float)) and reward >= 1.0

    # The terminal `result` frame, from the teed stream. Read there rather than from result.json
    # metadata so the count does not depend on the adapter forwarding anything.
    stream = path / "agent" / "jack.txt"
    if stream.is_file():
        for line in stream.read_text(errors="replace").splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            if obj.get("type") == "result":
                out["result"] = obj
    frame = out["result"] or {}
    for block in ("companion_steer", "memory_duty"):
        got = frame.get(block)
        if isinstance(got, dict):
            for key, value in got.items():
                if isinstance(value, int):
                    out["counters"][key] = value

    # The reasoning counters, off the SAME terminal frame. This is the fix the whole change is
    # for: they used to exist only on the `jack: reasoning: turn-summary` debug line, which a
    # stock harbor trial never collects, so a scored #640 run could see its scores but not whether
    # the agent had done anything.
    #
    # `None` here means the frame carried NO `reasoning_directives` key -- the agent OFF, where no
    # directive call is ever made. That is reported as "no field", never as five zeros: zeros
    # would read as "armed and asked for nothing", the opposite claim. An ARMED agent contributes
    # real zeros, and `directive_trials` below counts those trials, which is what distinguishes
    # the two states in the printed summary.
    got = frame.get("reasoning_directives") if isinstance(frame, dict) else None
    out["directives"] = (
        {f"directives_{key}": value for key, value in got.items() if isinstance(value, int)}
        if isinstance(got, dict)
        else None
    )
    return out


def arm_rows(
    jobs_dir: Path, seen: str, set_name: str, arm: str, tasks: list[str]
) -> dict[str, dict]:
    """Per-task aggregation for one arm: repeats kept apart, then reduced honestly."""
    job_name = f"bench-{set_name}-{arm}"
    rows: dict[str, dict] = {}
    for task in tasks:
        trials = [read_trial(d) for d in trial_dirs(jobs_dir, job_name, task)]
        valid = [t for t in trials if t["valid"]]
        rows[task] = {
            "trials": len(trials),
            "valid": len(valid),
            # Unscored trials are named, not folded into the denominator.
            "invalid": len(trials) - len(valid),
            "passes": sum(1 for t in valid if t["passed"]),
            # The two reductions #699 requires, both reported. `pass_any` is generous to the arm;
            # `pass_all` is the strict one. A verdict that inverts between them is the finding.
            "pass_any": 1.0 if any(t["passed"] for t in valid) else 0.0,
            "pass_all": 1.0 if valid and all(t["passed"] for t in valid) else 0.0,
            "rate": (sum(1 for t in valid if t["passed"]) / len(valid)) if valid else None,
            "counters": _sum_counters(valid),
            "directives": _sum_directives(valid),
            "directive_trials": sum(1 for t in valid if t["directives"]),
        }
    return rows


def _sum_counters(trials: list[dict]) -> dict[str, int]:
    out: dict[str, int] = {}
    for t in trials:
        for key, value in t["counters"].items():
            out[key] = out.get(key, 0) + value
    return out


def _sum_directives(trials: list[dict]) -> dict[str, int]:
    out: dict[str, int] = {}
    for t in trials:
        for key, value in (t["directives"] or {}).items():
            out[key] = out.get(key, 0) + value
    return out


def bootstrap_ci(values: list[float], n: int, seed: int) -> tuple[float, float]:
    """Percentile bootstrap of the mean. Seeded, so one queue read twice gives one interval."""
    if not values:
        return (0.0, 0.0)
    rng = random.Random(seed)
    means = []
    for _ in range(n):
        means.append(statistics.fmean(rng.choices(values, k=len(values))))
    means.sort()
    lo = means[int(0.025 * n)]
    hi = means[min(n - 1, int(0.975 * n))]
    return (lo, hi)


def print_arm(name: str, rows: dict[str, dict], tasks: list[str], *, strict: bool) -> None:
    """One arm's per-task table, plus its totals."""
    key = "pass_all" if strict else "pass_any"
    label = "pass_all" if strict else "pass_any"
    print(f"\n== {name}  (per task; reduction={label})")
    print(f"{'task':<34} {'trials':>6} {'valid':>5} {'pass':>4} {'invalid':>7} {label:>8}")
    print("-" * 72)
    for task in tasks:
        r = rows[task]
        print(
            f"{task:<34} {r['trials']:>6} {r['valid']:>5} {r['passes']:>4} "
            f"{r['invalid']:>7} {r[key]:>8.0f}"
        )
    n_tasks = sum(1 for t in tasks if rows[t]["valid"])
    total = sum(rows[t][key] for t in tasks)
    print("-" * 72)
    print(f"{'TOTAL':<34} {'':>6} {n_tasks:>5} {'':>4} {'':>7} {total:>8.0f}")
    if n_tasks:
        print(f"{'mean ' + label:<34} {'':>6} {'':>5} {'':>4} {'':>7} {total / n_tasks:>8.3f}")

    counters: dict[str, int] = {}
    for task in tasks:
        for k, v in rows[task]["counters"].items():
            counters[k] = counters.get(k, 0) + v
    if counters:
        print("\n  counters (whole arm): " + ", ".join(f"{k}={v}" for k, v in sorted(counters.items())))
    directives: dict[str, int] = {}
    with_line = 0
    for task in tasks:
        for k, v in rows[task]["directives"].items():
            directives[k] = directives.get(k, 0) + v
        with_line += rows[task]["directive_trials"]
    if directives:
        print("  directives (trials with the field: "
              f"{with_line}): " + ", ".join(f"{k}={v}" for k, v in sorted(directives.items())))
    else:
        print("  directives: NO reasoning_directives field on any frame of this arm")
        print("    (expected while the agent is OFF: it is an ABSENT field, NOT a zero reading)")


def _write_trial(root: Path, job: str, task: str, attempt: int, *, valid: bool, passed: bool,
                 steers: int = 0, armed: bool = False) -> None:
    """Lay down one trial in harbor's shape, for the selftest only.

    `armed` decides whether the frame carries `reasoning_directives` -- which is exactly the
    distinction the reader has to preserve: present (zeros or not) means the agent was ON, absent
    means it was OFF. No debug sink is written: nothing reads one any more.
    """
    d = root / job / f"{task}__{attempt}"
    (d / "agent").mkdir(parents=True, exist_ok=True)
    result = {
        "reward_valid": valid,
        "verifier_result": {"rewards": {"reward": 1.0 if passed else 0.0}},
    }
    (d / "result.json").write_text(json.dumps(result), encoding="utf-8")
    frame = {"type": "result", "companion_steer": {"steers": steers, "interrupts": 0}}
    if armed:
        frame["reasoning_directives"] = {
            "asked": 4, "applied": 2, "not_relevant": 1, "malformed": 1, "mapped": 1,
        }
    (d / "agent" / "jack.txt").write_text(json.dumps(frame) + "\n", encoding="utf-8")


def _selftest() -> int:
    """Prove the reductions and the validity rule, with no harbor and no binary."""
    import tempfile

    failures: list[str] = []

    def eq(label: str, got, want) -> None:
        if got == want:
            print(f"ok   {label}")
        else:
            failures.append(f"{label}: got {got!r}, want {want!r}")

    with tempfile.TemporaryDirectory() as td:
        root = Path(td)
        # arm `on`: task A passes on one repeat only (a flake), task B passes twice, one trial
        # is invalid and must be excluded rather than counted as a failure.
        _write_trial(root, "bench-711-on", "alpha", 1, valid=True, passed=True, steers=2)
        _write_trial(root, "bench-711-on", "alpha", 2, valid=True, passed=False, steers=1)
        _write_trial(root, "bench-711-on", "beta", 1, valid=True, passed=True)
        _write_trial(root, "bench-711-on", "beta", 2, valid=True, passed=True)
        _write_trial(root, "bench-711-on", "gamma", 1, valid=False, passed=False)
        # The same task name with a suffix must not be collected by the glob.
        _write_trial(root, "bench-711-on", "alpha-2", 1, valid=True, passed=True)

        rows = arm_rows(root, "711", "711", "on", ["alpha", "beta", "gamma"])
        eq("alpha: 2 trials", rows["alpha"]["trials"], 2)
        eq("alpha: pass_any is 1 (one repeat passed)", rows["alpha"]["pass_any"], 1.0)
        eq("alpha: pass_all is 0 (one repeat failed)", rows["alpha"]["pass_all"], 0.0)
        eq("alpha: steers summed across repeats", rows["alpha"]["counters"]["steers"], 3)
        eq("beta: pass_all is 1", rows["beta"]["pass_all"], 1.0)
        eq("gamma: invalid trial excluded from valid", rows["gamma"]["valid"], 0)
        eq("gamma: invalid counted separately", rows["gamma"]["invalid"], 1)
        eq("gamma: rate is None with no valid trial", rows["gamma"]["rate"], None)
        eq("a suffixed task name is not collected by `alpha`", sorted(rows), ["alpha", "beta",
                                                                             "gamma"])

        # The directives field: present in the armed arm, absent in the unarmed one.
        _write_trial(root, "bench-640-on", "alpha", 1, valid=True, passed=True, armed=True)
        _write_trial(root, "bench-640-off", "alpha", 1, valid=True, passed=True, armed=False)
        on_rows = arm_rows(root, "640", "640", "on", ["alpha"])
        off_rows = arm_rows(root, "640", "640", "off", ["alpha"])
        eq("on: directives_applied read from the frame field", on_rows["alpha"]["directives"][
            "directives_applied"], 2)
        eq("on: the field carries all five counts", on_rows["alpha"]["directives"], {
            "directives_asked": 4, "directives_applied": 2, "directives_not_relevant": 1,
            "directives_malformed": 1, "directives_mapped": 1,
        })
        eq("on: one trial carried the field", on_rows["alpha"]["directive_trials"], 1)
        eq("off: an absent field is no directives, not zeros", off_rows["alpha"]["directives"], {})
        eq("off: zero trials carried the field", off_rows["alpha"]["directive_trials"], 0)

    # The bootstrap is a function of its seed alone.
    vals = [1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0]
    eq("bootstrap is deterministic for a seed", bootstrap_ci(vals, 500, 7),
       bootstrap_ci(vals, 500, 7))
    lo, hi = bootstrap_ci(vals, 500, 7)
    eq("bootstrap interval brackets the mean", lo <= statistics.fmean(vals) <= hi, True)
    eq("bootstrap of an empty sample is (0, 0)", bootstrap_ci([], 10, 1), (0.0, 0.0))

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all analysis selftests passed")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--jobs-dir", default=None, help="where harbor wrote the trials")
    ap.add_argument("--self-test", action="store_true",
                    help="prove the reductions and validity rule; needs no harbor")
    ap.add_argument("--set", dest="set_name", default=None, choices=sorted(arms.ARMS))
    ap.add_argument("--tasks", default=None,
                    help="the fixed task order (default: bench/tbench2-holdout/tasks.txt)")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--bootstrap", type=int, default=BOOTSTRAP_N)
    args = ap.parse_args()

    if args.self_test:
        return _selftest()
    if not args.set_name:
        ap.error("--set is required unless --self-test")
    if not args.jobs_dir:
        ap.error("--jobs-dir is required")

    jobs_dir = Path(args.jobs_dir).expanduser()
    if not jobs_dir.is_dir():
        raise SystemExit(f"--jobs-dir: no directory at {jobs_dir}")
    tasks_path = (
        Path(args.tasks).expanduser()
        if args.tasks
        else Path(__file__).resolve().parents[3] / "bench" / "tbench2-holdout" / "tasks.txt"
    )
    tasks = task_order(tasks_path)
    if not tasks:
        raise SystemExit(f"{tasks_path}: no task names")
    print(f"queue: set {args.set_name}, {len(tasks)} tasks in FIXED order, seed={args.seed}")
    print(f"tasks: {tasks_path}")
    print(f"jobs:  {jobs_dir}")

    arm_names = list(arms.ARMS[args.set_name])
    by_arm: dict[str, dict[str, dict]] = {}
    for arm in arm_names:
        by_arm[arm] = arm_rows(jobs_dir, args.set_name, args.set_name, arm, tasks)
        missing = [t for t in tasks if not by_arm[arm][t]["trials"]]
        print(f"\narm {arm}: {len(tasks) - len(missing)} of {len(tasks)} tasks have trials")
        if missing:
            print(f"  MISSING: {', '.join(missing)}")

    # Both reductions, for every arm. A verdict that flips between them is the finding, so
    # printing only one would hide exactly the case #699 was about.
    for arm in arm_names:
        print_arm(arm, by_arm[arm], tasks, strict=False)
    for arm in arm_names:
        print_arm(arm, by_arm[arm], tasks, strict=True)

    # The paired difference, per judging pair, over tasks measured in BOTH arms.
    for a, b in arms.PAIRS[args.set_name]:
        for strict in (False, True):
            key = "pass_all" if strict else "pass_any"
            label = "pass_all" if strict else "pass_any"
            diffs = [
                by_arm[b][t][key] - by_arm[a][t][key]
                for t in tasks
                if by_arm[a][t]["valid"] and by_arm[b][t]["valid"]
            ]
            if not diffs:
                print(f"\n== paired {a} -> {b} ({label}): no task measured in both arms")
                continue
            mean = statistics.fmean(diffs)
            lo, hi = bootstrap_ci(diffs, args.bootstrap, args.seed)
            wins = sum(1 for d in diffs if d > 0)
            losses = sum(1 for d in diffs if d < 0)
            print(
                f"\n== paired {a} -> {b} ({label}) over {len(diffs)} tasks"
                f"\n   mean diff {mean:+.3f}  95% CI [{lo:+.3f}, {hi:+.3f}]  "
                f"(seed={args.seed}, {args.bootstrap} resamples)"
                f"\n   {b} better on {wins}, worse on {losses}, same on {len(diffs) - wins - losses}"
            )

    print("\nThis is the queue's arithmetic, not a verdict. Whether a switch helps is read against "
          "the pre-registration, not here.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
