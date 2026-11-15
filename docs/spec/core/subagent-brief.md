# Spec: a sub-agent's result is a typed `Brief`, not prose (#577)

**Area:** `area::core` · **Issue:** #577 · **Status:** spec only — **nothing implemented**; the four
decision points below are carried, not settled (§5) · **Register:** H-01 (constrained decoding,
`docs/harness-implementation-plan.md:66`) and H-06 (post-stream recovery, `:73`)
**Anchor:** every `file:line` below was re-read at `ad3c161b` (the `origin/main` tip this page was
written against). Line numbers cited from older pages are named as such.

> **Clean-room:** Jack's own tree only. No reference source was read and no reference CLI was
> launched. Every claim is a `grep`/`sed` of this repo at the anchor above.

---

## 1. The gap, measured

### 1.1 There is no `Brief` tool

`default_set_with_history_in` (`crates/jack-tools/src/lib.rs:542`) registers exactly thirteen tools:

| Line | Tool | Note |
|---|---|---|
| `:548` | `Bash` | |
| `:549` | `Read` | |
| `:550` | `Glob` | |
| `:551` | `Edit` | |
| `:554` | `Write` | |
| `:556` | `Grep` | behind `#[cfg(feature = "grep-tool")]` |
| `:557` | `TodoWrite` | |
| `:558` | `WebFetch` | |
| `:559` | `WebSearch` | |
| `:562` | `ExitPlanMode` | |
| `:570` | `MonitorTool` | the unwired form; a live session replaces it by name |
| `:574` | `AskUserQuestion` | |
| `:578` | `EnterPlanMode` | |

**No `Brief`, and no tool that returns a schema-checked value.** `grep -rn '"Brief"\|BriefTool'
crates/` returns nothing. `SendMessage`, `Skill` and the `Agent` spawn are wired as *runners* in
`jack-cli`/`jack-core`, not registered in this set, so the issue's own enumeration is right in
substance and off in detail — the authoritative list is the table above.

### 1.2 The worker→lead report is a `String`, and the fold is a string operation

`Completion::report` (`crates/jack-cli/src/subagents.rs:234`) produces the handoff at `:238`:

```rust
let text = crate::turn::final_text(&result.messages);
```

That is the model's final assistant text, verbatim. Everything downstream is string surgery on it,
which is *why* it is surgery: `bound_note` (`:258`) exists as a separate field only because a note
glued onto the raw text is the first thing `ReportFold::max_chars` pushes past the cut, so
`CompletionNotification::folded` (`crates/jack-core/src/agent.rs:685`) re-appends it after the fold.
A typed handoff would make `bound_note` **a field of the value**, not a substring whose survival
depends on where the fold lands. This is the strongest argument in the issue and it holds.

### 1.3 A worker that cannot comply says so in a paragraph

Nothing can force a worker to report an inability. The motivating case is first-hand: a `Plan`
worker dispatched against this repo had no file-editing tools and could not do two of its four
assignments, and said so in prose — discovered only by reading the prose. A required status field
would have made that a refusal at the tool boundary on the first call.

---

## 2. What already exists to build on — and what the issue gets wrong

The issue's decision 2 says *"Reuse `json_schema`/`grammar` constrained decoding … the judge
client already returns exactly-constrained literals with `choice` / `json_schema` / `grammar`
(register row H-01, confirmed by live-gateway probe)."* **This premise does not hold in this tree**,
and a lane must not plan against it.

**(a) No schema is ever sent to a provider.** `grep -rn "json_schema" crates/jack-provider/src/`
returns **0** lines, and `crates/jack-core/src/` returns **0**. The identifier lives in exactly two
files — `crates/jack-cli/src/main.rs:439` (the `Option<String>` CLI field, parsed at `:1404`) and
`crates/jack-cli/src/turn.rs:79` (the resolved `Option<Value>` on `Launch`) — and its only consumer
is a **post-hoc** check at `turn.rs:642`:

```rust
if let Some(schema) = json_schema.as_ref() {
    if let Err(reason) = schema_check(schema, &final_text(&result.messages)) {
```

So `--json-schema` validates the answer **after** the model has already answered. It constrains no
token. There is no `response_format`, `guided_json` or `grammar` field anywhere in the provider
crates.

**(b) The judge's "constrained" is a different mechanism.** `crates/jack-dynmem/src/judge_provider.rs`
does discuss a constraint being "honoured" (`:20-27`), but that is Hunch's own forced-choice
**first-token** constraint with first-token logprobs (rows a–e, `:18-30`) — a verdict classifier,
not a schema-constrained decoder, and it runs behind `JACK_JUDGE_PROVIDER_AUTO` (default OFF,
`:34-39`). Reusing it for `Brief` would mean reusing a verdict mechanism for a return contract.
**It is not a reusable schema-constrained decoding path.** Register row H-01 is `DOING`
(`:66`), and "client half landed" is not the same claim as "schema decoding exists".

**(c) The validator subset is far narrower than "JSON Schema".** `check_schema`
(`crates/jack-cli/src/turn.rs:2035`) implements exactly **two** keywords, then returns `Ok(())`:

- `type` (`:2036`) — and an unknown type is a hard `unsupported schema type` error (`:2046`)
- `required` (`:2055`), which also refuses a non-object output

