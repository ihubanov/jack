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

## Also in this branch

`needless_borrows_for_generic_args` at eleven sites passing `&String::from_utf8_lossy(..)` or
`&format!(..)` to a helper that takes `impl AsRef<str>`; the outer borrow is dropped, the inner ones
stay.

## Verified

`cargo clippy -p jack-cli --all-targets --features live-transport -- -D warnings` and the steer test
run on the Jetson under `one-at-a-time` alone.
