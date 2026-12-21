# #692: `judge-off-host` FAILs on a 200 because the route files its number under another key

## Observed

`jack vitals` on the installed `jack 0.2.4730` (`631e6582`) intermittently FAILed `judge-off-host`
with `... answered HTTP 200 but its reply carries no usable forced tool_use answer: {body}`. 2 of 6
`jack vitals --json` runs, 7 of 12 on a longer loop, and 12 of 30 direct gateway probes.

Probing the gateway directly at `POST http://172.30.40.9:9510/v1/messages` with the exact
`main_route_request_body` shape (forced `tool_choice` on `answer_checks`, a single `vitals-canary`
number property) returned, on every call, HTTP 200 `application/json`, `stop_reason: tool_use`, and
a `tool_use` block named `answer_checks` — so neither "the route ignores the forced tool_choice"
nor "an empty reply / empty stream" was the cause. What varied was the `input` object:

```
input={"vitals_checks": "0.1"}          input={"vitals": 0.05}
input={"vitals": "0.05"}                input={"vitals_placeholder": "0.5"}
input={"vitals": {"vitals-canary": 0.05}}   input={"vitals_confidence": "0.8"}
input={"vitals": 0.9}
```

Only a JSON **number in `0..=1`** under a key survives `parse_tool_answers`
(`crates/jack-dynmem/src/judge.rs:383-404`); a wrong key, a string-encoded number or a nested
object none does. `wanted` was never checked: the probe asked for `vitals-canary`, the route
answered a number under `vitals`, and the probe PASSed — while the live judge path, which reads the
verdict back **by id**, got no verdict at all.

The FAIL evidence could not show any of this: it was `first_line(body)`, the first 200 raw
characters (`crates/jack-cli/src/vitals.rs:4789-4798`), which land inside the `thinking` block and
stop before the `tool_use` block that follows it.

## Fix

* `check_judge_with` now passes the check ids this probe asked for into `main_route_answer_problem`
  (`crates/jack-cli/src/vitals.rs`), which returns `None` only when `parse_tool_answers` carries a
  number under **every** wanted id — the same lookup the live judge does.
* Its FAIL reason names the wanted id and describes the reply structurally:
  `blocks [thinking, tool_use]; tool_use \`answer_checks\` input keys [vitals_placeholder]`
  (`describe_content_blocks`), instead of a raw body dump that stops inside the reasoning.

## Verified

RED first, on the Jetson: both new tests fail against `origin/main` and pass with the fix —
`a_main_route_answer_under_the_wrong_key_fails` (a `{"vitals":0.9}` answer made the probe PASS) and
`a_main_route_fail_evidence_summarises_the_blocks_and_input_keys` (the evidence was the raw body,
no `vitals_placeholder`, no block types).
