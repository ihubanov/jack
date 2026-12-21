# Provenance — core — #729: the Explore gate decides on a requested WRITE, not on review vocabulary

**Observation.** `read_only_dispatch_refusal` (`crates/jack-core/src/agents.rs`) refused a `Explore`
spawn when `!asks_for_change(&spec.prompt) && classify_specialist(&spec.prompt) != Specialist::Plan`
was false — i.e. when EITHER `asks_for_change` was true OR `classify_specialist` returned
`Specialist::Plan`. Both judges were vocabulary scanners with no notion of the sentence's
grammatical role, so a pure read-and-report brief tripped them on words that names a change, a
deliverable, or even a prohibition:

| Brief (an excerpt) | Tripping classifier | Exact token | Why |
|---|---|---|---|
| `Review the diff since commit de9f59532 and report findings as text; do not edit anything.` | BOTH | `commit` | `asks_for_change` (WRITE_VERBS, bare stem); `classify_specialist` → `asks_for_deliverable` WORDS `commit` → Plan |
| `Review this patch and report findings as text; do not edit anything.` | BOTH | `patch` | WRITE_VERBS `patch`; deliverable WORDS `patch` |
| `Review the branch by-jack/729-review and report findings as text; do not make changes.` | `classify_specialist` only | `branch` | `asks_for_deliverable` WORDS `branch` → Plan; `asks_for_change` false |
| `Read the change and report findings, with the smallest fix for each. Do not edit anything.` | `classify_specialist` only | `fix` | `ordered_verb_matches` IMPLEMENTATION `fix` → Plan |
| `Review the diff and report findings by severity; do not write any files.` | `asks_for_change` only | `write` | WRITE_VERBS `write` inside the prohibition `do not write` |
| `Read crates/x.rs and report findings. Suggest an update to the docs if needed.` | `asks_for_change` only | `update` | WRITE_VERBS `update` as a noun (`an update`) |
| `read the config and report findings without modifying anything` | `asks_for_change` only | `modifying` | `ordered_verb_matches` stem `modify` + `ing` inside `without modifying` |
| `Review the branch and report findings. Mention any missing update to the docs.` | BOTH | `branch`, `update` | deliverable `branch` → Plan AND WRITE_VERBS `update` |

Tokenizer: `dispatch::words` splits on any char that is neither alphanumeric nor `-`, lowercased.
`crates/x.rs` → `crates`, `x`, `rs` — no hit. `read-only` stays ONE token, so it never yields
`read` or `only`. `by-jack/729-review` → `by-jack`, `729-review`. `de9f59532` is one token. The
`-ing` forms (`modifying`, `fixing`) match because `ordered_verb_matches` accepts `<stem>` or
`<stem>ing`. No path token ever tripped either judge; the tripping tokens were always a verb stem
or a deliverable noun.

Reproduced on `origin/main` `de9f59532` by porting both judges to a script and running the twelve
read-only briefs through them: 9 of 12 REFUSED. The minimal shape from the issue
(`Read crates/x.rs and y.rs and report findings as text; do not edit anything.`) passes because it
happens to contain none of the vocabulary; the review-brief shape (review / findings / report)
does not.

**Fix shape.** The gate is now the single judge
`if !asks_for_change(&spec.prompt) { return None; }` — the `classify_specialist == Plan` half is
gone. `asks_for_change` now counts a write word only when it is in **request position** in its own
clause (`in_request_position`, `clause_words`): it opens the clause (`Edit …`, `create a peer`),
follows a request lead-in (`to`, `please`, `then`, `and`, `should`, …), or is a deliverable
(`commit`, `push`, `mr`, `branch`, `merge request`, `snapshot gate`) after a creation determiner
(`a`, `an`, `one`, `new`, …). Two vetoes keep the read-only direction: a **negator** among the two
tokens before it in the same clause (`do not edit`, `without modifying`, `no changes`), and `to`
after a question word (`how to update`). The implementation verbs `classify_specialist` used to
contribute (`implement`, `add`, `fix`, `refactor`, `build`) are folded into the request-position
list, so #601's "create a WireGuard peer" (and "fix the failing pty test and open an MR") is still
refused. The refusal message now offers **two routes the caller can take**: re-issue the SAME brief
with the write-capable `subagent_type` (from the allowlist), OR keep `"Explore"` and re-issue a
read-only brief that names no write.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **A read-only review brief is accepted by `Explore`.** RED on `origin/main` `de9f59532` sources plus the three new test rows: `a_read_only_review_brief_is_not_refused` panicked at `agents.rs` — `#729: Explore must ACCEPT the read-only brief 'Review the branch by-jack/729-review and report findings as text; do not make changes.', got Some("this Agent call was NOT run: \`subagent_type="Explore"\` is a READ-ONLY agent …")`; `a_write_brief_naming_a_file_is_still_refused` panicked `#729: 'Edit crates/x.rs' asks for a write`; `the_refusal_names_a_route_the_caller_can_take` panicked `the refusal offers more than one way through: <pre-fix message>` — `test result: FAILED. 4 passed; 3 failed; 0 ignored; 2048 filtered out`, exit 101. GREEN after the fix: 7 passed; 0 failed, exit 0; `cargo clippy -p jack-core --all-targets` exit 0; `rustfmt --check` exit 0 on `crates/jack-core/src/agents.rs`. | `crates/jack-core/src/agents.rs` (`read_only_dispatch_refusal`, `asks_for_change`, `in_request_position`, `clause_words`, tests `a_read_only_review_brief_is_not_refused`, `a_write_brief_naming_a_file_is_still_refused`, `the_refusal_names_a_route_the_caller_can_take`, `asks_for_change_reads_ordered_verbs_only`); Jetson run `~/Documents/tmp/729-logs/{red,green,rerun}.log` | `docs/spec/agents/skills-subagents-teams.md` | `crates/jack-core/src/agents.rs` (test module, `#729` rows) |
| 2026-12-21 | **A write brief naming a file is still refused for `Explore`, and the refusal names a route.** The positive rows pin that the gate did not go slack: `Edit crates/jack-core/src/agents.rs to add the gate, then commit and push.`, `Edit crates/x.rs`, `In crates/x.rs, add a gate.`, `create a WireGuard peer over SSH and add it to the config`, `fix the failing pty test and open an MR`, `implement the fix and open an MR`, `modify the config and push it`, `Please commit the change and push the branch`, `Read the file. Then update the docs.`, `read the diff; write the new test`, and #390's reproduced "one MR with a snapshot gate" brief all still refuse, and the message contains `general-purpose` and `Two routes`. The five pre-existing gate tests (`the_dispatch_guard_refuses_a_create_brief_to_a_read_only_type`, `a_read_question_still_reaches_a_read_only_agent`, `the_dispatch_guard_still_fires_for_every_read_only_type`, …) still pass. | `crates/jack-core/src/agents.rs` (test module); `crates/jack-core/tests/dispatch_gate.rs`; `cargo test -p jack-core --lib -- <7 filters>` → 7 passed; 0 failed, exit 0; `cargo clippy -p jack-core --all-targets` → exit 0; `rustfmt --check crates/jack-core/src/agents.rs` → exit 0 | `docs/spec/agents/skills-subagents-teams.md` | `crates/jack-core/src/agents.rs` (test module, `#729` rows) |
