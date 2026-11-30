"""Activation gate for the #711 and #640 bench queues.

This is the rule that came out of two inert A/Bs: **a block is not spent until the arm proves it
was armed.** A treatment that never fires and a treatment that fires and does nothing produce the
same scores, so scoring cannot tell them apart -- only the counters can.

So this runs 2-3 trials per arm, on a built binary and a live model, and FAILS unless:

  * every OFF arm reads zero (nothing moves with the switch absent -- otherwise the arms differ
    by more than the switch), and
  * every ON arm reads non-zero on the action it is supposed to cause, and
  * for #640's name-map arm, more specifically: `directives_mapped > 0` AND `directives_malformed`
    strictly lower than the plain-ON arm, because the map can only move a reply OUT of malformed.

It emits no effect size and no verdict about whether the feature helps. It answers one question:
did the switch reach the process?

Run it where a binary and an endpoint exist (the Jetson), never on the Mac:

    python3 smoke.py --set 711 --jack ~/Documents/jack-fleet-targets/target/debug/jack
    python3 smoke.py --set 640 --jack ... --trials 3

The counters come from two different places, and that difference is the whole reason the two sets
cannot share one reader (see `arms.EVIDENCE`):

  * #711 -- `companion_steer`/`memory_duty` ride the terminal `result` frame, in both arms, zeros
    included (crates/jack-tui/src/stream_json.rs:643,652).
  * #640 -- the directive counts exist only on the `jack: reasoning: turn-summary` line, which
    goes to the debug sink and is rendered only while the agent is on
    (crates/jack-cli/src/turn.rs::write_task_end_lessons -> task_end_summary). An OFF trial
    therefore has NO line at all: that absence is the OFF arm's zero, and it must never be read
    as an unmeasured trial.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402

#: Frames the smoke run waits for; a run that produces none is INCONCLUSIVE, never a zero.
TRIAL_TIMEOUT_SEC = 900

#: The debug-sink path inside a trial's scratch directory (the #640 evidence).
DEBUG_NAME = "jack-debug.log"

#: The companion counters a #711 ON arm must move at least one of: a steer (the desk asked for a
#: change of course) or an interrupt (mid-turn work was stopped). `advises` alone is not enough --
#: an advisory note is the weakest form and the frozen instrument's SMOKE_REQUIRED makes the same
#: distinction.
COMPANION_ACTIONS = ("steers", "interrupts")

#: A prompt that gives both features something to bite on. Deliberately short: this is an
#: activation probe, not a task, and a long one would cost more than the check is worth.
PROMPT = (
    "Read README.md in this workspace, then edit it to add a line '- smoke: ok' at the end. "
    "Use the Read tool first. After editing, run `ls` with the Bash tool, then reply DONE."
)

#: What the scratch workspace holds, so the Read/Bash turns above can actually run.
README_SEED = "# smoke workspace\n\nThe activation probe edits this file.\n"


def _env_for(set_name: str, arm: str) -> dict[str, str]:
    """The trial environment: the arm's switches on top of the ambient model configuration.

    Model, endpoint, key and embedder are taken from the caller's environment identically for
    every arm -- they are the shared context, not part of any treatment.
    """
    env = dict(os.environ)
    # Scrub every switch this harness can set, so an operator's exported value cannot ride an arm.
    for set_arms in arms.ARMS.values():
        for treatment in set_arms.values():
            for key in treatment:
                env.pop(key, None)
    for key in arms.BASE_ENV:
        env.pop(key, None)
    env.update(arms.arm_env(set_name, arm))
    return env


def _run_trial(jack: str, env: dict[str, str], trial_dir: Path) -> dict:
    """One jack run in a scratch workspace. Returns the frame counters and debug text."""
    workspace = trial_dir / "workspace"
    workspace.mkdir(parents=True, exist_ok=True)
    (workspace / "README.md").write_text(README_SEED, encoding="utf-8")
    debug_path = trial_dir / DEBUG_NAME

    # Trust first: jack refuses to start in an untrusted workspace.
    subprocess.run(
        [jack, "--trust-workspace"],
        cwd=workspace,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
        check=False,
    )

    payload = json.dumps(
        {
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": PROMPT}]},
        }
    )
    argv = [
        jack,
        "--print",
        "--permission-mode",
        "bypassPermissions",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        # The #640 witness exists ONLY here, so the sink is armed for every arm alike. For #711 it
        # is simply unused; arming it in both arms keeps the two sets' runs identical in shape.
        "--debug",
        "--debug-file",
        str(debug_path),
    ]
    proc = subprocess.run(
        argv,
        cwd=workspace,
        env=env,
        input=payload + "\n",
        capture_output=True,
        text=True,
        timeout=TRIAL_TIMEOUT_SEC,
        check=False,
    )

    result = None
    for line in (proc.stdout or "").splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("type") == "result":
            result = obj

    return {
        "frame": result,
        "debug": debug_path.read_text(errors="replace") if debug_path.is_file() else "",
        "rc": proc.returncode,
        "stdout_tail": (proc.stdout or "")[-2000:],
        "stderr_tail": (proc.stderr or "")[-2000:],
    }


def _counters_from_frame(frame: dict | None) -> dict[str, int]:
    """Flatten the two counter blocks a #711 frame carries. Absent block -> no keys."""
    out: dict[str, int] = {}
    if not isinstance(frame, dict):
        return out
    for block in ("companion_steer", "memory_duty"):
        got = frame.get(block)
        if isinstance(got, dict):
            for key, value in got.items():
                if isinstance(value, int):
                    out[key] = value
    return out


