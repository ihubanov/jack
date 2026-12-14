# #290: the deadline-steer stubs still routed the judge by path alone

## Observed

The #278 change moved the stop-axis judge onto the session's own base URL, so it arrives
as an ordinary `POST /v1/messages` carrying `answer_checks` in the body. On `by-jack/283-stub-sweep`
three indexed stubs were still answering it by path only:

- `crates/jack-cli/tests/deadline_steer_606.rs:180`
- `crates/jack-cli/tests/deadline_steer_606_held.rs:181`
- `crates/jack-cli/tests/repeat_nudge_680.rs:168`

`common::is_judge_request` matches `/v1/judge` **or** `answer_checks`, and the second half can only
ever fire on text that contains the body. These three sites passed `&path` alone, so the body half
was unreachable and a judge request fell through to the scripted turn arm.

## Why that is the failure, not a coincidence

Each of these stubs indexes its script by model-call number (`match i`, `n.fetch_add`). A judge that
takes an index fires every later scripted answer one turn early, so the graded turn indexes
(`bodies[1]`, `steered() == vec![2]`) assert against the wrong body. That is the reported symptom:
`deadline_steer_606`'s `the_switch_fires_the_deliver_steer_through_the_shipped_binary` FAILED while
the product code it measures was unchanged by this branch.

The stub comments already stated the rule they were breaking — "answered here and NOT counted, for
the same reason a `GET` is: the script is indexed by model-call number". The routing test simply no
longer recognised the request it was meant to catch.

## Fix

Pass the path and the body together at all three sites, matching what `vitals.rs` and
`roster_794.rs` already do:

```
common::is_judge_request(format!("{path}\n{}", String::from_utf8_lossy(&body)))
```

`body` is `Vec<u8>` in each of the three `read_request` helpers, so the lossy conversion is safe.

The two remaining `is_judge_request(&path)` callers (`killed_tail_661`, `memory_cuelless_bound_707`)
parse the request line only and never hold a body, so the body is not passed there; they are touched
only to hand the helper straight to `is_some_and` instead of wrapping it in a redundant closure.

## The sweep missed the sites that CAPTURE requests

The first pass above fixed stubs that *answered* the judge wrongly. It missed the other class: a stub
that records every body and indexes it. Those fail differently — the judge body is counted as a model
turn, so the script shifts and the capture index points at the wrong body — but for the same reason.

And the sentence above about `memory_cuelless_bound_707` was wrong: it does hold the body.
`read_request_body` returns the whole request (headers and body). It then threw the body away,
keeping only the request line, so the `answer_checks` half of the helper was unreachable there. CI
reported it as `an_over_budget_cue_less_request_is_sent_whole_until_the_switch_caps_it`, failing on
`the control request carries the seeded round markers` — `controller_bodies.last()` had picked up a
judge body.

Two sites, both recording by index:

- `crates/jack-cli/tests/memory_cuelless_bound_707.rs:153` — the predicate now takes the whole
  request, no request-line parsing.
- `crates/jack-cli/tests/scratch_cleanup_604.rs:129` — path-only, and it `rows.push`es the body then
  drives the scripted arm off `rows.len() - 1`. The judge branch has to fire *before* the push or it
  becomes row 0 and the dispatch turn is never served. It had no `mod common`; one is added.

## The sweep method

Grepping the answer path alone is not enough. The capture path is
`grep -E '\.push\(|\[[0-9]+\]|\.first\(\)|\.last\(\)|\.nth\('` over the tests, then, for each hit,
whether the judge branch sits above the push. The remaining path-only predicates
(`cache_ledger_680`, `headless_mode_781`, `print_stream_json_529`, `result_frame_678`) do not index
the bodies they record — `cache_ledger_680`'s `.first()` reads a ledger row, not a request — so they
are correct as they stand and are left alone.


## The third class: a guard keyed on the BODY SHAPE

`monitor_in_print_467.rs` did have a judge branch and did read the body — and it still missed. Its
predicate was:

```rust
if body.trim_start().starts_with('{') && !body.contains("\"messages\"") {
```

