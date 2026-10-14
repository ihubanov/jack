# Agentic harness — gap analysis against `docs/AGENTIC_HARNESS_SPEC.md`

**Purpose of this file.** The operator asked for the gaps to be found and listed *separately*, so he can write proper specifications for the ones the harness spec does not already cover. This is that list. It is deliberately not a plan — the plan is `docs/harness-implementation-plan.md`, which tracks the work.

**How this was measured (so a reader can distrust it precisely).** Every status below comes from reading `origin/main` of this repository — `git grep` and file reads over `crates/`, not from the issue tracker and not from anyone's report. Where a term exists only as a wire field, a comment, or a `Cargo.toml` line, it is recorded as ABSENT with that noted, because a field named after a behaviour is not the behaviour. Jack is **16 crates, ~27,400 lines** at the time of writing.

**Status vocabulary.** `ABSENT` — nothing in `crates/` implements it. `PARTIAL` — some of it exists and the remainder is named. `PRESENT` — implemented; may still be unproven. `SPEC-GAP` — the *specification* does not cover it, so there is nothing to implement against yet; these are the ones the operator asked to be able to spec.

---

## Part A — the keystone absences (everything else leans on these)

### A1. §8 The calibrated judge service — **ABSENT**

Nothing in `crates/` matches `yes_if`, `no_if`, `logprob`, `single-token`, or `calibrat*`. There is no judge.

This is the single most consequential gap, because the spec routes **every meaning-decision** through this one service. Counting its dependents in the spec: tool-discovery gating (§7), the turn-end verification gate (§10.2), prompt-hook prose verdicts (§9.3), the runaway "stuck or narrowing?" decision (§12.1), the remote-files question (§12.2), fanout classification (§12.3), recipe applicability and recall relevance and the recall-precision filter (§13.5), supersede minting (§13.7), the fact write gate (§13.8), feedback polarity (§13.10), turn grading (§13.11), memory-map noise filtering (§13.4), auto-dispatch "is this real work" (§11.5), and export scrubbing (§14.8). **Fifteen subsystems cannot be built correctly before this exists**, and each one built without it will be built with a heuristic that the spec explicitly says was measured to be worse.

What a spec already covers: call shape, the `no_if` look-alike rule, effort/latency/accuracy table, the unsure band, the fail-null contract, auto-provisioning, and why there is no fallback model. §8 is implementable as written.

What is **not** covered and needs deciding: how a Rust client reads a constrained single-token probability from *this* gateway (the spec assumes a capability, names no API); what happens on a gateway that will not constrain output at all; whether the judge is in-process or a sidecar for Jack specifically.

### A2. §5 The entire context-window management pipeline — **ABSENT**

No function in `crates/` matches `fn *compact*`. There is no compaction of any kind, therefore none of: the token-accounting thresholds (§5.1), the four compaction modes (§5.2), full/externalized-memory compaction and its nine-section summary (§5.3), context collapse (§5.4), request virtualization (§5.5), working-memory snapshotting (§5.6), or the degradation ladder (§5.7). §15.6 token estimation is also absent (`estimate_tokens` — no match).

Consequence to state plainly: **Jack cannot survive a long session.** Every number in §18's "Context" block is unimplemented, and the first long task will hit the gateway's prompt limit with no recovery path. This is the gap most likely to make the harness unusable in practice while every individual feature looks fine.

### A3. §11.1–11.2 The common task framework — **ABSENT (and `jack-tasks` is not it)**

`crates/jack-tasks` is a **SAGE kanban board reader** — `TaskRow`, `status`, `from_sage_backlog`, `count_by_status`. It reads the board. It is not the in-memory task registry the spec describes, and the name collision is a trap for anyone reading the tree quickly.

Absent: the registry itself; the five-value status enum; the **eviction invariant** (terminal AND notified); per-task on-disk output files and their caps; the notification shape distinguishing a terminal close from a progress ping; "backgrounded means detached"; and **all seven task kinds** (in-process anonymous worker, named teammate, remote cloud session, local shell/monitor process, consolidation fork, tool-server activity monitor, local workflow) — plus the message-delivery bridge.

