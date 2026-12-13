# Provenance — sage — #200 the off save was graded on the log line that precedes it

**Companion to `200-ownership-dial-froze-first-paint.md`.** That row is the product fix. This row is a
harness race found immediately after it: one gate in `rerank_gpu_wiring.rs` reads a file the product
fills asynchronously, at the instant a *different* file changes.

**The observation.** Public run `49110721610`, at the fix head `2313afb54`, failed
`feature-gates` with exactly one test —
`an_unreachable_remote_turns_reranking_off_without_a_local_engine`, at `rerank_gpu_wiring.rs:1398`,
the `the off save must still clear a stored preference` assert.

The test writes to two files and reads them at different times. `jack.err` is the progress signal; the
`calls` file is written by the stand-in node's request handler (`record()`), and only when a request
actually arrives.

**Cause: the assertion races a step the product has not performed yet.** In `finish_remote_rerank`
(`sage_node.rs`), the failure arm is ordered

1. `report_remote_rerank_failure(..)` — writes `the remote reranker is not serving` to `jack.err`;
2. `disable_rerank(home, addr, ..)` — and only inside it, `post_settings_retrying` sends
   `POST /v1/dashboard/settings/reranker`.

The test waits for the line from (1) via `wait_for_log_line`, then immediately bare-reads `calls`
for evidence of (2). Between the two, `disable_rerank` still stats the node-operator key
(`node_operator_key_path`), may enter the `RERANK_SAVE_ATTEMPTS` retry loop, and then waits on a
socket round trip. A bare read can therefore land with the log line present and the call absent.

**Why this is the harness and not the product fix.** The commit `2313afb54` touches `sage_node.rs`
only in `addr_answers` (an early return on `ConnectionRefused`) and `ensure` (dial once, reuse the
answer in `port_answers`); both feed the node-attach path, and the remote-rerank probe
(`RemoteRerankProbe::rerank`) never consults either. `origin/main`'s copy of this test is identical
to the branch's — same assertions at the same lines. Sibling tests in the same file that grade the
call log poll for the call (`wait_for_rerank_off` grades on the sentinel record, written *after* the
save and its read-back) rather than one-shot reading it.

**The reduction.** A `wait_for_call` helper mirroring the existing `wait_for_log_line`: poll the call
log for the needle under the same 60 s deadlock guard, then grade the returned text. The subsequent
`setup/start` assert reads the same returned log, so it stays a true "never called".

**Witness.** The failing test at the fix head, on the Jetson under `live-transport,tui` through
`one-at-a-time`, then again with the helper. The compiler check is the Jetson's because local cargo
is denied on the laptop (#412).
