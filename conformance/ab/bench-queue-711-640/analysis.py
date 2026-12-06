"""Score a bench queue's arm set, per arm, with repeats aggregated per task.

What this prints and why it is shaped this way:

* **Per-arm counts** for every task, because a total hides which tasks moved. A queue of 25 that
  gains 3 is a different claim from one that gains 3 and loses 3.
* **Repeats aggregated per task, never a single trial picked.** #699 taught this the hard way: a
  scorer that takes one directory per task turned a real agreement into a spurious ANY-DIFF,
  because with two repeats per task a flake is not a result. So each task is reported as
  `pass_any` (at least one repeat passed) and `pass_all` (every repeat passed), and both are shown.
  Arming is the same argument: an arm that passes on one repeat and fails on the other is not a
  passing arm, and only `pass_all` says so.
* **Three numbers per arm, so arms compare side by side: pass rate, elapsed time, input tokens.**
  #680's `JACK_TOOL_DESC_CAP` shortens every tool description, which lowers the tool prefix -- but
  shorter text can also change how the model *uses* tools, so a token column read on its own is
  half a reading. Pass rate is printed beside it for that reason, and elapsed time beside both,
  because a token win paid for in wall-clock is a different claim. The three are summarised under
  every arm's table and again in one side-by-side block over the whole set. This is done for
  **every** arm set rather than as a #680 special case: the numbers cost nothing to collect, and a
  scorer that only knows how to report them for one set is a scorer an operator must remember to
  switch on.
* **Unreported is never zero -- for time and tokens exactly as for counters.** The terminal
  frame's `usage.input_tokens` is `Option<u64>` (`ResultUsage`,
  `crates/jack-tui/src/stream_json.rs:432`) and `from_run` fills it only under
  `RunUsage::measured()` (`stream_json.rs:1095`), which is `calls > unreported_calls`
  (`crates/jack-core/src/agent.rs:1603`). So `null` is the UNREPORTED sentinel and not zero; a
  frame with no `usage` key at all is the same absence. Both read as `None` here and print as the
  word "unreported". A fabricated `0` on the input-token column would look like a perfect result
  in exactly the comparison #680 exists to make, so this is the one rule the reader must not bend.
* **No verdict about whether the feature helps.** This is the queue's arithmetic, not its
  interpretation: it prints counts, rates and the paired difference with a seeded bootstrap CI, and
  leaves the reading to the operator who pre-registered the run.

Reads harbor's trial layout, which is ``<jobs_dir>/<job_name>/<task>__<id>/result.json`` with the
agent's stream at ``agent/jack.txt``. Nothing here launches, builds, or fetches.

**Deliberately NOT read here: the token ledger's `tools` bucket.** It is the direct "did the tool
prefix shrink" number -- a per-request split including `"tools"`, written to
``<config-home>/ledger/<session_id>.jsonl`` (``crates/jack-core/src/token_ledger.rs:234``) -- and
it would be the right column if it were collectable. It is not, for this queue: the ledger's
directory is resolved from the config home (``token_ledger.rs:255``, `JACK_CONFIG_DIR` or
`$HOME/.jack`), the renderer mounts no config home, and the adapter copies no ledger -- it tees
`jack.txt` and reads the terminal frame, nothing else. So the file is usually ABSENT per trial, and
a column that is absent on most trials is worse than no column: an operator would read the mean of
the two trials that happened to have one. The `tools` bucket therefore belongs in the smoke's
activation gate, where jack is started directly and the config home is known. Input tokens off the
terminal frame are the honest proxy at this layer: they are per RUN, not per request, and every
arm pays them the same way.

    python3 analysis.py --jobs-dir ~/Documents/jack698/tb/jobs \
        --set 640 --tasks ../../../bench/tbench2-holdout/tasks.txt

**AB mode: two harbor JOB dirs, one pair, no set table.** Everything above walks `arms.ARMS`,
which is right when the things compared are two arms of ONE cell. A harness A/B is not that shape:
it holds two whole job dirs, possibly from different binaries and possibly not named in `arms.py`
at all -- a reference run and a treatment run handed over by somebody else (#815, #592). `--arm-r`
and `--arm-j` therefore name the two job dirs DIRECTLY, and nothing in the comparison depends on a
set table or on which arm a name looks like. The task set is DERIVED from the `<task>__<id>` trial
directory names, so the arms cannot silently be walked on different task lists: a task present in
only one arm still appears in both tables, and the PAIR drops it and says so.

Five rules this mode lives by, each an argument rather than a preference:

* **The PRIMARY number is one bit per trial, reduced as a MEAN over the valid repeats.** Pass/fail
  off the verifier reward, the one field in a harbor trial that says the task's own tests ran and
  were satisfied. `pass_any`/`pass_all` stay the queue's flake guards, but the arm's number here is
  the mean: two repeats with one passing is a 0.5, not a generous 1 and not a harsh 0.
* **The SECONDARY number is the fraction of the trial's TESTS that passed**, from
  `verifier/ctrf.json` (`results.tests[].status`). A binary hides an 11-of-12 near-miss exactly as
  well as a 0-of-12 collapse; the fraction puts them apart. It is printed second because ctrf comes
  from the verifier and is often absent, so it is the weaker column -- which is why "no ctrf",
  "unparseable ctrf" and "zero tests" are ALL unreported and never `0`, and why the summary carries
  `ctrf_tasks`: a mean over 2 of 20 tasks must not read as the arm's number.
* **The difference is PAIRED, on BOTH numbers, over tasks measured in BOTH arms, with a seeded
  percentile bootstrap CI.** Paired because a task's own difficulty is noise that pairing cancels.
  Seeded, with the seed and resample count printed beside every interval so two tables can be told
  apart. A task invalid or unreported on either side leaves the pair, and the exclusions are
  COUNTED rather than quietly shrinking the denominator.
* **Validity is pinned, and pinned to MORE than `reward_valid`:** `reward_valid` not true, a
  missing reward, a name on the INVALID list, or an unavailable judge. The judge clause is the point
  of #815 -- a trial whose judge never answered ran a DIFFERENT system, and scoring it beside judged
  trials launders that difference into a treatment effect. The reading is `judge_health`'s, the
  module the adapter's own gate uses, so the rule stays one rule and not two copies of one: a trial
  is invalid when its sink carries `STARTUP SMOKE FAILED` or a `judge counters` tally with zero
  verdicts. A judge deliberately left OFF written no judge line and is a CONFIGURATION, not a fault,
  so it does not invalidate; a trial with no debug sink at all cannot be judged on this rule, and is
  counted separately rather than silently passed.
* **A load window FLAGS and does not invalidate.** `--load-windows` names intervals of shared-host
  serial work; a trial whose agent window overlaps one ran in a slower world. Flagging is kept apart
  from invalidity because a window can cover a tenth of a queue and deleting those trials would be
  a bigger lie than keeping them marked. Flags print per trial and are counted beside the numbers,
  and the flagged trials stay IN the arithmetic -- the count is there so a reader can weigh them.

    python3 analysis.py --arm-r ~/r/jobs/bench-592-off --arm-j ~/r/jobs/bench-592-on \
        --load-windows ~/r/loads.txt --seed 815
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import random
import re
import statistics
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
#: The adapter directory, for `judge_health` -- the #802 module that already reads a judge's
#: verdicts out of the debug sink. Imported rather than re-implemented so the adapter's gate and the
#: AB report cannot disagree about what a dead judge looks like.
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "bench" / "tbench2-adapter"))
import arms  # noqa: E402
import judge_health  # noqa: E402

#: The default bootstrap resample count and seed. Seeded so two readings of one queue agree; the
#: seed is printed with the interval so a reader can tell whether two tables came from one draw.
BOOTSTRAP_N = 5000
DEFAULT_SEED = 711

#: What counts as a pass: the reward meeting this. Harbor's verifier writes 1.0 for solved and
#: 0.0 for not; a partial-credit convention would still have to clear a threshold, and `passed`
#: stays one bit either way. Shared by both modes so neither can drift on what a pass is.
PASS_REWARD = 1.0

#: The word every unreported measurement prints as. A sentinel rather than a number on purpose:
#: `0` tokens and "nobody counted" are opposite claims, and the column exists to tell them apart.
UNREPORTED = "unreported"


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


def _frame_int(value) -> int | None:
    """An integer off a frame field, or `None`.

    `None` covers every absence at once -- a missing key, an explicit `null`, and a value that is
    not a count (a bool is an `int` in Python and is not a token count). None of them is zero.
    """
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _duration_ms(frame: dict) -> int | None:
    """The run's wall clock, from `ResultEvent.duration_ms` (a `u64` on the terminal frame).

    `None` when the frame carries no such field -- i.e. no terminal frame at all, since the field
    itself is not optional in the struct. Reported as unreported: a trial whose stream stopped
    before its result frame did not run fast, it did not report.
    """
    return _frame_int(frame.get("duration_ms"))


def _input_tokens(frame: dict) -> int | None:
    """The run's input tokens, or `None` when the frame reports none.

    The three absences this collapses to `None`, and why none may become `0`:
      * no `usage` key at all -- the frame predates the field, or is not an agent frame;
      * `"usage": {"input_tokens": null}` -- #657's UNREPORTED sentinel, written when
        `RunUsage::measured()` is false, i.e. no call in the run reported any count;
      * a non-integer value -- not a measurement.
    A run that measured nothing and a run that measured zero are opposite findings for a
    token-reduction A/B, and only the sentinel distinguishes them.
    """
    usage = frame.get("usage")
    return _frame_int(usage.get("input_tokens")) if isinstance(usage, dict) else None


def read_trial(path: Path) -> dict:
    """One trial's outcome: whether it scored, whether it passed, and its frame measurements."""
    out = {
        "dir": path,
        "valid": False,
        "passed": None,
        "counters": {},
        "result": None,
        "elapsed_ms": None,
        "input_tokens": None,
    }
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
    out["passed"] = isinstance(reward, (int, float)) and reward >= PASS_REWARD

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
    # Time and input tokens ride the SAME terminal frame as the counters, so a stock harbor trial
    # carries them with no adapter flag. Both stay `None` when the frame is absent or silent, and
    # neither is ever defaulted to 0 -- see `_input_tokens`.
    out["elapsed_ms"] = _duration_ms(frame)
    out["input_tokens"] = _input_tokens(frame)

    # The kill, straight off result.json. `AgentTimeoutError` is how harbor ends a trial that ran
    # out of clock, and it is written whether or not the verifier still passed -- which is exactly
    # the distinction the #680 diagnostic cell is built on: a reward of 1.0 BESIDE a timeout means
    # the output existed before the kill and the run kept going anyway.
    exc = data.get("exception_info") or {}
    out["exception_type"] = exc.get("exception_type") if isinstance(exc, dict) else None
    out["timed_out"] = out["exception_type"] == "AgentTimeoutError"
    out["reward"] = reward if isinstance(reward, (int, float)) else None

    for block in ("companion_steer", "memory_duty"):
        got = frame.get(block)
        if isinstance(got, dict):
            for key, value in got.items():
                if isinstance(value, int):
                    out["counters"][key] = value

    # The reasoning counters, off the SAME terminal frame. This is the fix the whole change was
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