Dependents: §11.3 delegation, §11.4 deep exploration, §12 every guard (they do per-worker bookkeeping on a registry that does not exist), §14.9 live-worker counting.

---

## Part B — implementation gaps against a spec that already covers them

| # | Spec | Subsystem | Status | What was measured |
|---|---|---|---|---|
| B1 | §4.8 | Loop reason vocabulary | **PARTIAL** | Only `MaxTurns` and `ToolUse` exist of 10 terminal + 8 continue reasons. The loop cannot express why it stopped. |
| B2 | §4.3–4.6 | Withheld recoverable errors, post-stream recovery, token-budget continuation | **ABSENT** | No prompt-too-long / oversized-media / degenerate-output / output-token recovery; no `+500k` budget parsing. |
| B3 | §7 | Progressive tool disclosure | **ABSENT** | The `deferred` matches are unrelated (`sandbox/linux.rs`, `tools/read.rs`, `cli/debug.rs`). No load tool, no stub rendering, no per-agent loaded set, no idle eviction. |
| B4 | §9.1 | Hook lifecycle events | **PARTIAL — 10 of ~27** | Present: PreToolUse, PostToolUse, Notification, PreCompact, SessionStart, SessionEnd, Stop, SubagentStart, SubagentStop, UserPromptSubmit. Missing: setup, instructions-loaded, config-change, cwd-changed, post-tool-use-failure, stop-failure, **post-compact**, permission-request, permission-denied, elicitation, elicitation-result, task-created, task-completed, teammate-idle, worktree-create, worktree-remove, file-changed. |
| B5 | §9.2 | Hook kinds | **PARTIAL — 2 of 5** | Only `command` and `prompt`. Missing `agent`, `http`, internal callback — and §10.2's always-registered agent-hook variant therefore cannot exist. |
| B6 | §9.2 | Hook async flag, matcher layering, trust gate | **UNVERIFIED** | Not measured this pass; check before claiming. |
| B7 | §10.1 | Edit-review gate | **ABSENT** | No match for `edit_review`. The spec says it is a launcher-installed settings hook, so it may belong outside the binary — decide where. |
| B8 | §10.2 | Turn-end verification gate | **PARTIAL** | `crates/jack-core/src/stop.rs` exists. The three axes, the already-blocked-once invariant, and the independent block-confirm judge need auditing against the spec (and the confirm judge needs A1). |
| B9 | §10.3 | Externalized verification engine + sandbox | **ABSENT** | No `mutant`, no ACCEPT/REJECT/CHEAP ruling, no checker catalog. `crates/jack-sandbox` is the **egress/permission** sandbox, not this one — second name collision. |
| B10 | §11.3 | Delegation tool | **PARTIAL** | An `Agent` tool exists; auto-background at 120 s, the model-id refusal, worktree/remote isolation, required-tool-server readiness, and the peer-privilege floor are unverified or absent. |
| B11 | §11.4 | Deep-exploration tool | **ABSENT** | No plan→execute→synthesize pipeline. |
| B12 | §11.5 | Auto-dispatch | **ABSENT** | No match for `auto_dispatch`. Needs A1 for judged mode. |
| B13 | §12.1 | Runaway guard | **ABSENT** | No hard caps (600 calls / 45 min), no sliding window, no write-up turn. |
| B14 | §12.2 | Remote nudge | **ABSENT** | — |
| B15 | §12.3 | Fanout detection | **ABSENT** | — |
| B16 | §13.5–13.11 | Memory **orchestration** layer | **ABSENT** | `crates/jack-beast` is a SAGE *client* (`client/hooks/http/request/response/wire`). `grounding`, `corroboration_count`, `challenge_count` are **wire fields**; `fitness` appears in a Cargo description and a doc comment. No `recipe`, no `consolidat*`, no `decay`, and `supersede` appears **only** in `Cargo.toml` comments. So: no client-side grounding ladder, no fitness ledger, no ontology/link classification, no recipes, no consolidation, no turn grading. |
| B17 | §13.4 | Boot sequence / memory map | **PARTIAL** | `jack-beast/src/hooks.rs` wires SessionStart/Stop. The budgeted brain-map, noise filtering, and the warm/cold signal are unverified. |
| B18 | §14.4 | Peer transports | **PARTIAL** | `jack-peer` has `client/frame/inbox/registry` — doorbell + inbox + registry. Dual-backed file+bus, the bus itself, and the honest cross-machine failure are unverified or absent. |
| B19 | §14.6 | Privilege floor on peer-started turns | **UNVERIFIED** | Security-relevant; audit explicitly. |
| B20 | §14.8 | Foreign-peer scrub + export ledger | **ABSENT** | Needs A1 for the judge layer. The ledger is the real control and is pure Rust — buildable now. |
| B21 | §14.9–14.11 | Teams, coordinator mode, remote agents, scheduled triggers, takeover | **PARTIAL** | `jack-core/src/team.rs` exists; the rest is unverified or absent. |
| B22 | §15.4 | Retry / fallback / error classification | **PARTIAL** | Backoff present somewhere; the capacity-overload counter, foreground-only capacity retry, fallback signal, and the prompt-too-long classifier need auditing. |
| B23 | §15.6 | Token estimation fallback | **ABSENT** | Blocks every §5 threshold. |
| B24 | §16 | Background-process housekeeping | **PARTIAL** | Some reap/housekeep matches. The session-liveness registry, bounded+owned+detached launcher, and the deterministic no-clocks reap policy need auditing. |
| B25 | §1.6 | Long-running server mode | **ABSENT** | The only HTTP in the tree is the SAGE client. No create-session / send-message SSE / permission endpoint / health / brain endpoint, no bearer token, no rate limit, no max-concurrent-turns. |
| B26 | §6.5 | Tool catalog | **PARTIAL — 10 of ~25 families** | Present: Bash, Read, Write, Edit, Glob, Grep, NotebookEdit, WebFetch, TodoWrite, Agent. Missing: PowerShell, list, image inspection, WebSearch, sandboxed REPL, video, plan-mode enter/exit, worktree enter/exit, brief/structured-output, config, task tools, peer/messaging tools, schedule/cron, remote-trigger, skill invoker, tool-search/load, integration resource list/read/auth, synthetic-output, sleep. |
| B27 | §6.2 | Concurrency safety | **UNVERIFIED** | The fail-closed default and the context-mutation invariant on both paths must be asserted, not assumed. |
| B28 | §3 | Conversation engine terminal subtypes | **PARTIAL** | `session.rs` exists; max-budget, max-structured-output-retries, and the error-ring-buffer watermark are absent (`structured_output` — no match). |

