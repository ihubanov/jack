# Terminal-Bench 2.0 hold-out — 25 tasks

A task list that was **not** used to diagnose the losses recorded in the #595–#600 investigation, so
a pass rate measured on it cannot be a score on the tasks whose failures already shaped the fixes.

Dataset: `terminal-bench@2.0`, 89 tasks. The registry pins the dataset to
`laude-institute/terminal-bench-2` at commit `69671fbaac6d67a7ef0dfec016cc38a64ef7a77c`; the 89 task
directory names at that commit are exactly the 89 names in the registry (checked, not assumed).

## How the 25 were chosen

1. **The diagnostic set is 10 tasks — but only 9 of them come from the diagnosis itself.** Nine are
   named in the bodies and notes of the #595–#600 investigation, matched as whole task names against
   all 89 rather than by eyeballing:

   `bn-fit-modify`, `break-filter-js-from-html`, `build-pmars`, `circuit-fibsqrt`,
   `cobol-modernization`, `code-from-image`, `configure-git-webserver`,
   `financial-document-processor`, `fix-git`

   The tenth, `filter-js-from-html`, appears only in the standing per-cell results table, not in the
   analysis. It is excluded from the pool anyway: over-excluding can only make a hold-out stricter,
   so the tie is resolved against inclusion. 79 tasks remain.

2. **A stricter pool than that was available, so it was used.** Of those 79, **40 appear nowhere at
   all** in the investigation's full text — not in a body, not in any note (every paged fetch was a
   single page, so no note was missed). The remaining 39 are mentioned incidentally (the results
   table, an invalid-trial ledger) without being diagnosed. Selecting from the 40 makes "not used
   for diagnosis" true in the strongest sense available. The arithmetic closes exactly: 79 = 40 + 39.

3. **The 25 are a proportional stratified sample of those 40**, stratified on `difficulty` from each
   task's own `task.toml`, then on `category` within a difficulty. Allocation is largest-remainder,
   so the proportions are not hand-tuned. Within a stratum the pick is ordered by a fixed hash of
   the task name, which makes the selection **reproducible and not chosen to look winnable**.

   | | hold-out (25) | pool (40) |
   |---|---|---|
   | medium | 14 (56%) | 23 (57.5%) |
   | hard | 11 (44%) | 17 (42.5%) |

   The match on difficulty is the property that matters for a fair comparison: a hold-out skewed
   harder than the population would make any pass rate look like a regression that is really a
   sampling artefact.

4. **No task was dropped for being hard, slow, or unmeasurable on one host.** One exclusion class was
   considered and rejected: 13 tasks fail at `docker compose up` on the lab's macOS runner, on a
   credential-helper fault that stops the run before the agent starts. Excluding them would bake one
   host's Docker fault into the dataset definition — and the fault may be fixed later, at which point
   the exclusion would silently shrink the set for no reason. **None of the 13 is in this list
   anyway** (the overlap with the 40 is empty), so nothing turned on the decision.

## The 25

| task | category | difficulty | agent timeout |
|---|---|---|---|
| `build-cython-ext` | debugging | medium | 900 s |
| `fix-code-vulnerability` | security | hard | 1800 s |
| `gcode-to-text` | file-operations | medium | 900 s |
| `git-leak-recovery` | software-engineering | medium | 900 s |
| `headless-terminal` | software-engineering | medium | 900 s |
| `install-windows-3.11` | system-administration | hard | 3600 s |
| `make-mips-interpreter` | software-engineering | hard | 1800 s |
| `model-extraction-relu-logits` | mathematics | hard | 1200 s |
| `modernize-scientific-stack` | scientific-computing | medium | 600 s |
| `mteb-leaderboard` | data-science | medium | 900 s |
| `path-tracing-reverse` | software-engineering | hard | 1800 s |
| `polyglot-rust-c` | software-engineering | hard | 1800 s |
| `query-optimize` | data-science | medium | 900 s |
| `raman-fitting` | scientific-computing | medium | 900 s |
| `regex-log` | data-processing | medium | 900 s |
| `rstan-to-pystan` | data-science | medium | 1800 s |
| `sam-cell-seg` | data-science | hard | 7200 s |
| `sanitize-git-repo` | security | medium | 900 s |
| `schemelike-metacircular-eval` | software-engineering | medium | 900 s |
| `sparql-university` | data-querying | hard | 900 s |
| `sqlite-db-truncate` | debugging | medium | 900 s |
| `sqlite-with-gcov` | system-administration | medium | 900 s |
| `torch-pipeline-parallelism` | software-engineering | hard | 900 s |
| `torch-tensor-parallelism` | software-engineering | hard | 900 s |
| `train-fasttext` | model-training | hard | 3600 s |

Category counts are proportional to the pool and were not forced to cover every category: the pool
has 6 categories represented by a single task each, and they cannot all be represented in a 25-draw
without over-weighting them. `software-engineering` (8) and `data-science` (4) dominate the list
because they dominate the pool.

## The 15-task reserve

Drawn from the same 40 by the same rule, held back so a task that turns out to be unmeasurable on a
runner can be replaced **without** reaching into the incidental-mention 39:

`feal-linear-cryptanalysis`, `git-multibranch`, `gpt2-codegolf`, `hf-model-inference`,
`mcmc-sampling-stan`, `merge-diff-arc-agi-task`, `polyglot-c-py`, `portfolio-optimization`,
`regex-chess`, `reshard-c4-data`, `tune-mjcf`, `video-processing`, `vulnerable-secret`,
`winning-avg-corewars`, `write-compressor`

A replacement must come from the reserve, and any such swap must be recorded with its reason — a
hold-out that is quietly edited after a run is not a hold-out.

## Format

- `tasks.txt` — the contract: one task name per line, `#` comments and blank lines ignored.
- `tasks.json` — the same names as a JSON array, for readers that would rather not parse text.
- `holdout.json` — the 25 rows with their strata and agent timeouts, plus the 15-task reserve and the
  40-task pool.

A consumer expands each name into a repeated `--include-task-name` / `-i` argument against the pinned
dataset; no launcher script is shipped, because the list is the useful thing and a script would
hard-code one site's backend, credentials and concurrency.

## Reading results of this set

Read validity from the **top-level** `reward_valid` in `result.json` — it is not nested under
`verifier_result`, and `verifier_result` is `null` on a trial that never got a verdict (which is
exactly the shape the credential fault produces). A trial with `reward_valid` false must be counted
as **unmeasured**, never as a failure.

The 13 credential-fault tasks are worth re-checking rather than assuming a one-off: the fault
recurred in bursts during re-runs, and the same tasks failed each time. Re-running them unchanged is
expected to re-fail, so they are annotated here as host-unmeasurable rather than dropped from the
dataset definition.

## What this list does NOT claim

- It is a **hold-out against the diagnosis**, not against the fixes. The remedies from that
  investigation are already on `main`; this set measures whether they generalise, and it was never
  used to find them.
- 25 of 89 is a quarter of the suite. A difference of one or two tasks is inside normal TB2 trial
  variance, and the re-run ledgers show host faults alone costing 20–40% of trials — so any pass
  rate must be reported next to its unmeasured count.
- Selection is reproducible (`holdout.json`, hash order), but no run of this set has happened yet, so
  it carries no results.
