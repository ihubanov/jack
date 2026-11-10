# Spec: Credential shapes are redacted from tool results (#430)

**Area:** `area::core` · **Issue:** #430 · **Status:** in-tree behaviour (not a reference execution)
**Seam:** `crates/jack-core/src/redact.rs`; applied at the single point every tool result passes
through (`crates/jack-core/src/agent.rs`, after the guarded tool run, before the result reaches the
transcript, the live observer, the §10.2 judge, or a later request).
**Witness:** `a_token_shaped_tool_result_is_redacted_before_it_reaches_the_transcript`
(`crates/jack-core/src/agent.rs`) plus the unit tests in `redact.rs` — required `test` stage.

---

## 1. Why a third line

#430 ships three controls on three different surfaces:

1. `credential-argv-guard.sh` — keep a secret off the command line / out of a CLI reveal;
2. `credential-file-guard.sh` — keep a stored credential from being read;
3. **this** — scrub whatever still reaches a tool result by another route before the loop stores
   it.

A tool result is untrusted, model-visible text. If a tool echoes a token — a file dump, a verbose
error, an `-x` trace that slipped past the guard — that string is copied into the transcript and
re-sent to the model on **every** later request. Redaction is defence-in-depth, not a substitute
for the two guards.

## 2. What is masked

The replacement is the literal `[REDACTED]`. Recognized shapes:

| Shape | Example |
|---|---|
| provider token prefixes | `glpat-`, `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`, `github_pat_`, `xox[baprs]-`, `AKIA…`, `sk-` |
| header values | `PRIVATE-TOKEN: …`, `Authorization: Bearer\|Basic\|Token …` |
| query/assignment values | `private_token=`, `access_token=`, `client_secret=`, `api_key=`, `password=`, `secret=` |
| netrc password line | `machine host login me password …`, `default login bob password …` |
| URL userinfo password | `scheme://user:pass@host` |

Each rule has a minimum body length and a permitted alphabet, so a short lookalike (`task-sk-1`,
`glpat-short`) is **not** masked. The pass is applied to `ToolOutput::content` and, when present,
every string inside `ToolOutput::blocks`.

## 3. The seam

`crates/jack-core/src/agent.rs` calls `redact_tool_output` **once**, on the result of the guarded
tool run, at the point all four readers share:

- the model-visible `tool_result`;
- the returned transcript;
- the live `TurnObserver` events;
- the §10.2 verification judge's `ToolCall` record.

Applying it anywhere else would either miss a reader or double-scrub.

## 4. Declared limits (not invented)

- It cannot recognize an arbitrary secret that carries no shape (a random string in an env dump
  with no key beside it).
- It does **not** scan `ToolOutput::transcript` — the transcript-only payload (a document Read's
  pdf bytes) that is never sent to the model and whose re-encoding could corrupt the file.
- It is a scrubber, not a detector of intent: a spelled-out secret (`password hunter2`) is caught
  by the `password=` shape only when an assignment/header form is used.
- The netrc rule masks a `password` value only where the entry is identifiable as netrc (#500): a
  `machine <name>` or `login`/`account` `<name>` anchors it, or — for a bare `default` entry, which
  has no name — the value carries a digit. A bare-`default` password of all letters is therefore
  left in place, because nothing separates it from a sentence such as `the default password is
  reviewed`. The word `password` alone is not an entry: prose keeps every word.

## 5. What proves it

- `redact.rs` unit tests: each shape is masked; a short lookalike and ordinary text are left
  unchanged (the control that a mask-everything routine cannot pass); blocks are scrubbed while
  `transcript` is kept.
- `agent.rs`: a real one-tool turn whose runner returns `token=glpat-…\nordinary line` asserts the
  model-visible `tool_result`, the returned transcript, and the next request all carry
  `[REDACTED]` and never the token, while `ordinary line` survives.
