"""Arm module for #711 — the companion's S2 (memory duty) and S3 (steer stage).

`extract` turns one recorded turn's **terminal result frame** into a count observation. `witness`
proves a companion switch reached the process.

## Why the frame, and not the debug log

The design's read-out is §7 item 3: per-trial action counts by type, "the read-out that makes
inertness impossible to report as 'no effect'". The counts are the two always-attached blocks
`memory_duty` (`prefetches/hits/invalidations/misses`) and `companion_steer`
(`advises/steers/interrupts/suppressed`), attached on every CLI terminal emitter
(`crates/jack-cli/src/turn.rs`, the `with_memory_duty`/`with_companion_steer` calls) and shaped in
`crates/jack-tui/src/stream_json.rs`.

The debug log CANNOT carry them. `MemoryDuty::line()` and `SteerDesk::line()` render exactly these
numbers, but neither is called from a product emit site — only from their own unit tests — so the
only place the counts actually travel is the frame. This module therefore reads the frame and
nothing else.

## The absence rule, and why zero is not absence

`None` (the harness's "could not be taken") is returned when the block is ABSENT from the frame,
or when its value is not a number. A block PRESENT with zeros is a measurement of zero, not an
absence: that is the whole point of the always-attached rule, and collapsing the two would let an
inert treatment be scored as an unmeasured one.

## Off-arms are not silent

The CLI attaches both blocks in both arms, as zeros when the switch is off, so an OFF trial yields
seven honest zeros rather than seven `None`s. That asymmetry is what the smoke gate rides: OFF all
zero, ON at least one non-zero, or the run is INCONCLUSIVE.
"""

import os

#: The block key in the frame -> the per-type counters the design reads out.
COUNTERS = {
    "companion_steer": (
        "advises",
        "steers",
        "interrupts",
        "suppressed",
        # #711 T2 split: the call identity separates a re-read from a repeat, and the two are what
        # H2's step-economy measure is supposed to move. Kept apart, never summed.
        "reread_steers",
        "repeat_steers",
    ),
    "memory_duty": ("prefetches", "hits", "invalidations", "misses"),
}

#: Every metric name this arm can extract, in the frame's own words.
COUNTER_NAMES = tuple(name for block in COUNTERS.values() for name in block)

#: Proof the process armed a companion. The consumer writes one line per observed event, and the
#: bus only exists when at least one of the group's switches resolved on, so this line can only
#: appear in an ON process.
BUS_MARKER = "jack-companion: agent="


def _frame(outputs, turn):
    res = outputs.get(turn)
    return res if isinstance(res, dict) else None


def _count(frame, metric):
    """The counter `metric`, or `None` when its block or key is absent or the value is not a count."""
    for block, names in COUNTERS.items():
        if metric not in names:
            continue
        got = frame.get(block)
        if not isinstance(got, dict):
            return None
        value = got.get(metric)
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            return None
        return float(value)
    return None


#: H2's second half: model rounds per task. Not a frame counter — it is counted from the
#: `jack-round: n=` debug lines (#696's step-economy measure), which the case below explains.
ROUNDS = "rounds_per_task"


def round_lines(debug_path):
    """How many model rounds this session issued, from its own debug log."""
    n = 0
    try:
        with open(debug_path, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                if line.startswith("jack-round: "):
                    n += 1
    except OSError:
        return None
    return n


def _rounds(outputs):
    """Model rounds per task: total rounds for the session, divided by the turns it ran.

    Why the debug log and not the frame: the frame carries `num_turns` (the run-level turn
    count), not the model's ROUNDS, and the counter blocks are per-action rather than per-step.
    `jack-round` is written before every request precisely so a round is observable
    (`crates/jack-core/src/exit_stage.rs`), and it is written by the product, not by the harness.

    Divided by the turns DRAVEN, not by the fixture's length: a session that lost a turn to a
    timeout would otherwise look cheaper per task than one that ran them all. Returns None when
    the log is absent or empty, which the harness records as unscored rather than as zero.
    """
    run = outputs.get("run")
    if not isinstance(run, dict):
        return None
    debug, turns = run.get("debug"), run.get("turns")
    if not debug or not turns:
        return None
    n = round_lines(debug)
    if not n:
        return None
    return {"value": n / float(turns), "evidence": f"{n} model round(s) / {turns} turn(s)"}


def extract(rec, truth, outputs):
    """Return {'value': <count>, 'evidence': str} for one measured truth entry, or None.

    Never guesses: an absent block, an absent key, or a non-numeric value is None, which the
    harness records as `scored: false` with a reason rather than as a zero.
    """
    metric = truth["metric"]
    if metric == ROUNDS:
        return _rounds(outputs)
    frame = _frame(outputs, truth["turn"])
    if frame is None:
        return None
    value = _count(frame, metric)
    if value is None:
        return None
    # The evidence names BOTH blocks, so a reader can see at a glance that the other stage was
    # armed alongside the one being read (and that its zero, if any, was a reported zero).
    steer = frame.get("companion_steer")
    duty = frame.get("memory_duty")
    evidence = (
        f"{metric}={value:g}; companion_steer="
        f"{_flat(steer) if isinstance(steer, dict) else 'absent'}; memory_duty="
        f"{_flat(duty) if isinstance(duty, dict) else 'absent'}"
    )
    return {"value": value, "evidence": evidence}


def _flat(block):
    return ",".join(f"{k}={block.get(k, 'absent')}" for k in sorted(block))


def witness(run_dir, events):
    """Proof a companion switch reached this process.

    The bus consumer logs one `jack-companion: agent=…` line per observed event, and the bus only
    exists when the process armed it — which it does when ANY of `JACK_COMPANION`,
    `JACK_COMPANION_MEMORY` or `JACK_COMPANION_STEER` resolved on. The line is therefore
    unreachable in an OFF process, which is the property a witness needs.

    What it does NOT prove, stated rather than implied: that the duty or the desk existed
    individually, or that either fired. Those are the counts' and the smoke gate's jobs — this
    witness only rules out "the arm was scored against a process where the whole feature was
    absent". It requires BOTH a `jack-companion:` line and one terminal frame carrying both
    blocks, so a stray line on a frame-less run cannot satisfy it alone.
    """
    frames = 0
    for event in events or ():
        if not isinstance(event, dict) or event.get("type") != "result":
            continue
        if isinstance(event.get("companion_steer"), dict) and isinstance(
            event.get("memory_duty"), dict
        ):
            frames += 1

    logs = os.path.join(run_dir, "logs")
    lines = 0
    if os.path.isdir(logs):
        for name in sorted(os.listdir(logs)):
            if not name.endswith(".debug"):
                continue
            try:
                with open(os.path.join(logs, name), "r", encoding="utf-8", errors="replace") as fh:
                    lines += sum(1 for line in fh if BUS_MARKER in line)
            except OSError:
                continue

    if not lines or not frames:
        return None
    return f"{lines} companion bus line(s); {frames} frame(s) carrying both count blocks"
