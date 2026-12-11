"""Judge-alive accounting for one bench trial (#802).

Why this module exists
----------------------
In the 2026-12-04 speed A/B (112 trials) **no trial ever got a Hunch verdict**. Every
judge-gated behaviour -- done-check, stop-check, verify gates, memory-gate decisions -- was
therefore OFF in both arms, and nothing in the results said so. The numbers were published as
if the judge had been running. That is the defect this module closes: a dead judge has to be a
recorded FACT about the trial, and the analysis has to report the share of trials that had a
judge at all.

What it reads
-------------
Jack's own debug sink, which the adapter already tees to ``/logs/agent/jack-debug.log``
(``DEBUG_LOG_PATH``). Three line shapes matter, all of them written by the judge child or the
startup smoke, never by this module:

  ``[hunch] startup smoke: judge AVAILABLE (one round-trip, N ms)``   the probe answered
  ``[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE -- ...``           the probe did not
  ``[hunch] judge counters: calls=N verdicts=M``                      the session's own tally

The counters line is the authority on whether a verdict was ever produced, because ``verdicts``
counts only calibrated, non-null answers (``thread_judge::JudgeStats``). ``calls>0 verdicts=0``
means "asked, always erred"; the smoke line alone cannot say that, since it only runs once.

Three-valued, on purpose
------------------------
``judge_unavailable`` is ``True`` (configured and it never answered), ``False`` (it answered), or
``None``/absent (**no judge was configured for this trial at all**). A judge-off arm is a
legitimate configuration and must stay distinguishable from a judge that broke; collapsing
"off" into "unavailable" would blame the wrong thing.

Pure: text in, a frozen dataclass out. No file, network or clock access, so ``--selftest`` runs
without a container.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path

#: The startup probe answered one real round-trip.
SMOKE_ALIVE = "startup smoke: judge AVAILABLE"

#: The startup probe failed -- the loud line #454 added so a dead child is never silent.
SMOKE_FAILED = "STARTUP SMOKE FAILED"

#: The session's own end-of-session tally. ``verdicts`` counts calibrated, non-null answers only.
COUNTERS = re.compile(r"\[hunch\] judge counters: calls=(\d+) verdicts=(\d+)")

#: Any ``[hunch]`` line at all is proof a judge transport was configured in that session.
HUNCH_LINE = "[hunch]"


@dataclass(frozen=True)
class JudgeHealth:
    """What one trial's debug log says about its judge."""

    #: Did the log carry any judge line at all? ``False`` means no judge was configured.
    configured: bool
    #: Calls that reached the transport (an errored call still counts).
    calls: int
    #: Calibrated verdicts actually produced.
    verdicts: int
    #: The startup smoke was seen failing / passing.
    smoke_failed: bool
    smoke_alive: bool

    @property
    def unavailable(self) -> bool | None:
        """``True`` when a configured judge never answered, ``False`` when it did, else ``None``.

        A judge that answered even once is available: the verdict is "did this trial have a
        working judge", not "was it perfectly reliable".
        """
        if not self.configured:
            return None
        return self.verdicts == 0

    @property
    def answer(self) -> str:
        """One word for a results table: ``alive`` / ``unavailable`` / ``off``."""
        verdict = self.unavailable
        if verdict is None:
            return "off"
        return "unavailable" if verdict else "alive"


def classify(text: str) -> JudgeHealth:
    """Read one debug log's verdict on its own judge.

    ``calls`` is summed over every counters line, so a session that respawned is not
    under-counted. When the counters line is absent entirely (a build older than #454, or a run
    cut short) the smoke lines are the only signal, and a failed smoke with no verdicts is still
    an unavailable judge -- the transport was configured, it was probed, and it did not answer.
    """
    configured = False
    calls = 0
    verdicts = 0
    counters_seen = False
    smoke_failed = False
    smoke_alive = False
    for line in text.splitlines():
        if HUNCH_LINE not in line:
            continue
        configured = True
        if SMOKE_ALIVE in line:
            smoke_alive = True
        if SMOKE_FAILED in line:
            smoke_failed = True
        match = COUNTERS.search(line)
        if match:
            counters_seen = True
            calls += int(match.group(1))
            verdicts += int(match.group(2))
    if counters_seen:
        # The counters are the authority; the smoke is corroboration only. A passing smoke still
        # implies a verdict, because the probe's own answer is counted.
        verdicts = max(verdicts, 1 if smoke_alive else 0)
    elif smoke_alive:
        verdicts = 1
    return JudgeHealth(
        configured=configured,
        calls=calls,
        verdicts=verdicts,
        smoke_failed=smoke_failed,
        smoke_alive=smoke_alive,
    )


