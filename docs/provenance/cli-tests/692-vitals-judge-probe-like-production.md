# Provenance — cli-tests — the `judge-off-host` probe judges like production (#692)

Observation-backed provenance for #692. No reference execution was performed for any row.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **The `judge-off-host` FAIL evidence names the blocks, the forced `tool_use`'s bounded `input` and the `stop_reason`, never a raw body slice.** `describe_content_blocks` renders `blocks [<types>]`, each `tool_use`'s name with its `input` object values (string values quoted, each truncated to 40 chars with an ellipsis) and the reply's `stop_reason` (`absent` when missing); `render_bounded_value` bounds every value so a long string cannot rebuild the dump the summary replaces. `first_line`'s 200-char slice landed inside the `thinking` block and could never show the `tool_use` that followed it. | Read of `crates/jack-cli/src/vitals.rs`: `main_route_answer_problem` → `describe_content_blocks` → `render_bounded_value`. Graded by `vitals::tests::a_main_route_fail_evidence_summarises_the_blocks_and_input_keys` and `vitals::tests::a_main_route_fail_evidence_renders_bounded_input_values_and_the_stop_reason` (RED on `origin/main` 59eeaa5a4: the evidence carried `input keys [vitals, vitals_note]` and no value and no `stop_reason`; GREEN with the fix). | — (no reference page) | loopback HTTP stubs in `crates/jack-cli/src/vitals.rs` (unit test module) |
| 2026-12-21 | **The probe judges like production: the shared `parse_tool_answers` parser, a number under the REQUESTED check id (`vitals-canary`), and ONE retry on an unusable reply before FAIL.** `main_route_answer_problem` returns `None` only when `jack_dynmem::parse_tool_answers` carries a number in `0..=1` under every id in `wanted`; a wrong-key number (`{"vitals":0.9}`), a string-encoded number and a nested object are all FAILs, never a false PASS. On an unusable reply the probe re-asks the same request once: a good retry PASSes and says `retried once after an unusable reply (...)`, a second unusable reply FAILs with `(retried once after: ...)`, and a usable first answer costs no retry. | Read of `crates/jack-cli/src/vitals.rs`: `check_judge_with` → `main_route_answer_problem` → `jack_dynmem::parse_tool_answers` (`crates/jack-dynmem/src/judge.rs`), the same call the live `judge_yes_no_outcome` path makes. Graded by `vitals::tests::a_main_route_answer_under_the_wrong_key_fails` and `vitals::tests::a_main_route_probe_retries_an_unusable_reply_once_and_says_so` (RED on `origin/main` 59eeaa5a4: the probe asked once and FAILed where the retry answered; GREEN with the fix, the stub's request counter asserting exactly 2 for a retried FAIL and 1 for a first-answer PASS). | — (no reference page) | loopback HTTP stubs (`main_route_stub`, `main_route_stub_seq`) in `crates/jack-cli/src/vitals.rs` |

**Observed.** A canned HTTP 200 Messages reply shaped like the issue's captured gateway probes
(`content: [{thinking}, {tool_use name:"answer_checks" input:{...}}]`, `stop_reason:"tool_use"`)
is parsed by the probe through the shared production parser and drives the check to PASS or FAIL as
the input carries the requested id or not.

**Unobserved.** The real 1214 gateway at the reported address was not contacted from this build:
the probe's own reply shapes are exercised through a local stub, and why the model files its number
under a wrong key is not something this repo controls. **Non-coverage:** the non-main-route
`/v1/judge` path is unchanged; this fragment scopes the `judge-off-host` main-route probe only.