There is **no `properties`, no `items`, no `enum`, no `additionalProperties`, no nested object or
array checking.** This bites decision 4 directly: the obvious "`status` is one of `done`/`unable`"
contract needs `enum`, which does not exist. Either the subset grows (and then it is a JSON-Schema
implementation with a widening scope) or the status field is validated as a bare `string` and the
*values* are enforced in the tool, not the schema. **That choice belongs with the operator (§5).**

---

## 3. The tool contract (the part a lane *can* settle)

`Brief` is a `Tool` like any other — `name`/`description`/`schema`/`call` (`crates/jack-tools/src/lib.rs:335`
for `schema`). Its distinguishing property is that its **`call` does not execute an effect**; it
records the worker's structured result as the run's outcome. Three consequences a lane can rely on:

1. **The returned value is the handoff.** `Completion::report` stops reading `final_text` for a
   child that called `Brief`, and reads the recorded value instead. Prose remains the fallback for
   a child that never calls it — so this is additive, and no existing child changes behaviour.
2. **`bound_note` becomes a field.** `CompletionNotification::folded` (`agent.rs:685`) renders it
   from the value rather than concatenating a substring, so a long structured result cannot lose
   its PARTIAL tag to the fold (§1.2).
3. **The tool does not validate its own input.** No harness code validates tool input against
   `Tool::schema` — `grep -rn "\.schema()"` finds only the definition marshalling in
   `lib.rs:406-418` and the doc comment at `:339-341` that says the *caller or the tool* does it.
   So `Brief` must validate in its own `call`, exactly as the trait comment allows.

---

## 4. The retry path, shaped on this tree's idiom

One attempt, validated; on a mismatch the validation error is returned as an ordinary
`Outcome::Error` the model can read and correct; **one** correction is allowed; a second mismatch
ends the run with a visible failure. This mirrors two existing rulings and invents neither:

- **prompt-too-long recovery** — one latch, one retry, then fail loud
  (`docs/spec/core/prompt-too-long-recovery.md` §4; the latches it cites are anchored at an older
  sha, so cite the page, not its line numbers).
- **degenerate replies** — discarded and retried **once**, then a visible error (operator ruling
  2026-11-12, recorded on #380; `docs/spec/core/post-stream-recovery-degenerate.md` §1).

A lane may settle this shape. It may **not** settle how many corrections is right without the
operator (§5).

---

## 5. Carried to the operator — the four decisions

These are #577's own four, with the evidence a decision needs. **None is settled here.**

### D1 — Where the schema comes from

| Option | Serves | Costs |
|---|---|---|
| **Call site** — the spawn carries the schema | a lead can ask different workers for different shapes; the motivating `Plan` case can demand `files_changed[]` | the schema travels the spawn wire and must be reachable at the tool boundary in the child |
| **Agent type** — declared once per type | a worker cannot be handed a contradictory schema; one place to read | a lead cannot ask for a shape outside its type's declaration |
| **Type default + call-site extension** | both | two sources of truth to keep coherent |

Evidence: the schema must reach the **child's** tool boundary. Children are spawned with their own
`ToolSet` (the same registration path, `lib.rs:542`), so a per-call schema has to be threaded there.
This is the decision with the most implementation consequence and the least evidence in the tree.

### D2 — Reuse or build the validator

Corrected by §2: **there is no wire-level constrained decoding to reuse.** The real choice is:

- **Lift `check_schema`** (`turn.rs:2035`) into a shared crate and grow it. One validator, no drift.
  This is a refactor of CLI plumbing into a library, and it must not change `--json-schema` output.
- **A second validator in the tool.** Fastest, and drifts from `--json-schema` on the first schema
  keyword added to only one of them.
- **Constrained decoding at the wire.** Strongest, but it does not exist yet (§2a) and provider
  support varies — so it is a *new capability*, not a reuse, and the retry path is still required
  wherever a provider ignores it.

### D3 — The retry shape

§4 gives the tree's idiom. Open: whether one correction is enough for a schema a model cannot see
before its first `Brief` call. A lane may implement one-then-fail; it may not pick a larger bound
without evidence that one fails in practice.

### D4 — How a worker reports it cannot comply

| Option | Reads as | Weakness |
|---|---|---|
| **Required `status`, `unable` a value** | a field the lead branches on | needs `enum` (§2c) or in-tool value checking |
| **Absence of `Brief` means unable** | one path | cannot distinguish *unable* from *broken/crashed* |
| **Separate refusal tool** | explicit intent, two verbs | two tools to teach, two paths to test |

The issue calls this "the point of the item", so it is the decision the operator should make first;
D1 and D2 follow from it.

---

## 6. Acceptance — how #577 will be graded

A lane's work is done when all of these are observable, not when the tool merely exists:

1. A child that calls `Brief` with a valid value delivers that **value** to the lead — asserted as a
   typed field, not as text (so a test cannot pass on prose that happens to parse).
2. A child that calls `Brief` with an invalid value gets the validation error back and, after one
   correction, either succeeds or the run fails **visibly** — with the failure naming the schema and
   the offending value.
3. A child that cannot do the work returns the `unable` contract, and the lead receives it as a
   field — the motivating regression (§1.3) becomes a test.
4. `bound_note` survives a report longer than `ReportFold::max_chars` — the §1.2 defect, currently
   held only by the `:258` workaround.
5. `--json-schema` behaves **byte-identically** to today (if D2 lifts the validator), graded by the
   five existing `schema_check_*` tests at `turn.rs:4190-4222`.

No fixture is owed: this is Jack's own return contract, with no reference surface to capture — the
same disposition as `docs/spec/core/prompt-too-long-recovery.md`.