@dataclass(frozen=True)
class Share:
    """How much of a cell had a working judge."""

    total: int
    alive: int
    unavailable: int
    off: int

    @property
    def judged_share(self) -> float:
        """Fraction of trials whose judge answered. A judge-off trial is not a working judge."""
        return self.alive / self.total if self.total else 0.0

    def line(self, label: str = "judge") -> str:
        """The one results line. Names the share FIRST, because that is the reading's caveat."""
        return (
            f"{label}: {self.alive}/{self.total} alive ({self.judged_share:.0%}), "
            f"{self.unavailable} unavailable, {self.off} off"
        )


def share(answers: "list[str | None]") -> Share:
    """Tally per-trial answers (``JudgeHealth.answer`` or ``judge_unavailable``) into a Share.

    Accepts both forms a result carries -- the ``alive``/``unavailable``/``off`` words and the
    three-valued boolean -- so a caller that read either field gets the same tally.
    """
    alive = unavailable = off = 0
    for answer in answers:
        if answer == "alive" or answer is False:
            alive += 1
        elif answer == "unavailable" or answer is True:
            unavailable += 1
        else:
            off += 1
    return Share(
        total=len(answers), alive=alive, unavailable=unavailable, off=off
    )


def _selftest() -> int:
    failures: list[str] = []

    def check(label: str, got: object, want: object) -> None:
        if got != want:
            failures.append(f"{label}: got {got!r}, want {want!r}")
        else:
            print(f"ok   {label}: {got!r}")

    # The shape 73 of the 112 trials actually logged: smoke failed, called, always erred.
    dead = classify(
        "[hunch] spawn: pid=69 transport=library seq=1\n"
        "[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE -- no calibrated verdict\n"
        "[hunch] judge counters: calls=3 verdicts=0 seq=6\n"
    )
    check("dead: unavailable", dead.unavailable, True)
    check("dead: answer", dead.answer, "unavailable")
    check("dead: calls", dead.calls, 3)

    alive = classify(
        "[hunch] startup smoke: judge AVAILABLE (one round-trip, 400 ms)\n"
        "[hunch] judge counters: calls=2 verdicts=2\n"
    )
    check("alive: available", alive.unavailable, False)
    check("alive: answer", alive.answer, "alive")

    off = classify("2026-01-01 [DEBUG] tool withheld: WebSearch\n")
    check("off: no judge line is not unavailable", off.unavailable, None)
    check("off: answer", off.answer, "off")

    # A failed smoke with no counters line at all is still unavailable: configured, probed, no answer.
    uncounted = classify("[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE\n")
    check("failed smoke, no counters: unavailable", uncounted.unavailable, True)

    # Summed over respawns, never last-wins.
    respawned = classify(
        "[hunch] judge counters: calls=1 verdicts=0\n"
        "[hunch] judge counters: calls=2 verdicts=3\n"
    )
    check("respawn: calls summed", respawned.calls, 3)
    check("respawn: verdicts summed", respawned.verdicts, 3)
    check("respawn: any verdict means alive", respawned.unavailable, False)

    # One verdict among many calls is alive: the question is whether the judge worked at all.
    flaky = classify("[hunch] judge counters: calls=9 verdicts=1\n")
    check("flaky: still alive", flaky.answer, "alive")

    # The cell-level share. Judge-off must NOT count as judged, or an arm that never configured a
    # judge would report a healthy 100% and the caveat would vanish.
    tally = share(["unavailable", "alive", "off", "off"])
    check("share: total", tally.total, 4)
    check("share: alive", tally.alive, 1)
    check("share: unavailable", tally.unavailable, 1)
    check("share: off stays off", tally.off, 2)
    check("share: judged share excludes off", round(tally.judged_share, 4), 0.25)
    check(
        "share: line names the share first",
        tally.line("speed-new-g0"),
        "speed-new-g0: 1/4 alive (25%), 1 unavailable, 2 off",
    )

    # The same tally from the boolean form a reading of `judge_unavailable` would give.
    from_booleans = share([True, False, None, None])
    check("share: boolean form agrees", from_booleans.line("x"), tally.line("x"))

    # An empty cell must not divide by zero mid-report.
    check("share: empty total", share([]).judged_share, 0.0)

    if failures:
        print(f"\n{len(failures)} FAILURE(S)")
        for failure in failures:
            print(f"FAIL  {failure}")
        return 1
    print("\nall judge-health assertions passed")
    return 0


