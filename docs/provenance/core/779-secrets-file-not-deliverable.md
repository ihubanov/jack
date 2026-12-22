# Provenance — core — a secrets file the brief forbade reading is not a deliverable (#779)

**Jack's own design, established by reading this tree and a real transcript.** Row 1 is the defect
as the code has it; row 2 is the behavior this branch gives it, graded by the tests named alongside.

The evidence is the operator's own tg-setup session
(`~/.jack/projects/…-TG/9c86a911-…jsonl`, 2026-12-22). A read-only web-research helper was briefed
"do not read the project's `info.txt` (it holds secrets)" (row 1487, 06:26:31Z). Its report (row
1458, 06:05Z) restated that prohibition. The (A) verification check then blocked with *"the task
names this output artifact — info.txt — and the run never exercised it. Serving it and fetching it
is the task's own check"*, which is wrong for a file the brief had just marked not-to-be-read.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | **Any `name.ext` word in the task statement becomes an `Artifact` criterion, with no verb test at all.** `extract_artifacts` split on whitespace/punctuation and kept every token whose extension was on a known list, so `info.txt` qualified equally from "write it to `info.txt`" and from "do not read `info.txt`". `unexercised_end_state` then reported the criterion `Unattempted` — the helper never read the file, by design — and blocked with "serving it and fetching it is the task's own check, not the sub-goal you were fixing". The run was correct and spent rounds arguing a point that was never a deliverable. | `extract_artifacts` at `verify.rs:952-981` before this change: no read/output verb in the condition, only `known && !found.contains`. The block text is `verify.rs:855-859`. RED: `verify::tests::a_path_the_brief_forbids_reading_is_not_an_artifact` failed with `got [Artifact { name: "info.txt" }]`. | — | — (test-only) |
| 2026-12-22 | **A name the statement forbids reading yields no artifact criterion.** `mentioned_as_output` requires at least one occurrence of the token not to sit under a prohibition, and `forbids_reading` tests the clause running up to the occurrence — clause-bounded on `\n ; , . ( )` — for a negation (`not`, `don't`, `dont`, `never`, `avoid`, `no`) within three words of a read verb (`read`, `touch`, `open`, `cat`, `consult`). One allowed occurrence is enough, so a name stated twice — "do not read X, write X" — stays a deliverable, and an output brokered after the comma of a prohibition is unaffected. The direction stays narrow in this module's usual way: a mention that is not clearly negated is still an artifact. | Graded by `verify::tests::a_path_the_brief_forbids_reading_is_not_an_artifact` (the transcript brief yields no `info.txt` criterion, and "do not read X (it holds secrets), write the report to out.md" yields exactly `out.md`), with the existing `a_bare_artifact_name_is_recognised`, `an_artifact_ending_the_sentence_is_still_recognised` and `a_missing_artifact_is_blocked_and_a_touched_one_is_not` kept green as the controls. | — | — (test-only) |
