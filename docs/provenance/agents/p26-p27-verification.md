# Provenance — agents — P-26 / P-27 the verification sub-agent and the lead's contract

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The structure follows `docs/HARNESS_AGENT_PROMPTS.md` §6 (the verifier) and §10 / the
verification contract as a behavioural checklist; the text is **Jack's own**, never the reference's
reproduced prompt strings. Per `docs/prompt-assembly-plan.md` §1, implementing the structure copies
nothing.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **The `verification` sub-agent has its own prompt (P-26), and it is adversarial.** Its contract: try to **break** the work rather than confirm it; two named failure modes (verification avoidance, and being talked round by the first 80%); it **must not modify the project** (no create/modify/delete in the project dir, no dependency installs, no git writes) but **may write ephemeral scripts to a temp dir** and cleans up; every check must carry the **command run** and the **real output** (a check with no command is a skip, not a PASS); at least one **adversarial probe** before PASS; and it ends with a parseable **`VERDICT: PASS\|FAIL\|PARTIAL`** line. Read-only tools: `Agent`/`ExitPlanMode`/`Edit`/`Write`/`NotebookEdit` are denied. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §6; graded by `agents::tests::verification_has_its_own_prompt_read_only_tools_and_the_verdict_contract` (asserts the prompt text, the read-only allowlist, and that it runs on its own prompt, not the fallback). Registered via `subagent_definition(Some("verification"))` and the `tool_allowlist` arm. | `docs/HARNESS_AGENT_PROMPTS.md` §6 | — (unit fixture in the test module) |
| 2026-10-15 | **The lead's own prompt carries the verification contract (P-27), so the verifier is actually called.** When a turn produces non-trivial implementation (3+ file edits, backend/API or infra change), an independent adversarial check must run **before** the lead reports completion, **regardless of who implemented**; the lead **owns the gate** and spawns `subagent_type="verification"`; its own checks **do not substitute**; on FAIL the lead fixes and resumes the verifier, on PASS it spot-checks a command, on PARTIAL it reports what could not be verified. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §6/§10; graded by `agents::tests::the_lead_prompt_carries_the_verification_contract` (the lead's `JACK_SYSTEM_PROMPT` names the `subagent_type="verification"` call and "you own the gate"). | `docs/HARNESS_AGENT_PROMPTS.md` §6, §10 | — (unit fixture) |

**Why this pair is the highest-value row (per the register):** Jack's own fleet discipline is exactly
this contract, and the project already has the failure modes it names on record — a gate "fixed" from a
first red reading that was a flake, and completion claimed from a self-report rather than an artifact.
Without P-27 the verifier would exist and never be invoked.

**Non-coverage:** does not spawn or drive the verifier; does not implement the individual prompts for
the other types (Explore `P-24`, Plan `P-25`, …). The `vendor-voice` and `anthropic-trace` gates run
over this text — no section names a vendor in the binary's voice.
