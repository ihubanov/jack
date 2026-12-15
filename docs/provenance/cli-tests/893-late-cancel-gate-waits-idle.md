# Provenance — cli-tests — the late-cancel gate must Esc a SETTLED pane (#893)

`gate211_a_cancel_after_the_turn_ended_is_a_no_op_and_the_pane_stays_live` asserts that an Esc
arriving after a turn has finished is a no-op. Its whole verdict rests on one thing being true when
the keystroke lands: the turn is already over. If it is not, the cancel is *legitimate*, the marker
is printed correctly, and the gate reds on a tree with nothing wrong with it.

The gate fired its Esc burst off the report TEXT appearing on the grid. That is a proxy, and under
load it is the wrong one — the text is painted well before the driver leaves its turn sub-loop, the
same drift `wait_idle` already exists for (#532, where a mode cycle issued at that moment opened a
dialog and lost its confirmation). On a contended runner the measurement therefore lands inside a
live turn about half the time. It is a race, not a hang: the job's `test` and `feature-tui` legs ran
past two hours and were cancelled rather than reporting, and identical reruns came back red once and
green once.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **The gate waits for a settled idle composer (`wait_idle`) before its Esc burst.** `wait_idle` blocks on the idle row (`^D exit`) in a SETTLED frame, so the turn sub-loop has returned and the burst provably starts after the end. The 40-Esc burst is kept — a single keystroke is one coin toss even from an idle pane, and extra Escs on already-idle frames cost nothing. | **Two identical runs, opposite verdicts:** the first parallel `tui_pty` run on the Jetson redded at trial 4 with `25/40` frames carrying the cancel marker (the burst reached back into a live turn), then the next run on the same tree and sha passed fully green with trials at `0/40`. **Isolation confirms it is load-dependent, not broken:** the gate alone with no load passes 3/3 in 13–30 s, while inside the full suite it takes over 60 s per test — the text-to-settle gap stretches exactly when the suite is parallel. **The branch does not touch the path:** `git diff --stat origin/main...HEAD` over `interactive.rs` and `tui_pty.rs` is empty, and `THE LATE CANCEL` is already present on main, so this is a pre-existing flake that reds any MR's CI rather than something introduced here. | — | — (`crates/jack-cli/tests/tui_pty.rs`) |
