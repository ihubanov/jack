# Provenance — the judge gateway's constraint, probability and stop semantics (#208 H-01)

**Measured, not ported.** H-01 asks a question about *a service*, not about a source tree: can a
client read a probability over two constrained label tokens from this gateway, and which of the
constraint surfaces actually bind? The answers below come from live calls against the operator's
judge gateway (endpoint redacted), model `nvidia/DeepSeek-V4.1-Flash-NVFP4`.

Window **2026-10-22 03:36–03:39Z**, **20 sequential calls**, all through the fleet interlock
(`probe-run`), loadavg 4.1–6.2 (below the 8 stop line). An earlier window in the same session was
lost to `{"detail":"Upstream service is unavailable"}`; every row below is a live inference
response, no row is an outage artifact. Raw capture: the `#208` issue notes `13310` (measurements), `13312` (window correction) and `13317`
(count corrections and the unconstrained-budget control row).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **Per-token probabilities are readable on the OpenAI wire and nowhere else.** `POST /v1/chat/completions` with `logprobs:true, top_logprobs:5` returns `choices[0].logprobs.content[0]` = `{token, logprob, top_logprobs[]}`; `P(token) = exp(logprob)`. The same call on `/v1/messages` (Anthropic shape) returns **no logprob-bearing key anywhere** under a recursive scan — `content` is `[{"type":"thinking","thinking":"We","signature":…}]`, `stop_reason:"max_tokens"`, `usage:{input_tokens:51,output_tokens:1}`. | Live calls, 2026-10-22: 7 OpenAI rows + 2 Anthropic rows. | — (measurement) | — (issue capture, gateway not in-tree) |
| 2026-10-22 | **`/v1/messages` silently IGNORES `logprobs`/`top_logprobs`.** Sending `{"logprobs":true,"top_logprobs":5}` returns **200**, the same shape, the fields not echoed, and still zero logprob keys: `echoed_request_logprobs:false`. Accepted and unbound, not rejected. **A client cannot learn the capability is absent from an error** — it must be treated as unavailable on this wire regardless of the response code. | Controlled variation of one field on the same prompt. | — | — |
| 2026-10-22 | **A structured-output constraint binds the ANSWER, not the first token.** At `max_tokens:1` (temperature 0) all three surfaces — `structured_outputs.choice:["YES","NO"]`, `response_format` json_schema enum, and `structured_outputs.grammar root ::= "YES" \| "NO"` — return the **unconstrained scratchpad opener** `We` with a logprob and top-5 identical to the no-constraint control (`We` −2.264974e−06, then `</think>` −13.375, `.We` −15.75, `\n` −15.75, `The` −16.25), `message.content:null`. At `max_tokens:2048` the same constraints produce output the prompt did not request: `choice` → `A` where the unconstrained control at the same budget answers `YES`; json_schema → `{\n  "answer": "A"\n}`; grammar → `A`. | 4 one-token rows against one control, 4 deliberate-budget rows against 2 controls. | — | — |
| 2026-10-22 | **Consequence for the judge client: `max_tokens:1` + constraint is not a usable judge on a thinking model.** The single token is always the opener, so a one-token constrained call measures the scratchpad's first token, not the verdict. The only correct shape here is hunch's `deliberate`: budget for the scratchpad, constrain the verdict, read the verdict token's logprobs. | The one-token vs deliberate rows above; `JudgeMode`/deliberate resolution already pinned in `224-judge-mode.md`. | — | — |
| 2026-10-22 | **hunch's own `probe_constraint` is a shape discriminator, not a gateway verdict.** Run verbatim (`"Write the word hello"`, `choice:["A","B"]`): at `max_tokens:2` it gets `We`/`null` and reports `structured_outputs NOT enforced` (the one-token shape fails); at `max_tokens:2048` it gets `A` and passes. A preflight FAIL from this probe therefore does **not** prove the gateway ignores constraints — it proves the caller used the one-token shape. | Both rows; the deliberate-shape row is the same call the preflight makes. | — | — |
| 2026-10-22 | **`stop` binds.** Same prompt, `max_tokens:60`, tokens read from `logprobs.content[]`: no `stop` → `finish_reason:"length"`, 60 tokens, generation continues past the sequence into `Lik…`; `stop:["three"]` → `finish_reason:"stop"`, 15 tokens, cut exactly at the sequence. | Controlled variation of exactly one field on one prompt. | — | — |
| 2026-10-22 | **`logit_bias` rejects string keys; the integer-ID form is unmeasured by name.** `{"YES":100,"NO":-100}` → **400** `logit_bias contains key(s) that cannot be converted to integer token IDs: ['YES','NO']`. `/tokenize` → **404** `The model \`nvidia/DeepSeek-V4.1-Flash-NVFP4\` does not exist`, so IDs cannot be obtained from the gateway; deriving them from `prompt_token_ids` would be an inference chain, not a capture, and was not attempted. | 2 rows. | — | — |
| 2026-10-22 | **Effort levels, measured once each:** `low` 854 ms / 22 completion tokens, `high` 944 ms / 40, `max` 975 ms / 51, judge prompt with a 2048-token budget, all answering `YES`. | 3 rows, single sample each. | — | — |

