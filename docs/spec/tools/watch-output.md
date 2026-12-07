# `WatchOutput` — when a watcher posts, and what terminal verdict wins (#845)

Status: **implemented** in `crates/jack-tools/src/watch_output.rs`; the notice row it renders is
`crates/jack-tui/src/notice.rs`. The model-facing contract (name, description, schema) is unchanged
by this page. What follows is Jack's own session-side behaviour: how often a watch may post, how a
terminal verdict is decided, and how its notices are drawn.

`WatchOutput` is a poller. It reads a log, a job's output or a command's output on an interval and
wakes the lead on news. Three rules keep a long watch readable.

## 1. A poll posts only on a CHANGE

Deduplication keys on the **last posted observation** — `(verdict, evidence)` — not on the previous
look. An unchanged poll therefore posts nothing, however many polls it spans.

The earlier rule re-posted any repeat that was exactly one look old, and refreshed its mark only on
a fresh report. Against a CI log whose newest line does not change between polls (`* Post Run
actions/checkout@v6`, unchanged for the length of the step) that is one identical notice per poll,
forever: the operator's session took ~12 identical blocks from one run.

The blip case the old grace existed to protect still works, because the key is the last *posted*
observation rather than "seen ever": `A, B, A` posts the second `A`, since it differs from the `B`
currently on the pane. Only a change posts, and only the newest thing posted is remembered.

- `Seen::report` — `watch_output.rs`; terminal verdicts bypass it, so a `done-*` is never swallowed.
- Tests: `ten_unchanged_looks_post_at_most_one_notice` (the issue's own 10× shape),
  `a_change_re_posts_even_when_the_earlier_text_returns`,
  `an_identical_verdict_is_posted_once_and_then_dropped`.

## 2. A run's own conclusion outranks the exit status

When the watched thing *states* its conclusion, that field decides the terminal verdict. The exit
status of the watching command is only an instrument for reading it, and a bad one — `gh run watch`
exits 1 on a run that succeeded, which told the operator's session `done-failure` about a green
release.

`stated_conclusion` reads the newest `conclusion=` / `Conclusion:` line in the window, accepting
the forms `gh` and `glab` print. A step's own conclusion is skipped (its line carries `step` and not
`run`), so a step's result cannot masquerade as the run's. With no conclusion stated, the exit
status speaks, as before.

- `Conclusion`, `stated_conclusion`, `command_end` — `watch_output.rs`.
- Tests: `a_runs_own_conclusion_outranks_the_exit_status` (both directions),
  `a_conclusion_is_read_in_the_forms_a_run_prints_it`, `with_no_conclusion_the_exit_status_speaks`.

## 3. A burst collapses onto one counted row

A progress window renders as a notice, and notices from one source share a row that counts instead
of stacking (`notice::source_key`, `grouped_line`). A watched background shell had no key — the
recognised forms covered a monitor's window and a sub-agent's window only — so its updates stacked a
full block each. `[background shell <id> ("<desc>") update]` now keys as `shell <id>`, matching the
sub-agent form one marker across.

The finish line keeps its own row: `update` is the non-terminal status, while `completed` and
`failed` are the state change carrying the outcome, so they are deliberately not keyed.

- `notice::source_key` — `notice.rs`.
- Test: `a_shell_updates_collapse_but_its_finish_does_not`.

## Non-coverage

The conclusion reader is a text scan of the watched output, not an API call: it holds only while
the command prints a conclusion field, and it reads the newest one rather than confirming the field
belongs to the run entity. A run that prints no conclusion falls back to exit status and inherits
exactly the defect in §2. Nothing here changes the judge, the fold, or the model-facing schema.
