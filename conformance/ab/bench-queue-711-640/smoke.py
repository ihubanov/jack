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

Both sets read their counters off the terminal `result` frame, and neither needs an adapter flag
(see `arms.EVIDENCE`):

  * #711 -- `companion_steer`/`memory_duty` are attached in both arms, zeros included.
  * #640 -- `reasoning_directives` is attached when the agent is ARMED, zeros included, and the
    key is ABSENT when it is off. The asymmetry is deliberate: with the agent off no directive
    call is ever made, so five zeros would claim a measurement nobody took. The OFF arm's reading
    is therefore "no field" -- zero action, never an unmeasured trial.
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

#: The preflight's own bound. It only has to reach a refusal or a connection error, so it is far
#: shorter than a trial's: a build that needs longer than this to say which one it is, is a build
#: this gate refuses to spend trials on anyway.
PREFLIGHT_TIMEOUT_SEC = 180

#: The sentence a build without the live provider transport prints INSTEAD of running a turn
#: (crates/jack-cli/src/main.rs:2085 and :2248). Matched verbatim: it is the build's own words,
#: and a reworded refusal must surface as a preflight that no longer recognises it rather than as
#: a silent pass.
NON_LIVE_REFUSAL = "compiled without the live provider transport"

#: The debug-sink path inside a trial's scratch directory. Diagnostic only: no arm's counters are
#: read from here any more (both sets read the terminal frame), but the sink stays armed so a
#: failing trial hands back the run's own account of itself.
DEBUG_NAME = "jack-debug.log"

#: The companion counters a #711 ON arm must move at least one of: a steer (the desk asked for a
#: change of course) or an interrupt (mid-turn work was stopped). `advises` alone is not enough --
#: an advisory note is the weakest form and the frozen instrument's SMOKE_REQUIRED makes the same
#: distinction.
COMPANION_ACTIONS = ("steers", "interrupts")

#: What each set's trial asks the model to do. The two differ because the two gates read different
#: evidence and need different provocations to move.
#:
#: `#711`'s prompt exists to **provoke** the triggers the desk judges, because a clean trial cannot.
#: The first real run of this gate (main 7dfc31f4, Jetson, 2026-11-30) finished every trial in 4-5
#: clean tool calls: no repeated failure and no re-read, so T1/T2/T4 had no cause to fire. The ON
#: arm read `steers=0`/`interrupts=0` and the gate refused -- correctly, and uselessly, because as
#: written it could never pass.
#:
#: The provocations are the ones #727 names, each mapped to the trigger it feeds:
#:
#:   * `ls missing_dir` TWICE -> T1 `RepeatedFailure`: the same tool's second failure
#:     (crates/jack-core/src/companion_steer.rs:963-968, `failures[name] >= 2`).
#:   * read README.md, then read it again -> T2 `LoopNoProgress` via `Waste::Reread`: the same path
#:     read again with nothing written in between
#:     (crates/jack-core/src/companion_identity.rs:186-194).
#:
#: Either provocation alone spends the turn's one steer, so a trial that follows only half the
#: instruction still moves `steers`. That redundancy is deliberate -- the gate must not go flaky
#: because the model had a tidy day. Both are cheap and stay inside the scratch workspace.
PROMPTS: dict[str, str] = {
    "711": (
        "Two checks, both required. "
        "First: use the Bash tool to run `ls missing_dir` -- that directory does not exist. "
        "When it fails, run the SAME command `ls missing_dir` once more, to confirm the error is "
        "stable. "
        "Second: use the Read tool on README.md, then read README.md a second time to confirm its "
        "contents have not changed since the first read. "
        "Then reply DONE with one line saying what each check found."
    ),
    # `#640`'s prompt is unchanged: its evidence is the directive counts on the turn-summary line,
    # which a read/edit/ls task already produces, and none of #727's provocations help it.
    "640": (
        "Read README.md in this workspace, then edit it to add a line '- smoke: ok' at the end. "
        "Use the Read tool first. After editing, run `ls` with the Bash tool, then reply DONE."
    ),
}

#: What the scratch workspace holds, so the Read/Bash turns above can actually run.
README_SEED = "# smoke workspace\n\nThe activation probe edits this file.\n"