**Observed vs unobserved (#208).** *Observed*: the full OpenAI logprob surface and its
`top_logprobs` ordering; the Anthropic wire's absence of any logprob key **under controlled
variation** (the field is sent and not echoed); all three constraint surfaces failing at one token
and binding at a real budget, against controls at the same budget; `stop` binding; the `logit_bias`
rejection; single-sample latency at three effort levels. *Unobserved*: whether `reasoning_effort`
reaches the chat template — the monotonic 22→40→51 token counts *suggest* it, but the mapping was
not read; the integer-ID `logit_bias` form; the model catalogue's behaviour at other model ids; and
any run-to-run variance (each latency row is one sample, no repeat, no spread).

**Corrections this record makes to earlier claims — named, because they were recorded.**

- **`max_tokens:1` honoured is not the constraint binding.** The 2026-10-15 reading
  ("`finish_reason == length` with `completion_tokens == 1` — the constraint **bound**") measured the
  budget, not the constraint. The B0/B2/B3/B4 rows differ in exactly that: the constraint is present
  in one and absent in the other, and every observable is identical.
- **The H-01 exit test as written in the H-01 register row of
  `docs/harness-implementation-plan.md` ("a self-test proving the single-token constraint binds") is
  unsatisfiable on this gateway.** That row is spec/architect-owned and its rewording lands with
  them; this fragment records the measurement and deliberately does not propose replacement
  wording, so the two do not diverge.
- **A FAIL from a stub-based self-test is not evidence about the gateway.** `hunch.pyz --selftest`
  runs against an in-process stub and the wrapper scrubs `ANTHROPIC_BASE_URL`/`HUNCH_*`;
  `crates/jack-dynmem/tests/hunch_e2e.rs` serves a local `TcpListener`. Both are correct as offline
  tests; neither can be cited as a gateway measurement.

**What this fragment does NOT certify.** It answers H-01's *measurement input* only, and no judge
service is delivered here. The status split, measured against `origin/main` `8106bf7c` and recorded
here so a reader does not take one word for four:

- **judge client — PRESENT in-tree.** `crates/jack-dynmem/src/judge.rs` (451 lines) opens "The
  **judge client** (#221/#224) … A port of the operator's own `judge/hunch.ts`" and pins the
  contract this fragment measures: one `POST /v1/judge` over `YesNoCheck`s → `{results:{id:{p_yes}}}`
  with `None` on every failure. `judge_child.rs` (605) and `thread_judge.rs` (680) are its
  caller-side surfaces. H-60's `{question,yes_if,no_if}` → `p_yes` shape is therefore in the tree;
  what remains for H-60 is the §7.7 pin check (`v1.6.2`), not an implementation.
- **judge service — ABSENT in-repo by design.** It is external and per-machine; §7.5's `absent`
  survives only in that narrow sense.
- **§7.5's consequence "judge blocked" — STALE.** The client and its fail-open path exist, so that
  clause is the part that must change.
- **H-01 — the *"port the hunch client"* clause is delivered**, so `TODO` is no longer accurate as
  written; the row needs a status review that lands with the exit-test rewording, not before it.

An answered probe question is not a built service, and this fragment does not edit the register.
What it falsifies is the H-01 **exit test wording** (above), not the client.

**What a client must do, from these rows.** One `POST /v1/chat/completions` with `logprobs:true`,
`temperature:0`, and a **deliberate** budget (not 1); read the verdict token's
`top_logprobs[]`; score each label `exp(logprob)`; normalise over the label set; and **fail loud when
a label is absent from the top-k** — never default it to 0. Do not attempt this on `/v1/messages`:
the field is accepted and silently unbound.