def _task_mean(trials: list[dict], key: str) -> float | None:
    """One measurement per task: the MEAN of its repeats that reported, or `None`.

    **Mean, not sum, and never one repeat picked.** Elapsed time and input tokens are each a
    property of ONE RUN of the task, so N repeats are N measurements of the same quantity rather
    than N parts of one total. Summing would make a 4-repeat arm look twice as slow and twice as
    expensive as a 2-repeat arm doing identical work, and would silently *shrink* when a repeat
    went invalid -- flattering the arm that lost trials. The mean is defined when only some
    repeats reported (over those that did) and `None` when none did, which keeps "unreported" from
    turning into the best possible number. The median was the alternative; with two repeats it is
    their midpoint anyway, and with three it discards the shape of the spread rather than
    averaging it, so the mean is what is printed.

    `pass_any`/`pass_all` are deliberately NOT reduced this way: they are boolean reductions whose
    whole point is the strict-vs-generous pair, so they stay exactly as they were.
    """
    got = [t[key] for t in trials if isinstance(t[key], int) and not isinstance(t[key], bool)]
    return statistics.fmean(got) if got else None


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
            # The two cost measurements, reduced per task before anything is said about the arm.
            "elapsed_ms": _task_mean(valid, "elapsed_ms"),
            "input_tokens": _task_mean(valid, "input_tokens"),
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


def arm_summary(rows: dict[str, dict], tasks: list[str]) -> dict:
    """The three numbers one arm is compared on: pass rate, elapsed time, input tokens.

    Every one of them is a mean over the TASKS that have a measurement, taken after each task has
    already been reduced across its repeats. That keeps two things true at once: a task with four
    repeats cannot outvote one with two, and a task that reported nothing is excluded rather than
    counted as a zero.

    `elapsed_tasks` / `token_tasks` are part of the answer, not decoration: a time mean over 6 of
    25 tasks is not the arm's time, and the printed line says so.
    """
    valid = [t for t in tasks if rows[t]["valid"]]
    elapsed = [rows[t]["elapsed_ms"] for t in tasks if rows[t]["elapsed_ms"] is not None]
    tokens = [rows[t]["input_tokens"] for t in tasks if rows[t]["input_tokens"] is not None]
    return {
        "tasks": len(tasks),
        "valid_tasks": len(valid),
        "rate": statistics.fmean([rows[t]["rate"] for t in valid]) if valid else None,
        "pass_any": statistics.fmean([rows[t]["pass_any"] for t in valid]) if valid else None,
        "pass_all": statistics.fmean([rows[t]["pass_all"] for t in valid]) if valid else None,
        "elapsed_ms": statistics.fmean(elapsed) if elapsed else None,
        "elapsed_tasks": len(elapsed),
        "input_tokens": statistics.fmean(tokens) if tokens else None,
        "token_tasks": len(tokens),
    }


def export_rows(rows: dict[str, dict], tasks: list[str]) -> dict:
    """One arm's per-task rows as plain JSON-ready data, keyed by task.

    The three numbers are the deliverable of this change, so they are reachable without scraping
    the table: a supervisor or a notebook calls `arm_rows` / `arm_summary` and gets the same
    arithmetic the printed table shows.
    """
    return {
        task: {
            "trials": rows[task]["trials"],
            "valid": rows[task]["valid"],
            "invalid": rows[task]["invalid"],
            "passes": rows[task]["passes"],
            "pass_any": rows[task]["pass_any"],
            "pass_all": rows[task]["pass_all"],
            "rate": rows[task]["rate"],
            "elapsed_ms": rows[task]["elapsed_ms"],
            "input_tokens": rows[task]["input_tokens"],
        }
        for task in tasks
    }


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


#: The width of the diagnostic window, in minutes. Ten is the supervisor's number and it is also
#: the smallest window that can straddle the last few turns of these tasks: the flat parts of a
#: timed-out run are 5-20 minutes of repeated reads, and a three-minute window would land inside a
#: single tool call often enough to report "100% tools" for a run that was mostly idle.
LAST_WINDOW_MIN = 10

#: The debug sink, as the adapter writes it: `/logs/agent/jack-debug.log` in-container, and harbor
#: copies that tree back to the trial dir (bench/tbench2-adapter/jack_agent.py:107-110). It sits
#: BESIDE `agent/jack.txt`, which is why the path below is the same directory.
DEBUG_LOG_REL = Path("agent") / "jack-debug.log"

#: One debug-sink line: `<rfc3339 millis> [DEBUG] [#<n>] <message>` (crates/jack-cli/src/debug.rs,
#: `line`). The timestamp is a fixed-width millisecond stamp, so it parses with strptime and
#: nothing here has to guess at a locale or a timezone.
_DEBUG_LINE = re.compile(
    r"^(?P<ts>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3})Z \[DEBUG\] \[#\d+\] "
    r"(?P<msg>.*)$"
)

#: A tool call, as the sink records it at the COMPLETION site (crates/jack-core/src/agent.rs,
#: `tool-call name=… call_id=… outcome=… duration_ms=… agent=…`). Everything after `agent=` is the
#: identity tail -- `path=`/`pattern=`/`command=` from `log_input_field` plus an optional
#: `failure=` -- and it is kept as ONE string rather than split into fields: a truncated `command=`
#: and a path containing a space are both legal, so splitting would invent boundaries the line
#: does not have.
_TOOL_CALL = re.compile(
    r"tool-call name=(?P<name>\S+) call_id=(?P<call_id>\S+) outcome=(?P<outcome>\S+) "
    r"duration_ms=(?P<ms>\d+) agent=(?P<agent>\S+)(?P<tail>.*)$"
)

#: A model call, recorded at the same completion site (`model-call ttfb_ms=… total_ms=…`).
_MODEL_CALL = re.compile(r"model-call ttfb_ms=(?P<ttfb>\d+|-)? total_ms=(?P<ms>\d+)")

_FAILURE_FIELD = re.compile(r"^\s*failure=(?P<tag>\S+)")


def parse_debug_log(path: Path) -> list[dict]:
    """The sink's lines that matter here, in file order, as timed events.

    Two event kinds are returned: `model` (one API call) and `tool` (one tool execution). Both are
    stamped at COMPLETION and both carry their own duration, so the interval each occupied is
    `[ts - duration, ts]` -- reconstructed rather than assumed from neighbouring lines, because the
    gap between two lines is not a measurement of anything.
    """
    events: list[dict] = []
    if not path.is_file():
        return events
    for raw in path.read_text(errors="replace").splitlines():
        m = _DEBUG_LINE.match(raw.strip())
        if not m:
            continue
        msg = m.group("msg")
        try:
            ts = datetime.strptime(m.group("ts"), "%Y-%m-%dT%H:%M:%S.%f").replace(
                tzinfo=timezone.utc
            )
        except ValueError:
            continue
        model = _MODEL_CALL.match(msg)
        if model:
            events.append({
                "kind": "model", "end": ts, "ms": int(model.group("ms")),
                "ttfb_ms": int(model.group("ttfb")) if (model.group("ttfb") or "").isdigit() else None,
            })
            continue
        tool = _TOOL_CALL.match(msg)
        if tool:
            tail = tool.group("tail") or ""
            fail = _FAILURE_FIELD.match(tail)
            failure = fail.group("tag") if fail else None
            identity = tail[fail.end():].strip() if fail else tail.strip()
            events.append({
                "kind": "tool", "end": ts, "ms": int(tool.group("ms")),
                "name": tool.group("name"),
                "outcome": tool.group("outcome"),
                "failure": failure,
                "identity": identity,
            })
    return events


def _union_ms(intervals: list[tuple[datetime, datetime]]) -> int:
    """Total milliseconds covered by a set of intervals, overlaps counted ONCE.

    Union rather than sum: a model call and a tool call cannot truly overlap in this loop, but a
    truncated or interleaved sink can hand back overlapping stamps, and summing them would report
    more busy time than the window has -- a share above 100%, which reads as a measurement error
    even when it is only double counting.
    """
    if not intervals:
        return 0
    ordered = sorted(intervals)
    total, cur_start, cur_end = 0, ordered[0][0], ordered[0][1]
    for start, end in ordered[1:]:
        if start > cur_end:
            total += int((cur_end - cur_start).total_seconds() * 1000)
            cur_start, cur_end = start, end
        elif end > cur_end:
            cur_end = end
    total += int((cur_end - cur_start).total_seconds() * 1000)
    return total


def last_window(path: Path, *, minutes: int = LAST_WINDOW_MIN, last_n_tools: int = 5) -> dict | None:
    """The final `minutes` of a run: what it spent them on, and what it was doing at the end.

    The window ENDS at the last event the sink recorded, not at a wall-clock guess. For a killed
    trial that is the line just before the kill, so it is the same instant; for a trial whose
    stream stopped early it is the last thing the run actually did, which is the honest anchor --
    padding the window to a nominal kill time would report idle time for a process that was not
    running.

    Returns `None` when there is nothing to report (no log, or no timed event in it): a fabricated
    "0% model" would be the exact opposite claim from "we never saw a model call".
    """
    events = parse_debug_log(path)
    if not events:
        return None
    end = max(e["end"] for e in events)
    start = end - timedelta(minutes=minutes)
    in_window = [e for e in events if e["end"] >= start]
    if not in_window:
        return None

    def intervals(kind: str) -> list[tuple[datetime, datetime]]:
        out = []
        for e in in_window:
            if e["kind"] != kind:
                continue
            # A duration that overruns the window is clipped to it: a 12-minute build in a
            # 10-minute window occupied all ten of them, not twelve.
            s = max(e["end"] - timedelta(milliseconds=e["ms"]), start)
            out.append((s, e["end"]))
        return out

    window_ms = int((end - start).total_seconds() * 1000)
    model_ms = _union_ms(intervals("model"))
    tool_ms = _union_ms(intervals("tool"))
    busy_ms = _union_ms(intervals("model") + intervals("tool"))
    tools = [e for e in in_window if e["kind"] == "tool"]
    models = [e for e in in_window if e["kind"] == "model"]

    def pct(ms: int) -> float:
        return round(100.0 * ms / window_ms, 1) if window_ms else 0.0

    return {
        "window_ms": window_ms,
        "window_start": start.isoformat(),
        "window_end": end.isoformat(),
        "model_calls": len(models),
        "tool_calls": len(tools),
        "model_ms": model_ms,
        "tool_ms": tool_ms,
        "idle_ms": max(window_ms - busy_ms, 0),
        "model_pct": pct(model_ms),
        "tool_pct": pct(tool_ms),
        "idle_pct": pct(max(window_ms - busy_ms, 0)),
        "last_tools": [
            {
                "name": e["name"],
                "outcome": e["outcome"],
                "failure": e["failure"],
                "identity": e["identity"] or None,
            }
            for e in tools[-last_n_tools:]
        ],
    }


