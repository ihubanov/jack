# Prompt assembly plan — register for `docs/HARNESS_AGENT_PROMPTS.md`

Companion to `docs/harness-implementation-plan.md` (`H-`) and `docs/tui-implementation-plan.md`
(`T-`). One `P-` row per unit of work. SAGE holds the live card (`idempotency_key` = the row id);
this file is the durable index. Same status vocabulary and the same four-count reporting.

---

## 0. Where Jack stood when this register was filed (2026-10-15)

*(Kept as the baseline the rows below were scored against; the current state is the §2/§3 status
columns, not this paragraph — re-measured 2026-10-22, when every lead section P-04…P-13 and the
sub-agent prompts were present at the shipped seam.)*

Jack then sent **one flat constant** as the request `system` on every turn —
`JACK_SYSTEM_PROMPT`, `crates/jack-core/src/agent.rs:35-41` at filing (now `:37-52`), four sentences
of identity. There was no assembler, no section list, no cache boundary, no environment block, no
memory injection, and no tool policy in the prompt at all.

Sub-agents were worse than partial. `crates/jack-core/src/agents.rs` knew subagent **types** and
their tool allowlists (`tool_allowlist`, `:163`) because the `Agent` tool's description was
observed — but the file contained no `system` field anywhere. **A spawned sub-agent was sent no
system prompt of its own.** Every sub-agent behaviour the harness spec relies on — Explore's
read-only discipline, Plan's refusal to write, the verifier's `VERDICT:` contract — was unenforced
by construction.

## 1. The one decision that is not mine (AWAITING OPERATOR)

`HARNESS_AGENT_PROMPTS.md` says of itself that the sub-agent prompts "are stored as literal strings
and are reproduced **verbatim** (scrubbed)". That makes the document two different things at once,
and the two halves cannot be treated alike:

- Its **structure** — the assembly order, the section list, the static/dynamic boundary, the
  per-subagent record (`agentType` / `whenToUse` / tool allowlist / model / own prompt), the
  environment trailer, the `VERDICT:` contract — is architecture. Implementing it copies nothing.
- Its **text** — ~700 lines of prompt reproduced from the reference's own definitions — is
  derivative text. Committing it would put the reference's strings in Jack's binary and in a repo
  that is published to GitHub.

That collides with the rule this whole project is built on: the reference is observed **by execution
only, never by reading its source**, and every provenance row cites an execution. It also collides
with the standing ruling that **docs may name the vendor but the binary's own voice may not** — the
ruling that turned !291 red and was fixed by !326.

**Proceeding under this assumption, which the operator can overturn:** implement the structure in
full, and write **Jack's own text** for every section and every sub-agent, using the spec as the
behavioural checklist — what each section must accomplish — and not as copy source. This is the
safer default and it is better for Jack regardless: Jack's prompt should sound like Jack. The
alternative (ship the text verbatim) is the operator's call alone, and nothing below is blocked
waiting for it.

Two consequences recorded so the distinction survives:

- Provenance class for every row here is **`operator-specified`**, never `observed`. No row may be
  filed under a provenance row claiming an execution.
- The `vendor-voice` and `anthropic-trace` gates run over all of it. A prompt section that names the
  vendor in the binary's voice is a gate failure, not an allowlist candidate.