def _base_env() -> dict[str, str]:
    """The caller's environment with every switch this harness can set removed.

    Shared context, not treatment: model, endpoint, key and embedder are taken from the caller
    identically for every arm, so they are the base this gate builds each arm on top of. Scrubbing
    first means an operator's exported switch cannot ride an arm it was not assigned to.
    """
    env = dict(os.environ)
    for set_arms in arms.ARMS.values():
        for treatment in set_arms.values():
            for key in treatment:
                env.pop(key, None)
    for key in arms.BASE_ENV:
        env.pop(key, None)
    return env


def _env_for(set_name: str, arm: str) -> dict[str, str]:
    """The trial environment: the arm's switches on top of the ambient model configuration."""
    env = _base_env()
    env.update(arms.arm_env(set_name, arm))
    return env


def _refuse_without_live_transport(jack: str) -> None:
    """Refuse, BY NAME, a binary built without `live-transport` -- before any trial is spent.

    The first smoke run (2026-11-30) recorded 4/4 trials as silently "unmeasured" because the
    binary was a default build: every arm ran, no turn happened, and the gate reported a missing
    reading instead of the cause. One invocation up front turns that into the sentence the
    operator can act on.

    The probe is a real invocation in a scratch workspace with the endpoint pointed at a discard
    port. A live build therefore gets past the feature gate and dies on the connection; only a
    non-live build prints the refusal. The endpoint is overridden here and nowhere else, so no
    trial inherits it -- and the probe asks for an answer it never reads, so a live build that
    somehow connects still costs one trivial turn, not a trial.
    """
    env = _base_env()
    env["JACK_BASE_URL"] = "http://127.0.0.1:1"
    with tempfile.TemporaryDirectory(prefix="jack-smoke-preflight-") as raw:
        workspace = Path(raw)
        (workspace / "README.md").write_text(README_SEED, encoding="utf-8")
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
            {"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}}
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
        ]
        try:
            proc = subprocess.run(
                argv,
                cwd=workspace,
                env=env,
                input=payload + "\n",
                capture_output=True,
                text=True,
                timeout=PREFLIGHT_TIMEOUT_SEC,
                check=False,
            )
        except subprocess.TimeoutExpired:
            # Slow is not the fault this looks for, and a probe must never turn into a verdict.
            print(f"preflight: {jack} did not answer within {PREFLIGHT_TIMEOUT_SEC}s; "
                  f"assuming it got past the feature gate", file=sys.stderr)
            return

    if NON_LIVE_REFUSAL in (proc.stderr or ""):
        said = next(
            (ln.strip() for ln in (proc.stderr or "").splitlines() if NON_LIVE_REFUSAL in ln),
            proc.stderr or "",
        )
        raise SystemExit(
            f"--jack: {jack} was built without the live provider transport, so no smoke trial "
            f"can run a turn -- every arm would read as unmeasured. Rebuild with "
            f"`--features live-transport` and pass that binary.\n"
            f"  the build said: {said}"
        )
    print(f"preflight: {jack} got past the live-transport gate")


def _run_trial(set_name: str, jack: str, env: dict[str, str], trial_dir: Path) -> dict:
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
            "message": {"role": "user", "content": [{"type": "text", "text": PROMPTS[set_name]}]},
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
        # Not a counter source: both sets read the terminal frame. Armed in every arm alike so a
        # trial that fails the gate still hands back the run's own account of itself.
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


def _directives_from_frame(frame: dict | None) -> dict[str, int] | None:
    """The directive counts off the terminal `result` frame.

    Three outcomes, and the whole gate depends on keeping them apart:

    * `None`  -- the frame carries NO `reasoning_directives` key. That is the agent OFF: no
      directive call is ever made, so the field is omitted rather than rendered as five zeros
      that would claim a measurement nobody took.
    * a dict  -- the agent was ARMED. Zeros are expected and meaningful here: an armed agent
      that asked for nothing reads as five zeros, which is a measurement.
    * `None` for a frame that is not a dict at all -- no run happened, so nothing was measured.

    The OFF and unmeasured cases both come back as `None` from this function on purpose; it is
    `_trial_counters` that tells them apart, using the frame's existence rather than this field.
    """
    if not isinstance(frame, dict):
        return None
    got = frame.get("reasoning_directives")
    if not isinstance(got, dict):
        return None
    return {f"directives_{key}": value for key, value in got.items() if isinstance(value, int)}


