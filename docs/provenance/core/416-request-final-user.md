# Provenance — core — #416 a request's final user block is named in `--debug`

**Provenance class: `own design` (no reference source).** The claim is about Jack's own agent loop
and its own debug sink, so there is no reference capture to cite. Every cite below is written
`path:line @ a8c80bb0` — the fix commit on this MR's branch, based on `main` at `9b657897`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-31 | **Every model request names its final user-role text block, its length, and the request's user-block count in `--debug`.** The line is emitted in `stream_turn` immediately after the `Request` is assembled and before dispatch (`crates/jack-core/src/agent.rs:2463 @ a8c80bb0`), through the process-wide sink (`jack_provider::debug::log`) that the CLI's `--debug-file` installs — there is no `tracing`/`log` layer in the workspace, and the request body itself is never persisted (`live.rs` records status only). The helper (`crates/jack-core/src/agent.rs:4480 @ a8c80bb0`) takes the request's **last** user-role message, trims it, and prints `chars=<n> user_blocks=<k> messages=<m> preview="<first 120 chars>"`; when the request carries no user-role message at all it prints `final_user=none user_blocks=<k> messages=<m>`. This is the #416 measurement step: with it, "the prompt never rode the request" (a length of 0 — the newest user block is a tool result — or an older preview) and "the prompt rode it once and the turn did not act on it" (the ask's own length, opening characters visible) are different readings of one log, instead of the indistinguishable silence both recorded occurrences left. | `the_debug_line_names_the_requests_final_user_block` (`crates/jack-core/tests/request_ask_416.rs:100 @ a8c80bb0`): a scripted tool round drives two model calls. Each line's `chars`, `user_blocks` and `messages` are computed from the messages the provider actually received (`SharedStub::requests`) and must equal what the line printed, so the log is checked against the wire and not re-derived from the transcript, and no fixed shape is encoded: on this tree call 1 reads the ask's own length with `user_blocks=1` and call 2 reads `chars=0` with `user_blocks=2` because the newest user block is the tool result, but a tree that keeps the ask as the final block stays green as long as the line keeps telling the truth. Red on the pre-fix tree: no such line is emitted. **Measured in CI only** — this host never compiles. | `docs/spec/core/request-assembly.md` §2–§5 | — |

**Scope, stated as a limit.** This slice makes the turn **measurable**; it does not yet change the
folding, fencing or attachment paths that decide what the request carries. The second recorded
occurrence (J2 06:50Z) has a reply quoting words that appear nowhere in the prompt, so what the
model received remains unmeasured until a turn runs with this line on. The cause-side fix follows
the first captured line.