---

## Part C — SPEC-GAPS: things with no specification to build against

These are what the operator asked for. Each needs a spec written before it can be implemented honestly, and each is listed with the questions a spec must answer.

### C1. The terminal UI — the spec puts it **out of scope**, and it is the operator's top complaint
§20 excludes "all terminal-UI rendering". But the operator's stated bar for usability is a TUI matter end to end: mouse selection, the folder-trust modal, slash-command dispatch, the dense look, bounded tool output, restored-session rendering (#190, #199, #200, #202, #149, #134). **The harness spec and the product bar currently contradict each other.** A spec must decide: what the TUI owes (layout contract, the one opinionated default, what is pinned by a captured oracle and what is Jack's own unpinned choice), how mouse modes are chosen, and what "intuitive" is measured against.

### C2. Provider wire plurality — the spec assumes **one** protocol
§1.1 states "a single rich messages protocol" and §15.1 only retargets the base URL. The operator's design intent, stated 2026-10-14, is "openai **and** anthropic compatible llm endpoints... users will use their own llm endpoints". Issue #206 is open for exactly this. A spec must answer: how a provider is selected (never sniffed from the URL), the per-adapter auth header, the request/response/SSE mapping per adapter, what happens to a field that cannot be mapped (the ruling is: refuse loudly, naming it), and which adapter a conformance fixture is stamped against.