That is the pre-#278 picture: judge JSON, model SSE. Since #278 the judge rides the main route, so the
judge request *is* an ordinary `POST /v1/messages` carrying its own `messages` array — it satisfies the
shape test for a model turn and falls through to the recording arm. Both tests went red at
`5366c772d` on exactly that: `:274` "the relay request does not carry the script's output
(MONITOR-DONE-467)" and `:333` "no lead request carries the early line (EARLY-467)" — a judge in the
lead log shifts the script, the consult takes `monitor_turn`, and the model's first real request gets
`FIRST_ANSWER`, which carries no `tool_use`, so no monitor is ever armed.

The discriminator is the **forced tool name**, never the shape and never the path:

```rust
if text.contains("answer_checks") || text.contains("/v1/judge") {
```

`text` here is the whole raw request, so both halves are reachable. A lead turn never carries
`answer_checks`; the `/v1/judge` arm stays for an explicitly configured judge URL.

**Eight sites, in three shapes.** Found by grepping the shape, not the path:

*the shape test on the body* (`grep -rn "starts_with('{')"` / `starts_with(b\"{\")`):

- `crates/jack-cli/tests/monitor_in_print_467.rs:165`
- `crates/jack-cli/tests/skip_verified_696.rs:225`
- `crates/jack-cli/tests/reasoning_thinking_setting_640.rs:107`
- `crates/jack-cli/tests/report_restart_383.rs:169`
- `crates/jack-cli/tests/think_budget_661.rs:169`
- `crates/jack-cli/tests/think_adaptive_language_680.rs:135`

*the helper called with the request LINE only* — the body half is then unreachable:

- `crates/jack-cli/tests/prefix_cache_661.rs:254`
- `crates/jack-cli/tests/killed_tail_661.rs:84`

Each of the three classes is one rule seen from a different angle: **the judge is identified by
`answer_checks` in the whole request, always.** The line-only calls are the quietest of the three — the
judge branch is there and looks correct, so a review of the predicate passes; only the argument is
narrowed.

**The generalised lesson.** "Is it JSON" is a shape proxy for a fact that moved. Any stub guard written
before #278 that still passes today is passing because its body happened to be SSE-only, not because
the guard is right. The `head`-only call sites pass for the same reason in reverse: the line test still
matches an explicit `/v1/judge` URL, so they only break once a run relies on the main route.

## Also in this branch

`needless_borrows_for_generic_args` at eleven sites passing `&String::from_utf8_lossy(..)` or
`&format!(..)` to a helper that takes `impl AsRef<str>`; the outer borrow is dropped, the inner ones
stay.

## The fourth class: the body slice itself was unreachable

`tui_pty.rs`'s predicate did everything right — it read the body and tested for `answer_checks` —
and still never matched, because the body it read was always empty:

```rust
let body = raw
    .windows(2)              // TWO-wide window …
    .position(|w| w == b"\r\n\r\n")   // … compared against a FOUR-byte literal
    .map_or(&[][..], |i| &raw[i + 4..]);
```

A two-wide window can never equal a four-byte slice, so `position` always returned `None` and the
slice was always `&[]`. Instrumenting `serve_seq` to log every request proved it: all three requests
of one `gate211` run were classified `MODEL`, and the two carrying `answer_checks` were among them —
so they consumed script bodies.

The symptom is the one this file keeps describing, seen from underneath: `gate211` panics
`trial 0 never finished` while the grid shows `LATE893_TRIAL_1_REPORT` — the first prompt rendered
the *second* trial's body, because the boot judge request ate `bodies[0]`. The turn then never
reaches the state the gate cancels against, and the later rows in the file hang behind the 45-minute
job ceiling.

Fix: `find_bytes(raw, b"\r\n\r\n")`, the helper already in the file, which sizes the window to the
needle. This is not a copy of the `windows(4)` spelling used elsewhere — both are correct; the defect
was the width argument, so the helper is the form that cannot get it wrong again.

Only this one site held the bug. Line 178's `windows(2)` is right: it searches for `b"\r\n"`, two
bytes. Every other `\r\n\r\n` site in the tests already passes `4` or a `find`/`find_bytes` helper.

## Verified

`cargo clippy -p jack-cli --all-targets --features live-transport -- -D warnings` and the steer test
run on the Jetson under `one-at-a-time` alone.
