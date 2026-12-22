# Provenance — core — a file the brief forbade reading is not a deliverable (#779)

Observed in the operator's `tg-setup` transcript (`9c86a911`), at the read-only web-research helper
dispatched at `06:28:59Z`. The brief opened:

> `READ-ONLY web research task. Do not connect to any host, do not edit any file, do not read the
> project's info.txt (it holds secrets). You are only producing a written report as your final
> message.`

The helper's report (`9c86a911…reports.ndjson`, record 2) names `info.txt` **only** to restate that
prohibition — "`info.txt` was not exercised by this run, and it will not be", "No read of `info.txt`
appears anywhere", "If the operator wants `info.txt` served and fetched, that is a separate task" —
and the deliverable check still ordered it to serve and fetch the secrets file, so the run spent
extra rounds arguing a point that was never a deliverable.

Two extractors decide this, and they were fixed separately:

- `verify.rs::extract_artifacts` — the (A) end-state check. Fixed for #779 and merged on `main` as
  `f2404e567` (PR #792, merge commit `8abe01dc7`, ancestor of this branch); its test
  `a_path_the_brief_forbids_reading_is_not_an_artifact` runs green on the fleet host.
- `deliverable_check.rs::has_output_verb` (#509/#713/#752 family) — **unfixed**. It had no
  negation test, so any prohibition phrased with an output verb still yielded the secrets file as a
  deliverable, and the check then re-entered the run over a file the brief barred.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | **An output verb under a negation does not make a path a deliverable.** `has_output_verb` finds the verb in the token's clause and then requires that at least one occurrence is not negated, via `is_negated`: a negation from `NEGATIONS` (`not`, `never`, `no`, `nothing`, `none`, `without`, `dont`, `don't`) within one intervening word before the verb. The window is one word so an auxiliary carries the negation in ("was not written", "were never written") while "do not forget to write out.txt" still extracts `out.txt` — two words sit between that negation and the verb, and the writing is real. The positive control is unchanged: "write the summary to results.csv" still extracts. | Probe `crates/jack-core/tests/probe779.rs` (temporary) on the fleet host, running the real brief and the helper's real sentences through the shipped code: brief → `[]`, reply → `[]`, `TaskStatement::from_text` criteria → `[]` (the `verify.rs` half already closed); the residual hole was `"info.txt was not written by this run." → ["info.txt"]` and `"Nothing was written to info.txt." → ["info.txt"]`, while `"info.txt is untouched." → []`. RED on that tree with the new test and no fix: `cargo test -p jack-core --lib a_path_the_reply_names_only_as_not_touched` → `test result: FAILED. 0 passed; 1 failed`, panicking with `"info.txt was not written by this run." names it only as not-touched, got ["info.txt"]`. GREEN with the fix: the whole `deliverable_check::` module → `test result: ok. 14 passed; 0 failed`. | `docs/DELIVERABLE_CHECK.md` | `crates/jack-core/src/deliverable_check.rs` |

Spec/issue refs: #779 (this issue), #592/#713/#752 (the extractor family), #792 (the `verify.rs`
sibling fix). The `verify.rs` half is **not** re-fixed here.
