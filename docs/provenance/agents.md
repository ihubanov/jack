# Provenance — agents

Observation-backed provenance for the **agents** area (spec: `docs/spec/agents/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Skills load from managed/user/project dirs (`Loading skills from: managed=/etc/claude-code/.claude-local/skills, user=<config-home>/skills, project=[<cwd>/.claude-local/skills]`); the project layer is cwd-only | reference `--debug` log (controlled config home, project skill present) | `docs/spec/agents/skills-subagents-teams.md` §1.1 | `agents/startup-log.txt` |
| 2026-10-04 | Skills are accounted per source and as unconditional/conditional (`Loaded N unique skills (…, managed:, user:, project:, additional:, legacy commands:)`); the reference ships 14 bundled + 1 builtin plugin skill | reference `--debug` log | §1.2, §1.3 | `agents/startup-log.txt` |
| 2026-10-04 | Skills reach the model as an incremental attachment (`Sending N skills via attachment (initial, N total sent)`) — progressive disclosure; skill/command dirs are hot-reload watched | reference `--debug` log | §1.4, §1.6 | `agents/startup-log.txt` |
| 2026-10-04 | Agent definitions load from `<config-home>/agents` and `/etc/claude-code/.claude-local/agents` | reference `--debug` log (rg search paths) | §2.1 | `agents/startup-log.txt` |
| 2026-10-04 | Agents/teams/skills tools `Agent`,`TeamCreate`,`TeamDelete`,`SendMessage`,`ListPeers`,`Skill` — names, descriptions, `input_schema` (e.g. `Agent.isolation` enum `worktree`; `SendMessage.message` string-or-object; `Agent` params description/prompt/subagent_type/model/run_in_background/name/team_name/mode/isolation) | captured `POST /v1/messages` body via the capture gateway | §2.2, §3.1, §3.2 | `agents/tools-agents.json` |
| 2026-10-04 | Teammate mode is read from config and defaults to `auto` (`[TeammateModeSnapshot] Captured from config: auto`); each session binds a UDS inbox at `/tmp/claude-local-<uid>/<pid>.sock` | reference `--debug` log | §3.3, §3.4 | `agents/startup-log.txt` |
| 2026-10-04 | Skill **discovery + malformed handling** (feeds #67): one skill per `<dir>/SKILL.md`; a valid + a no-frontmatter + an unterminated SKILL.md all **loaded** (`Loaded 3 unique skills … user: 3`) — the reference **tolerates** malformed frontmatter (no skip/warn) | reference `--debug` log, controlled config home | `docs/spec/skills/skill-loader.md` §1, §3 | `skills/skill-loader.json` |
| 2026-10-04 | `jack-skills` skill loader (#67): discovers `<dir>/SKILL.md` under the managed/user/project paths (§1.1), parses minimal `key: value` frontmatter (`name`/`description`, directory-name fallback), exposes summary pairs up front with bodies on demand (§1.4), counts per source (§1.2); a missing root contributes nothing (no error). **Malformed/absent frontmatter is TOLERATED — the skill LOADS** (name from dir; body falls back to the whole doc), matching the reference; no skip/warn | **Observed** by `docs/spec/skills/skill-loader.md` §3 (probe: valid + no-frontmatter + unterminated → `Loaded 3 unique skills`, no skip/warning). This **refutes** an earlier "skip + warn" assumption. Not established (§5): any malformed case that IS skipped, `name` source on conflict, cross-layer conflicts | `docs/spec/skills/skill-loader.md` §1–§3, `docs/spec/agents/skills-subagents-teams.md` §1 | `skills/skill-loader.json`, `agents/startup-log.txt` |
| 2026-10-04 | `Agent` tool advertised to the model: name, parameter set (description/prompt/subagent_type/model/run_in_background/name/team_name/mode/isolation), `mode`/`isolation` enums, `required`, `additionalProperties:false`; `jack-core::agents::agent_tool_definition()` mirrors that schema (per-property prose is a concise stand-in — full text deferred to the fixture replay driver while the manifest is `pending`) | captured `POST /v1/messages` body via the capture gateway; fixture-backed assertion `agent_schema_matches_the_fixture_structure` | §2.2 | `agents/tools-agents.json` |
| 2026-10-04 | `SendMessage` to a bare teammate name routes to a file-based team inbox `<config-home>/teams/<team>/inboxes/<name>.json` (JSON array appended on send; message shape `{from,text,summary,timestamp,read}`; sender defaults to `team-lead`), returning `{"success":true,"message":"Message sent to <name>'s inbox","routing":{…}}`; `uds:`/`bridge:` are a different (peering) transport | held reference session + synthetic peer; fixtures `sendmessage-routing.json`, `team-inbox.json`; fixture-backed assertions `routing_result_matches_the_fixture`, `message_json_matches_the_observed_shape`, `inbox_path_matches_the_observed_layout` | §3.2, `docs/spec/peer/peering.md` §4 | `peer/sendmessage-routing.json`, `peer/team-inbox.json` |
| 2026-10-04 | Subagent **execution** round-trip (`tool_use`→spawn→`tool_result` report-back, `run_in_background`) is explicitly **not** observation-backed (spec §2.3, §4; manifest `status: pending`). `jack-core::agents` implements it as **Jack's own design** (plan §5): the child runs with the spec's prompt as its own context, a tool allowlist derived from the observed `Agent.subagent_type` list, and the final assistant text returned as the parent's tool result; background spawn reports `run_in_background` unsupported | Jack design (no observation); acceptance test `spawned_subagent_report_returns_to_the_parent_turn` | §2.2–§2.3, §4 | — |
| 2026-10-04 | Hidden surface `jack --dump-skills [--json]` (#70): accounts skills per source (`managed`/`user`/`project`) as directory names under the **observed** layer paths (§1.1), with exact per-source counts | Surface exercised against a scratch tree (one user + two project skill dirs) — drives the §1.1 layer paths. Loader validation/conditional gating is #67's seam | `docs/spec/agents/skills-subagents-teams.md` §1.1 | — (fixture pending #70) |


| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-13 | **Jack ships its own compiled-in skills — a `bundled` layer (#176; not a reference behavior):** `crate jack-skills` gains a lowest-precedence **`Bundled`** source whose `SKILL.md` bodies are **compiled into the binary** (`include_str!`), plus `discover_bundled()`/`bundled_names()` and `discover_layers()` starting from them; `jack --dump-skills` now accounts a `bundled` layer. Ships **`peers`** and **`team`**, re-authored in Jack's own voice (no vendor word, no copied prose) from Jack's OWN surfaces — the `SendMessage` tool, `uds:<socketPath>` peer addressing, and the teammate bus — not lifted from the reference (the clean-room guard denies reads under its tree, and the vendor-scrub wants Jack's voice anyway). **`board` is deliberately HELD** until its task-board mechanism (#175, `tasks/<uuid>/`) lands: a skill for a subsystem that does not exist is a surface with nothing behind it. `takeover`/`herdr-browser` are nice-to-have, not in this change. The **compiled-in form is a supervisor ruling under precedent, NOT an operator ruling** — the plugin mechanism (#155/Plugins) is itself open, so a built-in must not depend on it; if plugins later deliver these, the sources move, the decision does not reverse | `cargo test -p jack-skills --lib` → **9 passed** (incl. `bundled_skills_are_compiled_in` — names `["peers","team"]`, all source=`Bundled`; and `bundled_skills_load_at_lowest_precedence` — with every on-disk layer absent the bundled skills still load); `cargo check -p jack-skills -p jack-cli` exit 0. No local *build* (the no-build rule) — `check`/`test --lib` only | `#176`; `docs/spec/skills/skill-loader.md`; `docs/claude-local-inventory.md` (8-ours/18-vendor; RULED `1a37ce3`) | `crates/jack-skills/bundled/{peers,team}/SKILL.md` |

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **The reference exposes `orchestrate` as a bundled skill/command, but NOT `remember`, `verify` or `loop` (#177).** The `system`/`init` event of the reference's `--print --output-format stream-json` carries its own `slash_commands` and `skills` arrays. In BOTH captured environments (vintage `1.0.0-local+g77c04285d.20261004` — the held pin) `orchestrate` appears in BOTH arrays, while `remember`, `verify` and `loop` appear in NEITHER — even though `docs/claude-local-inventory.md` §2 lists all four as vendor-derived bundled command *files*. The file-based inventory and the runtime-exposed surface therefore disagree for **3 of the 4** operator-approved clean-room targets; recorded, not reconciled. **Non-coverage:** the arrays are read exactly as captured (both used `--bare`); whether `remember`/`verify`/`loop` are disabled by config, unregistered, or absent is not determined. The four commands' *behaviour* (what each does when invoked) is **not** observed — that is the remaining step (`docs/spec/agents/bundled-commands.md` §5). **Not read:** no reference source was read; this is an execution's own output, per the clean-room guard. | reference `--print --output-format stream-json` `init` event (`slash_commands` / `skills` arrays) — two independent captures | `docs/spec/agents/bundled-commands.md` §2 | `tui/stream-json.jsonl`, `tui/stream-json-session-hooks.jsonl` |
| 2026-10-20 | **`remember`, `verify` and `loop` are UNREACHABLE in the reference — the §2 absence is genuine, not a listing effect (#177).** Invoked as slash commands (`-p "/remember …"` etc.), each is accepted then resolved to no skill: the turn ends with `result: "Unknown skill: remember"` / `"Unknown skill: verify"` / `"Unknown skill: loop"`, `num_turns: 2`, and `duration_api_ms: 0` — the capture gateway recorded **zero** request bodies, so no model turn was sent. This is the decisive test §2.1 called for: the three names are absent from the arrays AND do nothing when invoked. **Non-coverage:** the underlying why (disabled / unregistered / absent-from-build) is still not distinguished; only the observable outcome — `Unknown skill: <name>`, no turn — is established. **Not read:** an execution's own output, not source. | reference `-p "/<name> PROBE_MARKER"` `--output-format stream-json` in a fresh scratch `CLAUDE_CONFIG_DIR` (netns-isolated, via the capture gateway which recorded no request) — three invocations | `docs/spec/agents/bundled-commands.md` §2, §4 | `agents/177-bundled-command-behaviour.txt` (section A) |
| 2026-10-20 | **`/orchestrate` with NO arguments injects a usage template and makes no tool use (#177).** The command expands the user message to a `<command-message>`/`<command-name>` wrapper followed by `Usage: /orchestrate <your request>` and a one-line `Example: /orchestrate find all API endpoints and document their authentication methods`; the control turn (`hello`) carries the literal text `hello` and **no** `<command-message>` block, so the block is attributable to the command. **Non-coverage:** this is the template only; what the reference's model would then do with it is not observed (the gateway returns a canned turn). **Not read:** an execution's own output, not source. | reference `-p "/orchestrate"` against `conformance/tools/capture_gateway.py` (records the sent request body) vs a plain `-p "hello"` control, same launch | `docs/spec/agents/bundled-commands.md` §4, §5 | `agents/177-bundled-command-behaviour.txt` (section B) |
| 2026-10-20 | **`/orchestrate <args>` injects a programmatic-analysis block into the turn (#177).** After the `<command-message>`/`<command-name>`/`<command-args>` wrapper, a second injected block headed `# Orchestrated Analysis: <args>` reports `*Executed 3 exploration steps (3 successful)*` and a raw-evidence section with per-step fenced output. The steps ran in the process cwd, so the observable is the TEMPLATE (step list + raw-evidence fences + a synthesis line), not a fixed result. **Non-coverage:** (a) the cwd was an empty scratch dir, so step results were empty; (b) the `Synthesis failed (SyntaxError … "event: mes" …)` line is an INSTRUMENT artifact — the capture gateway answers with an SSE stream and the command's synthesis sub-call tried to JSON-parse it, so the synthesised NARRATIVE is not observed, only the failure line. **Not read:** an execution's own output, not source. | reference `-p "/orchestrate list the files in this repo"` against `conformance/tools/capture_gateway.py` (records the sent request body) | `docs/spec/agents/bundled-commands.md` §4, §5 | `agents/177-bundled-command-behaviour.txt` (section C) |

# Provenance — agents / free lead (#180)

Provenance for the free-lead seam (`docs/spec/agents/orchestration.md`, plan §0
`JACK_REWRITE_PLAN.md:49`). **Jack's own design, not an observation.** The `Agent` tool's
*model-facing* schema — including the `run_in_background` boolean — is observed (fixture
`conformance/fixtures/agents/tools-agents.json`). What is **not** observed, and is recorded here
so it is never read as parity: the **execution** round-trip (`tool_use` → spawn → `tool_result`)
is explicitly not reproduced by observation (`crates/jack-core/src/agents.rs:6`, spec §2.3/§4),
and the report-back contract is Jack's own (plan §5 names the agent loop a core concern). No
execution of the reference was performed for any row below — none could be.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-12 | The observed **input** half only: the `Agent` tool advertises a `run_in_background` boolean property | captured `POST /v1/messages` body via the capture gateway (reused from the M0 fixture) | `docs/spec/agents/skills-subagents-teams.md` §2.2 | `agents/tools-agents.json` |
| 2026-10-12 | **NOT OBSERVED — Jack's own design:** a `run_in_background` spec is dispatched off the lead's turn; `SubagentRunner` returns a `SpawnHandle` at once (the lead does not block); the child's terminal report is deposited on a `NotificationChannel` attributed to that handle; the lead folds it in on its next turn (orchestration spec §4.1 required result-return, §7 invariant 9). **No execution of the reference produced this** — the round-trip is out of observation by construction. | Jack design (plan §5; `agents.rs:6` non-observation) — unit tests in-crate, not a reference run | `docs/spec/agents/orchestration.md` §3 H2, §4.1, §7 | — |
| 2026-10-12 | `BackgroundDispatcher` — the "scheduler/notification channel that is not part of this seam" (`agents.rs:330`) — is a **trait whose contract jack-core owns** (dispatch returns before the child finishes; the report must land on the channel). No scheduler is executed or observed in this crate; the caller supplies the runtime. | Jack design (no reference counterpart observed) | `docs/spec/agents/orchestration.md` §3 H2 | — |
| 2026-10-12 | M7 crown-jewels gate gains a `free_lead` capture key with a **negative sample**: a transcript carrying the seam's error string scores FAIL, an empty capture INVALID — so the gate can now go red for the jewel's absence (it could not before). | Gate is Jack's own (`conformance/gates/m7-crown-jewels/gate.py`); the M7 capture is generated from a Jack run, not the reference | — | — |
| 2026-10-13 | **The lead's communication contract (operator ruling 2026-10-13, `docs/operator-decisions.md` @ 486339a).** A teammate's report is **folded, not forwarded**: the lead-side fold (`ReportFold`, applied in `Agent::fold_background_reports` for a background report and in `SubagentRunner` for a foreground one) caps the report at a stated length contract and appends a marker; the **full** report is retained on the `NotificationChannel` as evidence-on-request, never carried into the reply by default. **Jack's own design, NOT observed** — no reference execution produced this. | Jack design (operator ruling; no reference counterpart observed) — unit tests in-crate | `docs/spec/agents/orchestration.md` §4.1, §5; `docs/operator-decisions.md` (lead-voice ruling) | — |
| 2026-10-13 | M7 crown-jewels gate gains a `lead_voice` capture key with a **negative sample** scoring the lead's final reply shape for a status-class turn: a report over the caps, or a reply carrying the raw `[background subagent` fold marker (a relay), scores FAIL — so the voice criterion can go red, not merely be asserted. | Gate is Jack's own (`conformance/gates/m7-crown-jewels/gate.py`); the capture is generated from a Jack run | — | — |

# Provenance — agents / free-lead dispatcher wiring (#181)

Provenance for the **second half** of the free-lead crown jewel: not the seam
(`docs/provenance/agents/180-free-lead.md`, `crates/jack-core/src/agents.rs`) but the **wiring of
that seam into the shipped binary** (`crates/jack-cli`). #180 landed the library half — the
`SubagentRunner`, `BackgroundDispatcher` trait and `NotificationChannel` — but nothing in
`jack-cli` attached a dispatcher, advertised the `Agent` tool, or handed the lead a report
channel, so the shipping binary took the seam's error branch ("run_in_background subagents are
not yet supported …") and the model could not call `run_in_background` at all. That is the #140
shape (library has it, CLI refuses it), second instance.

**Jack's own design, not an observation.** The `Agent` tool's model-facing schema (including the
`run_in_background` boolean) is observed (fixture `conformance/fixtures/agents/tools-agents.json`);
the **execution** round-trip (`tool_use` → spawn → `tool_result`) is explicitly out of observation
(spec §2.3/§4), and the dispatcher is the trait `agents.rs` already names as "not part of this
seam". No execution of the reference was performed for any row below — none could be.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-13 | **NOT OBSERVED — Jack's own design:** `jack-cli` now wires the free-lead seam. The `Agent` tool is advertised to the model in the live `-p`/held turn (`crates/jack-cli/src/turn.rs`) and the interactive launch (`crates/jack-cli/src/interactive.rs`); a real `BackgroundDispatcher` (`subagents::RuntimeDispatcher`) runs each `run_in_background` child on this process's tokio runtime and deposits its terminal report on the shared `NotificationChannel`, attributed to its `SpawnHandle`; the lead (`Agent::with_background_reports`) drains that channel at the top of each turn, so the report folds in without a user prompt. Before this, the binary refused `run_in_background` and the model had no `Agent` tool. **No reference execution produced this** — the round-trip is out of observation by construction. | Jack design (plan §5; `agents.rs` non-observation) — verified end-to-end by the M7 `free_lead` capture against the built binary, not a reference run | `docs/spec/agents/orchestration.md` §3 H2, §4.1, §7 | — |
| 2026-10-13 | The `Agent`-tool runner and the lead share **one** `AnthropicWire` (`subagents::SharedProvider`, an `Arc`), because `AnthropicWire` is not `Clone`; a child's tools are the built-in set narrowed by the spec's `ToolAllowlist` and judged by the same permission-gated runtime as the lead's. **Jack's own design, NOT observed.** | Jack design (no reference counterpart observed) | `docs/spec/agents/orchestration.md` §3 H2 | — |
| 2026-10-13 | The M7 crown-jewels gate reads the base URL Jack **actually** reads: `JACK_BASE_URL`, the name #153 made canonical (`jack_config::BASE_URL_KEYS`). The gate previously read `ANTHROPIC_BASE_URL` — a name #153 **deleted** — so it could block on a variable Jack no longer consults and launch the binary with no base URL. The self-test now proves the gate **BLOCKS when `JACK_BASE_URL` is unset** (rc 2, no verdict), so the same rot cannot recur silently on the next rename. | Gate is Jack's own (`conformance/gates/m7-crown-jewels/gate.py`); both the block and the free-lead capture are generated from a Jack run, not the reference | — | — |


| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | **Discovered skills reach the MODEL on the live turn (#187; Jack's OWN design, not observed parity):** both live-turn paths — `crates/jack-cli/src/turn.rs` (the `-p`/held turn) and `interactive.rs` (the TUI) — now build the request `system` as `JACK_SYSTEM_PROMPT` **plus a `## Skills` section** naming every skill the loader discovered (bundled + managed/user/project, #67/#176) and carrying each skill's body; a new hidden `jack --dump-system-prompt [--json]` prints exactly what the model is sent. Before this, `jack_skills::discover_layers` was read from exactly ONE place (`--dump-skills`), so the two skills Jack ships were compiled into the binary and invisible to the model — the third capability-present/surface-absent defect in two days (after #140 and #181). **The mechanism is Jack's own design and is labelled so, not passed off as parity:** the reference exposes a lightweight skill *summary* and loads bodies **on demand** (`docs/spec/skills/skill-loader.md` §1.4); Jack has no on-demand skill-load surface, so it discloses the summary **and** the body **up front** — a deliberate divergence, chosen because a skill the model cannot read is a skill it cannot use. The subagent-type roster is **#169** (the `agents` subcommand, `--agent`/`--agents`) and is **linked, not duplicated** — this change only tells the model about what already exists | `cargo check -p jack-cli` clean, and again with `--features live-transport` (covers `turn.rs`) and `--features tui` (covers `interactive.rs`) — `Finished`, no errors. `ops/skills-advertised-gate.sh --self-test` → **3 checks pass** (a binary that advertises its skills is GREEN; the same skill present-on-disk-but-absent-from-the-model-surface is RED; the copy is exercised). The gate against the **pre-#187 artifact** (`0b503363`) → **RED**: `jack --dump-system-prompt` is `error: unknown option` and all four advertisements (the on-disk probe, its body, `peers`, `team`) are missing — the model was sent no skill surface | `#187`; `docs/spec/skills/skill-loader.md` §1.4; `#169` (linked, subagent roster) | `crates/jack-cli/src/skills.rs`; `ops/skills-advertised-gate.sh` |

# Provenance — agents — P-21 / P-22 sub-agent definitions and the environment trailer

**Provenance class: `operator-specified` — NOT `observed`.** No row here cites an execution of the
reference. The prompt text is `docs/HARNESS_AGENT_PROMPTS.md` — the **operator's own document**
(#230 operator ruling, 2026-10-17): §9 (fallback + trailer) is used **verbatim**, byte-for-byte, with
the assembly-time voice rename applied. (This supersedes the earlier "Jack's own text" wording.) The
document is written by the operator, not captured from the reference.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **A sub-agent runs on its OWN system prompt, not the lead's (P-21).** The definition record carries the type name, the when-to-use text shown to the lead, the model choice (`inherit` or a named model), and the sub-agent's own system prompt; the tool allow/deny list stays in the existing `tool_allowlist` (one source of truth, reachable via `SubagentDefinition::allowlist`). `crates/jack-cli/src/subagents.rs`'s `ChildFactory::build` no longer inherits the lead's `system` — it sets Jack's own sub-agent prompt. Before this the child was built from the lead's config, so every sub-agent discipline (Explore's read-only habit, Plan's refusal to write, the verifier's `VERDICT:` contract) was unenforced by construction. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §1; graded by `agents::tests::definition_record_carries_type_when_to_use_model_and_system` and `agents::tests::subagent_runs_on_its_own_prompt_not_the_leads` (the prompt must not contain the lead's `JACK_SYSTEM_PROMPT`). | `docs/HARNESS_AGENT_PROMPTS.md` §1 | — (unit fixtures in the test module) |
| 2026-10-17 | **The environment trailer (P-22) is the document's §9 Notes fence verbatim.** After its own prompt, a sub-agent receives the §9 `Notes:` text byte-for-byte (cwd **resets between bash calls**, absolute paths in the report, no emoji, no colon before a tool call), then the **lead's `# Environment` block**. The §9 fence's own `{{ENVIRONMENT BLOCK}}` placeholder line is substituted by that block — **reused, never re-rendered here** (the assembler's render, P-01/P-02/P-13). | Implemented as `SUBAGENT_TRAILER_NOTES` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::the_trailer_is_the_spec_notes_fence` (constant == the fence minus the placeholder), `trailer_states_the_cwd_reset_as_a_correctness_note`, and `trailer_reuses_the_assembler_environment_block`. | `docs/HARNESS_AGENT_PROMPTS.md` §9, §2.11 | `docs/HARNESS_AGENT_PROMPTS.md` §9 |
| 2026-10-17 | **The fallback prompt (P-29) is the document's §9 fence verbatim.** A definition that supplies no prompt of its own still gets the §9 fallback, byte-for-byte. | Implemented as `FALLBACK_SUBAGENT_PROMPT`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` and `agents::tests::subagent_runs_on_its_own_prompt_not_the_leads`. | `docs/HARNESS_AGENT_PROMPTS.md` §9 | `docs/HARNESS_AGENT_PROMPTS.md` §9 |
| 2026-10-18 | **The P-22 wire: a spawned child's prompt carries the lead's `# Environment` block (the residual of #230).** The trailer existed and `subagent_system_prompt` accepted an `environment_block`, but both call sites (`crates/jack-cli/src/turn.rs`, `interactive.rs`) passed `String::new()`, so the trailer's environment block was **empty on every spawn** — the child never saw its environment. Now `ChildFactory` holds the session `Facts` and `build` derives the block with the assembler's own render (`prompt::environment_block`, §2.11 with placeholders filled), so an empty block is unrepresentable: there is no call site that could pass one. | **Operator-specified (§2.11), not observed** — the block text is `docs/HARNESS_AGENT_PROMPTS.md` §2.11, rendered by the assembler. Graded by `subagents::tests::spawned_child_prompt_carries_the_leads_environment_trailer` at the **child seam** (`ChildFactory::build` → `AgentConfig::system`), asserting the child prompt ends **byte-for-byte** with `prompt::environment_block(&Facts)` — the same bytes the lead carries. | `docs/HARNESS_AGENT_PROMPTS.md` §2.11, §9 | — (unit fixture in the test module) |

**Non-coverage:** does not write the individual sub-agent prompts (P-23..P-29); does not render the
`# Environment` block (that is the assembler's, P-01/P-02/P-13). The `vendor-voice` and
`anthropic-trace` gates run over all of this text — no prompt section names a vendor in the binary's
voice.

# Provenance — agents — P-23 / P-24 / P-25 the core sub-agent prompts

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The prompt text is `docs/HARNESS_AGENT_PROMPTS.md` — the **operator's own document**
(#230 operator ruling, 2026-10-17): §3 (general-purpose), §4 (Explore) and §5 (Plan) are used
**verbatim**, byte-for-byte, with only the assembly-time voice rename applied (see the core
`230-lead-prompt-verbatim.md` fragment). This **supersedes** the earlier "Jack's own text, written
from the §N checklist" approach (`docs/prompt-assembly-plan.md` §1); the document is written by the
operator, not captured from the reference.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **`general-purpose` (P-23) is the document's §3 fence verbatim.** All tools; the §3 text is carried byte-for-byte. `subagent_definition(None)` (and any unknown type) returns it. | Implemented as the `GENERAL_PURPOSE_SUBAGENT_PROMPT` constant in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::core_agent_prompts_carry_their_spec_fence`. | `docs/HARNESS_AGENT_PROMPTS.md` §3 | `docs/HARNESS_AGENT_PROMPTS.md` §3 (the fence is its own fixture) |
| 2026-10-17 | **`Explore` (P-24) is the document's §4 fence verbatim.** Read-only is still enforced by the allowlist; the §4 text (systematic investigation, many tool calls, cite paths and line numbers) is carried byte-for-byte. | Same constant mechanism; graded by the same two tests. | `docs/HARNESS_AGENT_PROMPTS.md` §4 | `docs/HARNESS_AGENT_PROMPTS.md` §4 |
| 2026-10-17 | **`Plan` (P-25) is the document's §5 fence verbatim.** Read-only allowlist unchanged; the §5 text (README-only process, the Critical Files for Implementation trailer) is carried byte-for-byte. | Same constant mechanism; graded by the same two tests. | `docs/HARNESS_AGENT_PROMPTS.md` §5 | `docs/HARNESS_AGENT_PROMPTS.md` §5 |

**Non-coverage:** the *memory-omission* behaviour the spec attributes to Explore (§4: "project memory
files are intentionally omitted from its context") is a context rule, not prompt text, and Jack has no
memory-file injection to omit yet. `verification` (§6), `statusline-setup` (§7), the takeover agent
(§8), the fallback + trailer (§9) and the `Agent`-tool delegation guidance (§10) are handled in their
own fragments. `vendor-voice` / `anthropic-trace` run over all of it — the document names no vendor,
and the product's own name is not a vendor name.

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

# Provenance — agents — P-28 (+ the `--dump-agents` surface, register move)

**Provenance class: `operator-specified` — NOT `observed`.** The prompt text is
`docs/HARNESS_AGENT_PROMPTS.md` §7, the **operator's own document** (#230 operator ruling,
2026-10-17) — used **verbatim**, byte-for-byte, with the assembly-time voice rename applied. (This
supersedes the earlier "Jack's own text from the §7 checklist" wording.) The JSON it documents is the
reconciled field list (`docs/spec/tui/statusline.md` §1), shared with T-34 — and the §7 fence already
carries that list, so they agree by construction.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **The `statusline-setup` sub-agent's prompt (P-28) is the document's §7 fence verbatim.** Read + Edit only (its `tool_allowlist` is `Only([Read, Edit])`); the §7 text converts a shell PS1 to a `statusLine` command and documents the JSON the command receives on stdin. The fields the reconciliation dropped (`cost`/`totalUsd`, the permission `mode`) are absent from the fence — asserted. | Implemented as `STATUSLINE_SETUP_SUBAGENT_PROMPT` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::statusline_setup_documents_the_reconciled_field_list`. | `docs/HARNESS_AGENT_PROMPTS.md` §7, `docs/spec/tui/statusline.md` §1 | `docs/HARNESS_AGENT_PROMPTS.md` §7 |
| 2026-10-15 | **A hidden `jack --dump-agents [--json]` surface.** It prints each sub-agent type's when-to-use text and its **own** system prompt (`own_prompt: true`), or the fallback where a type supplies none. It emits the **rendered** prompt (`jack_core::subagent_own_prompt`, the voice rename applied), not the raw document fence, so no scrub stand-in reaches this shipped surface (#230 supervisor ruling). Same contract as its siblings: hidden, present in the default build, exit 0 on success. | Implemented in `crates/jack-cli/src/dump.rs` over `jack_core::SUBAGENT_TYPES` + `subagent_own_prompt`; graded by `agents::tests::subagent_types_enumerates_every_definition`. | — (Jack's own surface, siblings of `--invoke-tool` #46) | — |

**Register moved in this MR:** the P-20..P-30 rows in `docs/prompt-assembly-plan.md` §3 move from
`ABSENT`/`PARTIAL` to `PRESENT`, each citing the MR that shipped it (!338, !342, !344, !345, this
one); the two **non-coverage** limits are recorded in their own rows (P-24's memory-omission is a
context rule, not prompt text; P-30's fork regime is not implemented). P-31 stays `N/A`.

**Non-coverage:** the TUI side of the statusline (T-34) is jack-tui's; this row documents the
schema it must agree with, both ways, per the register.

# Provenance — agents — P-30 the `Agent` tool's delegation guidance

**Provenance class: `operator-specified` — NOT `observed`.** The reproduced text is
`docs/HARNESS_AGENT_PROMPTS.md` §10, the **operator's own document** (#230 supervisor ruling,
2026-10-18) — the two fenced blocks the document carries are used **verbatim, byte-for-byte**: "put
in verbatim every part the doc reproduces". (This supersedes the earlier "Jack's own text from the §10
checklist" wording.) The one part the document says is **not reproduced in full** (§10, final
paragraph — how to *write* the sub-agent's task, with worked examples) keeps Jack's **existing** text,
marked in the constant's doc comment as the gap; it is not invented. The `input_schema` still mirrors
the observed reference schema (unchanged).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The `Agent` tool's description (P-30) reproduces both §10 fences verbatim.** The classic-delegation block (when to reach for the Agent tool; do not over-use it; do not re-do the delegated work yourself) and the fork-mode block (an `Agent` call with no `subagent_type` creates a background fork that keeps its output out of context; "**If you ARE the fork** — execute directly"). These fences carry no scrub stand-in, so the assembly-time voice rename leaves them untouched. The document's "not reproduced in full" gap (guidance on writing the task, worked examples) is filled with Jack's existing first/last paragraphs, marked as the gap in the const's doc comment. | Implemented as `SPEC_AGENT_DELEGATION`, `SPEC_AGENT_FORK` and `AGENT_TOOL_DESCRIPTION` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::the_delegation_fences_are_the_spec_text` (each constant == its document fence, byte-for-byte) and `agents::tests::agent_tool_description_carries_the_spec_delegation_fences`. | `docs/HARNESS_AGENT_PROMPTS.md` §10 | `docs/HARNESS_AGENT_PROMPTS.md` §10 (the two fences; the document is its own fixture) |

**Non-coverage:** fork **mode itself** is still not implemented — an omitted `subagent_type` resolves
to the `general-purpose` type, not a background fork that keeps output out of the lead's context. The
description now announces the regime (the document reproduces it), so the register row records the
runtime gap explicitly (`docs/prompt-assembly-plan.md` P-30). The `vendor-voice` / `anthropic-trace`
gates run over this text — the document names no vendor.

# Provenance — agents — P-31 the session-takeover sub-agent prompt

**Provenance class: `operator-specified` — NOT `observed`.** The prompt text is
`docs/HARNESS_AGENT_PROMPTS.md` §8, the **operator's own document** (#230 operator ruling,
2026-10-17). The document marks this agent's prompt *generalised*; the supervisor ruling (2026-10-18)
is that the **generalised text IS the spec** — used **verbatim as written**, not re-verbatim-ified and
not reworded to be more specific. Its `CLI` tokens name command-line **applications** ("an upstream
CLI installation", "this CLI" install), not the product stand-in, so the assembly-time voice rename
does not touch them (the bare-`CLI` ruling).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The `claude-takeover` sub-agent's prompt (P-31) is the document's §8 generalised fence verbatim, and the agent is registered.** It migrates project config and chat transcripts from an upstream CLI installation into Jack and sets up session takeover; it uses the prompt's `takeover` subcommand, reads the upstream config READ-ONLY, and reports the resume command. The §8 fence carries no product stand-in, so it is unrenamed. | Implemented as `SESSION_TAKEOVER_SUBAGENT_PROMPT` (and wired into `subagent_definition(Some("claude-takeover"))`) in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::takeover_prompt_is_the_generalised_spec_text_verbatim`. | `docs/HARNESS_AGENT_PROMPTS.md` §8 | `docs/HARNESS_AGENT_PROMPTS.md` §8 |

**Non-coverage:** the `takeover` **subcommand** the prompt names is not yet implemented in Jack — the
prompt presupposes it (register row P-31, `docs/prompt-assembly-plan.md` §3). The agent is registered
with its own prompt and Read/Edit/Write/Bash/Glob/Grep allowlist; the surface it drives is still the
gap. The `vendor-voice` / `anthropic-trace` gates run over this text — the document names no vendor.