### C3. The brain-ownership rule — no spec, and a live defect (#207)
The spec says the substrate is pluggable and names required properties, but says nothing about **which** node Jack may read. Measured today: `SAGE_API_URL` exported by a co-installed tool's profile makes Jack read that tool's brain, and the ownership check only runs when the variable is unset. A spec must define: what "provably Jack's own node" means precisely enough to gate on, the sentinel's contents, behaviour when it is absent versus present-but-foreign, which env names Jack may read at all, and that the check runs on *every* path including an explicit opt-in.

### C4. The CLI surface — 52 flags and 8 subcommands with no spec
#155's ledger counts them; the harness spec never enumerates them. A spec must say, per flag: implemented, deliberately-absent-with-a-reason, or not-ours — and for a deliberate absence, what the binary must *do* when invoked with it (the operator's ruling: non-zero exit plus a message naming what Jack does instead).

### C5. Configuration: file format, precedence, and persistence
§1.2 covers launcher profiles and env; nothing specifies a settings *file*, its schema, the precedence chain against env and flags, how permission decisions persist, or how a setting is migrated. The wrapper at `~/.local/bin/jack` exists precisely because this is unspecified — and `install.sh` clobbers it on reinstall.

### C6. The on-disk transcript and session store
§5.3 requires the full transcript always be written untouched, and §17 makes it an invariant — but the **format** is unspecified: file layout, one file or a directory per session, resume semantics, file-history backups for rewind/restore (§14.11 assumes they exist), retention. There is an open operator question about whether to mirror the reference's per-session folder shape; this is where it gets answered.

### C7. Workspace trust
Present in Jack (#188 gate, #202 dialog) and **absent from the spec**, which mentions trust only as a hook-skipping condition (§9.2). A spec must define the trust record's location and format, what untrusted mode may still do, when the prompt appears, and what the dialog must state.

### C8. Conformance and evidence strategy
The repo's whole method — gates, fixtures, provenance rows, observation-by-execution, RED-first — is unspecified in the harness document. A spec must say what counts as evidence for each §-level behaviour, which behaviours are pinned to a captured oracle versus chosen by us, and what a gate must assert (the recurring lesson: assert the socket, the DEC mode set, the exact auth header — not the output).

### C9. Error taxonomy and Jack's voice
§17 demands silence be impossible, but no spec defines the user-facing error vocabulary, exit codes, or the voice rules the vendor-voice gate enforces.

### C10. Release, install, and update path
Unspecified: version stamping, the bundled SAGE pin and its drift refusal, what `install.sh` may overwrite (it currently clobbers the operator's wrapper), and the update/rollback story.

### C11. Observability for the operator
Telemetry is egress-blocked by design, which leaves no specified local story: what Jack logs, where, at what level, with what redaction, and how a failed background write surfaces.

### C12. Numeric constants: ownership and tuning
§18 lists ~200 constants. No spec says which are tunable, where they live, which are load-bearing invariants, or how a changed one is justified. Without this, §18 becomes 200 magic numbers nobody dares move.

### C13. The operator's own §19 list
§19 names eleven genuinely-undetermined behaviours (strong sender authentication, peer-dispatched handler restriction, bus federation, cross-model judge value, remote-nudge efficacy, collapse/reactive/snip internals, whether recall compounds, the egress host list, per-model context sizes, the re-propose tripwire, the partial-delta streaming default). These need **decisions**, not implementations, and each decision wants one line of spec.

---

## Part D — where the spec and this repository disagree on naming

Worth fixing in the spec or the code, because both collisions will mislead an implementer:

1. **`jack-tasks`** is the SAGE board reader; the spec's "task framework" (§11.1) is a different thing entirely and does not exist.
2. **`jack-sandbox`** is the egress/permission boundary; the spec's "sandbox" (§10.3) is the hardened checker-execution jail and does not exist.

---

## Honest limits of this analysis

Measured by name-presence over `origin/main` plus targeted file reads — not by running Jack against each behaviour. A subsystem can exist under a name I did not grep for; anything marked **UNVERIFIED** is explicitly not a claim. Nothing here was taken from a role session's report. The counts (10 of ~27 hook events, 2 of 5 hook kinds, 10 of ~25 tool families, 10 of 18 loop reasons) come from reading the enums and catalogs directly and are the most trustworthy numbers in the document; the PARTIAL rows are the least.