def _report(paths: list[str], require: float) -> int:
    """Print the share for one or more trial directories, and gate on it.

    Usage: ``judge_health.py report <trial-dir>...`` or ``judge_health.py gate <trial-dir>...``.

    A trial dir is harbor's own layout (``<trial>/`` holding ``result.json`` and ``agent/``).
    ``report`` always exits 0: it is a reading. ``gate`` exits 1 when the alive share is below
    ``require``, and is the check that must pass BEFORE an A/B is trusted -- a cell whose judge
    was dead measures the arm without the judge, not the arm.

    The sink is read for the same reason the adapter reads it: the child's stderr is nulled, so
    the debug file is the only surviving witness.
    """
    answers: list[str] = []
    for raw in paths:
        trial = Path(raw)
        # harbor's own layout: <trial>/agent/<sink>. The name is duplicated from the adapter
        # (DEBUG_LOG_PATH) on purpose -- this module stays importable with no harbor on the path.
        sink = trial / "agent" / "jack-debug.log"
        try:
            answers.append(classify(sink.read_text(errors="replace")).answer)
        except OSError:
            answers.append("off")
    tally = share(answers)
    print(tally.line())
    if tally.unavailable:
        print(f"unavailable share: {tally.unavailable}/{tally.total}")
    verdict = tally.judged_share >= require
    print(
        f"judge-alive gate: {tally.judged_share:.0%} alive, "
        f"{'meets' if verdict else 'BELOW'} the required {require:.0%}"
    )
    return 0 if verdict else 1


def _cells(jobs_dir: str, cells: list[str], require: float) -> int:
    """Print the judge-up share for each cell of a jobs dir, the way the analysis columns a run.

    Usage: ``judge_health.py cells <jobs-dir> [cell...]``. A cell is a directory of trials
    (``<jobs-dir>/<cell>/<trial>/agent/...``) -- the layout ``analyze.py`` iterates -- so the share
    lands beside the columns it qualifies, rather than in a separate reading someone must remember
    to run. Cells named on the command line are used as given (an arm that has not run yet still
    reports ``0/0``); with none named, every subdirectory of the jobs dir is a cell.

    Every cell is printed, including an empty one: the interesting failure is a cell that ran with
    its judge dead and otherwise looks completely normal. ``--require`` gates the RUN -- one cell
    under requirement fails the run, because an A/B is only as judge-alive as its worst arm.
    """
    root = Path(jobs_dir)
    if not root.is_dir():
        print(f"no such jobs dir: {jobs_dir}")
        return 1
    if not cells:
        cells = sorted(entry.name for entry in root.iterdir() if entry.is_dir())
    worst = 1.0
    if not cells:
        # No cell measured at all is not a pass: an empty jobs dir proves nothing.
        print("  (no cells)")
        worst = 0.0
    for cell in cells:
        sinks = sorted((root / cell).glob("*/agent/jack-debug.log"))
        answers: list[str] = []
        for sink in sinks:
            answers.append(classify(sink.read_text(errors="replace")).answer)
        tally = share(answers)
        worst = min(worst, tally.judged_share)
        print(f"  {cell:34s} {tally.line(label='judge')}")
    verdict = worst >= require
    print(
        f"\njudge-alive gate: worst cell {worst:.0%} alive, "
        f"{'meets' if verdict else 'BELOW'} the required {require:.0%}"
    )
    return 0 if verdict else 1


if __name__ == "__main__":
    import sys

    args = sys.argv[1:]
    if not args or args[0] == "selftest":
        raise SystemExit(_selftest())
    if args[0] == "cells":
        rest = args[1:]
        require = 1.0
        if "--require" in rest:
            at = rest.index("--require")
            require = float(rest[at + 1])
            rest = rest[:at] + rest[at + 2 :]
        if not rest:
            print(__doc__)
            raise SystemExit(2)
        raise SystemExit(_cells(rest[0], rest[1:], require))
    if args[0] in ("report", "gate"):
        rest = args[1:]
        require = 1.0
        if "--require" in rest:
            at = rest.index("--require")
            require = float(rest[at + 1])
            rest = rest[:at] + rest[at + 2 :]
        code = _report(rest, require)
        raise SystemExit(0 if args[0] == "report" else code)
    print(__doc__)
    raise SystemExit(2)
