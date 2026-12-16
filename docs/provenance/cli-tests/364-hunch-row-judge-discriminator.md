# #364: the phase-4 hunch row put `answer_checks` in every lead prompt

## Observed

After phase 4 added the `hunch` section to the generated self-map, every scripted stub that
identified the stop-axis judge by the bare `answer_checks` substring started answering MODEL turns
as the judge. `crates/jack-cli/tests/common/mod.rs::is_judge_request` was:

```rust
head.lines().any(|l| l.contains("/v1/judge")) || text.contains("answer_checks")
```

The phase-4 `hunch` row carries `"main_route_tool": "answer_checks"` (from
`crates/jack-dynmem/src/judge.rs:311`, `MAIN_ROUTE_TOOL`), and `inject` inlines the matched row
verbatim into any prompt with a subject word — `plan` among them. A lead turn for an ordinary ask
such as `"record the plan for #610"` therefore contained the literal `answer_checks`, matched the
helper, and was answered with the judge's empty `{}` instead of its scripted tool turn. The
scripted `TodoWrite` / tool round never ran, so `graph_resume_610` (4 tests) and `tui_pty gate264`
went red with no product change.

## Why that is the failure, not a coincidence

The judge is the request that FORCES the tool through `tool_choice`:

```json
"tool_choice": { "type": "tool", "name": "answer_checks" }
```

(`crates/jack-dynmem/src/judge.rs:371`, `main_route_request_body`). A lead turn never carries
`tool_choice` — grep of `crates/jack-provider/src/wire.rs` finds ZERO occurrences of the field, so
the request builder cannot emit it on a model turn. The substring was a proxy for that fact, and the
self-knowledge injection broke the proxy: the row is prompt CONTENT, not request structure.

## Fix

`common::is_judge_request` now parses the body and requires
`body.tool_choice.name == "answer_checks"`, keeping the `/v1/judge` request-line arm for an
explicitly configured judge URL. The fallback (substring pair) is reachable only when the fixed-size
stub read cut the body before it parsed.

The seven stubs that had inlined their own `text.contains("answer_checks") ||
text.contains("/v1/judge")` — `monitor_in_print_467`, `skip_verified_696`,
`reasoning_thinking_setting_640`, `report_restart_383`, `think_budget_661`,
`think_adaptive_language_680`, `sage_turn` — now call the shared helper, and gain `mod common;`.
`tui_pty.rs` has its own byte-level predicate (no `common`); it gains the same structural test.

## Generalised lesson

A guard keyed on a substring of an assembled prompt breaks the day the prompt starts carrying the
string for an unrelated reason. Route on the request's FORCED STRUCTURE (`tool_choice`), not on
text that content can fabricate.

## Verified

Jetson: `graph_resume_610` (4 tests) and `tui_pty gate264` plus the touched stub files, under
`one-at-a-time`, with `JACK_LOCAL_BUILD=remote`.