def print_last_window(tasks: list[str], arm_names: list[str], jobs_dir: Path, set_name: str,
                      *, minutes: int = LAST_WINDOW_MIN) -> None:
    """One line per trial: the share of its last `minutes`, its last few calls, and the outcome.

    The "output already existed" column is read from the VERIFIER's reward, never inferred from the
    log: a reward of 1.0 beside an `AgentTimeoutError` means the artifact was complete before the
    kill, and that is the only claim a log reader is entitled to make about it. Where the verifier
    never scored the trial the column says `unscored` rather than guessing.
    """
    print(f"\n== last {minutes} minutes, per trial (from the debug sink)")
    header = (f"{'task':<34} {'reward':>6} {'killed':>7} {'model%':>7} {'tool%':>6} {'idle%':>6} "
              f"{'calls':>6}  last tools")
    print(header)
    print("-" * len(header))
    for task in tasks:
        for arm in arm_names:
            job_name = f"bench-{set_name}-{arm}"
            for d in trial_dirs(jobs_dir, job_name, task):
                trial = read_trial(d)
                win = last_window(d / DEBUG_LOG_REL, minutes=minutes)
                reward = trial.get("reward")
                reward_s = "unscored" if reward is None else f"{reward:g}"
                killed = "yes" if trial.get("timed_out") else "no"
                if win is None:
                    print(f"{task:<34} {reward_s:>6} {killed:>7} {'-':>7} {'-':>6} {'-':>6} "
                          f"{'-':>6}  no debug sink, nothing measured")
                    continue
                last = "; ".join(
                    f"{t['name']}"
                    + (f"[{t['failure']}]" if t["failure"] else "")
                    + (f" {t['identity']}" if t["identity"] else "")
                    for t in win["last_tools"]
                ) or "(none)"
                print(f"{task:<34} {reward_s:>6} {killed:>7} {win['model_pct']:>6.1f}% "
                      f"{win['tool_pct']:>5.1f}% {win['idle_pct']:>5.1f}% "
                      f"{win['model_calls'] + win['tool_calls']:>6}  {last}")


def deliverable_check_rows(
    jobs_dir: Path, set_name: str, arm: str, tasks: list[str]
) -> dict[str, int]:
    """Per-arm read of #592's marker off the debug sink: did the check run, refuse, and convert?

    The gate in `smoke.py` proves the switch REACHED the accept site. This is the other question,
    and the only one that decides whether the feature is worth its cost: **did a run that was
    re-entered go on to pass?**

    Three buckets, and the split is the finding:

      * `reentered` -- the sink carries `action=reenter`. The check refused and the run continued.
      * `clean` -- the check ran and cleared the run on its first look (`action=accept`, no
        re-entry). The common case on a task that writes what it was asked for.
      * `unmeasured` -- no `deliverable-check:` line at all. Either the arm was OFF (expected) or
        the run never reached its accept site (not a refusal, not an acceptance -- no reading).

    `reentered_passed` is what the re-entry is spent to buy: of the trials whose check refused, how
    many still passed the verifier. A re-entry whose trials never convert is pure cost, and the
    table has to be able to say so rather than leave it to the reader's impression of the rate.
    """
    out = {
        "trials": 0, "checks": 0, "reentered": 0, "clean": 0, "unmeasured": 0,
        "reentered_valid": 0, "reentered_passed": 0, "clean_valid": 0, "clean_passed": 0,
    }
    job_name = f"bench-{set_name}-{arm}"
    for task in tasks:
        for d in trial_dirs(jobs_dir, job_name, task):
            trial = read_trial(d)
            out["trials"] += 1
            sink = d / DEBUG_LOG_REL
            lines = [
                line
                for line in (sink.read_text(errors="replace") if sink.is_file() else "").splitlines()
                if arms.DELIVERABLE_MARKER in line
            ]
            if not lines:
                out["unmeasured"] += 1
                continue
            out["checks"] += len(lines)
            refused = any(arms.DELIVERABLE_REENTER in line for line in lines)
            bucket = "reentered" if refused else "clean"
            out[bucket] += 1
            if trial["valid"]:
                out[f"{bucket}_valid"] += 1
                out[f"{bucket}_passed"] += 1 if trial["passed"] else 0
    return out


def _fmt_ratio(num: int, den: int) -> str:
    """`3/7`, or `-` when the denominator is zero. Never a percentage of nothing."""
    return f"{num}/{den}" if den else "-"


def print_deliverable_check(
    set_name: str, arm_names: list[str], jobs_dir: Path, tasks: list[str]
) -> None:
    """#592's own report: the marker per arm, and whether a re-entry converted the run.

    Printed only for this set. No other set's sink carries a `deliverable-check:` line, so running
    this over them would print `unmeasured` everywhere and read as a failed check rather than as a
    set that does not use it.
    """
    print(f"\n== deliverable check: set {set_name} (marker from the debug sink)")
    header = (f"{'arm':<14} {'trials':>7} {'checks':>7} {'reentered':>10} {'cleared':>8} "
              f"{'unmeasured':>11} {'re-entered pass':>16} {'cleared pass':>13}")
    print(header)
    print("-" * len(header))
    for arm in arm_names:
        r = deliverable_check_rows(jobs_dir, set_name, arm, tasks)
        print(
            f"{arm:<14} {r['trials']:>7} {r['checks']:>7} {r['reentered']:>10} "
            f"{r['clean']:>8} {r['unmeasured']:>11} "
            f"{_fmt_ratio(r['reentered_passed'], r['reentered_valid']):>16} "
            f"{_fmt_ratio(r['clean_passed'], r['clean_valid']):>13}"
        )
    print("\n  re-entered pass: of the trials whose check REFUSED, how many still passed the"
          "\n  verifier -- the conversion the re-entry is spent to buy. 'cleared pass' is the same"
          "\n  for runs the check cleared on its first look. A re-entry that never converts is"
          "\n  cost without benefit. `unmeasured` is no marker at all: on the OFF arm that is the"
          "\n  switch being absent, and on the ON arm a run that never reached its accept site."
          "\n  Neither is a zero.")


def fmt_span(ms: float | None) -> str:
    """A duration in seconds, or the word "unreported" -- never "0.0s" for an absent frame."""
    return UNREPORTED if ms is None else f"{ms / 1000.0:.1f}s"


def fmt_tokens(n: float | None) -> str:
    """A token count, or the word "unreported" -- never "0", which would read as a perfect run."""
    return UNREPORTED if n is None else f"{n:,.0f}"


def fmt_rate(value: float | None) -> str:
    """A rate, or "n/a" where no task was scored -- an unmeasured rate is not a zero rate."""
    return "n/a" if value is None else f"{value:.3f}"


def print_arm(name: str, rows: dict[str, dict], tasks: list[str], *, strict: bool) -> None:
    """One arm's per-task table, plus its totals and its three headline numbers."""
    key = "pass_all" if strict else "pass_any"
    label = "pass_all" if strict else "pass_any"
    print(f"\n== {name}  (per task; reduction={label})")
    print(f"{'task':<34} {'trials':>6} {'valid':>5} {'pass':>4} {'invalid':>7} {label:>8} "
          f"{'time':>10} {'in_tok':>10}")
    print("-" * 94)
    for task in tasks:
        r = rows[task]
        print(
            f"{task:<34} {r['trials']:>6} {r['valid']:>5} {r['passes']:>4} "
            f"{r['invalid']:>7} {r[key]:>8.0f} {fmt_span(r['elapsed_ms']):>10} "
            f"{fmt_tokens(r['input_tokens']):>10}"
        )
    n_tasks = sum(1 for t in tasks if rows[t]["valid"])
    total = sum(rows[t][key] for t in tasks)
    print("-" * 94)
    print(f"{'TOTAL':<34} {'':>6} {n_tasks:>5} {'':>4} {'':>7} {total:>8.0f}")
    if n_tasks:
        print(f"{'mean ' + label:<34} {'':>6} {'':>5} {'':>4} {'':>7} {total / n_tasks:>8.3f}")

    # The per-arm summary: the three numbers an operator compares across arms. Printed for every
    # arm of every set, so nothing has to be switched on for #680 specifically.
    s = arm_summary(rows, tasks)
    print(f"\n  SUMMARY {name}: pass rate {fmt_rate(s['rate'])}"
          f" (pass_any {fmt_rate(s['pass_any'])}, pass_all {fmt_rate(s['pass_all'])}"
          f" over {s['valid_tasks']} scored tasks)"
          f"\n           elapsed per run: {fmt_span(s['elapsed_ms'])}"
          f" (mean over {s['elapsed_tasks']} of {s['valid_tasks']} tasks)"
          f"\n           input tokens per run: {fmt_tokens(s['input_tokens'])}"
          f" (mean over {s['token_tasks']} of {s['valid_tasks']} tasks)")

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


def print_side_by_side(
    set_name: str, arm_names: list[str], by_arm: dict[str, dict[str, dict]], tasks: list[str]
) -> None:
    """Every arm of the set on one screen, on the three numbers the queue is read for.

    This block is the deliverable: pass rate, elapsed time and input tokens, one row per arm, with
    the same task set and the same per-task reduction behind each column. The two `n` columns say
    how many tasks each mean covers, so a mean over a fraction of the queue cannot pass for the
    arm's number.
    """
    print(f"\n== side by side: set {set_name}, {len(tasks)} tasks")
    print(f"{'arm':<14} {'pass rate':>10} {'pass_any':>9} {'pass_all':>9} "
          f"{'elapsed':>11} {'in_tokens':>11} {'time_n':>7} {'tok_n':>6}")
    print("-" * 88)
    for arm in arm_names:
        s = arm_summary(by_arm[arm], tasks)
        print(f"{arm:<14} {fmt_rate(s['rate']):>10} {fmt_rate(s['pass_any']):>9} "
              f"{fmt_rate(s['pass_all']):>9} {fmt_span(s['elapsed_ms']):>11} "
              f"{fmt_tokens(s['input_tokens']):>11} {s['elapsed_tasks']:>7} {s['token_tasks']:>6}")
    print("\n  elapsed and in_tokens are PER RUN (repeat-mean per task, then mean over tasks)."
          "\n  time_n / tok_n are how many tasks each mean covers; 'unreported' means no frame"
          "\n  reported it, which is not a zero and must not be read as one.")


