# Provenance — dynmem — the judge rides the main route (#278)

**Observed on the running product, not read from a reference tree.** The judge's stop axes were
judging nothing at all, and the log said so in a way that named the mechanism.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | **The stop-axis judge rides the main route when it names no judge of its own.** `JudgeConfig.main_route` is set when a base URL is armed and no judge URL, and no `library` mode, is named; the call is then a `POST <base>/v1/messages` carrying a Messages body with the verdict forced through one `tool_choice` tool (`answer_checks`, one required `number` per check id), and the reply is read back out of the `tool_use` block by `parse_tool_answers`. The service vocabulary (`{context, checks}`, `POST /v1/judge`, `p_yes`) is untouched on the other branch. | Issue #278's log line, `kai-agentic-fleet` pid `1048906`: **18 of 21** stop-axis judgements returned `class=none outcome=unreachable ms=7`, while the main model's own TTFB on the same turns was **2382 ms**. Seven milliseconds is under a round trip, so nothing was on the wire — the judge was still addressed at the loopback default on a box whose only reachable endpoint is its gateway. A gateway answers the judge-service shape with a **200 and no `results`**, which reads as a broken judge rather than a mis-addressed one, so the request shape is switched with the path and not only the host. Graded by `judge::tests::the_main_route_body_forces_the_tool_and_its_reply_is_read_back` (the body and its inverse parser round-tripped, plus prose-only / out-of-range / empty replies failing open) and, over a loopback stub that behaves like the gateway, `judge_main_route::tests::the_main_route_posts_messages_and_reads_the_forced_tool` (asserts `/v1/messages`, the named model, the forced tool, the absence of `checks`, and the verdict read back). | — (no reference page) | loopback gateway stub, `tests/judge_main_route.rs` |
| 2026-12-10 | **The judge borrows the session's model and credential with the route.** With nothing judge-specific named, `model` and `api_key` fall back to the session's own (`jack_config::MODEL_KEYS` / `API_KEY_KEYS`); an explicit judge value still wins in both. | Same #278 ruling — the stop axes reuse the model, auth and gateway the turn already uses, so no separate service has to exist and the local judge becomes an explicit opt-in (`JACK_JUDGE_URL`, or `JACK_JUDGE_MODE=library` for the child). Graded by `judge::tests::the_judge_borrows_the_main_route_when_it_names_none_of_its_own`. | — | — (unit fixtures) |
| 2026-12-10 | **The main route is an armed judge; a bare route is not.** `configured` — the flag the stop gate reads to separate #649's "no judge is armed" refusal from #679's conclude-and-hold — now counts the main route **when a model is named**, because a gateway plus a model is an authority whether or not the operator ever heard of the judge. A borrowed base URL with no model stays unconfigured: nothing told the gateway whom to answer as, which is a mis-addressed judge, not an armed one. Every explicit selector still arms it. `SessionJudge::configured`'s doc is updated to match. | #278 plus #679's distinction, which the flag is for; graded by `judge::tests::the_main_route_arms_the_judge_but_a_bare_route_does_not`. The superseded #838/#679 test (`a_borrowed_route_does_not_make_the_judge_configured`) is folded into it. | — | — (unit fixtures) |
| 2026-12-10 | **A blank judge selector is trimmed before the choice, not after.** A whitespace-only `JACK_JUDGE_URL` now hands over to the main route instead of stranding the judge on the loopback default — the blank case behaves like the absent one. | The #278 fallback order itself; the trim makes "named" and "unset" the only two states. Graded by the blank-URL arm of `the_judge_borrows_the_main_route_when_it_names_none_of_its_own`. | — | — (unit fixtures) |

**Observed vs unobserved (#278).** *Observed*: config resolution for every arm (named judge URL,
named library mode, borrowed route, blank selector, nothing at all); the request the main route is
sent, byte-for-byte, against a loopback stub asserting the path, the model, the forced `tool_choice`,
the schema's required ids, and that `checks`/`context` are absent; and the reply read back through
the forced tool, with prose-only, out-of-range and empty replies failing open. *Unobserved*: a
verdict from a **real** gateway — the stub is shaped to the contract, not measured against a live
endpoint, so whether a given gateway honours `tool_choice` with a forced tool that the model will
actually fill is still open, and with it whether the 7 ms becomes a real judgement in production.
Also unobserved: `max_tokens` sufficiency against a reasoning model — a budget-spent reasoning pass
is #679's `Unusable` and is handled there, not here.

**Non-coverage (#278).** No judge service is retired, ported or reconfigured: an explicitly named
`JACK_JUDGE_URL` and the loopback default still behave exactly as before, and `library` still selects
the child (#224). The main route adds a route, it does not remove one.