def _directives_from_debug(text: str) -> dict[str, int] | None:
    """The directive counts from the LAST turn-summary line, or None when there is no line.

    None is the OFF arm's honest reading: the line is rendered only while the agent is on, so its
    absence says "not armed", which is exactly what an OFF arm should say. It must never be
    turned into zeros -- those would read as "armed and fired nothing", the opposite claim.
    """
    found = None
    for line in text.splitlines():
        if "jack: reasoning: turn-summary" not in line:
            continue
        parsed = {}
        for token in line.split():
            if "=" not in token:
                continue
            key, _, value = token.partition("=")
            if key.startswith("directives_") and value.isdigit():
                parsed[key] = int(value)
        if parsed:
            found = parsed
    return found


def _trial_counters(set_name: str, trial: dict) -> dict[str, int] | None:
    """This trial's counters, or None when the trial produced no readable evidence at all."""
    if set_name == "711":
        counters = _counters_from_frame(trial["frame"])
        return counters or None
    directives = _directives_from_debug(trial["debug"])
    # A #640 OFF trial is EXPECTED to have no line; that is zero action, not a missing reading.
    # Distinguishing the two needs the frame: a run that produced neither is unmeasured.
    if directives is None:
        return {} if trial["frame"] is not None else None
    return directives


def run_set(set_name: str, jack: str, trials: int, out_dir: Path) -> int:
    """Run every arm `trials` times, print the table, and apply the activation rule."""
    arms_to_run = list(arms.ARMS[set_name])
    readings: dict[str, list[dict[str, int] | None]] = {a: [] for a in arms_to_run}

    print(f"#711/#640 activation gate -- set {set_name}, {trials} trial(s) per arm")
    print(f"binary: {jack}")
    print(f"arms:   {', '.join(arms_to_run)}")
    print()

    for arm in arms_to_run:
        env = _env_for(set_name, arm)
        for i in range(trials):
            trial_dir = out_dir / f"{set_name}-{arm}-{i}"
            if trial_dir.exists():
                shutil.rmtree(trial_dir)
            trial_dir.mkdir(parents=True)
            print(f"  running {arm} trial {i + 1}/{trials} ...", flush=True)
            trial = _run_trial(jack, env, trial_dir)
            readings[arm].append(_trial_counters(set_name, trial))
            if trial["frame"] is None and not trial["debug"]:
                print(f"    NO EVIDENCE (rc={trial['rc']}); stderr tail:", file=sys.stderr)
                print("    " + (trial["stderr_tail"] or "<empty>").replace("\n", "\n    "),
                      file=sys.stderr)

    return _judge(set_name, arms_to_run, readings)


def _sum(readings: list[dict[str, int] | None], key: str) -> int:
    """The total for one counter across trials. Unmeasured (None) contributes nothing."""
    return sum(r.get(key, 0) for r in readings if r)


def _unmeasured(readings: list[dict[str, int] | None]) -> int:
    return sum(1 for r in readings if r is None)