# ------------------------------------------------------------------------------------------------
# AB mode: two job dirs, both metrics, the pinned validity rule
# ------------------------------------------------------------------------------------------------

#: The verifier's machine-readable test report, inside a trial dir. Usually absent -- the adapter
#: copies it back when the verifier leaves one -- and an absent file is unreported, not a zero.
VERIFIER_CTRF_REL = Path("verifier") / "ctrf.json"

#: The AB report's column formatters. They repeat the queue's "unreported, never 0" rule for the
#: two metric columns, where a fabricated zero would read as the worst possible result.
def fmt_fraction(value: float | None) -> str:
    """A 0-1 fraction, or "unreported" -- an absent ctrf is not a run that failed every test."""
    return UNREPORTED if value is None else f"{value:.3f}"


def _tests_fraction(path: Path) -> float | None:
    """The share of one trial's tests that passed, or `None` when nothing usable was written.

    `results.tests[].status` is the only field that says "passed", so only an explicit `passed`
    counts in the numerator; `skipped` and any unknown status are not passes, which is the
    conservative reading of a report that listed them. Every dict entry counts in the denominator
    whether or not it carries a status, because the verifier naming it means it ran.

    Three absences collapse to `None` and none may become `0`: no file (the common case), a file
    that will not parse, and a report with zero tests. `0` on the last would claim that tests ran
    and all failed when the verifier in fact recorded nothing to run -- the exact collapse the
    fraction exists to see past.
    """
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text(errors="replace"))
    except (OSError, ValueError):
        return None
    results = data.get("results") if isinstance(data, dict) else None
    tests = results.get("tests") if isinstance(results, dict) else None
    if not isinstance(tests, list):
        return None
    entries = [t for t in tests if isinstance(t, dict)]
    if not entries:
        return None
    return sum(1 for t in entries if t.get("status") == "passed") / len(entries)


#: One line of a load-windows file: a minute-resolution UTC stamp and START or STOP.
_WINDOW_LINE = re.compile(r"^(?P<ts>\d{4}-\d{2}-\d{2}T\d{2}:\d{2}Z)\s+(?P<mark>START|STOP)$")


def load_windows(path: Path) -> list[tuple[datetime, datetime]]:
    """The intervals a shared host was busy, from `--load-windows`, for the overlap test.

    Read the way an operator writes such a file by hand: `#` comments and blanks ignored, `START`
    opening an interval and the next `STOP` closing it. A `STOP` with nothing open is skipped,
    because one stray line must not throw away the windows around it; a final `START` never stopped
    is closed against itself, because a trial still only has to be near it to be worth a flag.
    """
    out: list[tuple[datetime, datetime]] = []
    if not path.is_file():
        return out
    open_start: datetime | None = None
    for raw in path.read_text(errors="replace").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        match = _WINDOW_LINE.match(line)
        if not match:
            continue
        try:
            ts = datetime.strptime(match.group("ts"), "%Y-%m-%dT%H:%MZ").replace(tzinfo=timezone.utc)
        except ValueError:
            continue
        if match.group("mark") == "START":
            open_start = ts
        elif open_start is not None:
            out.append((open_start, ts))
            open_start = None
    if open_start is not None:
        out.append((open_start, open_start))
    return out


def agent_window(path: Path) -> tuple[datetime, datetime] | None:
    """The trial's agent activity, earliest to latest, off the debug sink.

    `parse_debug_log` already stamps each event at completion and carries its own duration, so the
    window is `[earliest start, latest end]` with the start pulled back by its own duration -- built
    from measurements rather than from a guess at process life. `None` when the sink holds no timed
    event: a trial with nothing parseable cannot be placed against a window, and is counted as
    unflaggable rather than assumed clean.
    """
    events = parse_debug_log(path)
    if not events:
        return None
    first = min(e["end"] - timedelta(milliseconds=e["ms"]) for e in events)
    return (first, max(e["end"] for e in events))


def overlaps(window: tuple[datetime, datetime], intervals: list[tuple[datetime, datetime]]) -> bool:
    """Does the window touch any interval? Endpoints touch, and touching is an overlap."""
    start, end = window
    return any(start <= w_end and end >= w_start for w_start, w_end in intervals)


def invalid_list(path: Path) -> set[str]:
    """The trial DIRECTORY names an operator wrote off, one per line.

    Matched against `<task>__<attempt>` rather than against the task, so one bad repeat of a task
    can be dropped while its good repeats keep scoring. A missing file is an empty list: the flag is
    optional and its absence means nobody wrote anything off, not that the arm is unusable.
    """
    names: set[str] = set()
    if not path.is_file():
        return names
    for line in path.read_text(errors="replace").splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            names.add(line)
    return names


def arm_tasks(arm_dir: Path) -> list[str]:
    """Every task name a job dir holds, off its `<task>__<attempt>` directory names.

    Split on the LAST `__`: the separator is fixed but a task name is not, so `a__b` must keep its
    tail. Files are skipped -- a stray file in a job dir is not a trial.
    """
    names: set[str] = set()
    for entry in arm_dir.iterdir():
        if entry.is_dir() and "__" in entry.name:
            names.add(entry.name.rsplit("__", 1)[0])
    return sorted(names)


def ab_read_trial(path: Path, listed: set[str], windows: list[tuple[datetime, datetime]]) -> dict:
    """One trial read for the AB report: `read_trial`'s fields plus the pinned AB validity rule.

    `read_trial` is reused for the reward and the frame, so the two modes cannot drift on what a
    pass is. What is added is what only an A/B needs: the test fraction, the judge's answer, and the
    reasons the trial is thrown out -- kept as a LIST so the printed breakdown can say WHY a trial
    left the denominator, and so a trial with two faults reports both instead of the first one.

    The judge rule is #815's, and it is `judge_health`'s reading, not a second one. A VERDICT is
    counted only from `[hunch] judge counters: calls=N verdicts=M`, and only `M` counts -- it tallies
    calibrated, non-null answers, so a call that erred is not a verdict. A passing
    `startup smoke: judge AVAILABLE` implies one verdict (the probe's own answer is counted). Hence
    `unavailable` means a `STARTUP SMOKE FAILED` line, or a counters tally whose verdicts sum to
    zero -- the two signatures of a configured judge that never answered. `off` (no `[hunch]` line at all)
    is a configuration and stays valid. With no sink there is nothing to read, so the trial is valid
    and counted in `no_log` -- a missing log is reported, never silently passed.

    Validity here is deliberately SEPARATE from `read_trial`'s `valid`: the queue's rule must not
    change underneath the sets that already use it.
    """
    trial = read_trial(path)
    reasons: list[str] = []
    if path.name in listed:
        reasons.append("listed_invalid")
    rj = path / "result.json"
    if not rj.is_file():
        reasons.append("no_result")
    else:
        try:
            data = json.loads(rj.read_text(errors="replace"))
        except (OSError, ValueError):
            data = None
            reasons.append("unreadable_result")
        if data is not None and data.get("reward_valid") is not True:
            reasons.append("reward_valid_false")
    # A valid trial whose reward is absent would otherwise read as a 0.0 pass: the metric needs a
    # number the verifier never wrote, so it is an exclusion and not a failure.
    if trial["valid"] and trial["reward"] is None:
        reasons.append("no_reward")

    judge: str | None = None
    no_log = False
    sink = path / DEBUG_LOG_REL
    if not sink.is_file():
        no_log = True
    else:
        judge = judge_health.classify(sink.read_text(errors="replace")).answer
        if judge == "unavailable":
            reasons.append("judge_unavailable")

    trial.update({
        "tests_fraction": _tests_fraction(path / VERIFIER_CTRF_REL),
        "judge": judge,
        "no_log": no_log,
        "reasons": reasons,
        "ab_valid": not reasons,
        "window": agent_window(sink),
        "flagged": False,
        "unflaggable": False,
    })
    if windows:
        if trial["window"] is None:
            trial["unflaggable"] = True
        elif overlaps(trial["window"], windows):
            trial["flagged"] = True
    return trial


def ab_arm_rows(
    arm_dir: Path, tasks: list[str], listed: set[str], windows: list[tuple[datetime, datetime]]
) -> dict[str, dict]:
    """Per-task AB rows for one arm: both metrics, invalid trials kept apart.

    Both metrics are MEANS over the valid repeats that reported, `None` when none did -- the rule
    `_task_mean` already applies to time and tokens, for the same reason: a repeat measures the
    task, it is not a part of a total, and an absent measurement is not a zero. Pass is 1.0/0.0 per
    trial, so its mean IS the fraction of repeats that passed.
    """
    rows: dict[str, dict] = {}
    for task in tasks:
        trials = [ab_read_trial(d, listed, windows) for d in trial_dirs(arm_dir.parent,
                                                                      arm_dir.name, task)]
        valid = [t for t in trials if t["ab_valid"]]
        passes = [1.0 if t["passed"] else 0.0 for t in valid]
        tests = [t["tests_fraction"] for t in valid if t["tests_fraction"] is not None]
        reasons: dict[str, int] = {}
        for t in trials:
            for reason in t["reasons"]:
                reasons[reason] = reasons.get(reason, 0) + 1
        rows[task] = {
            "trials": len(trials),
            "valid": len(valid),
            "invalid": len(trials) - len(valid),
            "reasons": reasons,
            "pass": statistics.fmean(passes) if passes else None,
            "tests": statistics.fmean(tests) if tests else None,
            "ctrf_trials": len(tests),
            # The judge state behind the table's `judge` column: the first trial that has a sink
            # and says anything about the judge, else `None` (which prints as "no sink"). One
            # reading per task rather than a count, because the column answers "was this task's
            # judge ALIVE" -- the counts that matter (off, no_log) are carried beside it.
            "judge": next((t["judge"] for t in trials if t["judge"]), None),
            "no_log": sum(1 for t in trials if t["no_log"]),
            "judge_off": sum(1 for t in trials if t["judge"] == "off"),
            "flagged": sum(1 for t in trials if t["flagged"]),
            "unflaggable": sum(1 for t in trials if t["unflaggable"]),
        }
    return rows