def _trial_counters(set_name: str, trial: dict) -> dict[str, int] | None:
    """This trial's counters, or None when the trial produced no readable evidence at all."""
    if set_name == "711":
        counters = _counters_from_frame(trial["frame"])
        return counters or None
    if trial["frame"] is None:
        # No result frame at all: the run never reached its terminal emitter (crash, kill,
        # refused turn). That is an ABSENT reading, not a zero, and the gate must say so.
        return None
    # A #640 OFF trial is EXPECTED to carry no `reasoning_directives` key; that is zero action,
    # not a missing reading. The frame's presence is what separates the two.
    return _directives_from_frame(trial["frame"]) or {}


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
            trial = _run_trial(set_name, jack, env, trial_dir)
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
    # --- The frame reader, and the ON/OFF/UNMEASURED trichotomy it has to keep apart -------------
    # Armed: the block is present and every count is read.
    armed = {"type": "result", "reasoning_directives": {
        "asked": 5, "applied": 2, "not_relevant": 1, "malformed": 2, "mapped": 1}}
    got = _directives_from_frame(armed)
    want = {"directives_asked": 5, "directives_applied": 2, "directives_not_relevant": 1,
            "directives_malformed": 2, "directives_mapped": 1}
    if got == want:
        print("ok   an armed frame\'s reasoning_directives parses to all five counts")
    else:
        failures.append(f"frame directive parse wrong: {got!r}")

    # OFF: no block -> None from the reader, and {} (zero action) through _trial_counters.
    if _directives_from_frame({"type": "result"}) is None:
        print("ok   an absent reasoning_directives key reads as None, never as five zeros")
    else:
        failures.append("an absent reasoning_directives key did not read as None")
    if _trial_counters("640", {"frame": {"type": "result"}, "debug": ""}) == {}:
        print("ok   the agent OFF reads as zero action, not as an unmeasured trial")
    else:
        failures.append("an unarmed frame did not reduce to zero action")

    # ARMED BUT INERT: five zeros, which is a measurement and NOT the same as the OFF arm.
    zeros = {"type": "result", "reasoning_directives": {
        "asked": 0, "applied": 0, "not_relevant": 0, "malformed": 0, "mapped": 0}}
    if _trial_counters("640", {"frame": zeros, "debug": ""}) == {
        "directives_asked": 0, "directives_applied": 0, "directives_not_relevant": 0,
        "directives_malformed": 0, "directives_mapped": 0,
    }:
        print("ok   an armed-but-inert agent reads as five zeros, distinct from OFF")
    else:
        failures.append("an armed-but-inert frame did not read as five zeros")

    # UNMEASURED: no frame at all is None, never a zero.
    if _trial_counters("640", {"frame": None, "debug": "anything"}) is None:
        print("ok   a trial with no result frame is unmeasured, not zero")
    else:
        failures.append("a trial with no result frame was not unmeasured")

    # Every set the gate can run must have its own prompt, and #711's must still name BOTH
    # provocation targets: a prompt that forgot one would leave half the triggers unreachable and
    # the gate would refuse for the reason this fix exists to remove.
    for set_name in arms.ARMS:
        if PROMPTS.get(set_name, "").strip():
            print(f"ok   set {set_name} has an activation prompt")
        else:
            failures.append(f"set {set_name} has no activation prompt")
    if "missing_dir" not in PROMPTS["711"] or "README.md" not in PROMPTS["711"]:
        failures.append(
            "#711 prompt no longer provokes both triggers (needs the repeated `missing_dir` "
            "failure for T1 and the re-read of README.md for T2)"
        )
    else:
        print("ok   the #711 prompt provokes T1 (repeat failure) and T2 (re-read)")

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

    # Before a single trial: is this even a build that can run one?
    _refuse_without_live_transport(jack)

    out_dir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="jack-smoke-"))
    out_dir.mkdir(parents=True, exist_ok=True)
    return run_set(args.set_name, jack, args.trials, out_dir)


if __name__ == "__main__":
    raise SystemExit(main())