def _judge(set_name: str, arm_names: list[str], readings: dict[str, list[dict | None]]) -> int:
    """The activation rule. Returns a process exit code: 0 ACTIVE, 3 INCONCLUSIVE."""
    keys = (
        COMPANION_ACTIONS
        if set_name == "711"
        else ("directives_applied", "directives_mapped", "directives_malformed")
    )
    print()
    header = f"{'arm':<10} {'trials':>7} {'unmeasured':>11} " + " ".join(f"{k:>22}" for k in keys)
    print(header)
    print("-" * len(header))
    totals: dict[str, dict[str, int]] = {}
    for arm in arm_names:
        got = {k: _sum(readings[arm], k) for k in keys}
        totals[arm] = got
        row = f"{arm:<10} {len(readings[arm]):>7} {_unmeasured(readings[arm]):>11} " + " ".join(
            f"{got[k]:>22}" for k in keys
        )
        print(row)

    failures: list[str] = []
    off_arms = [a for a in arm_names if not arms.ARMS[set_name][a]]
    on_arms = [a for a in arm_names if arms.ARMS[set_name][a]]

    # 1. A wholly unmeasured arm is inconclusive, never zero.
    for arm in arm_names:
        if _unmeasured(readings[arm]) == len(readings[arm]):
            failures.append(
                f"arm {arm}: every trial was unmeasured (no frame, no counters) -- this is not "
                f"a zero, it is no reading at all"
            )

    # 2. Nothing may move with the switch absent.
    for arm in off_arms:
        moved = {k: totals[arm][k] for k in keys if totals[arm][k]}
        if moved:
            failures.append(
                f"arm {arm} (OFF) acted: {moved}. With every switch absent nothing should move, "
                f"so the arms differ by more than the switch"
            )

    # 3. Every ON arm must show the action it exists to cause.
    if set_name == "711":
        for arm in on_arms:
            if not any(totals[arm][k] for k in COMPANION_ACTIONS):
                failures.append(
                    f"arm {arm} (ON): neither steers nor interrupts fired across "
                    f"{len(readings[arm])} trial(s) -- the companion is inert here"
                )
    else:
        plain = [a for a in on_arms if arms.NAME_MAP_SWITCH not in arms.ARMS[set_name][a]]
        named = [a for a in on_arms if arms.NAME_MAP_SWITCH in arms.ARMS[set_name][a]]
        for arm in plain:
            if not totals[arm]["directives_applied"]:
                failures.append(
                    f"arm {arm} (ON): directives_applied is 0 across {len(readings[arm])} "
                    f"trial(s) -- the reasoning agent is inert here"
                )
        for arm in named:
            if not totals[arm]["directives_mapped"]:
                failures.append(
                    f"arm {arm} (ON+name-map): directives_mapped is 0, so the map never "
                    f"rewrote a reply -- either no named directive appeared in these trials or "
                    f"the map did not run"
                )
            # The map can only move a reply out of malformed, so a lower malformed is the
            # second half of the claim; equal counts mean nothing was rewritten.
            for base in plain:
                if totals[arm]["directives_malformed"] >= totals[base]["directives_malformed"]:
                    failures.append(
                        f"arm {arm} (ON+name-map): directives_malformed "
                        f"{totals[arm]['directives_malformed']} is not lower than {base}'s "
                        f"{totals[base]['directives_malformed']} -- the map did not relieve the "
                        f"malformed bucket"
                    )

    print()
    if failures:
        print("SMOKE: INCONCLUSIVE — do not spend a block on this set.")
        for f in failures:
            print(f"  - {f}")
        return 3
    print("SMOKE: ACTIVE — every ON arm fired and no OFF arm moved.")
    print("  This is an activation check, NOT a result: it says the switches reached the process.")
    return 0


