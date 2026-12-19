# #381: the write-scope e2e stub routed the judge by path, so the gate was never reached

## Observed

`crates/jack-cli/tests/write_scope_381_e2e.rs` failed all three arms in the public pr-gate
`feature-gates` job (`cargo test -p jack-cli --features live-transport`), with the streamed stdout
holding only the `system/init` frame, one `assistant` text frame (`RESULT-FRAMES-381: done.`) and
the `result` frame at `num_turns: 1` — zero `tool_result` frames, and no file created in any arm.

The stub's judge guard was the path literal only:

```rust
if text.contains("/v1/judge") { /* answer {} and take no index */ }
```

That matches nothing on this tree. `#278` moved the stop-axis judge onto the **main route**: with no
judge URL named the verdict is forced through an `answer_checks` tool on `POST /v1/messages`
(`common::is_judge_request`). A logging stub pointed at the built binary recorded the sequence:

```
REQ POST #0 /v1/messages            tool_choice={"name": "answer_checks", "type": "tool"}   <- judge
REQ POST #1 /v1/messages?beta=true  tool_choice=null                                        <- the real lead turn
REQ POST #2 /v1/messages            tool_choice={"name": "answer_checks", "type": "tool"}   <- judge
```

The judge therefore took script index 0 and was handed the scripted `Write` SSE turn, while the
session's real first turn got `done_sse()`. The write-scope gate was never consulted at all — the
empty `tool_result` was a harness mis-route, not a gate that failed to ask.

## Why that is the failure, not a coincidence

The judge is the request that FORCES the tool through `tool_choice`; a lead turn never carries the
field (grep of `crates/jack-provider/src/wire.rs` finds zero occurrences). A path-only guard is a
proxy that broke the day the judge moved, and this stub was one of the few still carrying its own
inlined predicate instead of the shared helper — the exact trap `#364` documented.

## Fix

`mod common;` and `if common::is_judge_request(&text)` replace the path-only check, the same
discriminator the sibling live-transport stubs already use. No assertion changed: the gate's own
`write-scope` wording must still reach the tool result, nothing may land in the denied arms, and
`--add-write-dir` must still create the file.

## Verified

Jetson (`CARGO_TARGET_DIR=/home/sniffski/Documents/jack-fleet-targets/target-jack574-e2e`,
`one-at-a-time`):

- RED before the fix, `cargo test -p jack-cli --features live-transport --test write_scope_381_e2e`:
  `test result: FAILED. 0 passed; 3 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.36s`
- GREEN after the fix, same command:
  `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.36s`
- Sibling `--test write_scope_381`: `6 passed; 0 failed`.
- `cargo fmt --all -- --check` clean; `cargo clippy -p jack-cli --features live-transport --test
  write_scope_381_e2e -- -D warnings` clean.

## Generalised lesson

A stub that answers a forced-tool judge request must route on the request's STRUCTURE
(`tool_choice`), never on a path literal that a routing change can glide past.
