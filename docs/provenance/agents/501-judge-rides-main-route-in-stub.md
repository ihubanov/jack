# Provenance — agents — the judge stub on the background-child witness (#501)

**Observed on the running product, not read from a reference tree.** Running the `#501` witness
alone against the `#278` branch produced a verdict line naming the mechanism straight away.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **A scripted gateway stub must route the judge by its BODY, not its path, once the judge rides the main route.** `#278` moved the judge off `POST /v1/judge` onto the base URL's `POST /v1/messages`, forcing the verdict through an `answer_checks` tool. `…/v1/judge` is now reached only when a judge URL is named explicitly. A stub that keys on the path alone therefore stops recognising the judge request, answers it as a lead turn (an SSE block the judge cannot read as a verdict) **and** advances the lead counter. With the dispatch turn pushed off index 0 the child is never spawned, so the witness sees zero `subagent-bg-start` lines and fails at 0 against an expected 1. The discriminator is the body's forced tool name; the reply is the JSON the judge parses, `content[].type == "tool_use"` with `input` holding one in-range probability per check id taken from the request's own `input_schema.required`. An explicit-judge arm keeps the `/v1/judge` route, so both are matched. | `cargo test --features live-transport --test background_child_debug_501 -- a_background_child_leaves_a_start_and_an_end_line_naming_its_spawn` under `one-at-a-time` on the Jetson (isolated `TMPDIR`, `CARGO_TARGET_DIR` reused), on `ad042cca8` (= `#278` merged up onto main): `left: 0, right: 1`, and the run's own log carried `[hunch] verdict: FAILED (unreachable judge / unmatched reply) after 20000 ms` before the assertion. The same test passed on `main` before `#278`. Graded by that witness itself. | — (no reference page) | loopback gateway stub in `crates/jack-cli/tests/background_child_debug_501.rs` |

**Observed vs unobserved (#501/#278 crossing).** *Observed*: the failure, its log line, and that the
`answer_checks` discriminator clears it — the witness is the check. *Unobserved here*: nothing about
the main route's own contract (that is `docs/provenance/dynmem/278-main-route.md`); this fragment
records only that the stub had to learn the new request shape, and that path-keying a stub is now a
silent mis-route rather than a loud one.

**Non-coverage.** The stub still answers every check `0.9` and the test still runs with
`JACK_VERIFY_GATE=0`: the gate is not exercised here, only the routing. Whether the gate would accept
the turn is dynmem's witness, not this one.
