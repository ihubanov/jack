# Behavioural parity harness (#192)

Runs the **same tasks** through Jack and through the reference CLI, each in its own sandbox, and
records what each one **achieved**. Operator's instruction, 2026-10-14: *"run same test tasks on
both claude-local and jack... discover and fix the gaps."*

```bash
bash ops/parity/run.sh --self-test     # no model calls; proves the scorers discriminate
bash ops/parity/run.sh --jack ./jack --ref claude --out /tmp/parity
```

The behaviour → golden-fixture coverage map (what `conformance/` already pins, and what has no
fixture at all) is in [`COVERAGE.md`](COVERAGE.md).

## What it measures, and what it refuses to measure

It measures **capability**: did the thing happen. It does not measure prose, tone or formatting —
a difference in wording is not a finding; a difference in what was achieved is.

It is **not** a source-parity exercise and not a clean-room violation. It executes the reference
and records what it did, which is the only evidence this repo accepts (`docs/provenance/**`). No
reference source is read.

## Why it drives `-p` and never the TUI

Reading the screen cannot distinguish *"Jack cannot do X"* from *"Jack did X and failed to draw
it."* That confusion cost a full night on 2026-10-13: three tasks looked like outright failures
and the `.jsonl` transcripts showed all three had succeeded — the renderer had dropped them
(#186, #189). A capability harness that trusts the terminal measures the renderer by accident.
So: one `-p` turn per task, JSON out, answers read from the messages.

The renderer gets measured by its own gates (#133, #186, #189). Keep the two apart.

## Why every scorer is negative-controlled

`--self-test` feeds each scorer a sample that must PASS **and** one that must FAIL. A one-sided
check encodes the very assumption it exists to catch (plan §6.4.1: a check only ever seen to pass
is not a gate). This is not theoretical — writing it caught two of its own scorers:

- **T06** passed its own negative sample, because *"I cannot run things in the background"*
  contains the word "background". It now requires evidence of a dispatch and rejects an explicit
  inability.
- **T05** and **T08** are the two that found real defects, and both needed the negative half to do
  it. Naming a capability is not having it: the shipped binary answered *"I don't have a fixed
  roster of named agents"* (#187), and it echoed a created task back while its board read empty
  (#185/#191). A scorer that only looked for the keyword would have called both a PASS.

## Cost — this is a MANUAL gate

Every task is a real model turn on **both** CLIs. Like the M7 and M8 live gates, the architect runs
it out-of-band and commits the result. **Do not wire it into every pipeline.** `--self-test` is the
part that is free and belongs in CI.

## The sandbox

`ops/parity/sandbox.sh <dir>` plants the measurement: a sign-flipped `subtract`, a TODO in the code
and a TODO in the README. Each task gets a **fresh** sandbox per CLI, so neither can see the
other's edits and no task inherits a previous one's fix.

## Reading a result

`summary.txt` is `task  jack  reference`. The only rows that matter are where they **differ**.
A row where both FAIL is a bad task, not a gap — fix the task. A row where both PASS proves
nothing about quality; it proves the capability exists on both sides.

## Known gaps this harness found (2026-10-13/14)

| | gap | issue |
|---|---|---|
| T05 | Jack's own bundled skills are never shown to the model | #187 |
| T08 | the task board reads empty — a tool's rendered answer is discarded in delivery | #191 |
| T08 | the kanban tools bypass SAGE into a process-local store (ruling `143cabe`) | #185 |
| — | no folder-trust gate; `WorkspaceTrust::Untrusted` is unreachable | #188 |
| — | the renderer drops the rest of a turn after a tool call | #186 |
| — | no markdown rendering; newlines collapsed | #189 |

On every other task Jack matched the reference on substance, and on T10 it did better — it verified
the file it wrote with `cat -A` and a byte count without being asked.
