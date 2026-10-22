# Provenance — sage — #148 SAGE setup and governance (observed first run)

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | **Zero-question first run** (#148a): started with a fresh `HOME` + config dir, `claude-local --beast-sage -p …` comes up and completes with **no prompt** — the process never reads stdin and blocks on nothing; stderr carries only the launcher banner. | Controlled first run of the running oracle, `--beast-sage -p "Reply with exactly the word: ok" --output-format json`: exit 0, stdout JSON `result:"ok"`, no stdin read. No oracle source read. | `docs/spec/sage/sage-first-run-observed.md` §1 | `sage/first-run-session-log.txt` |
| 2026-10-19 | **First run writes the agent definitions** (#148a): the run creates `$HOME/.claude-local/agents/` holding `beast-bool-judge.md`, `beast-sage-belief-auditor.md`, `beast-sage-critic.md`, `beast-sage-curator.md`, `beast-sage-feedback-critic.md`, `beast-sage-verifier.md`, and `beast-sage-worker-1.md … beast-sage-worker-5.md`. | Listing of `$HOME/.claude-local/agents/` after the controlled run (scratch home). | §2.1 | `sage/distinct-identity-worker-1.md` |
| 2026-10-19 | **The SAGE data root** (#148a): the brain's state lives at `~/.sage-beast/` — `agent.key` (identity seed), `team/worker-1..5.key`, a per-identity `agents/` record dir, node markers (`.autostarted`, `node.pid`, `sage.pid`, `version.txt`), `.sessions/`, `config.yaml`, `p2p.key`, `certs/`, `mcp-tokens/`. | `ls` of `~/.sage-beast/` and `~/.sage-beast/team/`. | §2.2 | `sage/sage-data-root.txt` |
| 2026-10-19 | **The orchestrator identity is host-global, not per-config-dir** (#148a): a fresh-`HOME` run minted **no** `~/.sage-beast` under the scratch home and left `~/.sage-beast/agent.key`'s mtime unchanged, yet still made signed SAGE requests — so a plain session reuses the host identity rather than minting one. | Scratch home (`find`) had no `.sage-beast`; `~/.sage-beast/agent.key` mtime unchanged; the run's traffic appears in `~/.sage-beast/node.log`. | §2.3 | — |
| 2026-10-19 | **Governance defaults** (#148a): the node answers **loopback only** (`SAGE memory wired → http://127.0.0.1:8099`), and the SessionStart recall is **local** — domains `beast-sage.v2.recipes` (`memN=0`) and `beast-sage.v2.tools` (`memN=25`) with `recall_mode=semantic_only`, `semantic_degraded=false`, `catalog: synced null` (no federation). | Launcher banner wiring line + `[recipe-wire]` stderr lines + `~/.sage-beast/node.log` request lines (`POST /v1/embed`, `POST /v1/memory/query`). | §3 | `sage/first-run-banner.txt`, `sage/first-run-session-log.txt` |
| 2026-10-19 | **A distinct identity per agent** (#148b): each `beast-sage-worker-N.md` written at setup declares its **own** `SAGE_IDENTITY_PATH` (`~/.sage-beast/team/worker-N.key`) and its **own** MCP connection (`wNsage`); its prompt states the tools "sign as **you**" and the `sage-team` board is shared. The on-disk `team/worker-{1..5}.key` are distinct files. | The generated worker definition + `ls` of `~/.sage-beast/team/`. | §4 | `sage/distinct-identity-worker-1.md`, `sage/sage-data-root.txt` |
| 2026-10-19 | **Launcher path does not honour `CLAUDE_CONFIG_DIR`** (#148a, recorded divergence): with both `HOME=<scratch>` and `CLAUDE_CONFIG_DIR=<scratch>/cfgA` set on the launcher (`run.sh --beast-sage`) path, the config home was written at `$HOME/.claude-local/` and `cfgA/` stayed empty. (The direct-entrypoint path is what `config-home-layout.txt` exercises; the two paths differ.) | `find` of the scratch `HOME` and `cfgA` after the run. | §2.1 (note) | — |
| 2026-10-19 | **Not observed** (#148): the **wipe** flow (never exercised); a later agent **spawned + registered end-to-end** (definitions are written, but no worker was spawned and no new `agents/` record appeared); a **first-ever-machine** start (host already had a node + identity, so the run **attached**); **federation/egress** beyond the loopback default. | Stated as limits; no observation exists, so no behavior is claimed. | §5 | — |

# Provenance — sage — #148 SAGE setup gate (§5 assertions)

The §5 assertions are **Jack's own design** (`docs/spec/sage/sage-setup.md` §5), not oracle
behavior, so they are established by the spec contract — not by an observation. Each is pinned as a
tracked **pending** conformance case. As of `3433aa1b` (2026-10-20) none was implemented or
exercised against main: the node lifecycle landed under #147 (closed 2026-10-20), but the
identity/onboarding/wipe behaviour assertions 2–4 name does not exist. Since then #259 has landed a
measurement of assertion 1 against the shipped binary (`259-zero-question-setup-test.md`); the
conformance case itself stays `pending` until a jack-spec meta edit. The observed reference evidence
that informs assertions 1 and 4 is recorded separately in `148-sage-first-run-observed.md`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5 zero questions (tracked, pending)** (#148): a fresh state reaches a working brain with no input beyond `jack`, question count asserted ZERO. | Jack design (spec contract), no observation. Reference baseline exists (a fresh-`HOME` run completes with no stdin read — see `148-sage-first-run-observed.md` §1); the Jack-side count is unmeasured until #147. **[MEASURED 2026-10-20 by #259 — see `259-zero-question-setup-test.md`; the conformance case itself stays `pending` until a jack-spec meta edit.]** Tracked as #259 (Relates to #148, #147). | `docs/spec/sage/sage-setup.md` §5 | `sage/sage-setup-zero-questions.meta.json` |
| 2026-10-20 | **§5 later agent joins (tracked, pending)** (#148): a second agent added afterwards is addressable by the first WITHOUT re-running setup. | Jack design (spec contract), no observation — provenance records a spawned+registered agent as "Not observed". Verified absent on main `3433aa1b`: `jack sage` exposes only `Stop` (`crates/jack-cli/src/main.rs:697-705`), `jack agents` is a settings roster, and the live board gate excludes multi-agent onboarding (`conformance/gates/kanban-e2e/README.md:97`). **[MEASURED on #260 (`jack-core/260-later-agent`, MR !540); the conformance case itself stays `pending` until a jack-spec meta edit.]** Owed by jack-core; tracked as #260 (Relates to #148, #147). | §5 | `sage/sage-setup-later-agent-joins.meta.json` |
| 2026-10-20 | **§5 wipe empties (tracked, pending)** (#148): the wipe command empties the brain — a recall returns NOTHING where it previously returned something. | Jack design (spec contract), no observation — the wipe flow was "never exercised". Verified absent on main `3433aa1b`: `grep -rni 'wipe' crates/` returns zero matches, `jack sage` exposes only `Stop` (`crates/jack-cli/src/main.rs:697-705`), and the tool surface has no delete verb (`conformance/gates/task-board/check.py:23`). Owed by jack-core; tracked as #261 (Relates to #148, #147). | §5 | `sage/sage-setup-wipe-empties.meta.json` |
| 2026-10-21 | **§5 one key per user (tracked, pending)** (#148): the user has exactly ONE signing key under Jack's data root, minted once and never overwritten; concurrent sessions resolve to it and contend on its fence. | **RULED 2026-10-21** — the operator's word "One key per user" (recorded in `docs/operator-decisions.md` via !547), confirming the shipped design and superseding the earlier "distinct identities" assertion. Shipped mechanism: one key path (`crates/jack-cli/src/sage_node.rs:354-356`; `crates/jack-cli/src/sage.rs:393-399`), never overwritten (`jack_sage::ensure_agent_key`, `crates/jack-sage/src/wire.rs:564`), one write in flight per process (`:617`, lock `:874-879`) plus identical-call held-retry at 2/4/6 s (`:853-861`). Reference evidence remains real but is a **declared divergence from the observed reference**: the reference minted distinct `team/worker-N.key`; Jack ships one key per user. The case stays `pending` — Jack-side exercise is **non-coverage**, not an obligation owed by #147. Tracked as #262 (Relates to #148, #147). | §5 | `sage/sage-setup-distinct-identities.meta.json` |

# Provenance — sage — #259 zero-question SAGE setup (§5.1, measured)

The §5.1 assertion (`docs/spec/sage/sage-setup.md` §2/§5) is now **measured against the shipped
binary**, not described. `crates/jack-cli/tests/sage_setup.rs` drives the setup path
(`sage_node::ensure` attach-or-start plus the identity mint) with a stdin that is **not a TTY and
never reaches EOF**: the write end of a pipe stays open and no byte is ever written, so any prompt
would block forever and the test's bounded deadline would fail. The observables are the exit status
and the artifacts setup writes — the ownership sentinel naming a live node pid with this jack as an
attacher, and a 32-byte identity seed that persists after exit — plus the empty board rendered
through the LIVE transport (not the loud `Broken` fallback).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5.1 zero questions (MEASURED)** (#259): a fresh state — scratch `HOME`/`JACK_CONFIG_DIR`, no key, no node — completes setup with no prompt: exit 0, the empty board rendered through a LIVE transport, and both artifacts written (`sage/jack-node.json` naming a live node pid and this jack as an attacher; `sage/agent.key` a 32-byte Ed25519 seed that persists after exit). | CI job `<job>` at `<sha>`: `cargo test -p jack-cli` runs `sage_setup::fresh_setup_completes_with_zero_questions`; its negative control `held_open_stdin_would_block_a_prompt` proves the same held-open stdin blocks a reader, so the zero-prompt assertion is not vacuous. The node is a stand-in `sage-gui` with its own scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §2, §5 | `crates/jack-cli/tests/sage_setup.rs` |

**Non-coverage (declared, not claimed).** This measures the SETUP contract, not the whole wire: the
stand-in node answers only the board READ (`GET /v1/memory/tasks`), so it does not prove that the
bundled `sage-gui` serves recall/submit. The where-it-lives line (§2 item 3) is still absent and is
NOT asserted here. The conformance fixture `sage/sage-setup-zero-questions.meta.json` stays
`pending` — flipping a case counted→verified is a jack-spec meta edit, not this test's to make.
Later-agent onboarding (§5.2, #260) and wipe (§5.3, #261) remain separate.

# Provenance — sage — #261 wipe empties (§5.3, measured)

The §5.3 assertion (`docs/spec/sage/sage-setup.md` §2.1/§5) is now **measured against the shipped
binary**, not described. `crates/jack-cli/tests/sage_wipe_empties.rs` drives `jack sage wipe` with a
scratch `HOME`/`JACK_CONFIG_DIR`, a stand-in node, and an OS-assigned port; the seeded board lives
INSIDE Jack's data root, so the wipe removes the same bytes a real node's state would occupy. The
test asserts the task is visible before the wipe, refuses-without-`--yes`, removes the state and the
ownership sentinel, keeps `bin/` and `agent.key`, shows an EMPTY board afterwards, and finally
re-seeds the board to prove the same binary still renders a task — so the empty read is the wipe's
effect and not a stand-in that stopped answering.

The wipe is **Jack's own design** (the spec contract), not oracle behavior: the observed first run
never exercised a wipe, so no observed command name or output shape exists to match. The exercised
refusal path (`wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering`) covers the
unsafe case directly — a sentinel whose `starttime` does not match means the stop correctly declines
to signal a recycled pid (#218 item 4), the recorded address still answers, and the wipe must refuse
rather than delete state out from under a live node.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-21 | **§5 wipe empties (MEASURED)** (#261): `jack sage wipe --yes` stops Jack's node and empties the brain under `<config home>/sage` — the seeded board is gone and a board read afterwards returns NOTHING where it previously returned the task. `bin/` (the bundled node) and `agent.key` (the user's one signing key, #238) are kept, the key byte-identical. Without `--yes` the command refuses and changes nothing; it also refuses, leaving the brain intact, while the address recorded in Jack's own sentinel still answers after the stop. | CI job `<job>` at `<sha>`: `cargo test -p jack-cli` runs `sage_wipe_empties::wipe_empties_the_brain_and_a_board_read_returns_nothing` (before → refuse → wipe → after → re-seed control) and `wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering`. The node is a stand-in with its own scratch data root and dynamically selected ports — never the host node, whose address is never probed. | `docs/spec/sage/sage-setup.md` §2.1, §5 | `crates/jack-cli/tests/sage_wipe_empties.rs` |
| 2026-10-21 | **Stand-in installed by `rename`, not by in-place write** (#261, harness robustness — not a spec behavior): writing the executable stand-in directly at its final path left a window where that path was open for writing; a `fork()` from another test thread inherited the write fd and the child's `execve` failed `ETXTBSY` ("Text file busy"). The bytes are now staged in a sibling temp file, chmod'd, and `rename`d into place, so the target is never open for writing. Two controls come with it: `reinstalling_the_executable_changes_the_destination_inode` states the mechanism deterministically (a `rename` install leaves a NEW inode; write-in-place keeps one node for the file's life), and `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail` samples the race — a writer thread reinstalls the executable continuously while the main thread execs it, 200 spawns, failing on any spawn error (not only `ETXTBSY`; a torn read mid-write is `ENOEXEC`, the same defect wearing another errno). Without either, a green suite is only "the window was never hit". | Red CI job 68968 (`test`, pipeline 5558, sha `fb8b7621`), terminal line `panic at crates/jack-cli/tests/sage_wipe_empties.rs:382:48: spawn stand-in node: Os { code: 26, kind: ExecutableFileBusy, message: "Text file busy" }`. | — (harness, no spec page) | `crates/jack-cli/tests/sage_wipe_empties.rs` |

**Non-coverage (declared, not claimed).** The real bundled `sage-gui` is not exercised: the
stand-in answers the board read, so this measures Jack's wipe path and the state it removes, not the
bundled node's own store format. The conformance fixture
`sage/sage-setup-wipe-empties.meta.json` stays `pending` — flipping a case counted→verified is a
jack-spec meta edit, not this test's to make.

