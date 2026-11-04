# Provenance — core — #434 a new brief is still the live instruction after the fold

**Provenance class: `own design` (no reference source).** The claim is about Jack's own request
assembly and its own `--debug` output, so there is no reference capture to cite. The incident
evidence is the J1 session `36588063-605a-4e44-b0a0-737023a05f9e` and its debug sink
`~/.jack/debug/jack-1062582.txt` (2026-11-02 05:31Z, build `a65e122c`).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **On every request of a turn, the request's final user-role text block is the turn's live brief — never an empty tool result, never the previous task's state.** The measured failure: on J1 at 05:31Z the new brief B was seated correctly on the turn's opening request (`jack-fold: #416 ask-reseated … blocks_above=249`; `request final_user chars=370 preview="Supervisor: !1059 p8197 publish-voice red…"`), the model read one file, and the very next request printed `jack-fold: synthetic-lifted … blocks=1 anchor=1` and `request final_user chars=0 user_blocks=127 messages=252 preview=""` — the final user-role block was the tool result, while B sat at the head (`#337`). The lane answered the previous task ("Confirmed the pushed state … Stopping here per instruction"). The same `chars=0` line recurs on the prior turn's later requests (05:24:23, 05:24:28), so it is every request after a folded turn's first tool round. Session size: 687 content-bearing records, 707,624 bytes of text before B — ≈177k tokens on the repo's default ~4 B/token estimator, past the issue's 150k target; the fold's own `read-ledger`/`synthetic-lifted` lines prove the fold engaged. | `a_new_brief_is_the_live_instruction_after_the_turn_first_tool_round` (`crates/jack-core/tests/fold_live_ask_after_tool_round_434.rs`, RED today): a >150k-token transcript (asserted with the fold's own ruler) ending in task A's completed turn and an unrelated brief B, driven through `Agent::run` with a recall stub so the fold engages, a `Read` tool so the turn has one real tool round, and a scripted provider that answers only from the request's final user-role text block (B's sentinel if present, A's otherwise). It asserts the opening request ends on B (passes), then that the request after the tool round has a **non-empty** final user block carrying B and not A (RED: `chars=0`), and that the turn's answer is about B (RED: the oracle answers A). Built and run on the Jetson, never this host. | `docs/spec/core/turn-brief-survives-fold.md` | — (the incident's session transcript and debug sink are the observation; no reference fixture is owed) |

**Scope, stated as a limit.** This pins the deterministic half — the assembled request on every
request of the turn. It does not bound what a live model does with a correct request; that is
nondeterministic and is not this gate's assertion. It also does not claim the fold is the only
cause: the contract is the observable (the final user block), and a fix may re-seat, restate, or
otherwise keep B last.