def ab_arm_summary(rows: dict[str, dict], tasks: list[str]) -> dict:
    """One arm's numbers and, beside them, everything that qualifies them.

    The qualification is not decoration. `ctrf_tasks` says how many tasks the test-fraction mean
    really covers, `reasons` says what the excluded trials were excluded FOR, and the flag counts
    are printed while the flagged trials remain IN the means -- an arm flagged on half its queue
    must not be read as a clean one, and an arm with a third of its trials invalid must not have a
    mean over the rest passed off as its own.
    """
    reasons: dict[str, int] = {}
    for task in tasks:
        for key, value in rows[task]["reasons"].items():
            reasons[key] = reasons.get(key, 0) + value
    passes = [rows[t]["pass"] for t in tasks if rows[t]["pass"] is not None]
    tests = [rows[t]["tests"] for t in tasks if rows[t]["tests"] is not None]
    return {
        "tasks": len(tasks),
        "valid_tasks": sum(1 for t in tasks if rows[t]["valid"]),
        "pass": statistics.fmean(passes) if passes else None,
        "tests": statistics.fmean(tests) if tests else None,
        "ctrf_tasks": len(tests),
        "invalid": sum(rows[t]["invalid"] for t in tasks),
        "reasons": reasons,
        "no_log": sum(rows[t]["no_log"] for t in tasks),
        "judge_off": sum(rows[t]["judge_off"] for t in tasks),
        "flagged": sum(rows[t]["flagged"] for t in tasks),
        "unflaggable": sum(rows[t]["unflaggable"] for t in tasks),
    }


def _fmt_reasons(reasons: dict[str, int]) -> str:
    """`a=1, b=2` -- or `none`, so an empty breakdown reads as empty and not as a blank."""
    return ", ".join(f"{k}={v}" for k, v in sorted(reasons.items())) or "none"


def print_ab_arm(label: str, rows: dict[str, dict], tasks: list[str]) -> None:
    """One arm's per-task table, then the summary and its qualifiers."""
    print(f"\n== {label} (per task)")
    header = (f"{'task':<34} {'trials':>6} {'valid':>5} {'invalid':>7} {'pass':>7} "
              f"{'ctrf':>7} {'judge':>12} {'flag':>4}")
    print(header)
    print("-" * len(header))
    for task in tasks:
        r = rows[task]
        judge = r["judge"]  # alive / off / None -- None is "no sink", set below
        judge = "no sink" if judge is None else judge
        print(f"{task:<34} {r['trials']:>6} {r['valid']:>5} {r['invalid']:>7} "
              f"{fmt_fraction(r['pass']):>7} {fmt_fraction(r['tests']):>7} {judge:>12} "
              f"{r['flagged']:>4}")
    s = ab_arm_summary(rows, tasks)
    print("-" * len(header))
    print(f"  SUMMARY {label}: pass rate {fmt_rate(s['pass'])} over {s['valid_tasks']} scored of "
          f"{s['tasks']} tasks")
    print(f"           test fraction {fmt_fraction(s['tests'])} "
          f"(mean over {s['ctrf_tasks']} of {s['valid_tasks']} scored tasks)")
    print(f"           invalid trials {s['invalid']} ({_fmt_reasons(s['reasons'])})")
    print(f"           judge deliberately OFF (a configuration, NOT invalid): {s['judge_off']}")
    print(f"           judge unjudgeable, no debug sink (NOT invalid): {s['no_log']}")
    print(f"           load-window flagged (STILL IN the numbers): {s['flagged']}; "
          f"unflaggable: {s['unflaggable']}")


def print_ab_pair(
    metric: str, title: str, r_rows: dict[str, dict], j_rows: dict[str, dict],
    tasks: list[str], only_r: list[str], only_j: list[str], seed: int, n: int,
) -> None:
    """The paired J - R delta for one metric, with a seeded interval and the exclusions counted.

    The exclusions are printed as two counts because they are two different findings: a task dropped
    because a side was INVALID is a trial-quality fact, and one dropped because a side never
    REPORTED is a measurement gap. Folding them into one number would hide which the run has more
    of. Tasks only one arm holds are counted apart again, since for those there is no pair at all.
    """
    diffs: list[float] = []
    dropped_invalid = 0
    dropped_unreported = 0
    for task in tasks:
        r_value, j_value = r_rows[task][metric], j_rows[task][metric]
        if r_value is None or j_value is None:
            if r_rows[task]["invalid"] or j_rows[task]["invalid"]:
                dropped_invalid += 1
            else:
                dropped_unreported += 1
            continue
        diffs.append(j_value - r_value)
    print(f"\n== paired J - R, {title}")
    print(f"   over {len(diffs)} tasks paired; dropped {dropped_invalid} invalid on a side, "
          f"{dropped_unreported} unreported on a side; "
          f"{len(only_r)} tasks only in R, {len(only_j)} only in J")
    if not diffs:
        print("   no task measured in BOTH arms -- nothing to compare")
        return
    mean = statistics.fmean(diffs)
    lo, hi = bootstrap_ci(diffs, n, seed)
    wins = sum(1 for d in diffs if d > 0)
    losses = sum(1 for d in diffs if d < 0)
    print(f"   mean diff {mean:+.3f}  95% CI [{lo:+.3f}, {hi:+.3f}]  (seed={seed}, {n} resamples)")
    print(f"   J better on {wins}, worse on {losses}, same on {len(diffs) - wins - losses}")


def print_ab_flags(
    r_rows: dict[str, dict], j_rows: dict[str, dict], tasks: list[str],
    arm_r: Path, arm_j: Path, windows: list[tuple[datetime, datetime]],
) -> None:
    """Every flagged trial by name, so a reader can spot-check the overlap rather than trust a count.

    Re-walks the trial dirs instead of carrying them through the rows: the rows keep counts, and a
    flag section that printed only counts would leave no way to inspect the windows it claims.
    """
    print("\n== load-window flags, per trial (a flag does NOT invalidate)")
    found = 0
    for arm_dir, rows in ((arm_r, r_rows), (arm_j, j_rows)):
        for task in tasks:
            if not rows[task]["flagged"]:
                continue
            for d in trial_dirs(arm_dir.parent, arm_dir.name, task):
                window = agent_window(d / DEBUG_LOG_REL)
                if window is None or not overlaps(window, windows):
                    continue
                found += 1
                hit = [w for w in windows if overlaps(window, [w])]
                print(f"   {arm_dir.name}/{d.name}: agent window "
                      f"{window[0].isoformat()} .. {window[1].isoformat()}"
                      f"  hits {', '.join(f'{a.isoformat()}..{b.isoformat()}' for a, b in hit)}")
    if not found:
        print("   none")


def ab_main(ap: argparse.ArgumentParser, args: argparse.Namespace) -> int:
    """AB mode's whole run: read both arms, print the report, return an exit code."""
    if not args.arm_r or not args.arm_j:
        ap.error("AB mode needs BOTH --arm-r and --arm-j")
    arm_r = Path(args.arm_r).expanduser()
    arm_j = Path(args.arm_j).expanduser()
    for flag, arm in (("--arm-r", arm_r), ("--arm-j", arm_j)):
        if not arm.is_dir():
            raise SystemExit(f"{flag}: no directory at {arm}")
    inv_r = Path(args.invalid_r).expanduser() if args.invalid_r else arm_r / "INVALID-R.txt"
    inv_j = Path(args.invalid_j).expanduser() if args.invalid_j else arm_j / "INVALID-J.txt"
    windows = load_windows(Path(args.load_windows).expanduser()) if args.load_windows else []

    tasks_r, tasks_j = arm_tasks(arm_r), arm_tasks(arm_j)
    tasks = sorted(set(tasks_r) | set(tasks_j))
    only_r = sorted(set(tasks_r) - set(tasks_j))
    only_j = sorted(set(tasks_j) - set(tasks_r))
    if not tasks:
        raise SystemExit(f"no trial dirs under {arm_r} or {arm_j}")

    print(f"AB: R={arm_r}")
    print(f"    J={arm_j}")
    print(f"tasks: {len(tasks)} (union of both arms; {len(only_r)} only in R, "
          f"{len(only_j)} only in J)")
    print(f"bootstrap: seed={args.seed}, {args.bootstrap} resamples")
    print(f"invalid lists: R={inv_r} J={inv_j}")
    print(f"load windows: {args.load_windows or '-'} ({len(windows)} intervals)")

    r_rows = ab_arm_rows(arm_r, tasks, invalid_list(inv_r), windows)
    j_rows = ab_arm_rows(arm_j, tasks, invalid_list(inv_j), windows)

    print_ab_arm("R reference", r_rows, tasks)
    print_ab_arm("J treatment", j_rows, tasks)
    print_ab_pair("pass", "PRIMARY: task pass, 1/0 per trial over valid repeats", r_rows, j_rows,
                  tasks, only_r, only_j, args.seed, args.bootstrap)
    print_ab_pair("tests", "SECONDARY: fraction of the trial's tests passed", r_rows, j_rows,
                  tasks, only_r, only_j, args.seed, args.bootstrap)
    print_ab_flags(r_rows, j_rows, tasks, arm_r, arm_j, windows)

    if args.json:
        out = {
            label: {"tasks": rows, "summary": ab_arm_summary(rows, tasks)}
            for label, rows in (("R", r_rows), ("J", j_rows))
        }
        Path(args.json).expanduser().write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
        print(f"\nwrote {args.json}")

    print("\nThis is the pair's arithmetic, not a verdict. Whether the treatment helps is read "
          "against the pre-registration, not here.")
    return 0


#: The selftest's marker for "the frame carries no `usage` key at all". Distinct from `None`,
#: which writes the #657 `null` sentinel -- the two absences are different bytes on the wire and
#: the reader must treat both as unreported, so the selftest has to be able to produce both.
_NO_USAGE = object()

#: The selftest's marker for "no `verifier/ctrf.json` was written". `None` cannot carry it, because
#: an empty status list is itself a meaningful ctrf -- a verifier report of zero tests.
_NO_CTRF = object()


