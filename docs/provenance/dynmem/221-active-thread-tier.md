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

**Non-coverage (slice 2).** The judge client is **not yet wired to a `ThreadJudge`**: the tier's
`ThreadJudge` trait is **sync** while the judge is an async, fire-and-forget call, so the adapter
that drives `observe_turn` from a completed judgement is the next increment. `HUNCH_REF` /
`hunchProvision` (auto-starting the judge service) is **not** ported — the reference's provisioner
`git clone`s and `pip install`s a service into `$HOME`, which the observer's own launch-safety note
records as a network side-door (§ the #202 provenance row), not a behaviour to reproduce.

**Non-coverage (slice 1).** The **live judge client** is a trait seam only: `UnreachableJudge`
(always fail-open) ships, but no fire-and-forget network judge is wired, and the tier is **not yet
wired into the agent loop** — `ThreadState` is not held by the fold cache and `inject_pins_first` is
not yet called at the attachment build (#220's wiring is a separate, unmerged branch,
`jack-core/220-fold-core`; the pin set is designed to live beside `FoldCache` there). `touch`/eviction
relevance is a token-overlap proxy for the judge's own relevance read, which arrives with the live
judge. This module is **additive** to `crates/jack-dynmem` (new `thread` module; one new
`RecallSource::Pin` variant; one new `jack_config` knob).

**Decision AWAITING OPERATOR** (recorded here, not assumed): `DEFAULT_STALE_TURNS = 6` (the
abandonment window) is a Jack-side choice — the reference had no such rule. The operator may want a
different window, or abandonment keyed on the judge rather than on token overlap.
