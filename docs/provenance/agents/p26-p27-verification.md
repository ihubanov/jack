# Provenance — agents — P-26 / P-27 the verification sub-agent and the lead's contract

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The verifier's prompt is `docs/HARNESS_AGENT_PROMPTS.md` §6 — the **operator's own
document** (#230 operator ruling, 2026-10-17), used **verbatim**, byte-for-byte, with the
assembly-time voice rename applied. (This supersedes the earlier "Jack's own text from the §6
checklist" wording.)

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **The `verification` sub-agent's prompt (P-26) is the document's §6 fence verbatim, and it is adversarial.** The §6 text is carried byte-for-byte: try to **break** the work rather than confirm it; two named failure modes; **must not modify the project** but **may write ephemeral scripts to a temp dir**; every check carries the **command run** and the **real output**; at least one **adversarial probe** before PASS; ends with a parseable **`VERDICT: PASS\|FAIL\|PARTIAL`** line. Read-only tools: `Agent`/`ExitPlanMode`/`Edit`/`Write`/`NotebookEdit` are denied. | Implemented as `VERIFICATION_SUBAGENT_PROMPT` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::verification_has_its_own_prompt_read_only_tools_and_the_verdict_contract`. | `docs/HARNESS_AGENT_PROMPTS.md` §6 | `docs/HARNESS_AGENT_PROMPTS.md` §6 (the fence is its own fixture) |
| 2026-10-15 | **The lead's own prompt carries the verification contract (P-27), so the verifier is actually called.** When a turn produces non-trivial implementation (3+ file edits, backend/API or infra change), an independent adversarial check must run **before** the lead reports completion, **regardless of who implemented**; the lead **owns the gate** and spawns `subagent_type="verification"`; its own checks **do not substitute**; on FAIL the lead fixes and resumes the verifier, on PASS it spot-checks a command, on PARTIAL it reports what could not be verified. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §6/§10; graded by `agents::tests::the_lead_prompt_carries_the_verification_contract` (the lead's `JACK_SYSTEM_PROMPT` names the `subagent_type="verification"` call and "you own the gate"). | `docs/HARNESS_AGENT_PROMPTS.md` §6, §10 | — (unit fixture) |

**Why this pair is the highest-value row (per the register):** Jack's own fleet discipline is exactly
this contract, and the project already has the failure modes it names on record — a gate "fixed" from a
first red reading that was a flake, and completion claimed from a self-report rather than an artifact.
Without P-27 the verifier would exist and never be invoked.

**Non-coverage:** does not spawn or drive the verifier; does not implement the individual prompts for
the other types (Explore `P-24`, Plan `P-25`, …). The `vendor-voice` and `anthropic-trace` gates run
over this text — no section names a vendor in the binary's voice.