def _write_trial(root: Path, job: str, task: str, attempt: int, *, valid: bool, passed: bool,
                 steers: int = 0, armed: bool = False, duration_ms: int | None = None,
                 input_tokens=_NO_USAGE, with_reward: bool = True, ctrf=_NO_CTRF,
                 debug: str | None = None) -> Path:
    """Lay down one trial in harbor's shape, for the selftest only.

    `armed` decides whether the frame carries `reasoning_directives` -- which is exactly the
    distinction the reader has to preserve: present (zeros or not) means the agent was ON, absent
    means it was OFF. No debug sink is written: nothing reads one any more.

    `duration_ms` and `input_tokens` are omitted from the frame by default, so a trial written the
    way the older call sites write it is an UNREPORTED trial -- the shape a stream that stopped
    before its result frame leaves behind. `input_tokens=None` writes the #657 `null` sentinel
    under a present `usage` object; an int writes a real measurement.

    `with_reward` false writes a result with `reward_valid` true and NO `verifier_result`, the shape
    a verifier that scored nothing leaves. `ctrf` is a status list written to `verifier/ctrf.json`
    (`[]` is a report of zero tests, which is different from `_NO_CTRF`'s absent file), and `debug`
    is written verbatim to `agent/jack-debug.log`. The trial dir is returned so a caller can edit
    the result again.
    """
    d = root / job / f"{task}__{attempt}"
    (d / "agent").mkdir(parents=True, exist_ok=True)
    result = {"reward_valid": valid}
    if with_reward:
        result["verifier_result"] = {"rewards": {"reward": 1.0 if passed else 0.0}}
    (d / "result.json").write_text(json.dumps(result), encoding="utf-8")
    frame = {"type": "result", "companion_steer": {"steers": steers, "interrupts": 0}}
    if duration_ms is not None:
        frame["duration_ms"] = duration_ms
    if input_tokens is not _NO_USAGE:
        # `json.dumps` writes Python `None` as `null`, which is exactly the sentinel to reproduce.
        frame["usage"] = {"input_tokens": input_tokens}
    if armed:
        frame["reasoning_directives"] = {
            "asked": 4, "applied": 2, "not_relevant": 1, "malformed": 1, "mapped": 1,
        }
    (d / "agent" / "jack.txt").write_text(json.dumps(frame) + "\n", encoding="utf-8")
    if ctrf is not _NO_CTRF:
        (d / "verifier").mkdir(parents=True, exist_ok=True)
        (d / "verifier" / "ctrf.json").write_text(
            json.dumps({"results": {"tests": [{"status": s} for s in ctrf]}}), encoding="utf-8")
    if debug is not None:
        (d / "agent" / "jack-debug.log").write_text(debug, encoding="utf-8")
    return d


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
        # A trial with no result frame at all reported no time and no tokens. This is the shape the
        # older call sites write, so it must stay unreported rather than become 0.
        eq("no frame: elapsed is unreported", rows["alpha"]["elapsed_ms"], None)
        eq("no frame: input tokens are unreported", rows["alpha"]["input_tokens"], None)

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

        # ---- time and input tokens: the three numbers --------------------------------
        # A frame that carries both must read both, off the terminal frame.
        _write_trial(root, "bench-probe-cap", "measured", 1, valid=True, passed=True,
                     duration_ms=12_345, input_tokens=9_876)
        both = arm_rows(root, "probe", "probe", "cap", ["measured"])
        eq("a frame with duration_ms reads it", both["measured"]["elapsed_ms"], 12_345.0)
        eq("a frame with usage.input_tokens reads it", both["measured"]["input_tokens"], 9_876.0)
        eq("... and prints as a number, not the sentinel",
           fmt_tokens(both["measured"]["input_tokens"]), "9,876")
        eq("... and the time prints as seconds", fmt_span(both["measured"]["elapsed_ms"]), "12.3s")

        # `"usage": {"input_tokens": null}` is #657's UNREPORTED sentinel. It must NOT be 0.
        _write_trial(root, "bench-probe-cap", "null_usage", 1, valid=True, passed=True,
                     duration_ms=1_000, input_tokens=None)
        # A frame with no `usage` key at all is the same absence.
        _write_trial(root, "bench-probe-cap", "no_usage", 1, valid=True, passed=True,
                     duration_ms=1_000)
        sentinel = arm_rows(root, "probe", "probe", "cap", ["null_usage", "no_usage"])
        eq("`input_tokens: null` is unreported, not 0",
           sentinel["null_usage"]["input_tokens"], None)
        eq("`null` prints as the word, never as 0",
           fmt_tokens(sentinel["null_usage"]["input_tokens"]), UNREPORTED)
        eq("a frame with no `usage` key is unreported too",
           sentinel["no_usage"]["input_tokens"], None)
        eq("... and prints as the word", fmt_tokens(sentinel["no_usage"]["input_tokens"]),
           UNREPORTED)
        eq("the elapsed reading survives an unreported usage",
           sentinel["no_usage"]["elapsed_ms"], 1_000.0)

        # Repeats reduce PER TASK: two repeats with different durations become their mean, which is
        # neither one trial picked nor their sum.
        _write_trial(root, "bench-probe-cap", "spread", 1, valid=True, passed=True,
                     duration_ms=1_000, input_tokens=100)
        _write_trial(root, "bench-probe-cap", "spread", 2, valid=True, passed=True,
                     duration_ms=3_000, input_tokens=300)
        spread = arm_rows(root, "probe", "probe", "cap", ["spread"])
        eq("two repeats reduce to their MEAN duration per task",
           spread["spread"]["elapsed_ms"], 2_000.0)
        eq("two repeats reduce to their MEAN input tokens per task",
           spread["spread"]["input_tokens"], 200.0)

        # One repeat reported, the other did not: the mean is over the repeats that measured, so
        # the unreported one neither zeroes the task nor counts as a measurement.
        _write_trial(root, "bench-probe-cap", "partial", 1, valid=True, passed=True,
                     duration_ms=1_000, input_tokens=100)
        _write_trial(root, "bench-probe-cap", "partial", 2, valid=True, passed=True,
                     duration_ms=3_000)
        partial = arm_rows(root, "probe", "probe", "cap", ["partial"])
        eq("a partial task means its time over both repeats",
           partial["partial"]["elapsed_ms"], 2_000.0)
        eq("a partial task means its tokens over the one repeat that measured",
           partial["partial"]["input_tokens"], 100.0)

        # The arm summary is the three numbers, and it says how many tasks each one covers.
        merged = {**spread, **partial, **sentinel, "measured": both["measured"]}
        order = ["spread", "partial", "null_usage", "no_usage", "measured"]
        summary = arm_summary(merged, order)
        eq("summary: pass rate is the mean of the per-task rates", summary["rate"], 1.0)
        eq("summary: elapsed covers every task, the unreported-usage ones included",
           summary["elapsed_tasks"], 5)
        eq("summary: tokens cover only the tasks that measured", summary["token_tasks"], 3)
        eq("summary: the token mean is over the measured tasks only (200, 100, 9876)",
           summary["input_tokens"], 3_392.0)
        eq("summary: the time mean is over all five task values (2000, 2000, 1000, 1000, 12345)",
           summary["elapsed_ms"], 3_669.0)

        # An arm that measured no usage at all summarises as unreported -- not as 0.
        none_measured = arm_summary(sentinel, ["null_usage", "no_usage"])
        eq("an arm that measured no usage reports None for tokens",
           none_measured["input_tokens"], None)
        eq("... and prints it as the word", fmt_tokens(none_measured["input_tokens"]), UNREPORTED)
        eq("... while its time, which did report, still prints",
           fmt_span(none_measured["elapsed_ms"]), "1.0s")
        eq("an empty rate prints n/a, not 0", fmt_rate(None), "n/a")

        # The reader is written against whatever sets `arms.ARMS` holds, so this works whether or
        # not a "680" entry has landed: one probe trial per arm of every set, and every one of them
        # must read back its three numbers.
        for set_name, set_arms in arms.ARMS.items():
            for arm_name in set_arms:
                _write_trial(root, f"bench-{set_name}-{arm_name}", "probe", 1, valid=True,
                             passed=True, duration_ms=2_000, input_tokens=42)
                arm_row = arm_rows(root, set_name, set_name, arm_name, ["probe"])
                summary_arm = arm_summary(arm_row, ["probe"])
                eq(f"set {set_name}/{arm_name}: elapsed reads", summary_arm["elapsed_ms"], 2_000.0)
                eq(f"set {set_name}/{arm_name}: input tokens read", summary_arm["input_tokens"],
                   42.0)
                eq(f"set {set_name}/{arm_name}: pass rate reads", summary_arm["rate"], 1.0)

    # ---- the diagnostic cell's last-window report --------------------------------
    # A sink written the way the adapter writes it, so the parser is exercised against the real
    # line shape rather than a hand-simplified one: strftime stamp, [DEBUG], the #504 sequence
    # number, then the message.
    def _debug(dirpath: Path, rows: list[tuple[str, str]]) -> None:
        (dirpath / "agent").mkdir(parents=True, exist_ok=True)
        body = "".join(f"{ts} [DEBUG] [#{i}] {msg}\n" for i, (ts, msg) in enumerate(rows, 1))
        (dirpath / "agent" / "jack-debug.log").write_text(body, encoding="utf-8")

    # 10 minutes of a stuck run: 6 min inside two long tool calls, 2 min in one model call, and
    # 2 min with nothing recorded. Stamped at COMPLETION, as the sink does.
    stuck = root / "bench-diag680-main" / "stuck__1"
    stuck.mkdir(parents=True, exist_ok=True)
    _debug(stuck, [
        # NOTE the field order, which is the emitter's, not a convenient one: the line is
        # `agent=…{failure}{input_fields}` (agent.rs), so `failure=` comes BEFORE `path=`/`command=`.
        # A fixture that put it last would pass against a parser that reads real lines wrong.
        ("2026-12-01T10:02:00.000Z", "tool-call name=Bash call_id=c1 outcome=ok duration_ms=360000 agent=main command=sleep 6"),
        ("2026-12-01T10:04:00.000Z", "tool-call name=Read call_id=c2 outcome=error duration_ms=0 agent=main failure=not-found path=/w/a.rs"),
        ("2026-12-01T10:08:00.000Z", "model-call ttfb_ms=800 total_ms=120000 input_tokens=10 output_tokens=5 cached_tokens=- cache_creation_tokens=- attempt=1 model=m agent=main"),
        ("2026-12-01T10:10:00.000Z", "tool-call name=Bash call_id=c3 outcome=ok duration_ms=180000 agent=main command=make"),
    ])
    win = last_window(stuck / "agent" / "jack-debug.log")
    eq("window ends at the last event", win["window_end"], "2026-12-01T10:10:00+00:00")
    eq("window is clipped to 10 minutes", win["window_ms"], 600_000)
    # The 6-minute call ENDS at the window's start, so only its last 2 minutes are inside it: a
    # duration overrunning the window is CLIPPED to it, never counted whole (which would report
    # more busy time than the window holds).
    eq("a call overrunning the window is clipped to it", win["tool_ms"], 300_000)
    eq("model time is the call's own total_ms", win["model_ms"], 120_000)
    # tool 300s + model 120s - the 60s the two overlap = 360s busy, so 240s of the window is idle.
    eq("idle is the remainder after the UNION of both", win["idle_ms"], 240_000)
    eq("shares are against the window", (win["tool_pct"], win["model_pct"]), (50.0, 20.0))
    eq("the last 5 identities are kept verbatim", [t["identity"] for t in win["last_tools"]],
       ["command=sleep 6", "path=/w/a.rs", "command=make"])
    eq("a failure tag is split off the identity", win["last_tools"][1]["failure"], "not-found")
    eq("... and the call's own name survives", win["last_tools"][1]["name"], "Read")

    # No sink at all is "nothing measured", never 0%.
    bare = root / "bench-diag680-main" / "bare__1"
    bare.mkdir(parents=True, exist_ok=True)
    eq("a trial with no debug sink reports None", last_window(bare / "agent" / "jack-debug.log"),
       None)

    # A reward of 1.0 beside the kill is the solved-then-killed shape: both fields must read.
    _write_trial(root, "bench-diag680-main", "killed", 1, valid=True, passed=True)
    killed_dir = root / "bench-diag680-main" / "killed__1"
    rj = json.loads((killed_dir / "result.json").read_text())
    rj["exception_info"] = {"exception_type": "AgentTimeoutError"}
    (killed_dir / "result.json").write_text(json.dumps(rj), encoding="utf-8")
    # Read through `read_trial`, which is what both `arm_rows` and the report use for one trial.
    # `arm_rows` keeps only COUNTS, so a test that indexed `["trials"]` was indexing an int --
    # the selftest caught exactly that in the report, and this is the corrected reading.
    ktrial = read_trial(killed_dir)
    eq("a killed trial is marked timed out", ktrial["timed_out"], True)
    eq("... and its passing reward is kept, not discarded", ktrial["reward"], 1.0)

    # --- #592: the deliverable-check reduction, in both directions -------------------------------
    # Three trials of one task, one per bucket, written with a real sink beside the frame so the
    # reader is exercised on the bytes the product actually writes:
    #   `refused` -- check ran and re-entered, and the run went on to PASS (the conversion).
    #   `cleared` -- check ran and accepted immediately, and the run passed.
    #   `silent`  -- no `deliverable-check:` line at all: unmeasured, never a zero.
    _write_trial(root, "bench-592-on", "reentry", 1, valid=True, passed=True)
    _write_trial(root, "bench-592-on", "noddy", 1, valid=True, passed=True)
    _write_trial(root, "bench-592-on", "quiet", 1, valid=True, passed=True)
    (root / "bench-592-on" / "reentry__1" / "agent").mkdir(parents=True, exist_ok=True)
    (root / "bench-592-on" / "reentry__1" / "agent" / "jack-debug.log").write_text(
        "2026-01-01T00:00:00.000Z [DEBUG] [#1] deliverable-check: extracted=1 unmet=1 "
        "action=reenter\n",
        encoding="utf-8",
    )
    (root / "bench-592-on" / "noddy__1" / "agent").mkdir(parents=True, exist_ok=True)
    (root / "bench-592-on" / "noddy__1" / "agent" / "jack-debug.log").write_text(
        "2026-01-01T00:00:00.000Z [DEBUG] [#1] deliverable-check: extracted=0 unmet=0 "
        "action=accept\n",
        encoding="utf-8",
    )
    r592 = deliverable_check_rows(root, "592", "on", ["reentry", "noddy", "quiet"])
    eq("592: the refused trial lands in `reentered`", r592["reentered"], 1)
    eq("592: the accepted trial lands in `clean`", r592["clean"], 1)
    eq("592: a trial with no marker is unmeasured, not clean",
       r592["unmeasured"], 1)
    eq("592: a refused trial that passed counts as converted", r592["reentered_passed"], 1)
    eq("592: the check-line total counts every marker, not just refusals", r592["checks"], 2)

    # The same three trials with the switch OFF: no markers anywhere, so the whole arm is
    # unmeasured and no re-entry is invented from an absent sink.
    off592 = deliverable_check_rows(root, "592", "off", ["reentry", "noddy", "quiet"])
    eq("592 OFF: nothing measured at all", off592["trials"], 0)

    # ---- AB mode: two arms, both metrics, the pinned validity rule --------------------------
    # The arms are two real job dirs with `<task>__<id>` trial dirs under them, because that is
    # what the CLI takes. Each task below is one case, and the expected numbers are written out
    # in the comments so the assertions test arithmetic rather than echo the code.
    ab_dir = root / "ab"
    arm_r, arm_j = ab_dir / "bench-815-r", ab_dir / "bench-815-j"
    def _sink(entries: list[tuple[str, str]]) -> str:
        return "".join(f"{ts} [DEBUG] [#{i}] {msg}\n" for i, (ts, msg) in enumerate(entries, 1))
    ALIVE = _sink([("2026-12-05T22:40:00.000Z", "[hunch] judge counters: calls=4 verdicts=3")])
    DEAD = _sink([("2026-12-05T22:40:00.000Z",
                   "[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE -- no answer")])
    dead_z = _sink([("2026-12-05T22:40:00.000Z", "[hunch] judge counters: calls=5 verdicts=0")])
    in_win = _sink([("2026-12-05T22:40:00.000Z",
                     "tool-call name=Bash call_id=c1 outcome=ok duration_ms=60000 agent=main x")])
    out_win = _sink([("2026-12-05T23:10:00.000Z",
                      "tool-call name=Bash call_id=c1 outcome=ok duration_ms=60000 agent=main x")])
    # A judge deliberately left OFF writes no `[hunch]` line at all. That is a CONFIGURATION and
    # must stay valid -- collapsing it into `judge_unavailable` would blame the arm for a switch the
    # operator turned off, and #815 is exactly about not mistaking "no judge" for "dead judge".
    offjudge = _sink([("2026-12-05T22:40:00.000Z",
                       "tool-call name=Bash call_id=c1 outcome=ok duration_ms=60000 agent=main x")])
    # solved: both pass, ctrf 1/2 -> 2/2. deadj: J's judge never answered. quiet: no sink either
    # side. noctrf / zerotests: the test metric is unreported. flagged / offwin: inside and
    # outside the one load window. listed / noreward / badvalid: three ways to be written off.
    _write_trial(ab_dir, arm_r.name, "solved", 1, valid=True, passed=True,
                 ctrf=["passed", "failed"], debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "solved", 1, valid=True, passed=True,
                 ctrf=["passed", "passed"], debug=ALIVE)
    _write_trial(ab_dir, arm_r.name, "broke", 1, valid=True, passed=True,
                 ctrf=["passed", "failed"], debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "broke", 1, valid=True, passed=False,
                 ctrf=["failed", "failed"], debug=ALIVE)
    _write_trial(ab_dir, arm_r.name, "fixed", 1, valid=True, passed=False,
                 ctrf=["failed"], debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "fixed", 1, valid=True, passed=True,
                 ctrf=["passed"], debug=ALIVE)
    _write_trial(ab_dir, arm_r.name, "fixed2", 1, valid=True, passed=False,
                 ctrf=["passed", "failed"], debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "fixed2", 1, valid=True, passed=True,
                 ctrf=["passed"], debug=ALIVE)
    for task in ("quiet", "noctrf", "zerotests", "flagged", "offwin", "listed"):
        _write_trial(ab_dir, arm_r.name, task, 1, valid=True, passed=True)
    _write_trial(ab_dir, arm_j.name, "quiet", 1, valid=True, passed=True)
    _write_trial(ab_dir, arm_j.name, "noctrf", 1, valid=True, passed=True, debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "zerotests", 1, valid=True, passed=True, ctrf=[],
                 debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "flagged", 1, valid=True, passed=True, ctrf=["passed", "passed"],
                 debug=in_win)
    _write_trial(ab_dir, arm_r.name, "offwin", 1, valid=True, passed=True, ctrf=["passed"],
                 debug=out_win)
    _write_trial(ab_dir, arm_j.name, "listed", 1, valid=True, passed=True, debug=ALIVE)
    _write_trial(ab_dir, arm_r.name, "noreward", 1, valid=True, passed=True, with_reward=False)
    _write_trial(ab_dir, arm_j.name, "noreward", 1, valid=True, passed=True, with_reward=False,
                 debug=ALIVE)
    _write_trial(ab_dir, arm_r.name, "badvalid", 1, valid=True, passed=True)
    _write_trial(ab_dir, arm_j.name, "badvalid", 1, valid=False, passed=False, debug=ALIVE)
    # deadj: the same passing trial on both sides, but J's judge is dead.
    _write_trial(ab_dir, arm_r.name, "deadj", 1, valid=True, passed=True, debug=ALIVE)
    _write_trial(ab_dir, arm_j.name, "deadj", 1, valid=True, passed=True, debug=DEAD)
    _write_trial(ab_dir, arm_j.name, "deadz", 1, valid=True, passed=True, debug=dead_z)
    _write_trial(ab_dir, arm_r.name, "offjudge", 1, valid=True, passed=True, debug=offjudge)
    _write_trial(ab_dir, arm_j.name, "offjudge", 1, valid=True, passed=True, debug=offjudge)
    # A task present only in R still appears; the pair has to drop it and count the drop.
    _write_trial(ab_dir, arm_r.name, "onlyr", 1, valid=True, passed=True)
    win_file = ab_dir / "loads.txt"
    win_file.write_text("# serial build\n\n2026-12-05T22:39Z START\n"
                        "2026-12-05T22:41Z STOP\n", encoding="utf-8")
    windows = load_windows(win_file)
    eq("windows: comments and blanks skipped, one interval kept", len(windows), 1)
    stray = ab_dir / "stray.txt"
    stray.write_text("2026-12-05T23:00Z STOP\n2026-12-05T23:30Z START\n", encoding="utf-8")
    eq("windows: a stray STOP is skipped, an open START still closes", len(load_windows(stray)), 1)
    eq("windows: a missing file is no windows", load_windows(ab_dir / "nope.txt"), [])
    # The default invalid path is <arm>/INVALID-J.txt, and a missing one is an empty list.
    (arm_j / "INVALID-J.txt").write_text("# broken harness\nlisted__1\n", encoding="utf-8")
    listed_j = invalid_list(arm_j / "INVALID-J.txt")
    eq("invalid list: comments skipped, the name kept", listed_j, {"listed__1"})
    eq("invalid list: a missing file is empty", invalid_list(ab_dir / "INVALID-R.txt"), set())
    r_tasks = arm_tasks(arm_r)
    j_tasks = arm_tasks(arm_j)
    tasks = sorted(set(r_tasks) | set(j_tasks))
    eq("tasks are derived from both dirs", (len(set(r_tasks) - set(j_tasks)),
                                           len(set(j_tasks) - set(r_tasks))), (2, 1))
    r_rows = ab_arm_rows(arm_r, tasks, set(), windows)
    j_rows = ab_arm_rows(arm_j, tasks, listed_j, windows)
    # The metric and the reductions, exactly. `fixed` r=0 j=1, `broke` r=1 j=0.
    eq("r: a passing repeat reads 1", r_rows["solved"]["pass"], 1.0)
    eq("r: `fixed` never passed", r_rows["fixed"]["pass"], 0.0)
    eq("t: a ctrf of 1 of 2 reads one half", r_rows["solved"]["tests"], 0.5)
    eq("j: two of two reads one", j_rows["solved"]["tests"], 1.0)
    eq("t: two bad tests read zero, and that is not unreported", j_rows["broke"]["tests"], 0.0)
    # The validity rule, one reason at a time.
    eq("listed: invalid and said why", j_rows["listed"]["reasons"], {"listed_invalid": 1})
    eq("no reward: invalid even though reward_valid is true",
       j_rows["noreward"]["reasons"], {"no_reward": 1})
    eq("reward_valid false: invalid", j_rows["badvalid"]["reasons"], {"reward_valid_false": 1})
    eq("judge dead on the smoke: invalid", j_rows["deadj"]["reasons"],
       {"judge_unavailable": 1})
    eq("judge dead on a zero verdict tally: invalid", j_rows["deadz"]["reasons"],
       {"judge_unavailable": 1})
    eq("judge alive: valid", j_rows["solved"]["reasons"], {})
    eq("... but the queue's own `valid` is untouched by the AB rule",
       read_trial(arm_j / "deadj__1")["valid"], True)
    eq("no sink: valid with no reason, and counted as unjudgeable",
       (j_rows["quiet"]["reasons"], j_rows["quiet"]["no_log"]), ({}, 1))
    # A sink with a tool line and no judge line is an arm that turned the judge OFF: valid, read as
    # `off`, and NOT counted in `no_log` (there was a sink to read).
    eq("judge OFF: valid and not a reason", j_rows["offjudge"]["reasons"], {})
    eq("judge OFF: read as the word, not as a missing sink",
       j_rows["offjudge"]["judge"], "off")
    eq("judge OFF: not counted in no_log", j_rows["offjudge"]["no_log"], 0)
    # Two tasks read `off` in J: `offjudge` above, and `flagged` -- whose sink carries a tool line
    # at the same stamp and no judge line. Deliberately NOT asserting 1 here, because the count
    # being over more than the case under test is the real shape.
    eq("judge OFF: summarised as a configuration", ab_arm_summary(j_rows, tasks)["judge_off"], 2)
    eq("invalid trials are out of the metric", j_rows["deadj"]["pass"], None)
    eq("... and counted", j_rows["deadj"]["invalid"], 1)
    # Unreported is None, never 0, for both the file and the zero-test report.
    eq("no ctrf is unreported", j_rows["noctrf"]["tests"], None)
    eq("a ctrf of zero tests is unreported too", j_rows["zerotests"]["tests"], None)
    eq("a ctrf of zero tests still has a valid trial", j_rows["zerotests"]["valid"], 1)
    eq("no ctrf prints as the word", fmt_fraction(None), UNREPORTED)
    # The flag: in the window yes, outside no, and the trial stays valid either way.
    eq("a windowed trial is flagged", j_rows["flagged"]["flagged"], 1)
    eq("... and is still in the numbers", j_rows["flagged"]["pass"], 1.0)
    eq("an out-of-window trial is not flagged", r_rows["offwin"]["flagged"], 0)
    # The arithmetic of the pair, computed by hand. Eight tasks survive the exclusions on the pass
    # metric: `fixed` and `fixed2` improve, `broke` breaks, five tie -- so the mean is +1/8. Both
    # sides being measured is not enough; a side that is INVALID is dropped even when a value could
    # have been read, which is why `broke`'s neighbour `deadj` (J judge-dead) is absent.
    diffs_pass = [j_rows[t]["pass"] - r_rows[t]["pass"] for t in tasks
                  if r_rows[t]["pass"] is not None and j_rows[t]["pass"] is not None]
    eq("pair: two tasks improve and one breaks, so the mean is +1/9",
       (len(diffs_pass), statistics.fmean(diffs_pass)), (9, 1 / 9))
    # The test metric has fewer still: four tasks carry two ctrf reports, summing +1.5 overall.
    diffs_tests = [j_rows[t]["tests"] - r_rows[t]["tests"] for t in tasks
                   if r_rows[t]["tests"] is not None and j_rows[t]["tests"] is not None]
    eq("pair: the test metric means +3/8 over its 4 measured tasks",
       (len(diffs_tests), statistics.fmean(diffs_tests)), (4, 3 / 8))
    lo_p, hi_p = bootstrap_ci(diffs_pass, 200, 9)
    eq("pair: the interval brackets the mean",
       lo_p <= statistics.fmean(diffs_pass) <= hi_p, True)
    eq("pair: the interval is the seed's, not the run's",
       bootstrap_ci(diffs_pass, 200, 9), (lo_p, hi_p))
    # Summaries carry the qualifiers, including the counts the pair has to exclude.
    j_sum = ab_arm_summary(j_rows, tasks)
    eq("summary: j invalid total counts every reason", j_sum["invalid"], 5)
    eq("summary: the reasons are broken down", j_sum["reasons"]["judge_unavailable"], 2)
    eq("summary: ctrf_tasks is below valid_tasks when a ctrf is missing",
       j_sum["ctrf_tasks"] < j_sum["valid_tasks"], True)
    eq("summary: an empty breakdown prints none", _fmt_reasons({}), "none")
    # `flagged` and `offjudge` share the in-window stamp, so both are flagged and both stay counted.
    eq("summary: a flagged arm says so", j_sum["flagged"], 2)
    eq("summary: r's one invalid is the reward-less trial",
       ab_arm_summary(r_rows, tasks)["reasons"], {"no_reward": 1})
    # The report itself must run and name what it excluded.
    import contextlib, io
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        print_ab_arm("J", j_rows, tasks)
        print_ab_pair("pass", "t", r_rows, j_rows, tasks, ["onlyr"], [], 7, 50)
    printed = buf.getvalue()
    eq("report: an invalid arm prints its breakdown", "invalid trials 5" in printed, True)
    eq("report: the pair counts the invalid drop", "dropped 5 invalid" in printed, True)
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
                    help="the fixed task order (default: the set's own list, else "
                         "bench/tbench2-holdout/tasks.txt)")
    ap.add_argument("--last-minutes", type=int, default=LAST_WINDOW_MIN,
                    help="the diagnostic window's width in minutes (default: 10)")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED)
    ap.add_argument("--bootstrap", type=int, default=BOOTSTRAP_N)
    ap.add_argument("--json", default=None,
                    help="also write {arm: {tasks: {task: {...}}, summary: {...}}} here")
    # AB mode. The two job dirs are the whole comparison, so a set table and a task list are both
    # derived rather than named.
    ap.add_argument("--arm-r", default=None,
                    help="AB mode: the REFERENCE harbor job dir (with <task>__<id>/ trials)")
    ap.add_argument("--arm-j", default=None,
                    help="AB mode: the TREATMENT harbor job dir (with <task>__<id>/ trials)")
    ap.add_argument("--invalid-r", default=None,
                    help="invalid trial names for R (default: <arm-r>/INVALID-R.txt)")
    ap.add_argument("--invalid-j", default=None,
                    help="invalid trial names for J (default: <arm-j>/INVALID-J.txt)")
    ap.add_argument("--load-windows", default=None,
                    help="START/STOP intervals of shared-host work, to FLAG (not invalidate)")
    args = ap.parse_args()

    if args.arm_r or args.arm_j:
        return ab_main(ap, args)
    if args.self_test:
        return _selftest()
    if not args.set_name:
        ap.error("--set is required unless --self-test")
    if not args.jobs_dir:
        ap.error("--jobs-dir is required")

    jobs_dir = Path(args.jobs_dir).expanduser()
    if not jobs_dir.is_dir():
        raise SystemExit(f"--jobs-dir: no directory at {jobs_dir}")
    # A set that declares its own list (the #680 diagnostic cell) must default to THAT list:
    # falling back to the 25-task hold-out would silently analyse 40 trials against 25 task names
    # and report the other 15 as missing.
    own = arms.SET_TASKS.get(args.set_name)
    tasks_path = (
        Path(args.tasks).expanduser()
        if args.tasks
        else (
            Path(__file__).resolve().parent / own
            if own
            else Path(__file__).resolve().parents[3] / "bench" / "tbench2-holdout" / "tasks.txt"
        )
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

    # The deliverable: every arm of the set on pass rate, elapsed time and input tokens at once.
    if len(arm_names) > 1:
        print_side_by_side(args.set_name, arm_names, by_arm, tasks)

    # #592's own reduction: the marker per arm and whether a re-entry converted the run. This is
    # the set's whole point -- the paired difference below says whether the switch changed the pass
    # rate, but only this says whether the mechanism FIRED and what firing bought.
    if arms.EVIDENCE.get(args.set_name) == "marker" and args.set_name == "592":
        print_deliverable_check(args.set_name, arm_names, jobs_dir, tasks)

    # A diagnostic cell's whole product is the timeline of each timed-out trial. Printed only when
    # the sink exists somewhere in the queue, so an ordinary A/B (whose adapter may not have been
    # writing one) does not print forty rows of "nothing measured".
    if arms.EVIDENCE.get(args.set_name) == "diagnostic" or any(
        (t["dir"] / DEBUG_LOG_REL).is_file()
        for arm in arm_names
        for task in tasks
        for t in by_arm[arm][task]["trials"]
    ):
        print_last_window(tasks, arm_names, jobs_dir, args.set_name, minutes=args.last_minutes)

    # The paired difference, per judging pair, over tasks measured in BOTH arms. A diagnostic cell
    # has no pair by construction (`arms.DIAGNOSTIC_SETS`), so it skips this rather than raising.
    for a, b in arms.PAIRS.get(args.set_name, ()):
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

    # The same three numbers, arithmetically, for a caller that wants them rather than a screen.
    if args.json:
        out = {
            arm: {
                "tasks": export_rows(by_arm[arm], tasks),
                "summary": arm_summary(by_arm[arm], tasks),
            }
            for arm in arm_names
        }
        Path(args.json).expanduser().write_text(json.dumps(out, indent=2) + "\n",
                                                encoding="utf-8")
        print(f"\nwrote {args.json}")

    print("\nThis is the queue's arithmetic, not a verdict. Whether a switch helps is read against "
          "the pre-registration, not here.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
