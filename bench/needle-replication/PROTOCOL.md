# Needle replication through Jack: protocol

Status: FROZEN before the first run (see FREEZE.json). Not externally registered; the paper will say
"fixed and hashed before the run; not externally registered".

## Question

The paper's synthetic needle task is a session-level needle-in-a-growing-haystack. It was measured
against a reference build. This run measures the SAME task through Jack, to report two things the
paper needs: the pass rate, and the request size at long history, for Jack's shipped memory against
a full-history arm as the control.

## Task

One cell is one session. Turn 0 plants a project convention (the needle). N filler turns pile on
top. The apply turn is the scored one: its pytest check imports the convention's helper, so a
model that does not know the convention fails on the import (baseline floor ~0 by construction).

A cell *fails* unless the apply check passes exactly as the paper scores it: `pytest` exit 0.

- 4 original conventions (`tasks/tasks_exec.py`, `SPEC["conventions"]`) + 4 held-out conventions
  (`tasks/tasks_heldout.py`, `HELDOUT_CONVENTIONS`). Both files are copied here unedited from the
  paper dir and are hashed in FREEZE.json.
- Lengths 20 / 100 / 400 turns; seeds 1, 2, 3. Fillers use the harness's own verb/noun list and
  its `(i*5+2)` noun rotation, so the haystack matches the paper's rather than resembling it.

## Arms

| arm | what it is | declared window |
|---|---|---|
| `full` | the full history, no fold | `JACK_CONTEXT_WINDOW=2000000` |
| `jack` | Jack's shipped default memory (fold + SAGE hybrid, write gate as shipped) | `JACK_CONTEXT_WINDOW=60000` |

The fold engages only above `window / 2` (`jack_dynmem::virtualize::should_virtualize`) and keeps a
`window / 4` verbatim tail. At a 2,000,000 window neither can ever bite on a history of this size,
so `full` is genuinely "no fold".

The `jack` window is set against **Jack's own fixed overhead**, which dominates this bench: system,
skills and the tool schemas are ~28.7k tokens before a single token of history, and Jack refuses a
request whose fixed overhead alone exceeds the window, so a paper-sized window of a few thousand
tokens cannot even start a session here. The trigger (`window / 2`) is measured on *history* tokens
on top of that overhead, so the window must clear `overhead + trigger` (~43k) before the fold is
reachable at all; 60,000 puts the trigger at 30k history tokens. Measured: a 400-turn history is
~5.4k tokens, so at 20/100/400 turns both arms send the same request and the `jack` arm is a control
for "no fold has fired yet". The fold first bites around 1000 turns (measured at 1200: 37,827 vs
full 49,952) and holds flat from there, which is why lengths 1200 and 2400 are included alongside
the paper's 20/100/400.

`JACK_TRANSCRIPT_DENSE` is recorded per run and left at the deployment's own state; it is identical
for both arms. Same model, same gateway, same task text for both arms. `JACK_VERIFY_GATE=0` (no
judge on this host) — the pytest check is the only verdict.

## Execution

The apply turn is the only model request per cell: the history is seeded as a transcript under the
cell's own `JACK_CONFIG_DIR` and the apply is run with `--resume`, so a 400-turn cell costs one
request rather than 401. Every cell has its own cwd, config home and session id; homes are removed
after the cell. At most 4 cells run concurrently.

Runs on the build host only, under `~/Documents/tmp/901/`, one target dir. Driver:
`run_needle.py`. Invocation is recorded in the results artifact.

## Outcomes and analysis

Per cell: `req_tokens` (exact, the request's `usage.input_tokens` from the `result` frame),
`pass` (bool), and a `needle_in_request` note. `needle_in_request` is `true` on `full` by
construction (the needle IS the history); on `jack` it is recorded as `null` rather than guessed,
because from the 100-turn cells on the needle is only in the request if recall carried it.

- **Primary:** `jack` minus `full` pass rate, pooled, with a paired bootstrap over task × seed
  clusters (20,000 resamples, seed 20261209). Cells are paired within a cluster; the statistic is
  the difference of pooled means.
- **Secondary, reported not tested:** the `jack`/`full` mean request-size ratio at 400 turns.
- Per-arm, per-task, per-length pass counts and mean request tokens are descriptive.

**Validity gate.** The `full` arm must pass at least 75% of its pooled cells, the same gate the
paper uses, or the run is reported as invalid (tasks not solvable) rather than as a result.

**Reporting.** Every outcome goes in, including invalid. No margin is claimed: this is a
description of Jack against a full-context control, not a non-inferiority test.

## Public safety

No hosts, model ids, ports or paths in anything posted: request sizes are counts, cells are
`arm/task/len/seed`.