**SUPERSEDED (2026-10-17, #230).** The default above ("Jack's own text") was overturned: the operator
ruled that `docs/HARNESS_AGENT_PROMPTS.md` is used **verbatim** — the document is the source, only its
own `{{PLACEHOLDERS}}` substituted — and #230's description reads "same approach as !343". This is why
the section constants below are the document's fences byte-for-byte, with a golden test
(`golden_assembled_prompt_bytes`) reading `want` from the document so the two cannot drift. The
scrubbed stand-ins ("the CLI"/"the Assistant", and the product-referring bare `CLI`) are renamed at
assembly by `prompt::VOICE_SUBSTITUTIONS` (supervisor ruling), leaving the fences pinned. Three further
scope calls were resolved by the supervisor, not here: §10 (reproduce every part the doc carries; keep
Jack's text for the "not reproduced in full" gap), §8 (the *generalised* text is the spec), and bare
`CLI` (product-referring → the product's name; generic → unchanged).

---

## 2. The assembler (spec §1, §2)

| id | row | status | evidence / gap |
|---|---|---|---|
| P-01 | A prompt **assembler**: ordered named sections concatenated per session, replacing the single constant | `PRESENT` | `prompt.rs` registry; the live `-p` turn, the interactive launch and `--dump-system-prompt` all compose through `session_facts::compose`. Pinned at the shipped-binary seam by `crates/jack-cli/tests/dump.rs::dump_system_prompt_carries_every_spec_section_in_order` — the assembled body carries P-05…P-13 in the document's order, not a flat constant |
| P-02 | A **static/dynamic boundary**: everything above it is identical across sessions and cacheable, everything below is per-session | `PRESENT` | enforced in `assemble_with`; `the_static_prefix_is_byte_identical_across_sessions` (static prefix) and the conditional-section-above-the-line refusal test pin it; the shipped-binary order test above also pins the split between P-10 and P-11 (the dynamic tail starts there). **Non-coverage:** the wire still sends one `system` block with no `cache_control` marker — the boundary is ordering-only today (`docs/spec/core/system-prompt.md`) |
| P-03 | Identity preamble, with the interactive and non-interactive variants distinguished | `PRESENT` | `SPEC_IDENTITY` is the §2.1 fence verbatim. **Non-coverage** (architect ruling 5, 2026-10-23; same convention as P-04): only the interactive variant is shipped — the interactive/non-interactive *distinction* has no consumer until an SDK path exists, so it is declared, not carried as PARTIAL |
| P-04 | Intro section, including the security-testing posture and the no-guessed-URLs rule | `PRESENT` | `SPEC_INTRO` = §2.2 fence verbatim; **non-coverage:** the Output Style first-sentence rewrite (couples with P-15) is not implemented |
| P-05 | `# System` — output is user-visible, permission modes and denial handling, `<system-reminder>` tags are system-sourced, suspected injection in tool results is flagged to the user, hook feedback counts as the user's, context is compacted automatically | `PRESENT` | `SPEC_SYSTEM` = §2.3 fence verbatim; pinned by `golden_assembled_prompt_bytes` (!343 text, measured this MR) |
| P-06 | `# Doing tasks` | `PRESENT` | `SPEC_DOING_TASKS` = §2.4 fence verbatim; pinned by the golden test |
| P-07 | `# Executing actions with care` — reversibility and blast radius, confirm before hard-to-reverse or outward-facing actions, authorization does not generalise, no destructive shortcuts around obstacles | `PRESENT` | `SPEC_EXECUTING_CARE` = §2.5 fence verbatim; pinned by the golden test |
| P-08 | `# Using your tools` — prefer the dedicated tool over shell, track work, parallelise independent calls | `PRESENT` | `SPEC_USING_TOOLS` = §2.6 fence verbatim; pinned by the golden test |
| P-09 | `# Tone and style` — including `file_path:line_number` references | `PRESENT` | `SPEC_TONE_AND_STYLE` = §2.7 fence verbatim; pinned by the golden test |
| P-10 | `# Output efficiency` | `PRESENT` | `SPEC_OUTPUT_EFFICIENCY` = §2.8 fence verbatim; pinned by the golden test |
| P-11 | `# Session-specific guidance` — assembled from whichever bullets apply to the session | `PRESENT` | `SPEC_SESSION_GUIDANCE` = §2.9 fence verbatim, a DYNAMIC section placed first below the boundary; the standard-profile bullet set is rendered as-is. This MR |
| P-12 | Memory / persistent-instruction files injected verbatim | `PRESENT` | `prompt/memory.rs` + `Facts::memory_files`; resolved from `<config-home>/JACK.md` + `<cwd>/JACK.md` by `jack-cli/src/session_facts.rs`, shown at `--dump-system-prompt` — landed !351 (`jack-core/p-conditional-sections`, merge `8ca633d1`, merged 2026-10-15); registered `prompt.rs:179` (measured `1d4f394b`) |
| P-13 | `# Environment` — cwd, git-or-not, platform, shell, OS version, model identity and cutoff; the extra worktree warning; any additional working directories | `PRESENT` | `SPEC_ENVIRONMENT` is the §2.11 fence verbatim, placeholders kept as placeholders and filled at assembly (`environment`); the worktree warning + extra dirs are appended. Both the **lead** (the live turn composes through `session_facts::compose`) and the **sub-agent trailer** receive it: the trailer's block is derived from the session `Facts` **inside `ChildFactory::build`** (`prompt::environment_block`), so an empty block is unrepresentable — the two child call sites (`turn.rs:588`, `interactive.rs:482`) no longer pass `String::new()`. !338; the wire is !397 (#230 P-22). The **lead** half is pinned by a committed wire test — `crates/jack-cli/tests/dump.rs::dump_system_prompt_carries_the_environment_section_to_the_lead` asserts the shipped binary's `--dump-system-prompt` (the same `compose` the live turn and TUI send) carries `# Environment` with the cwd and model-identity lines; this turns the previously execution-only lead evidence into a red-on-regression test. OBSERVED COST (pre-wire): the installed build guessed a macOS home dir and burned a turn. |
| P-14 | `# Language` — **always present**, naming the configured language or **English** at the default, and **re-asserted as the last system bytes of every model call** | `PRESENT` | `prompt/language.rs` + `Facts::language` (setting `language` / `JACK_LANGUAGE`); landed !351 (`8ca633d1`). Made always-on by !1237 (`24b95d83`) after a session with no anchor drifted out of its stated language (#515): the section now renders at the default too, so the language is **stated, not assumed**. **#515 recurrence (this MR):** the section alone did not hold in a long agentic session — it sits above the whole dynamic tail (MEMORY, `# Environment`, MCP instructions, the appended skills section) and thousands of tokens from the generation point, and a live turn drifted into Chinese with the anchor present but buried. The anchor is now ALSO carried as `AgentConfig::language_anchor` and appended **after** every per-call system block in `Agent::system_for_request`, so it is the final system bytes on every model call of the turn (a constant ~35 B; the transcript is untouched, so the `#434`/`#470` message-tail properties are not disturbed). One `language::render` feeds both copies, so they cannot drift. `--system-prompt` gets no re-assert (the override owns its prompt). Pinned by `the_language_anchor_is_reasserted_as_the_last_system_bytes_on_every_call` (two calls, tool round in between), `without_the_opt_in_the_system_block_is_sent_unchanged`, and `the_tail_anchor_matches_the_assembled_section_and_yields_to_an_override`. **Non-coverage:** the drift was observed in a live session; the fix is a request-shape property, and whether any given model now honours it is not measured. |
| P-15 | `# Output Style: <name>` — only when a style is active, and it also rewrites the intro's first sentence | `PRESENT` | `prompt/output_style.rs` + `Facts::output_style` (setting `output_style` / `JACK_OUTPUT_STYLE`); the intro coupling (P-04) is **not** implemented — P-04 itself is `PRESENT`, only the coupling is absent. Landed !351 (`8ca633d1`); registered `prompt.rs:194` (measured `1d4f394b`) |
| P-16 | `# MCP Server Instructions` — one sub-heading per connected server that supplied instructions | `PRESENT` | `prompt/mcp_instructions.rs`; `jack-mcp` `connect` captures the initialize `instructions`, and only **connected** servers reach `Facts::mcp_servers` (a failed server is never advertised) — landed !351 (`8ca633d1`); registered `prompt.rs:199` (measured `1d4f394b`) |
| P-17 | `# Scratchpad Directory` — only when a per-session scratchpad is enabled | `PRESENT` | `prompt/scratchpad.rs` + `Facts::scratchpad` (setting `scratchpad` / `JACK_SCRATCHPAD_DIR`); landed !351 (`8ca633d1`); registered `prompt.rs:204` (measured `1d4f394b`); #542: with the setting on and `JACK_SCRATCHPAD_DIR` unset the directory is `<config-home>/scratchpad/<session-id>` (`default` when no id resolves), never the shared `<config-home>/scratchpad` |
| P-18 | `# Function Result Clearing` — only when tool-result clearing is on, naming how many are kept | `PRESENT` | `prompt/function_result_clearing.rs` + `Facts::clearing_kept` (setting `functionResultClearing` / `JACK_FUNCTION_RESULT_CLEARING`); landed !351 (`8ca633d1`); registered `prompt.rs:209` (measured `1d4f394b`) |
| P-19 | The closing summarize-tool-results reminder | `PRESENT` | `SPEC_SUMMARIZE_REMINDER` = the §2.12 fence verbatim (its two-column bullet-nesting indent stripped — markdown list nesting, not prompt text); an ALWAYS-on `Dynamic` section placed LAST in the registry ("always, near the end" — not gated on P-18). Pinned by `the_reminder_matches_its_spec_fence`, `the_summarize_reminder_is_always_present_and_last`, and the golden test. #230 P-19 slice |

## 3. Sub-agents (spec §3–§9)

| id | row | status | evidence / gap |
|---|---|---|---|
| P-20 | A **sub-agent definition record**: type name, when-to-use text shown to the lead, tool allow/deny list, model choice (inherit or a smaller model), and its own system prompt | `PRESENT` | `SubagentDefinition` (`crates/jack-core/src/agents.rs`): type name, when-to-use, `ModelChoice`, own `system`; the allow/deny list stays in the one `tool_allowlist` source of truth. !338 |
| P-21 | A sub-agent runs on **its own** prompt, not the lead's | `PRESENT` | `ChildFactory::build` (`crates/jack-cli/src/subagents.rs`) sets `config.system` from `subagent_system_prompt(type, env)` instead of inheriting the lead's. !338 |
| P-22 | The **environment trailer** appended to every sub-agent: absolute paths only (cwd resets between calls), return absolute paths, no emoji, plus the same `# Environment` block | `PRESENT` | `subagent_trailer`; the `# Environment` block is the assembler's own §2.11 render (`prompt::environment_block`), derived from the session `Facts` **inside `ChildFactory::build`** so it is never empty. Wired at the two call sites (`turn.rs`, `interactive.rs`), no longer `String::new()`. !338; #230 P-22 wire |
| P-23 | `general-purpose` — all tools; complete the task fully, report concisely for relay | `PRESENT` | `GENERAL_PURPOSE_SUBAGENT_PROMPT`. !349 (merged `7b061bb8`); superseded verbatim by !379 (merged `022a1cf6`) |
| P-24 | `Explore` — read-only enforced by the allowlist, thoroughness levels, cites paths and line numbers; memory files deliberately omitted from its context | `PRESENT` | `EXPLORE_SUBAGENT_PROMPT`; read-only allowlist already present. **Non-coverage:** the *memory omission* is a context rule, not prompt text — Jack has no memory-file injection to omit yet. !349 (merged `7b061bb8`); superseded verbatim by !379 (merged `022a1cf6`) |
| P-25 | `Plan` — read-only, explores then returns a step-by-step plan, ends with the critical-files list | `PRESENT` | `PLAN_SUBAGENT_PROMPT`. !349 (merged `7b061bb8`); superseded verbatim by !379 (merged `022a1cf6`) |
| P-26 | `verification` — adversarial; may write ephemeral scripts to a temp dir but never touch the project; every check carries the command and its real output; ends with a parseable `VERDICT: PASS\|FAIL\|PARTIAL` | `PRESENT` | `VERIFICATION_SUBAGENT_PROMPT` + a `tool_allowlist` arm denying Agent/ExitPlanMode/Edit/Write/NotebookEdit. !349 (merged `7b061bb8`); superseded verbatim by !379 (merged `022a1cf6`) |
| P-27 | The **verification contract** bullet in the lead's own prompt: the lead owns the gate and must verify before reporting completion | `PRESENT` | `JACK_SYSTEM_PROMPT` gains a `# Verification` section naming `subagent_type="verification"`. !349 (merged `7b061bb8`); superseded verbatim by !379 (merged `022a1cf6`) |
| P-28 | `statusline-setup` — Read and Edit only; the statusline JSON schema it documents | `PRESENT` | `STATUSLINE_SETUP_SUBAGENT_PROMPT` documents the **reconciled** field list in `docs/spec/tui/statusline.md` §1 (the same list `T-34` emits) — not a second schema; Read+Edit only. This MR |
| P-29 | The default / fallback sub-agent prompt for a definition that supplies none | `PRESENT` | `FALLBACK_SUBAGENT_PROMPT` is the §9 fence verbatim; every registered type now supplies its own prompt, so it is the `unwrap_or` default only. This MR |
| P-30 | Delegation guidance in the `Agent` tool's description: when to delegate, when not to, and the fork regime if enabled | `PRESENT` | `AGENT_TOOL_DESCRIPTION` carries **both** §10 fences the document reproduces (classic delegation, fork mode) verbatim — 2026-10-18 supervisor ruling: "put in verbatim every part the doc reproduces". The part the doc says is "not reproduced in full" (how to write the prompt/worked examples) keeps Jack's existing text, marked as the gap. **Non-coverage:** fork *mode itself* is still not implemented (an omitted `subagent_type` resolves to `general-purpose`), so the description announces the regime while the runtime does not yet branch on it. This MR |
| P-31 | session-takeover sub-agent | `PRESENT` | `SESSION_TAKEOVER_SUBAGENT_PROMPT` is the document's §8 *generalised* fence verbatim as written (2026-10-18 supervisor ruling: the generalised text **is** the spec). The agent is registered; the `takeover` **subcommand** the prompt names is still not implemented (the prompt presupposes it). This MR |

## 4. Non-agent prompt surfaces (spec §12)

Listed so the inventory is honest; each is tracked under the `H-` series, not here.

| id | row | status | tracked as |
|---|---|---|---|
| P-32 | Conversation compaction prompt | `ABSENT` | the `H-` §5 rows |
| P-33 | Memory extraction / consolidation prompts | `ABSENT` | the `H-` memory rows + the dynmem port |
| P-34 | Output styles as injected response-shaping prompts | `ABSENT` | with P-15 |
| P-35 | Small single-purpose helper prompts (prompt suggestion, doc maintenance, date parsing, vision bridging) | `ABSENT` | **OUT OF SCOPE for v1** — architect scope call (ruling 6, 2026-10-23), reversible on the operator's word, not attributed to him. None of the four is a Jack surface element; each is a reference-internal helper prompt and becomes a separate future item if ever wanted: (a) prompt suggestion, (b) doc maintenance, (c) date parsing, (d) vision bridging |
| P-36 | The judge / classifier prompts that score and gate memory writes and recalls | `ABSENT` | `H-01`, which depends on #206 for logprobs |
| P-37 | The **operating-discipline overlay** (spec §2): confirm-before-change, produce → check → correct, belief revision, graceful recovery, calibration — always on; plus a memory-tier half (large data via scripts, delegation and long-horizon planning, memory discipline, vision via a describer) appended only when the memory tier is on | `PRESENT` | `SPEC_OPERATING_DISCIPLINE` registered as the last `Static` section (`crates/jack-core/src/prompt.rs`), so it sits above the cache boundary and is byte-identical across sessions; the memory-tier half is `SPEC_MEMORY_DISCIPLINE` in `crates/jack-core/src/prompt/memory_discipline.rs`, a `Dynamic` section gated on `Facts::memory_tier` — the P-14..P-18 emptiness pattern, absent when off. The spec states these as **behavioural requirements, not prompt copy**, so the words are written fresh (like `self_description`) rather than fenced; `the_operating_discipline_is_always_present`, `the_memory_tier_discipline_is_gated_on_the_memory_tier` and `the_operating_discipline_names_no_vendor` pin it. **Live source, no settings key (#405):** `Facts::memory_tier` is no longer hard-wired — a session takes it from `SageSurface::memory_tier_is_live()`, the same surface its SAGE tools use, so the section describes the tier that actually exists; `--dump-system-prompt` takes it from `SageSurface::memory_tier_is_served()`, which reports only a node that is already answering and never starts one. Both the off and on states are pinned by the memory-tier fact tests and `the_memory_tier_discipline_is_gated_on_the_memory_tier`. This MR |

---

## 5. Counts at filing

| ABSENT | PARTIAL | PRESENT | GATED / DONE | N/A |
|---|---|---|---|---|
| 28 | 7 | 0 | 0 | 1 |

36 rows.

## 6. Sequencing

1. **P-01 + P-02** — the assembler and the boundary. Nothing else in this file can land without it,
   and retrofitting the cache boundary later means re-auditing every section.
2. **P-13** — `# Environment`. Cheapest row with real behavioural payoff: the model currently cannot
   see its own working directory, platform or shell.
3. **P-21 + P-22** — give sub-agents their own prompt and the environment trailer. Until this lands,
   every row in §3 has nowhere to be installed.
4. **P-26 + P-27** — the verifier and the contract that makes the lead call it.
5. **P-05, P-07, P-08** — the behaviour sections that describe machinery Jack already has
   (permission modes, hooks, dedicated tools) and currently never mentions to the model.
6. The remainder, with each conditional section (P-14..P-18) landing together with the feature it is
   conditional on — a section that announces a capability Jack does not have is a lie in the prompt.

A note on testing, learned from the dynmem port: **"identical when the feature is off" is a property
to prove, not to assert.** P-01 must land with a golden test over the assembled prompt bytes, so a
later section cannot silently change what every turn sends.

## 7. Register movement — 2026-10-15 (measured on main, not inferred)

The register must MOVE or it cannot do the job it was filed for. `P-01`, `P-02`, `P-13` move from
`ABSENT` to **`PARTIAL` — merged but NOT WIRED**: !336 built the assembler and `!324`/CI are green,
yet `git grep 'prompt::' crates/jack-cli/` returns **zero** and `agent.rs:67` still sends the flat
`JACK_SYSTEM_PROMPT`. A unit test over `assemble()` is exactly what let this ship dead, so the test
that matters asserts at the WIRE (the provider was handed `# Environment` + the real cwd). `P-05`,
`P-07`, `P-08` move `ABSENT` -> **IN-FLIGHT** (!343). Rows do not go to `DONE` on a merged MR alone —
only on the exit test that would have caught the dead path.

## 8. Register movement — 2026-10-23 (measured at `1d4f394b`)

`P-12`, `P-14`, `P-15`, `P-16`, `P-17`, `P-18` move `IN-FLIGHT` -> **`PRESENT`**. The MR named in
their evidence, `jack-core/p-conditional-sections`, is **!351**, merged 2026-10-15 as `8ca633d1`;
its branch head `0d94a703` is an ancestor of main. Measured at `1d4f394b`,
`crates/jack-core/src/prompt.rs`: `Facts` carries `memory_files`, `language`, `output_style`,
`scratchpad` and `clearing_kept` (`:69-84`), and the dynamic registry registers `memory` (`:179`),
`language` (`:189`), `output_style` (`:194`), `mcp_instructions` (`:199`), `scratchpad` (`:204`)
and `function_result_clearing` (`:209`). `PRESENT`, not `GATED`/`DONE`: no main gate is named for
each section's wire effect, and the P-15 intro coupling (P-04) remains unimplemented — a
non-coverage note on an otherwise shipped section, not an in-flight one.

**Cite correction, 2026-10-23 (`cabf0983`).** `P-23`–`P-27` cited **!344** and **!342**, which are
`state=closed` with `merged_at=null` — a closed MR is not a landing. The content first reached main
in **!349** (`jack-tools/p28-statusline-surface`, merge `7b061bb8`, 2026-10-15) and was re-landed
verbatim as the operator spec by **!379** (`jack-spec/230-lead-prompt`, merge `022a1cf6`,
2026-10-18); both merge commits are ancestors of `cabf0983`. The rows now cite that pair.
