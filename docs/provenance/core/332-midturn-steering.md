# Provenance — core — #332: a prompt typed mid-turn is delivered at the next tool-call boundary

Observation-backed provenance for the #332 fix. Evidence rev is **`c47b7cbf`**, the commit that
implements it; the fragment and rollup commits after it leave every cited file byte-identical.
Base: `origin/main` **`c9b06556`** at push time (the merge of `jack-core/326-poison-recovery`;
main at that point already carried `668fc54e`, the !771/#313 output-budget merge, which also edits
`agent.rs`). The merge sha is **pending** (the MR is not merged); `c47b7cbf` is reachable from the
branch, so every cite below is written as `path:LINE @ c47b7cbf` and resolves at that rev.

**The reference behaviour is quoted, not reproduced.** Issue #332 records it as: "in the reference
CLI, a message typed while the agent is working is queued and delivered between tool calls in the
same turn, and the agent acts on it without the turn being cancelled." No reference CLI run is
recorded here (none was executed on the build host for this slice), so the contract implemented is
the issue's stated one; it is not independently observed with a provenance fixture. The defect
itself IS a live-session observation: a supervisor instruction typed into a busy session waited for
the turn to end — turns ran 60–98 minutes — and the only way in was Ctrl+C.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A prompt typed while a turn is running reaches the model inside that turn, at the next tool-call round, and is not processed a second time.** #252 already folds a queued prompt into the live context at the top of every tool round (`peek_queued_prompts`, `crates/jack-core/src/agent.rs:3047 @ c47b7cbf`); the missing half was that the prompt then ALSO received its own follow-up turn, so a delivered instruction was handled twice. The loop is unchanged; the contract around it is re-pointed. The peek stays non-destructive, but the seam is now the **delivery commit**: each key inserted into `messages` is marked on the queue (`mark_delivered`, `crates/jack-core/src/agent.rs:611 @ c47b7cbf`, called from the insertion site at `crates/jack-core/src/agent.rs:3079-3081 @ c47b7cbf`) and the observer is told to echo it as a user row (`TurnObserver::user_message_injected`, `crates/jack-core/src/agent.rs:276 @ c47b7cbf`; emission at `crates/jack-core/src/agent.rs:3083-3087 @ c47b7cbf`) — a dedupe hit (already surfaced this turn) is neither marked nor re-emitted. The REPL owns the decision on the turn's exit (`crates/jack-cli/src/interactive.rs`): a **settled** turn discards the marked entries (`discard_delivered`, `crates/jack-core/src/agent.rs:617 @ c47b7cbf`, called at `crates/jack-cli/src/interactive.rs:1457 @ c47b7cbf`) so there is no duplicate follow-up turn and the turn's own persist is the only transcript write; a **cancelled** (`crates/jack-cli/src/interactive.rs:1433 @ c47b7cbf`) or **errored** (`crates/jack-cli/src/interactive.rs:1505 @ c47b7cbf`) turn clears the marks (`clear_delivered`, `crates/jack-core/src/agent.rs:630 @ c47b7cbf`), so the prompt stays queued and still gets its own turn. The #252 invariant survives re-pointed: the prompt surfaces exactly once and is never lost; only *where* the once happens moves (mid-turn when reachable, follow-up turn otherwise). The user row is emitted mid-turn, not necessarily first (`crates/jack-tui/src/lib.rs:197-206 @ c47b7cbf`) — the renderer's `UserTurn` arm already seals the open assistant/tool blocks and opens a new exchange, so the event is the same; only its timing widens. | `crates/jack-core/src/agent.rs` unit `a_queued_no_uuid_prompt_surfaces_once_and_is_not_lost` (`crates/jack-core/src/agent.rs:5990 @ c47b7cbf`), now driven through a `RecordingObserver`: a real two-round turn over the stub, asserting the prompt is echoed as exactly ONE `user:` event with the text as typed, that the peek itself still removes nothing, and that the settled action (`discard_delivered`) then leaves the queue empty. `a_queued_prompt_stays_queued_when_the_turn_errors_after_the_injection` (`crates/jack-core/src/agent.rs:6126 @ c47b7cbf`) is the **non-vacuous unsafe arm**: the peek runs before the first request, the stub's first request FAILS, the test asserts the failing request body carried the steer (so the mark existed), then the unsafe action (`clear_delivered`) leaves the prompt queued and `take_one` returns it — a mark cannot outlive a failed turn. `a_queued_prompt_survives_a_run_cancelled_before_the_seam` (`crates/jack-core/src/agent.rs:6196 @ c47b7cbf`) is declared **vacuous by construction** in its own doc comment: the cancel flag is set before the run, so the seam is never reached; it only shows no mid-turn row is emitted and the entry survives a run that did not get that far. End-to-end: the pty gate `accept_332_steer_typed_during_a_tool_call_reaches_the_same_turn` (`crates/jack-cli/tests/tui_pty.rs:5499 @ c47b7cbf`) scripts a `Bash sleep 2` call, types and submits a steer WHILE the tool runs, and asserts (i) the post-tool request body (request 2) carries the steer text — delivery inside the same turn, (ii) the steer renders as a user row, and (iii) the lead request count stays at 2 with exactly one `STEER_332` occurrence — the old double-processing contract would show a third request and a second row. Execution evidence **pending** at this rev: this branch is CI-only, so the unit arms are measured by the pushed pipeline's `test` job and the pty arm by `tui-parity`. | `docs/provenance/core/324-midturn-once.md` (the same turn-boundary family); issue #332, and the #252 seam it extends | — (no reference behaviour reproduced; Jack design) |

**Non-coverage / declared limits.** (1) **The seam is the tool-call boundary, not mid-stream.** A
prompt typed while the model is streaming a round still waits for that round's tool call; a turn
that ends without another tool round falls through to the follow-up turn — that is the documented
fallback, not a defect, and no row above claims live interruption of a running request. (2) **The
settled arm is chosen by turn-future result, not by whether the injected prompt was read.** The
`Some(Ok(result))` arm discards delivered marks for every normal return, including a
non-`EndTurn` outcome; the injected message is inside `result.messages` and is persisted once, so
nothing is duplicated or lost, but a turn that returns `Aborted` through a cancel flag set before
the request (rather than through the cancelled-turn path, which takes the `None` arm) would not
run a follow-up turn for that prompt. The tested cancel path is the `None` arm — the one the REPL
actually takes — and (ii-b) covers the error path. (3) **Renderers other than jack-tui are not
exercised:** the mid-turn `UserTurn` contract is asserted against the TUI pty only; the API doc
states the requirement, no second renderer implements it yet. (4) The pty gate keys on a 2 s tool
window with fixed sleeps (250 ms before Enter, 700 ms settle), the same rhythm the existing pty
gates use; it is a terminal-state assertion, not a race-window proof.
