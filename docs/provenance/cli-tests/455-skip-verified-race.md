# Provenance — cli-tests — #455 the skip_verified_696 stub waits for the whole request, not one read

**Jack's own design, established from Jack's own code and the reproductions on the Orin build host.**
The reference source is not consulted.

`a_proved_burst_skips_the_verifier_only_with_the_switch_on` intermittently failed at
`crates/jack-cli/tests/skip_verified_696.rs:383` — "with the switch on and the check passed, the
dispatch must be answered" — with the captured answer text `hello` alone: the `Agent` dispatch was
never answered at all. Not a product bug; the fixture's HTTP reader lost the race with the kernel's
segmenting of the request.

**The race.** `read_full_request` (`skip_verified_696.rs:167`) ends its read loop on **either**
condition: the whole request is in the buffer, **or** the buffer has no header terminator yet —
`if let Some(sep) = … { … } else { break; }` (`:185`–`:186`). That `break` is the bug. A read that
hands over only part of the headers returns to `serve()` (`:214`), which then classifies a *truncated*
buffer: `common::is_judge_request(&text)` (`:242`) sees no `tool_choice.name == "answer_checks"`, so a
judge request is not recognised as a judge request. It falls through to the scripted-answer counter
(`:248`–`:254`), consumes one of the four scripted replies, and shifts every later arm — the `Agent`
dispatch's own request is answered with the leftover `DONE_TEXT` (`hello`), so no verifier is
dispatched and no skip answer is produced. The failure lands on the assertion at `:383`; the cause is
two hundred lines earlier in the fixture's own read loop.

**Why the judge is on this stub at all.** `#838`: with no `JACK_JUDGE_URL` named, the judge rides the
session's own base URL, so its `POST /v1/messages` arrives here too. That is why the classifier exists
and why mis-classifying it costs a scripted turn.

**Instrumented evidence (Jetson, proved-on arm, a passing run).** Logging every accepted connection
showed the exact mix the arm depends on — four main-loop bodies, three judge bodies, every one
classified correctly (`POST /v1/messages` + `judge=true` at 26377 / 1885 / 9857 bytes;
`POST /v1/messages?beta=true` + `judge=false` at 98532 / 98941 / 99240 / 99884 bytes). So in the
common case the classification is right and the script suffices — the failure is purely the ordering,
not a missing judge request.

**The fix waits on the real condition.** The `else { break; }` is replaced by `continue`: a read that
contains no header terminator yet is kept and the loop reads again, and the pre-existing
`buf.len() >= sep + 4 + need` check (Content-Length body complete) is what ends the loop. `Ok(0)` and
`Err(_)` still break, so a closed or broken connection does not spin. No sleep, no retry pad.

**Forcing the bad ordering on demand.** `JACK696_SPLIT_READ` is a test-only switch in the fixture that
delivers the request in **16-byte segments**, standing in for a kernel that hands the stub a partial
header segment — the exact input the old `else { break; }` mishandled. With the pre-fix loop and the
seam armed the arm fails on its own assertion; with the fix and the seam armed it passes, because the
read loop now ignores the segmentation.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A loopback stub must wait for the whole HTTP request — headers plus the Content-Length body — before classifying it; "no header terminator in this read" is not "request complete".** Ending the read loop on a partial buffer made a judge request (`POST /v1/messages`, `tool_choice.name == "answer_checks"`) fail `is_judge_request` and consume a scripted turn, so the `Agent` dispatch went unanswered and `#696`'s proved-arm assertion at `skip_verified_696.rs:383` fired with only `hello`. The test-only seam is named outside the `JACK_*` product-switch namespace (`JACK696_SPLIT_READ`, matching `JACK733_BAD_ORDER` / `JACK498_HOLD_UNPACK`). | **Forced ordering on the Orin build host (jetson-agx-orin), under the fleet lock, target `~/Documents/jack-fleet-targets/target-431proof`:** pre-fix read loop + `JACK696_SPLIT_READ=1` → `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 3 filtered out; finished in 0.80s`, panicking at `skip_verified_696.rs:389` on `#696: with the switch on and the check passed, the dispatch must be answered:` with the answer `hello`. Fixed loop + `JACK696_SPLIT_READ=1` → `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.64s`. Fixed loop, unarmed, 10 consecutive runs of the one test → `pass=10 fail=0` (`test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out`, finished times 1.18s–2.01s). | — | `crates/jack-cli/tests/skip_verified_696.rs` |
