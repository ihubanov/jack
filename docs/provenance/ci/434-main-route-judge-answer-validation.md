# Provenance — ci / the main-route judge check validates the answer, not just the status (#434)

Observation-backed provenance for #434. **Jack's own design, not an observation** — no reference
execution was performed for any row.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **A main-route 2xx is a PASS only when the body carries the forced `tool_use` verdict the live judge path parses.** `check_judge` now runs `main_route_answer_problem` before returning PASS: the body is parsed as `serde_json::Value` and handed to `jack_dynmem::parse_tool_answers` (the same validation the live path uses). An HTML page (proxy/captive portal), a gateway error object, an empty body, a JSON object with no `content` array, or a prose-only reply served as HTTP 200 all FAIL, with the reason naming what was actually returned (status, first line or the error message). | Issue #434 review of #422: the arm returned `Check::pass("judge rides the main route …")` on any 2xx without parsing the body, so a gateway or proxy answering 200 with a login page reported a healthy judge while the live path would treat the same body as `Unusable`. Graded by `vitals::tests::a_main_route_2xx_with_a_well_formed_tool_answer_passes` and `vitals::tests::a_main_route_2xx_without_a_parseable_answer_fails_and_says_why` (loopback stub serving each shape). | — (no reference page) | loopback HTTP stub in `crates/jack-cli/src/vitals.rs` tests |

**Observed vs unobserved (#434).** *Observed*: the main-route arm against a loopback stub for one
well-formed forced-tool reply (PASS) and five malformed 2xx bodies (FAIL, each carrying status and
reason). *Unobserved*: a real gateway's forced-tool JSON shape — the stub is shaped to the contract
`parse_tool_answers` already accepts; whether a given gateway honours `tool_choice` is #278's open
question, not this row's. *Non-coverage*: `check_judge`'s other route (`JACK_JUDGE_URL` → `/v1/judge`)
is unchanged; the cleartext `http://` transport limitation named in #434 is untouched here.
