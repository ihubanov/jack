# Provenance — dynmem — the active-thread tier (#221)

**Ported from the operator's own code, not from the running reference.** The source is the
operator-authored `threadState.ts` (the operator's own `claude-local`, flag `BEAST_SAGE_THREAD`,
default ON) — operator-authored, so Jack's clean-room discipline is not engaged; there is no
reference observation to pin. The two defect requirements below are **contract**, in the design from
the first commit, not retrofits.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **A cheap judge pins the user's OWN objective-defining turns, verbatim.** Check 1 (`ThreadJudge::defines_objective`) answers Y/N per turn; a `Yes` pins the turn text **exactly as written** — nothing generated, summarised, or paraphrased. `Pin::text` is the raw turn. | Ported from `threadState.ts` (the objective Y/N judge); graded by `thread::tests::a_pin_is_verbatim`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **A second check supersedes completed pins, so the set stays the live thread.** Check 2 (`ThreadJudge::supersedes`) names the pins a new objective completes; those are retired. | Ported from `threadState.ts` (the supersede check); graded by `thread::tests::completion_supersede_retires_the_named_pin`. | — | — (unit fixtures) |
| 2026-10-18 | **Retirement on topic switch or abandonment — NOT only completion-supersede (DEFECT FIX).** The reference retired a pin only when a new objective completed/replaced it *on the same topic*; a clean topic switch to unrelated work could not evict old objectives, so at the cap the tier injected a stack of stale objectives first and diluted the latest ask. `observe_turn` retires every pin whose topic is not the switch's topic, and every pin untouched for `stale_turns` (`DEFAULT_STALE_TURNS = 6`). | Contract from issue #221 (the TS saturation defect); graded by `thread::tests::topic_switch_retires_unrelated_objectives` and `thread::tests::abandonment_retires_a_pin_left_untouched`. | — | — (unit fixtures) |
| 2026-10-18 | **Relevance-ranked eviction at the cap (DEFECT FIX).** `MAX_PINS = 8`; when a new pin would exceed it, the newest and most cue-relevant pins are anchored and the **oldest untouched** one is dropped (`evict_one`; the just-inserted pin is never the victim). | Contract from issue #221; graded by `thread::tests::cap_evicts_the_oldest_untouched_and_anchors_the_newest` and `thread::tests::cap_keeps_the_cue_relevant_pin_over_an_irrelevant_older_one`. | — | — (unit fixtures) |
| 2026-10-18 | **Pins injected FIRST, ahead of recall.** `inject_pins_first` ranks pins (most cue-relevant, then newest), renders them as `RecallSource::Pin` items, and prepends them to the recall list via `combine_recall`, capped at `cap` (`cap == 0` injects nothing). | Contract from issue #221 ("Pins injected first in the recalled-memory attachment, ahead of recall"); graded by `thread::tests::pins_are_injected_first_ahead_of_recall` and `thread::tests::inject_first_zero_cap_is_empty_and_no_pins_passes_recall_through`. | — | — (unit fixtures) |
| 2026-10-18 | **Off the turn path, judged at most once, fully fail-open.** `observe_turn` never errors and returns `ThreadUpdate` (never a `Result`); an unreachable judge (`None` from either check) is `Noop`; the per-session seen-set makes each turn judged at most once; the tier is default **ON** (`JACK_DYN_MEM_THREAD`; only an explicit falsy value disables it). | Contract from issue #221; graded by `thread::tests::unreachable_judge_is_a_quiet_noop`, `thread::tests::each_turn_is_judged_at_most_once_per_session`, `thread::tests::disabled_tier_never_calls_the_judge_or_pins`, and `thread::tests::flag_is_default_on_and_only_explicit_falsy_turns_it_off`. | — | — (unit fixtures) |
| 2026-10-18 | **Pin count AND pin text logged under ONE gate (#225).** claude-local gated the count and the contents on two different flags, so a session could log `pins=8` while the text stayed dark and a diluted set looked healthy. `log_pins` writes both on one `[thread] sid= tid=` line through the one debug sink; `None` sink does no I/O. | The #225 note (issued with #221), implemented against `debug::emit`/`thread_line`; graded by `thread::tests::log_pins_writes_count_and_text_under_one_gate`. | — | — (unit fixtures) |

| 2026-10-18 | **The judge client (slice 2) — one `POST <url>/v1/judge` for a calibrated yes/no, fail-open on every path.** The active-thread tier's two checks are answered by Jack's own judge client: a shared `context` plus a map of `YesNoCheck {question, yes_if, no_if}`, answered by `{results:{id:{p_yes}}}`. `judge_request_body` is the pure request shape; `parse_yes_no_results` reads `p_yes` (finite, in `0..=1`) and returns `None` for every unreadable shape (no `results`, non-object, empty, out-of-range); an unreachable service, a non-2xx, a timeout, or no transport at all are **all** `None` = "don't act". `is_unsure` marks the middle band `(0.15, 0.85)` — a shrug, not an answer — so a durable caller can raise `Effort` rather than act on a coin flip. | Ported from `judge/hunch.ts` and `judge/hunchProvision.ts` (operator-authored, staging bundle); graded by `judge::tests::request_body_has_the_yesno_shape_and_omits_unset_fields`, `judge::tests::parse_reads_p_yes_and_rejects_bad_shapes`, `judge::tests::is_unsure_is_the_open_middle_band`, `judge::tests::empty_checks_is_an_empty_success_with_no_request`, `judge::tests::without_live_transport_the_judge_is_absent_and_fail_open`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The judge endpoint is Jack's own knob and defaults to the service's loopback address.** `JACK_JUDGE_URL` (+ `JACK_JUDGE_MODEL`, `JACK_JUDGE_API_KEY`) replaces the reference's `HUNCH_URL`/`HUNCH_MODEL`/`HUNCH_API_KEY` (#153 class 2 — never a tool-shared name; #207 is the failure mode). Unlike the embedding tier there is always a config: an unset URL resolves to `http://127.0.0.1:8791`. Missing `live-transport` ⇒ the judge is absent ⇒ `None` (fail-open), the same as every other failure. | Jack's own names (operator ruling 2026-10-13, #153 class 2); graded by `judge::tests::config_defaults_to_loopback_and_reads_jack_names` and `jack-config::tests::env_key_chains_are_jack_only`. | — | — |

| 2026-10-18 | **The live judge (slice 3) — the sync `ThreadJudge` answered by the async judge client, fail-open.** `HttpThreadJudge` implements the tier's sync `ThreadJudge` on top of a `JudgeTransport` seam; the trait stays sync so the pure tier stays network-free, and the transport is the only thing that touches the wire. In production `live_thread_judge` wraps `judge_yes_no` in a `block_on` (run off the turn path — a `spawn_blocking`); in tests a **fake HTTP** returns a canned verdict. A judge that cannot be reached makes every check `None` and `observe_turn` is a quiet no-op. | Contract from issue #221 ("the judge is Jack's own judge client … a judge that cannot be reached must make the tier a quiet no-op"); graded by `thread_judge::tests::a_verdict_pins_a_turn_and_a_retire_verdict_retires_it`, `thread_judge::tests::unreachable_judge_is_fail_open_and_leaves_state_unchanged`, `thread_judge::tests::a_below_bar_pin_verdict_does_not_pin`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The tier's two checks, plus the batched retire read.** Check 1 is `pin_check` (is this turn setting the objective/referent) and `switch_check` (is this a clean switch to unrelated work) in one request; check 2 is `retire_check` (does this turn resolve/complete an existing objective), asked **once per pin in a single batched request** so a full set rides one cached prefix. A verdict acts only at/above `JUDGE_BAR = 0.7` (ledger #228 row `441614b0`); the pin text named in the retire question keeps the acknowledgement near-miss out (row `1a817c45`). | The #221 issue contract + ledger #228 rows (`441614b0` bar 0.7, `1a817c45` acknowledgement-never-retires, `9b10bec` batched 60 s / single 30 s timeouts); graded by `thread_judge::tests::check_wording_carries_the_ledger_constraints`, `thread_judge::tests::objective_from_verdict_gates_on_the_bar_and_reads_the_switch`, `thread_judge::tests::supersedes_with_no_pins_makes_no_request`. | — | — (unit fixtures) |
| 2026-10-18 | **The `ThreadJudge` is sync over an async client — the adapter is a callable seam, not a second transport.** A yes/no judge cannot emit a free-form topic, so the objective's topic key is derived from the verbatim turn text (lowercased, whitespace-collapsed) — the same token-overlap proxy the tier already ranks on; the switch signal rides `switch_check`, not the topic. | Contract from the sync trait (slice 1) + the async client (slice 2); graded by `thread_judge::tests::objective_from_verdict_gates_on_the_bar_and_reads_the_switch`. | — | — (unit fixtures) |
| 2026-10-18 | **Retired is not deleted — a resolved pin moves to a capped, verbatim done ledger (slice 4).** A pin the reply **resolved** (the completion-supersede path) is **not** deleted: it is recorded on the done ledger (`ThreadState::resolved`), capped at `MAX_RESOLVED = 12` and kept **verbatim**, newest kept. Deleting it made the reference agent claim delivered work was "never delivered" and lose what came before. | Ledger #228 row `01c7718e`; graded by `thread::tests::a_resolved_pin_moves_to_the_done_ledger_not_deleted` and `thread::tests::the_done_ledger_keeps_only_the_newest`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The done ledger is injected after the live pins as ONE item (`thread://done`), framed as delivered.** `done_ledger` renders the resolved asks as a single `RecallSource::Resolved` item: `RESOLVED_HEADER` on the first line, then one verbatim line per ask (`format_resolved`, whitespace-collapsed, cut at a word boundary at `RESOLVED_WIDTH = 160`). `inject_pins_first` orders the head **live pins → done ledger → recall**, so a finished ask sits behind the live thread and ahead of recalled memory. | Ledger #228 row `01c7718e` + the byte-exact `RESOLVED_HEADER` / `formatResolved(width=160)`; graded by `thread::tests::the_done_ledger_is_injected_after_the_live_pins`, `thread::tests::format_resolved_cuts_at_a_word_boundary`, and `thread::tests::done_ledger_is_none_when_nothing_resolved`. | — | — (unit fixtures) |
| 2026-10-18 | **The thread headers and the ledger caps are pinned as the operator's constants.** `MAX_PINS = 8`, `MAX_RESOLVED = 12`, `RESOLVED_WIDTH = 160`, `THREAD_PIN_HEADER`, `RESOLVED_HEADER` are exposed and golden-tested so a future change to any one is a deliberate edit. | The operator's `e7c20c97` constant list (ledger #228 rows `00e3795e`/`e7c20c97`); graded by `thread::tests::headers_and_caps_are_the_operator_constants`. | — | — (unit fixtures) |
| 2026-10-18 | **Wired into the agent loop (slice 5) — pins injected first at request assembly, the tier observed at the turn seam.** `Agent` now holds the `ThreadState` (beside the fold cache) and a `ThreadJudge`; `with_thread_tier` arms both. `request_messages` builds the fold attachment from `inject_pins_first(cue, pins, resolved, &recall, cap)` — live pins first, then the done ledger, then the store recall — so the acceptance "pins injected FIRST, ahead of recall" now holds on the **live** path (before this, `request_messages` passed no pins at all). `record_tier` runs at the end-of-iteration seam: it takes the last text-bearing **user** turn, judges it **at most once** (the state's seen-set is the guard), and updates the pin set. Main-thread only by construction (invariant 1). | Contract from issue #221 (acceptance: "pins injected first in the recalled-memory attachment, ahead of recall"); graded by `agent::tests::the_active_thread_tier_injects_pins_first_ahead_of_recall`, `agent::tests::record_tier_pins_the_objective_turn_off_the_turn_path`, and `agent::tests::a_subagent_thread_never_pins_an_objective`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **The tier update runs OFF the turn path, on a dedicated OS thread.** `record_tier` spawns a `std::thread` (`jack-core` is runtime-agnostic — no `tokio` in its dependencies, so `spawn_blocking` is unavailable) to run `observe_turn`; the live judge `block_on`s its own private runtime, which would **panic** inside the session's async runtime. The pre-check on the seen-set avoids spawning for a turn already judged. | Contract from issue #221 ("fire-and-forget off the turn path") + the `live_thread_judge` runtime warning; graded by `agent::tests::record_tier_pins_the_objective_turn_off_the_turn_path`. | — | — (unit fixtures) |
| 2026-10-19 | **A finished objective survives a restart (slice 6) — the done ledger is persisted to a per-project file.** `done.rs` appends one line per **retired-as-done** objective (`DoneRecord {sid, id, text, at}`; text capped verbatim at `DONE_TEXT_CAP = 1500` chars) to `<dir>/done.jsonl`, written from `ThreadState::record_resolved` — the completion-supersede path only — on the (already off-turn) retire path. Best-effort: a filesystem failure never errors. On cold start `ThreadState::restore_done` loads the newest `MAX_RESOLVED` records **for this session** into the resolved set before any new turn is judged, and emits `done-restore: N finished objectives`. | Upstream `53a1cd0` (claude-local !204, merged `5b40aa39`), issued as the #221 note "finished objectives survive a restart"; graded by `done::tests::a_finished_objective_survives_a_restart_verbatim`, `done::tests::a_superseded_pin_is_written_and_restored_through_threadstate`, and `done::tests::the_persisted_text_is_capped_verbatim`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **Restore is session-scoped and keeps only the newest entries.** `restore_done` skips every record whose `sid` differs from the live session (so a second session in the same directory restores none of the first's entries, matching session-scoped recall, ledger #228 row 21) and keeps the newest `n`, oldest dropped. A missing file, or an unreadable line, is an empty restore — never an error. | The #221 note (other sessions' entries are never restored) + row 21; graded by `done::tests::another_sessions_entries_are_never_restored`, `done::tests::restore_keeps_only_the_newest_n`, and `done::tests::a_missing_file_restores_nothing_not_an_error`. | — | — (unit fixtures) |
| 2026-10-19 | **The tier is ARMED at the CLI seam (slice 7) — the wire that slice 5 lacked a caller for.** `Agent::with_thread_tier_for_session(config_home, session_id)` builds the `ThreadState` with its per-project done file beside the dynmem store (`<config_home>/dynmem`), restores this session's finished objectives into the done ledger **before** the first turn is judged, builds the live judge, and calls `with_thread_tier` in one step — hiding `jack-dynmem` types so the CLI names only jack-core. Both `Agent` construction sites in `jack-cli` (`turn.rs`, the `-p` turn; `interactive.rs`, the TUI loop) now call it beside `with_dynmem_store`. An empty session id, or a disabled tier (`JACK_DYN_MEM_THREAD` falsy), arms nothing. The judge reaches the wire only under `live-transport`: `jack-core` gains a `live-transport` feature forwarding `jack-dynmem/live-transport`, and `jack-cli`'s own feature forwards it — off by default so the rustc-1.87 build stays green. | The #221 note (the arming "is the next increment and touches the CLI wiring"); graded by `agent::tests::with_thread_tier_for_session_arms_a_session_only` and the reused tier tests (`done::tests::*`, `thread::tests::*`, `thread_judge::tests::*`). | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **Identity + standing-rules slots — injected first of all, never retired (ledger #228 row `3ccec48`).** `ThreadState` gains a **standing** collection (the **identity slot** first by convention, then the standing-rules slots) held in a separate vec, so **no** pin retirement path (`observe_turn`'s supersede / topic-switch / abandonment / cap-eviction) can reach it. `standing_ledger` renders it as **one** item (`thread://standing`) under `STANDING_HEADER`, and `inject_pins_first` now orders the head **standing → live pins → done ledger → recall**, so the durable frame is never the cap's victim. `identity()`/`standing()`/`set_standing`/`with_standing` are the accessors. | Ledger #228 row `3ccec48`; graded by `thread::tests::standing_slots_are_injected_first_of_all_and_never_retired` and `thread::tests::standing_survives_cap_eviction_that_drops_live_pins`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **The live judge's private runtime is dropped safely — the drop-in-async defect (slice 7 follow-up).** The live judge owns a private `tokio::runtime::Runtime`; the `Agent` that holds it is dropped at process teardown **inside** the session's own `#[tokio::main]` runtime, and tokio **panics** dropping a `Runtime` from within an async context ("Cannot drop a runtime in a context where blocking is not allowed"). `LiveTransport` now hands its runtime to a plain thread when a runtime is ambient (`Handle::try_current()`), dropping it directly otherwise — so the judge is safe to build and drop on the session's async path. The defect was latent in slice 3 (no production caller armed the judge until slice 7). | CI pipeline 4720 (`feature-live-transport` and `msrv-floor`): `crates/jack-cli/tests/held_session.rs` exited 101 with that panic at process teardown; graded by `thread_judge::tests::dropping_the_live_judge_inside_a_runtime_does_not_panic`. | — | — (unit fixtures) |

**Non-coverage (slice 2).** The judge client is **not yet wired to a `ThreadJudge`** by itself — that
is slice 3, which supplies `HttpThreadJudge` (above). `HUNCH_REF` / `hunchProvision` (auto-starting
the judge service) is **not** ported — the reference's provisioner `git clone`s and `pip install`s a
service into `$HOME`, which the observer's own launch-safety note records as a network side-door (§
the #202 provenance row), not a behaviour to reproduce.

**Non-coverage (slice 3).** The live judge is a real `ThreadJudge` but is **not yet wired into the
agent loop**: nothing holds a `ThreadState` beside the fold cache or calls `observe_turn` yet (that
is the same #220 fold-wiring gap as slice 1, `jack-core/220-fold-core`). *(Superseded by slice 5
above: the tier is now held beside the fold cache and `observe_turn` is called at the turn seam.)*
`live_thread_judge` builds a
private `tokio` runtime and `block_on`s the client, so its call site **must** be off the session's
async runtime (a `spawn_blocking`/dedicated thread) — a `block_on` inside the session's own runtime
would panic; this is documented on the function and is the contract the wiring must honour. The
`hunchBoolAccurate` re-ask (raise `Effort` to `max` when a durable verdict lands in the unsure middle
band) is **not** ported: slice 3 sends `High` for the per-turn pin check and the service default for
the retire check, and does not yet re-ask on a shrug.

**Non-coverage (slice 1).** The **live judge client** is a trait seam only: `UnreachableJudge`
(always fail-open) ships, but no fire-and-forget network judge is wired, and the tier is **not yet
wired into the agent loop** — `ThreadState` is not held by the fold cache and `inject_pins_first` is
not yet called at the attachment build (#220's wiring is a separate, unmerged branch,
`jack-core/220-fold-core`; the pin set is designed to live beside `FoldCache` there). *(Superseded
by slice 5 above: `ThreadState` is held beside the fold cache and `inject_pins_first` is called at
the attachment build.)* `touch`/eviction
relevance is a token-overlap proxy for the judge's own relevance read, which arrives with the live
judge. This module is **additive** to `crates/jack-dynmem` (new `thread` module; one new
`RecallSource::Pin` variant; one new `jack_config` knob).

**Decision AWAITING OPERATOR** (recorded here, not assumed): `DEFAULT_STALE_TURNS = 6` (the
abandonment window) is a Jack-side choice — the reference had no such rule. The operator may want a
different window, or abandonment keyed on the judge rather than on token overlap.

**Decision AWAITING OPERATOR — the check wording (slice 3).** The tier's `threadState.ts` is not
readable here (absent from the staging bundle; the live copy is clean-room-blocked), so the *exact*
`pin_check`/`switch_check`/`retire_check` strings are **not** available. The slice-3 strings are
modelled on the two sanctioned operator-authored analogue judges that ARE staged
(`memory-orchestration/turnJudge.ts`, `memory-orchestration/supersedeJudge.ts`) and carry the ledger
#228 constraints, but they are **provisional**: the operator should pin them against the real
`threadState.ts` before the tier is relied on in a live session.

**Decision AWAITING OPERATOR — the standing-slot header (ledger #228 row `3ccec48`).** As with the
check wording, the tier's `threadState.ts` is not readable here, so the operator's exact
`STANDING_HEADER` string is not available; the shipped string is provisional, modelled on the two
sibling headers (`THREAD_PIN_HEADER`, `RESOLVED_HEADER`). Likewise the *shape* of the two slots —
whether "identity" is a distinct single slot versus the first entry of one standing set — is modelled
here as one ordered collection (identity first). The operator should pin both before the tier is
relied on in a live session.

**Non-coverage (row `3ccec48`).** The standing slots are **library** capability: `set_standing` /
`with_standing` exist and are tested, and `inject_pins_first` injects them first, but **nothing sets
them in production yet** — the CLI arming (`with_thread_tier_for_session`) does not populate an
identity or standing-rules slot. What the identity/standing text *is* (the system prompt? the
session's standing rules?) is an operator decision, so wiring it is deferred rather than guessed.

**Decision AWAITING OPERATOR — which retirements populate the done ledger (slice 4).** The contract
(`01c7718e`) says "retired pins are not deleted — they go to the done ledger". Slice 4 records the
pins the reply **resolved** (the completion-supersede path, the "delivered" sense the ledger header
speaks to: *things the user asked that you already delivered*). The tier's other retirement paths —
topic-switch, abandonment, cap-eviction — are **not** routed to the ledger here, because a pin
evicted while still *open* is not "delivered"; calling it so would recreate the exact failure the
ledger exists to prevent. The operator's later correction comment (`13d31e79`) reframes those paths
(a switch **parks** an unfinished objective as a recallable handle; an unfinished objective is never
dropped), which is a change to the **flat-tier retirement model** itself — tracked with the groups
slice below, not silently folded into this one.

**Non-coverage (slice 4).** The `THREAD_PIN_HEADER` constant is exposed and golden-tested but the
live pins are still injected one `RecalledItem` per pin (slice 1) rather than as one header-framed
block; framing the live-pin block with `THREAD_PIN_HEADER` pairs naturally with the working-memory
**groups** slice (the operator's `HEAD_CHECK` groups model), where the active objective is injected
in full as one item. The durable cold-start ledger (`53a1cd0`, `thread-done.jsonl`) is **no longer**
in this slice's non-coverage — it lands in slice 6 (below). The retire/park **reason** distinction
is still **not** in this slice. *(Superseded by slice 5 above: the tier is now wired into the agent
loop; the pin-group framing remains open.)*

**Non-coverage (slice 6).** The done-file is a **library** capability: `ThreadState::restore_done`
exists and is tested, but **nothing calls it in production yet** — the tier itself is still armed
nowhere (no `with_thread_tier`/`with_done_log` call site outside tests), so a live session does not
yet persist or restore. The arming (build the `ThreadState` + `DoneLog` + live judge and call
`with_thread_tier`) is the next increment and touches the CLI wiring. Only the verbatim `text` is
read back on restore; `topic`/`turn` are reconstructed empty, which is sufficient for the done
ledger (it injects the verbatim ask) but is not a full round-trip of the pin. *(Superseded by slice
7 above: the CLI now arms the tier at both `Agent` construction sites, so a live session persists
on retire and restores on cold start.)*

**Non-coverage (slice 7).** The arming wires the **state**, the **done file**, and the **judge**, but
the tier still does not inject as one header-framed block (the pin-group framing from slice 4's
non-coverage remains open, paired with the working-memory **groups** slice), and the retire/park
**reason** distinction is still absent. The restore is a partial pin round-trip: only the verbatim
`text` is read back (`topic`/`turn` reconstructed empty), per slice 6. The judge's live reach is
gated on `live-transport`: under the default rustc-1.87 build the judge is the fail-open floor, so
the tier is armed but a quiet no-op — the arming is wired, not yet exercised end-to-end until a
`live-transport` build runs against a judge service. The three "Decision AWAITING OPERATOR" items
(check wording, which retirements populate the done ledger, `DEFAULT_STALE_TURNS`) remain open.
