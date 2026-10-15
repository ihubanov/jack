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
| observed at | `2026-10-14T17:59:31Z` |

## Captured in this MR (4 of 6)

| case | what it exercises |
|---|---|
| `plain-stream` | a streamed turn — OpenAI SSE `choices[].delta`, `[DONE]` |
| `plain-nonstream` | the same turn with `stream:false` |
| `tool-one` | one function call (`tool_choice:"auto"`), streamed `tool_calls` fragments |
| `tool-two` | **two** tool calls in one assistant message (index 0+1, distinct ids) |

## NOT captured here — named, not glossed (2 of 6)

- **`token-ceiling`** — the instrument has the case, but the run **did not reach the ceiling**
  (`vintage.json` records `finish_length: false`; the model emitted EOS → `finish_reason:"stop"`).
  A "ceiling" fixture that does not demonstrate a ceiling is not evidence, so it is **excluded** and
  owed on a re-run (`max_tokens:6` + a long prompt is already wired in the instrument).
- **`logprobs` / `top_logprobs`** — the instrument has the case (it is **#208's judge input** and
  therefore the priority one) but the run has not produced it yet. Owed on a re-run.

Both are blocked on the capture job's queue — not on the instrument. When the re-run lands, the two
cases are added to this directory in a follow-up commit on the same MR.

## The job

`ci/openai-obs.yml` (job-only; `include:`d by `.gitlab-ci.yml`) brings the server up **on the
runner**, caches the model, and emits `obs-out/` — the files committed here. Committing these
fixtures does **not** re-trigger the job (its `rules` anchor is the capture *inputs* only).

**No adapter code** — this MR is the observation.
