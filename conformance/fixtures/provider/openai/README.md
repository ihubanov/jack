# OpenAI-compatible wire captures (#206 stage 1)

Observed behaviour of a **real OpenAI-compatible server**, for the `openai-compat` adapter (MR2).
These are EXECUTION captures, not spec recall: each `<case>.request.json` is the exact request body
and `<case>.response.http` is the exact HTTP/SSE response, captured through a logging forward-proxy
by `conformance/tools/openai_observe.py` running on the CI runner.

## Preconditions (which produced them)

See `vintage.json` for the full record. Summary:

| | |
|---|---|
| server | `llama.cpp` **`llama-server`** — `version: 0.6.0-dev (build 11617, commit 14310190c)` |
| model | **Qwen2.5-0.5B-Instruct Q4_K_M**, 491,400,032 B, sha256 `74a4da8c…a9db` |
| endpoint | `POST /v1/chat/completions` (the OpenAI shape, not `/v1/messages`) |
| observed at | `2026-10-15T04:06:24Z` |

## Captured (6 of 6)

| case | what it exercises |
|---|---|
| `plain-stream` | a streamed turn — OpenAI SSE `choices[].delta`, `[DONE]` |
| `plain-nonstream` | the same turn with `stream:false` |
| `tool-one` | one function call (`tool_choice:"auto"`), streamed `tool_calls` fragments |
| `tool-two` | **two** tool calls in one assistant message (index 0+1, distinct ids) |
| `token-ceiling` | `max_tokens:6` **binds** — the final SSE chunk carries `finish_reason:"length"` |
| `logprobs` | non-streaming `max_tokens:1` + `logprobs`/`top_logprobs` — the **#208 judge input** |

### The two that were owed (now captured, with the evidence)

- **`token-ceiling`** — an earlier attempt did not reach the ceiling (the model EOS'd → `"stop"`).
  This capture reaches it: `token-ceiling.response.http` has exactly one `finish_reason`, and it is
  `"length"` (the final chunk, `predicted_n:6`). A ceiling that EOS'd normally would not be evidence;
  this one names the ceiling.
- **`logprobs`** — the OpenAI-shaped judge contract: `stream:false`, `max_tokens:1`, `logprobs:true`,
  `top_logprobs:5`, `temperature:0`. The response is a single JSON body with
  `finish_reason:"length"` and the logprob array **intact** at `choices[0].logprobs.content[0]`:
  the sampled token `Yes` at `logprob:-0.0416`, plus a 5-entry `top_logprobs` (`Yes`, `yes`, `No`,
  `Sure`, `no` with their logprobs). That is what a calibrated judge reads a probability from
  (`P(token)=exp(logprob)`), and it confirms `max_tokens:1` bound (`usage.completion_tokens:1`).

## The job

`ci/openai-obs.yml` (job-only; `include:`d by `.gitlab-ci.yml`) brings the server up **on the
runner**, caches the model, and emits `obs-out/` — the files committed here. Committing these
fixtures does **not** re-trigger the job (its `rules` anchor is the capture *inputs* only).

**No adapter code** — this MR is the observation.
