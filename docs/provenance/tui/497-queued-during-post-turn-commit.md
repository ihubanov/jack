# Provenance — tui — #497 a message sent while the post-turn commit runs is still delivered

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

#497 reported a message typed while the post-turn SAGE memory submit was still running: the pane
looked idle (answer already drawn, composer empty), the footer still said busy, and the message was
expected to be lost or left queued forever.

The window was made measurable rather than guessed. A python node stand-in drops a marker file the
instant it receives `POST /v1/memory/submit` and then holds the response, so the follow-up is typed
while the commit is provably in flight. The debug log of the run is the ground truth, and it shows
the message is delivered:

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **A message submitted during the post-turn commit is carried by the next turn, not dropped.** The end-of-turn memory commit runs inside the turn (`crates/jack-core/src/agent.rs:5971`), the submit is queued mid-turn and never marked delivered (no tool round follows it), so the outer loop's `take_queued_turn` promotes it. The debug log orders it: `jack-turn: start messages=3` at 28.330Z, `memory-commit-done ms=6039` at 34.530Z, `jack-turn: start messages=8` at 34.635Z 105 ms later, and the following request carries `PROOF_497_QUEUED_MID_COMMIT`. | `crates/jack-cli/tests/queued_after_commit_497.rs` — `a_message_sent_while_the_post_turn_commit_runs_is_still_delivered` drives a real sized forkpty (not `script(1)`) and asserts against the mock gateway's own request log that a request after the commit carries the follow-up. The `submit_seen_497` marker proves the hold engaged. Passed on the Jetson: `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.30s`. | — | `crates/jack-cli/tests/queued_after_commit_497.rs` |
| 2026-12-17 | **The same holds across the 503 signing-key fence ladder, not just a slow 200.** #497's reported shape is `sage-submit: held, retry n/3`, so the node stand-in was made to answer the fence: attempts 1–3 return 503 `Signing key temporarily held`, attempt 4 commits, so the 2/4/6 s backoff runs inside the commit window. The turn still gets the follow-up. | Same fixture, fenced stub: `test result: ok. 1 passed; 0 failed; … finished in 50.90s` (vs 9.30s unfenced) and `memory-commit-done ms=19630` in the debug log, which is the retry ladder's own time. | — | `crates/jack-cli/tests/queued_after_commit_497.rs` |

**Non-coverage / what is NOT claimed.** The branch touches only the test file, and the test is green
on unmodified `main` (rebased onto it, both runs). So this fragment records a **pin of behaviour
that already holds** on current main — the promotion path is #129/#252 and predates the report — and
NOT a reproduction of an unfixed defect. #497 was reported on a pre-rebase build; the loss mechanism,
if one still exists, is not this window. The three settle arms were each checked for a queue drop:
`Some(Ok)` discards delivered marks except on an empty reply (#129), `Some(Err)` and the cancel arm
clear the marks so the prompt keeps its own turn. No arm was found that drops an undelivered prompt.