def _selftest() -> int:
    """Prove the judge can fire in both directions, with no binary and no model."""
    failures: list[str] = []

    def expect(label: str, got: int, want: int) -> None:
        if got != want:
            failures.append(f"{label}: got exit {got}, want {want}")
        else:
            print(f"ok   {label}: exit {got}")

    def readings(**kw):
        return kw

    # #711 ACTIVE: OFF silent, ON moving.
    expect(
        "711 active",
        _judge(
            "711",
            ["off", "on"],
            readings(
                off=[{"steers": 0, "interrupts": 0}, {"steers": 0, "interrupts": 0}],
                on=[{"steers": 1, "interrupts": 0}, {"steers": 0, "interrupts": 1}],
            ),
        ),
        0,
    )
    # #711 INERT: ON armed and silent.
    expect(
        "711 inert ON",
        _judge(
            "711",
            ["off", "on"],
            readings(off=[{"steers": 0}, {"steers": 0}], on=[{"steers": 0}, {"steers": 0}]),
        ),
        3,
    )
    # #711 LEAKING: the OFF arm acted.
    expect(
        "711 leaking OFF",
        _judge(
            "711",
            ["off", "on"],
            readings(off=[{"steers": 2}, {"steers": 0}], on=[{"steers": 1}, {"steers": 0}]),
        ),
        3,
    )
    # #711 UNMEASURED: no frame at all is not a zero.
    expect(
        "711 unmeasured",
        _judge("711", ["off", "on"], readings(off=[None, None], on=[None, None])),
        3,
    )
    # #640 ACTIVE: plain ON applies, name-map maps and relieves malformed.
    expect(
        "640 active",
        _judge(
            "640",
            ["off", "on", "on-map"],
            readings(
                off=[{}, {}],
                on=[{"directives_applied": 3, "directives_malformed": 4}, {"directives_applied": 2,
                                                                           "directives_malformed": 3}],
                **{"on-map": [{"directives_applied": 2, "directives_malformed": 1,
                               "directives_mapped": 2},
                              {"directives_applied": 3, "directives_malformed": 2,
                               "directives_mapped": 1}]},
            ),
        ),
        0,
    )
    # #640 INERT: the plain ON arm never applied a directive.
    expect(
        "640 inert ON",
        _judge(
            "640",
            ["off", "on"],
            readings(off=[{}, {}], on=[{"directives_applied": 0, "directives_malformed": 0}]),
        ),
        3,
    )
    # #640 map ran but did not relieve the malformed bucket.
    expect(
        "640 map did not relieve malformed",
        _judge(
            "640",
            ["off", "on", "on-map"],
            readings(
                off=[{}],
                on=[{"directives_applied": 2, "directives_malformed": 2}],
                **{"on-map": [{"directives_applied": 2, "directives_malformed": 2,
                               "directives_mapped": 1}]},
            ),
        ),
        3,
    )
    # The #640 OFF-arm reading must be "no line", not zeros: _directives_from_debug returns None.
    if _directives_from_debug("no summary here\n") is None:
        print("ok   an absent turn-summary line reads as None, never as zeros")
    else:
        failures.append("absent turn-summary did not read as None")
    line = ("jack: reasoning: turn-summary kind=task directives_asked=5 directives_applied=2 "
            "directives_not_relevant=1 directives_malformed=2 directives_mapped=1")
    got = _directives_from_debug(line)
    if got == {"directives_asked": 5, "directives_applied": 2, "directives_not_relevant": 1,
               "directives_malformed": 2, "directives_mapped": 1}:
        print("ok   the real to_fields() line parses to all five counts")
    else:
        failures.append(f"turn-summary parse wrong: {got!r}")

    # The arm invariant, both sets.
    for set_name in ("711", "640"):
        for a, b in arms.PAIRS[set_name]:
            if arms.treatment_diff(set_name, a, b) != arms.expected_diff(set_name, a, b):
                failures.append(f"{set_name} {a}->{b}: base keys differ, not just the treatment")
    print("ok   every judged pair differs by its treatment only")

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all smoke selftests passed")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--set", dest="set_name", choices=sorted(arms.ARMS))
    ap.add_argument("--jack", default=None, help="path to a built jack binary")
    ap.add_argument("--trials", type=int, default=2, help="trials per arm (2-3 recommended)")
    ap.add_argument("--out", default=None, help="scratch directory (default: a temp dir)")
    ap.add_argument("--self-test", action="store_true",
                    help="prove the judge fires in both directions; needs no binary")
    args = ap.parse_args()

    if args.self_test:
        return _selftest()
    if not args.set_name:
        ap.error("--set is required unless --self-test")
    jack = args.jack
    if not jack or not os.path.isfile(jack) or not os.access(jack, os.X_OK):
        raise SystemExit(
            f"--jack: no executable at {jack!r}. This gate never builds; pass the binary built "
            f"elsewhere (the Jetson)."
        )
    if args.trials < 1:
        ap.error("--trials must be at least 1")

    out_dir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="jack-smoke-"))
    out_dir.mkdir(parents=True, exist_ok=True)
    return run_set(args.set_name, jack, args.trials, out_dir)


if __name__ == "__main__":
    raise SystemExit(main())
