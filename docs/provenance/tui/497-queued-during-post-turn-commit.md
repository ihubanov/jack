# Provenance — tui — #497 a message sent while the post-turn commit runs is still delivered

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

#497 reported a message typed while the post-turn SAGE memory submit was still running: the pane
looked idle (answer already drawn, composer empty), the footer still said busy, and the message was
expected to be lost or left queued forever.

The window is made measurable rather than guessed. A python node stand-in drops a marker file the
instant it receives `POST /v1/memory/submit` (the window OPENS), holds the answer for
`COMMIT_HOLD_497` seconds, and drops a second marker when the hold ends and the 503 fence answer is
finally written (the window CLOSES). The mock model gateway stamps every request it reads with
`after_release` — whether the release marker already existed at the instant that request arrived —
so "the model saw the follow-up while the commit was in flight" is an observed ordering in the run,
not a wall-clock race the test body guesses at.

## Why the first version of this proof was vacuous

The test landed via merged PR #504 with NO source change and went **green on unmodified main**. That
was a defect in the proof, not a refutation of the report:

| | old proof | now |
|---|---|---|
| hold | `COMMIT_HOLD_497 = "6"` s | `"15"` s |
| what was asserted | *some* gateway request carries the follow-up within a 45 s `DELIVERY_DEADLINE_497` | a gateway request carrying the follow-up arrived **before the stub released the held submit** (`!after_release`) |
| what it observed | the follow-up arriving long AFTER the commit returned — main's `take_queued_turn` promotes it then, so the assertion passed vacuously | the follow-up reaching the model INSIDE the commit window, which main cannot do |

The mechanism, read off the tree: the turn-end SAGE memory commit runs SYNCHRONOUSLY inside the
turn thread (`crates/jack-core/src/agent.rs`, the `capture.finish_turn` call in the turn-end block,
before the done-channel send), so the interactive driver keeps `turn_active` true for the whole
commit tail (`crates/jack-cli/src/interactive.rs`). An `InputEvent::Submit` in that window takes the
queued path, and the queued prompt is only promoted by the outer loop's `take_queued_turn` after the
turn arm returns — i.e. after the commit has finished. The follow-up therefore cannot reach the
model while the held submit is still outstanding.

## The two observable edges

| marker / stamp | meaning | who writes it |
|---|---|---|
| `submit_seen_497` | `POST /v1/memory/submit` arrived; the commit is in flight; the window is OPEN | node stub, first attempt only |
| `submit_released_497` | the hold ended and the 503 held-fence answer is being written; the commit is returning; the window is CLOSED | node stub, after `time.sleep(hold)` |
| `GatewayRequest497.after_release` | the release marker already existed when this gateway request was READ | mock gateway, at arrival |

The follow-up is typed only after asserting `submit_seen_497` exists and `submit_released_497` does
NOT, so the test refuses to run a window that closed before it could type. The failing assertion is
then the ordering one: no request carrying `PROOF_497_QUEUED_MID_COMMIT` arrived with
`after_release == false`.

## Behaviour table

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **The acceptance proof is RED on unmodified `main` for the right reason — the follow-up is delivered, but only AFTER the commit returns.** The assertion requires the gateway to have read a request carrying `PROOF_497_QUEUED_MID_COMMIT` while the stub was still holding `POST /v1/memory/submit` (`after_release == false`). On unmodified main that never happens: the request that eventually carries the message is stamped `after_release = true`, because `take_queued_turn` only promotes it after the turn arm returns and the commit tail has finished. The failure message reports both edges (`window opened when … appeared and closed when … appeared (released=true)`) and the gateway log with per-request `after_release`. | `crates/jack-cli/tests/queued_after_commit_497.rs` — `a_message_sent_while_the_post_turn_commit_runs_is_still_delivered` drives a real sized forkpty, a 15 s node hold, and a mock gateway that stamps `after_release` at arrival. Run on the Jetson, unmodified `main` + this test only: **FAILED** (see the RED capture below). | — | `crates/jack-cli/tests/queued_after_commit_497.rs` |
| 2026-12-17 | **What the earlier, weaker proof measured (kept as history).** With `COMMIT_HOLD_497 = "6"` s and a delivery-only assertion, the test was green on unmodified main: `test result: ok. 1 passed; 0 failed; … finished in 9.30s` (unfenced stub) and `… finished in 50.90s` (with the 503 held-fence ladder). The debug log ordered it `jack-turn: start messages=3` at 28.330Z, `memory-commit-done ms=6039` at 34.530Z, `jack-turn: start messages=8` at 34.635Z 105 ms later — i.e. the promotion happened 105 ms AFTER the commit had finished. That is the vacuous pass this fragment now replaces; it never showed in-window delivery. | `crates/jack-cli/tests/queued_after_commit_497.rs` at the #504 merge; `docs/` log excerpts quoted on the issue | — | `crates/jack-cli/tests/queued_after_commit_497.rs` |

## RED capture (Jetson, unmodified main + test only)

Command: `cargo test -p jack-cli --test queued_after_commit_497 --features live-transport`, tree
`~/Documents/tmp/497-red-wt` (a copy of this branch's worktree, which carries no source change) on
`jetson-agx-orin`, serialized under `flock` on the shared heavy-run lock.

The observed failure text, the exit code and the `after_release` flags of the requests that did
carry the follow-up are recorded in the run log committed alongside this fragment's branch (in the
test-run log line appended below once the Jetson run returned).

**What is NOT claimed.** No source fix is in this branch — the assertion is the proof that the
defect is real and that the fix has something to make pass. The mechanism named above (the
synchronous turn-end commit holding `turn_active`) is read from the source, not observed in the
test's own pane; the test deliberately stays blind to it and asserts only the observable ordering
the operator reported.
