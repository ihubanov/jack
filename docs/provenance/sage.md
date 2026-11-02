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
| 2026-10-20 | **§5 zero questions (tracked, pending)** (#148): a fresh state reaches a working brain with no input beyond `jack`, question count asserted ZERO. | Jack design (spec contract), no observation. Reference baseline exists (a fresh-`HOME` run completes with no stdin read — see `148-sage-first-run-observed.md` §1); the Jack-side count is unmeasured until #147. **[MEASURED on linux 2026-10-20 by #259 — RED on darwin at `crates/jack-cli/tests/sage_setup.rs:192:5` (#357), see `259-zero-question-setup-test.md`; the conformance case itself stays `pending` until a jack-spec meta edit.]** Tracked as #259 (Relates to #148, #147). | `docs/spec/sage/sage-setup.md` §5 | `sage/sage-setup-zero-questions.meta.json` |
| 2026-10-20 | **§5 later agent joins (tracked, pending)** (#148): a second agent added afterwards is addressable by the first WITHOUT re-running setup. | Jack design (spec contract), no observation — provenance records a spawned+registered agent as "Not observed". Verified absent on main `3433aa1b`: `jack sage` exposes only `Stop` (`crates/jack-cli/src/main.rs:697-705`), `jack agents` is a settings roster, and the live board gate excludes multi-agent onboarding (`conformance/gates/kanban-e2e/README.md:97`). **[MEASURED on #260 (`jack-core/260-later-agent`, MR !540); the conformance case itself stays `pending` until a jack-spec meta edit.]** Owed by jack-core; tracked as #260 (Relates to #148, #147). | §5 | `sage/sage-setup-later-agent-joins.meta.json` |
| 2026-10-20 | **§5 wipe empties (tracked, pending)** (#148): the wipe command empties the brain — a recall returns NOTHING where it previously returned something. | Jack design (spec contract), no observation — the wipe flow was "never exercised". Verified absent on main `3433aa1b`: `grep -rni 'wipe' crates/` returns zero matches, `jack sage` exposes only `Stop` (`crates/jack-cli/src/main.rs:697-705`), and the tool surface has no delete verb (`conformance/gates/task-board/check.py:23`). Owed by jack-core; tracked as #261 (Relates to #148, #147). | §5 | `sage/sage-setup-wipe-empties.meta.json` |
| 2026-10-21 | **§5 one key per user (tracked, pending)** (#148): the user has exactly ONE signing key under Jack's data root, minted once and never overwritten; concurrent sessions resolve to it and contend on its fence. | **RULED 2026-10-21** — the operator's word "One key per user" (recorded in `docs/operator-decisions.md` via !547), confirming the shipped design and superseding the earlier "distinct identities" assertion. Shipped mechanism (cites read at `d3f57803`): one key path (`crates/jack-cli/src/sage_node.rs:362-373`; `crates/jack-cli/src/sage.rs:411-414`), never overwritten (`jack_sage::ensure_agent_key`, `crates/jack-sage/src/wire.rs:624`), one write in flight per process (`crates/jack-sage/src/wire.rs:674-677`, lock `:934-939`) plus identical-call held-retry at 2/4/6 s (`:680-687`, retry loop `:949-959`). Reference evidence remains real but is a **declared divergence from the observed reference**: the reference minted distinct `team/worker-N.key`; Jack ships one key per user. The case stays `pending` — Jack-side exercise is **non-coverage**, not an obligation owed by #147. Tracked as #262 (Relates to #148, #147). | §5 | `sage/sage-setup-distinct-identities.meta.json` |
| 2026-10-22 | **§5 one-key fixture capture (declared divergence, cites NOT re-anchored)** (#148): the fixture `sage/sage-setup-distinct-identities.meta.json` declares the divergence from the reference in its `notes` (line 9), but the cites inside that capture are the capture's own positions, not the re-anchored ones. | Declared on this row: a fixture is a capture — left byte-identical, so its cites are recorded as captured and are **not** re-anchored: `crates/jack-cli/src/sage_node.rs:354-356`, `crates/jack-cli/src/sage.rs:393-399`, `crates/jack-sage/src/wire.rs:564`, one-write-in-flight `:617` / lock `:874-879`, held-retry `:853-861` / loop `:889-895` (fixture `notes`, read at `30a6b840`). The live anchors for the same mechanism, re-derived at `d3f57803`, are the row above. The fixture's own `captured_against_commit` is `"n/a (Jack design — #148 §5)"`, so the capture carries no rev of its own — which is exactly why the positions are declared rather than corrected. This row lives in the per-issue fragment; `ops/provenance-build.sh:27-39` renders the rollup as a verbatim concatenation of it, so the builder copies the line and never summarises it. | §5 | `sage/sage-setup-distinct-identities.meta.json` |

# Provenance — sage — local embedding server flags and tier order (#227)

The local tier is a prebuilt `llama-server` Jack manages, not an inference dependency in Rust
(issue note 19360). Two facts from the operator's own measurement fix the argv and the order;
both come from Jack's issue record, not from the reference source tree.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **The three tiers share one vector space only with `--override-kv qwen2.attention.causal=bool:false` and `--pooling last`.** gte-Qwen2 is bidirectional, but llama.cpp runs Qwen2 causally by default; without the override the cosine against the remote fp16 embedder is 0.85-0.92, and mean pooling is 0.51-0.62 — both too far to share stored vectors. With the override plus last pooling the GPU tier matches the remote at **cos 0.9997-0.9999** (1536-dim, ~390 ms/text GPU, 760-1280 ms/text CPU). | Issue #227 note 18516: the operator's measurement on the laptop with prebuilt binaries only (Vulkan `llama-server`, model second-state Q8_0, `-ngl 99`), four fixed texts against the remote vLLM embedder. No reference source read. | — | — |
| 2026-10-28 | **Tier order is GPU → CPU → remote, remote optional/opt-in.** Jack must pick the first tier that answers a **1536-dim probe** at node start, report which tier and why, and derive `semantic_degraded` from that real state — never a silent fallback to the hash embedder. | Issue #227 note 18510 (operator's final ruling), restated in 18511 and bound in 18518; the 1536-dim width is the shared-store invariant (same model at every tier). No reference source read. | — | — |
| 2026-10-28 | **The process half is where the flags are enforced, and it is Rust under `crates/jack-sage/src/embed_server.rs`.** It locates the installed binary + GGUF (env override, else `<exe>/../etc/jack/embed-engine.json`), spawns on loopback, falls back GPU → CPU by probe, and `kill`+`wait`s every loser and the winner. Node-singleton wiring (one server per node, `JACK_EMBED_URL` export, `semantic_degraded`) is a follow-up in jack-cli's `sage_node.rs`. | This branch's source and its unit tests (argv exactness, fallback with a scripted probe and a real child, reap-on-stop); selection logic is the already-merged `crates/jack-sage/src/embed_tier.rs` (!844). No reference source read. | — | — |
| 2026-10-29 | **The launch argv bounds context with `-c 2048`; the server's default 32k does not fit the GPU.** `llama-server` defaults to a 32768-token context, and the operator's 2 GB MX130 failed with `ErrorOutOfDeviceMemory` before the model answered — no context size was being passed. The hand run of 2026-10-28 fits the model and server at `-c 2048` in **1,948 MiB**. An embedding request is one short text, so the small window costs nothing; `-b`/`-ub` keep their defaults (2048/512), which are `<=` this value, so neither needs a matching flag. | The operator's live laptop check of the merged wiring on main `9a099810` (2026-10-29): tier startup reached `llama-server` and the GPU tier aborted with `ErrorOutOfDeviceMemory` with no `-c` on the argv; the 1,948 MiB figure is the same day's hand run. `embed_server.rs`'s argv tests now assert `-c 2048` on both tiers. No reference source read. | — | — |
| 2026-10-28 | **The install half and the runtime half meet on ONE record, and the node start is what spawns the server.** `install.sh`/`install.ps1` write `<prefix>/etc/jack/embed-engine.json` (`schema`,`pin`,`dim`,`model{path,…}`,`engines[{backend,path,…}]`, every path prefix-relative); the earlier row's `embed-local.json` name was wrong and is corrected here. `ServerLocation` reads that record (the `JACK_LLAMA_SERVER_BIN`+`JACK_EMBED_GGUF` pair wins when both are set), picks the GPU engine by backend name (`vulkan`/`metal`) and keeps the `cpu` engine for the CPU tier. `sage_node::ensure` calls `embed_server::start_tiered` — GPU → CPU → an explicitly configured remote as the **third** candidate, never an override — exports `JACK_EMBED_URL`+`JACK_EMBED_MODEL` for its own wire, records `embed{tier,url,model,pid,starttime}` in the node sentinel for later attachers, and the LAST attacher's teardown stops that pid by identity with the node. A measured "nothing answered" sets `JACK_EMBED_DOWN`, so `semantic_degraded`/`recall_mode` report keyword-only instead of claiming a semantic tier nothing measured. | This branch's source (`embed_server.rs`, `wire.rs`, `jack-cli/src/sage_node.rs`, `install.sh`'s 2b-local-embed block, `install.ps1`'s engine-record block) and its tests: the library tests (record resolution from the prefix, remote-as-third-tier, "a configured remote is never probed when a local tier wins") and the binary-level `crates/jack-cli/tests/embed_tier_wiring.rs`, which runs the shipped `jack` against a stubbed `sage-gui`/`llama-server` and asserts the launch argv, the recorded tier, and that the server dies with the node. CI-only; nothing built locally. No reference source read. | — | — |

# Provenance — sage — #227 install the embed stand-in inside a short-lived child

`crates/jack-sage/src/embed_server.rs::fake_server` wrote the `fake-llama-server` stand-in to its
final path in place and chmod'd it there. That leaves the inode at `path` open for writing while
the test binary's other threads fork; the forked child inherits that write fd, and its `execve` of
the same path fails with ETXTBSY — so no tier ran at all. This row records the harness fix, not a
product behavior change.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-29 | **The embed stand-in is installed by a short-lived `sh` child (staging file, `chmod 0755`, `mv -f` onto the destination), never by writing the destination in place.** Job **121158** (`test`, pipeline **7399**, ref `main` @ `c2d09542`, terminal `failed`, `script_failure`) prints `thread 'embed_server::tests::gpu_failure_falls_back_to_cpu_and_reaps_the_loser' (14555) panicked at crates/jack-sage/src/embed_server.rs:542:33:` followed by `CPU tier should have won: no local embedding tier answered a 1536-dim probe (gpu: could not start /tmp/jack-227-fallback-14550-1793244823465906169/fake-llama-server (gpu tier): Text file busy (os error 26); cpu: could not start …/fake-llama-server (cpu tier): Text file busy (os error 26))`. Both tiers failing with errno 26 in the same test means neither was ever executed. The installer now mirrors `crates/jack-cli/tests/common/mod.rs::write_executable`, which measured the same race and records why rename alone is insufficient (the rename installs the staging inode, so a write fd held by the installing process poisons the exec anyway). `fake_server`'s signature is unchanged and both arms still spawn a real child; no assertion was deleted, relaxed, or cfg-gated. | Read `/jobs/121158/trace` and quoted the failing test name, panic site and both errno-26 tier lines verbatim; the fix's own `test` row on this MR is the post-fix measure — **until that row is terminal the fix is UNMEASURED**. | — (harness, no spec page) | `crates/jack-sage/src/embed_server.rs` |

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
| 2026-10-20 | **§5.1 zero questions (MEASURED on linux)** (#259): a fresh state — scratch `HOME`/`JACK_CONFIG_DIR`, no key, no node — completes setup with no prompt: exit 0, the empty board rendered through a LIVE transport, and both artifacts written (`sage/jack-node.json` naming a live node pid and this jack as an attacher; `sage/agent.key` a 32-byte Ed25519 seed that persists after exit). | CI job `<job>` at `<sha>` (placeholder never filled in this row; the claim is linux-scoped): `cargo test -p jack-cli` runs `sage_setup::fresh_setup_completes_with_zero_questions`; its negative control `held_open_stdin_would_block_a_prompt` proves the same held-open stdin blocks a reader, so the zero-prompt assertion is not vacuous. The node is a stand-in `sage-gui` with its own scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §2, §5 | `crates/jack-cli/tests/sage_setup.rs` |
| 2026-10-28 | **§5.1 zero questions (RED on darwin — declared divergence, not a flake)** (#357): the same test is RED on macOS at `crates/jack-cli/tests/sage_setup.rs:192:5` — the `node_alive_seen` assertion, "the sentinel's node pid was never a live process — the recorded node did not come up". Setup itself now COMPLETES (no prompt, no deadline expiry); the assertion fails because the test's own liveness probe reads `/proc/{node_pid}` (`sage_setup.rs:145`), a path darwin does not have. Not closable by raising `SETUP_DEADLINE`. | **MEASURED by this MR's author (job trace read at 2026-10-28T11:20:44Z)**: CI job 113742 (`test-macos-census`, pipeline 7126) at `a5bce9d0` (MR !825 head, the S3 portable-liveness branch): `fresh_setup_completes_with_zero_questions ... FAILED` at `sage_setup.rs:192:5`, `finished in 2.57s`. The pre-port baseline on main `239be6ba` (job 113092, sampled 2026-10-28T10:02:56Z) failed at `:160:13` (`SETUP_DEADLINE`) after 60.12 s — the failure POINT moved, so a duration comparison would misread this as the same cause. **UNMEASURED here:** a darwin census at the current main tip `a3ba3b45`. Cure owner: #357 S2/S5 (darwin setup-path portability, no `/proc`, node lifecycle); if S5 does not cure it, it stays a declared divergence. | `docs/spec/sage/sage-setup.md` §2, §5 | `crates/jack-cli/tests/sage_setup.rs` |

**Non-coverage (declared, not claimed).** This measures the SETUP contract, not the whole wire: the
stand-in node answers only the board READ (`GET /v1/memory/tasks`), so it does not prove that the
bundled `sage-gui` serves recall/submit. The where-it-lives line (§2 item 3) is still absent and is
NOT asserted here. The conformance fixture `sage/sage-setup-zero-questions.meta.json` stays
`pending` — flipping a case counted→verified is a jack-spec meta edit, not this test's to make.
Later-agent onboarding (§5.2, #260) and wipe (§5.3, #261) remain separate.

# Provenance — sage — #260 later-joining session (§5.2, measured)

**This row measures a REINTERPRETATION of §5, not its literal wording.** The §5 assertion "a second
agent added afterwards is addressable by the first **without re-running setup**" is measured under
the operator's ruling that there is **one signing key per user** (#238): a later-joining agent means
a second **session of the SAME user sharing the ONE identity** — no second key exists, nothing is
copied, and no config is edited. A **distinct-identity** reading is #262's **DECLARED-CONTRADICTED**
territory and is deliberately **NOT measured here**. If a future reader takes this row as evidence
that per-agent identity works, the row has failed.

The board is keyed by that agent id, so a task addressed to the identity is reachable by every
session of it. Every probe below runs against a stand-in node in a **scratch `HOME`/
`JACK_CONFIG_DIR` on OS-assigned ports**; the operator's node at `127.0.0.1:8099` is never read,
written, or health-checked.

`crates/jack-cli/tests/sage_later_agent.rs` drives the shipped `jack`:

1. a fresh `jack --dump-tasks` starts Jack's node (the sentinel records a live pid and this jack as
   an attacher, observed while setup runs) and mints exactly ONE identity — `<home>/sage/agent.key`,
   a 32-byte seed, mode 0600 (asserted after the run; no `agents/` directory, no second key);
2. session **A** (`jack --sage-board`) starts the brain and reads the board carrying the task
   addressed to the identity;
3. session **B**, later and with no setup re-run, attaches to the **same** node — the sentinel pid
   is unchanged and BOTH sessions are recorded as attachers — and renders that same task. B's
   request carries the **same** `X-Agent-Id` as A's; the key file is byte-identical and no second
   key appears anywhere under the config home; B prints one line saying it joined the running brain
   as that agent (id prefix);
4. the LAST attacher's exit stops the node and removes the sentinel (#218).

The stand-in node is a `sage-gui` script: it binds the REST port Jack chooses, serves each
connection on its own thread, answers `GET /v1/memory/tasks` from the map for the request's
`X-Agent-Id`, and HOLDS every board read until the test writes a release file. The hold is what
keeps A attached while B joins (the node stops when the last attacher exits), so B genuinely
attaches rather than restarting the brain. Its negative control,
`stand_in_node_keys_the_board_on_the_agent_header`, sends a direct request with no header and one
with an unknown id and gets an EMPTY board, while the known id gets its task.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5.2 later session joins (MEASURED)** (#260): a second session on the same config home reaches the brain the first started, with no setup re-run — one node pid, both sessions recorded as attachers, the same `X-Agent-Id` (the id derived from the single shared key), the same task on the board, no second key, and a one-line join notice. | CI job `test` at the MR head sha runs `sage_later_agent::later_session_joins_the_same_identity_and_board_without_setup_rerun`; its negative control `sage_later_agent::stand_in_node_keys_the_board_on_the_agent_header` proves the stand-in keys the board on `X-Agent-Id`. Scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §3, §5 | `crates/jack-cli/tests/sage_later_agent.rs` |
| 2026-10-20 | **§5.4 distinct per-agent identities — DECLARED-CONTRADICTED, not implemented** (#262): the spec's "each agent's key path differs" is in direct tension with the operator's #238 "one key per user". The architect ruled it declared-contradicted; this slice asserts the OPPOSITE property (one shared identity, later session joins) and deliberately mints no per-agent keys. | Ruling on #262; no test claims key-path distinctness. The single key is asserted explicitly in the row above. | `docs/spec/sage/sage-setup.md` §3.1, §5.4 | — |

**2026-10-21 — red cause ESTABLISHED: a product defect, not the instrument.** The
`later_session_…` test failed deterministically at jobs 64018 (pipeline 5337), 64779 (pipeline 5367)
and 65571 (`fe4bff67`, pipeline 5404). The instrumented run at 65571 shows the stand-in's log
carrying only the expected `NOREQ` liveness rows (no `EXC`), while the request record holds BOTH
GETs: B's board read reached the server, and the process then vanished without answering it. Cause:
`sage_node.rs` armed `PR_SET_PDEATHSIG` on the node, and the kernel delivers that signal when the
parent *thread* terminates for **any** reason — a clean exit included. Session A — the session that
SPAWNED the node — exits after its own read, so the node died under session B even though
`detach_on_exit` had deliberately kept it for the still-live attacher (#218). The kernel behaviour
was measured directly (a child with `PDEATHSIG=SIGTERM` is dead within 1 s of a normal parent exit).
Fix in this MR: the death signal is removed and the node's lifetime is the attacher SET (#218) — a
`SIGKILL`ed Jack's claim ages out, and the next attacher takes the same node and stops it on its own
exit as the last one; `crates/jack-cli/tests/sage_node_signal.rs`
(`sigkill_leaves_the_node_for_the_next_attacher`) asserts that contract — including a BOUNDED
reclaim (10 s from the next attach, asserted, not "eventually") — and `later_session_joins_…`
exercises it end to end. Between a `SIGKILL` of the starting session and the next attach there is
an ORPHAN WINDOW: a node with no live attacher and a sentinel pointing at it; the two gates that
read `jack-node.json` after jack exits (kanban-e2e, sage-url-ownership) are outside the covered
case in that window. **This row is not evidence of a green until a CI
run of the fixed tree actually greens it.**

**Redaction (write-site, 2026-10-21).** Nothing printed on failure carries private key material:
the record holds only `METHOD PATH X-Agent-Id`, where the id is the 64-hex **public** key the wire
already sends and already printed before this branch; `NOREQ` rows now log the request line only
(never header bytes); and the "same identity" assertion compares the DERIVED PUBLIC id instead of
the raw seed, so a failing `assert_eq!` cannot dump the 32-byte seed into a CI trace.

**Non-coverage (declared, not claimed).**

- **§4 steps 3–4** (B moves the task to done; A can tell it did) are not driven: the shipped CLI has
  no task-update probe.
- **"A creates a task for B" is NOT expressible on the live wire.** `sage_task` is deliberately
  refused on the live transport — the kanban write route is not part of the captured wire and Jack
  does not invent one (`crates/jack-sage/src/wire.rs`). The test therefore seeds the task that is
  already addressed to the shared identity: what it measures is that BOTH sessions of the identity
  reach it, not that one session created it. A's `--sage-board` create step is a loud, honest error,
  which is the existing contract.
- The stand-in answers the board read and accepts a write-shaped POST only; the real bundled
  `sage-gui` is not exercised (the same limit #259 declared).
- Node-side agent directory/name resolution is unmeasured.
- The conformance fixture `sage/sage-setup-later-agent-joins.meta.json` stays `pending`, and
  `sage/sage-setup-distinct-identities.meta.json` stays open as #262's declared contradiction.
  Flipping a case counted→verified is a jack-spec meta edit, not this test's to make.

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

# Provenance — sage — #274 ETXTBSY negative control (harness robustness, measured)

The wipe suite's stand-in installer already writes a sibling staging file and installs it from a
short-lived child, so no thread in the test process holds a write fd for the executable's inode.
This row records the control that makes "the installer is clean" a measurement rather than a
passing counter.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **ETXTBSY is reachable where the suite runs, and the write handle is its cause** (#274, harness robustness — not a spec behavior): `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` opens the stand-in's own inode for writing, keeps the handle across the spawn, and requires that spawn to FAIL with errno 26, `ErrorKind::ExecutableFileBusy`, and a debug message naming `ExecutableFileBusy` and `"Text file busy"`. Closing the handle must then restore a successful exec, which pins the open write fd (not a wrong-cause failure) as the cause. A planted control that checked only a non-zero rc would pass vacuously on any unrelated spawn error. The control answers job 73289 (main at `f0000000` era): the cross-process 200-spawn control passed at the instant the real path failed with `Os { code: 26, kind: ExecutableFileBusy, message: "Text file busy" }`, so a green sample proves only "the window was never hit". `fsync` stays out of the install: the fd CLOSE in the child is what closes the window, and `sync FILE` would add a portability requirement for a durability property this scratch fixture does not need. | `cargo test -p jack-cli` runs `sage_wipe_empties::an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`. Job evidence pending: pipelines 5897 (`773d8ba0`, `test` skipped behind a red `fmt-clippy`) and 5896 (same sha) both predate a green `test` at the fix sha; the row is anchored to the pushed tree, not to a CI result. | — (harness, no spec page) | `crates/jack-cli/tests/sage_wipe_empties.rs` |
| 2026-10-22 | **The control's post-`drop` tail is a kernel release, so sibling forks must be excluded** (#274, harness robustness): jobs 76722/76724 (sha `051b0779`) show the planted phase passing and the NEXT exec still reporting `ExecutableFileBusy` after `drop(writer)`. Linux drops the inode's `i_writecount` at the last release of the open `struct file` (`__fput`, `f_count == 0`), not at the `File` drop; `cargo test` runs this file's tests on parallel threads, and a sibling `fork()` inside the open-writer window copies the sole write fd into a child that keeps the inode open-for-write until its `execve`. Every fork in the file now takes a file-local `Mutex`, and the control holds it across open→exec-fails→close→exec-succeeds, so the tail stays causal with no poll or deadline. Do not "fix" a future red by deleting the tail: a bare successful exec after `drop` is the property that pins the handle as the cause. | `cargo test -p jack-cli` runs the same case; the mutex exercise is the test itself (the planted Err branch runs every time). CI jobs 76722 (`msrv-floor`) and 76724 (`feature-live-transport`) established the flake at `051b0779`. | — (harness, no spec page) | `crates/jack-cli/tests/sage_wipe_empties.rs` |

# Provenance — sage — #311 one shared fixture installer (`tests/common`)

#301 made the last two in-place installers ETXTBSY-safe by copying the short-lived-`sh` helper
into each integration file it touched; the deliberate cost was four copies of the same helper.
This row records the follow-up that folds them into one file without changing either measured
harness's behaviour.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-25 | **One ETXTBSY-safe installer for the four integration suites** (#311, harness robustness — not a spec behavior): `crates/jack-cli/tests/common/mod.rs` holds the single `write_executable` — stage in a sibling file, `chmod 0755`, `rename`, all in a short-lived `sh` child — plus `write_executable_with_guard`, which takes a caller guard held from just before the installing child is spawned until the install completes. `sage_wipe_empties.rs`, `sage_later_agent.rs`, `sage_node_signal.rs` and `sage_setup.rs` each include the module (`mod common;`) and keep only their own `write_stand_in` / `write_fake_node` call; `sage_wipe_empties.rs` passes its file-local `fork_exec` lock in, so every install in that binary still runs inside the fork/exec window it took before the fold. `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` is unchanged and still reports on its own line, so the control's witness is not borrowed from a sibling suite. | `git grep -n 'set_mode(0o755)' -- crates` returns zero rows at the pushed sha; one `test` job runs all four suites plus the negative control, and the four named arms and the control's own `... ok` line are quoted from that job's trace on the MR. | — (harness, no spec page) | `crates/jack-cli/tests/common/mod.rs` |

**Non-coverage (declared, not claimed).** The fold is a source-shape change: it adds no new
assertion and widens no coverage. The suites' own non-coverage declarations (the real bundled
node is not exercised; the stand-in answers the board read) carry over unchanged.

# Provenance — sage — #322 the board 403 is Jack's identity co-location

**Observation (live session, bundle `507e22357`, and verified read-only on Jack's own node).** The
board read failed with HTTP 403 `CEREBRUM Root cannot use the open-task agent API` /
`Root is not an agent`, and `POST /v1/agent/register` was refused with `CEREBRUM Root cannot
register or update an ordinary agent identity`.

**What the identity actually is.** Jack signs with `<SAGE_HOME>/agent.key` (derived public id
`1adbefc9…`). On Jack's own node that id is `network_agents.genesis-admin` (`role = admin`), the
ordinary `agents` table has zero rows, and all committed memories carry
`memories.submitting_agent = 1adbefc9…`. The node is behaving correctly; the defect is that Jack
spawned its node with only `SAGE_HOME`, so the node's generated `config.yaml` resolved
`agent_key_file` to the same file Jack signs with. Jack also never called the observed
`POST /v1/agent/register` (present in `conformance/fixtures/beast/sage-recall-wire.json`).

**Behaviour now.** On a node that has **not** been initialized (`<SAGE_HOME>/config.yaml` absent),
Jack passes `SAGE_IDENTITY_PATH=<SAGE_HOME>/node-identity.key` to `sage-gui serve`, so the node owns
its genesis identity and the user's one signing key stays an ordinary agent (operator ruling #238,
"one key per user", is unchanged — no second user key is minted). An initialized node is never
re-spawned under a different identity path, because its genesis is already fixed; it keeps its
identity and gets the classified diagnostic below.

`HttpSageTransport::register_agent` calls the observed `POST /v1/agent/register`
(`{"name": …}`), signed like every other call, and classifies the answer:
`202`/`200`/`201`/`409` → `Enrolled`; the node's `403` `root-not-agent` body → `RootIdentity`; any
other answer → `Rejected { status, detail }` with the node's own body quoted. Registration is
best effort and runs once per process: it decides whether the **board** is usable and never takes
the recall/write path down with it.

**Diagnostics are classified, not shouted.** Four states stay distinguishable, because "the board
does not work" has four different remedies: enrolled (silent); **Root** (identity separation at
node creation — never a retry); **explicit rejection** (the node's status and body, e.g. pending
review); **unreachable** (the transport is already `Broken` and names the address, so it cannot be
confused with Root). The warning prints the derived id prefix only — never the key or its path.

**Graded by.** `crates/jack-sage/tests/wire.rs`
`register_agent_accepts_the_observed_202_and_a_repeat_409`,
`register_agent_classifies_the_root_refusal_by_its_error_body`,
`register_agent_keeps_a_non_root_403_as_its_own_rejection` — each drives a scripted `POST
/v1/agent/register` and asserts the classification; and `crates/jack-cli/src/sage_node.rs`
`a_fresh_home_gives_the_node_its_own_identity`,
`an_initialized_home_keeps_the_identity_it_was_created_with` — asserted on the built spawn command,
not by starting a node.

**Not this row.** An **existing** node whose genesis admin is already the user key cannot be fixed
in place. Re-attribution through export → re-init → import is a migration against live data and is
**AWAITING OPERATOR**; the open measurement is whether the vault import preserves
`submitting_agent`, since preserving the old admin id would clear the 403 while leaving the board
owned by an identity Jack no longer signs as.

# Provenance — sage — #322 `remember_fact` must say whether the fact was stored

**Observation (live session, bundle `507e22357`).** `remember_fact` answered only with the staging
note — `Staged (grounding: none). It is committed at the end of this turn if the turn verifies …` —
and nothing later told the model whether that commit happened. The tool's promise is honest but it
is a promise: at call time the record is client-side only, and the outcome lands at the verified
turn end.

**What made "stored" unobservable.** `MemoryCapture::finish_turn` mapped a sink `Err` to
`TurnCommit::default()` (`{committed: 0, dropped: 0}`), which is byte-identical to "this turn staged
nothing". A commit that never reached the node therefore read as a quiet turn; the only trace was
one session-scoped warning to the human, never to the model.

**Behaviour now.** The commit outcome is carried into the transcript as harness feedback
(`is_meta: true`, user role — never the user's words, and excluded from the turn's recorded request
by `last_text(…, skip_meta = true)`). Four shapes, and silence when there is nothing to say:

- committed > 0 → `stored N fact(s) on the node … durable … a later turn, including one after
  --continue, will find them by recall`;
- sink `Err` → `the facts staged this turn were NOT stored — the commit failed (<reason>) …`;
- unverified turn with drops → `dropped N staged fact(s) — this turn did not verify …`;
- nothing staged, or a sink with no staging half → no line at all (a receipt must not invent a
  count it did not measure).

The failing reason is kept on the capture (`last_failure`) and cleared by the next successful
commit, so a stale cause is never reported against a later turn.

**Graded by.** `crates/jack-core/tests/memory_capture.rs`
`a_verified_commit_receipt_says_the_facts_are_stored`,
`a_failed_commit_receipt_says_not_stored_and_names_the_cause`,
`an_unverified_turn_receipt_says_what_was_dropped` — each drives the real agent loop with a stub
sink that controls the commit half, and asserts the receipt text from `result.messages`.

**Not this row.** The board 403 (`Root is not an agent`) and the missing kanban write route are
separate #322 findings: the node's agent table is empty because Jack never calls the observed
`POST /v1/agent/register`. See the issue's two remaining items.

# Provenance — sage — #322 live memory surface (store reporting, recall after restart, board)

**Reproduced** on the exact prebuilt bundle `507e22357` (pipeline 6645, job 100028), in a scratch
`HOME` + `JACK_CONFIG_DIR` with a scratch SAGE node on its own ports: `sage_turn` returned the
"needs the SAGE node's kanban write RPC" transport error; `remember_fact` returned the captured
`Staged (grounding: none)…` note with no storage answer; `sage_backlog` returned 200 against a fresh
node but the live node answered the identical signed `GET /v1/memory/tasks` with 403. The live
session transcript (`~/.jack/projects/.../063434bd-…jsonl`, lines 419/466/608) carries the same three
results verbatim, so the reproduction is not a paraphrase of the issue.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A live `remember_fact` says it is NOT stored yet** (#322). The live staging arm now returns `{staged:true, grounding:"none", stored:false, note:"Staged, NOT YET STORED…"}`; the offline arm keeps the observed capture byte-for-byte (`stored` is omitted). The verified turn end reports the commit count on the debug trace (`jack-memory: verified=true committed=N staged_dropped=0`) and emits `memory: stored N staged fact(s) in SAGE` when N > 0. Before this, only the DROP path was observable, so a successful commit and "nothing was staged" looked identical. | Reproduced above with the prebuilt bundle; the live node’s DB shows the 16 facts from the failing session DID commit at 06:15:40–06:16:12, so the failure was reporting, not storage. Witnesses: `wire::tests::live_staging_says_the_record_is_not_stored_yet` and `memory_capture::a_verified_commit_reports_how_many_staged_facts_were_stored`. The offline capture is not edited; the live note is a declared extension. | §3.2 (staging); #303 §13.8 (verified commit) | `beast/remember-fact.json` (offline staging, unchanged) |
| 2026-10-26 | **A dedicated embedder speaks the full OpenAI `/v1/embeddings` contract** (#322). `JACK_EMBED_URL` is read the same way `jack-dynmem` reads it — a full endpoint with `{model, input:[text]}` → `{data:[{embedding}]}`. A base or `/v1` form is normalised to `/v1/embeddings`; only an **unset** embedder uses the node’s observed `/v1/embed` `{text}` path. A fresh transport recalls the stored fact (the after-`--continue` path). The decisions tier no longer swallows a broken recall silently: it logs `jack-sage-decisions: recall broken …` / `… timed out …` and then fails open. | Live evidence: the operator wiring exports `JACK_EMBED_URL=http://…:9501/v1/embeddings`; the old client appended `/v1/embed` and got HTTP 404, so `SageDecisionRecall` returned an empty tier with no line (the `jack-midturn` trace carries only warm-store ids, never a SAGE UUID). A direct `POST /v1/embeddings` + signed `POST /v1/memory/query` with the live key returned all 20 committed records, so recall itself was never node-broken. Witness: `wire::tests::a_dedicated_embedder_speaks_the_openai_contract` (before: path `…/v1/embeddings/v1/embed`, body `{text}`). | §2.4/§7 (embedding dependency + recall wire) | `beast/sage-recall-wire.json` (node path, unchanged) |
| 2026-10-26 | **The wire never guesses a key location** (#322). `read_agent_seed` requires `SAGE_AGENT_KEY`; the operator-specific `$HOME/.sage-beast/beast-agent.key` fallback is gone. The CLI already satisfies this: `sage::ensure_key` points the env at Jack's own `<data root>/agent.key` and mints the identity when absent (#259), so no deployment loses a working key. A key-absent transport now refuses with `no SAGE agent key: set SAGE_AGENT_KEY to the 32-byte Ed25519 seed file`. | Our own publish-surface job (100853) on the #322 branch: `publish-voice-gate RED: 2 unlisted vendor/wording hit(s)` at `crates/jack-sage/src/wire.rs:653-654` — the published crate carried the operator's private home-directory naming. The gate's doctrine is to fix the code, not widen `ops/publish-voice-allow.txt` (protocol identifiers only), so the fallback was removed; the CLI seam is covered by `ensure_key`. | §2.4 (identity) | — (gate evidence) |
| 2026-10-26 | **The live board 403 is node state, not a Jack code defect** (#322, declared divergence). On the live node (chain post-app-v23) the key Jack signs with is the committed **CEREBRUM Root** credential. Signed GETs prove both gates: the Root key → `403 root-not-agent`; a non-Root, unenrolled key → `403 active-agent-required`. The same binary and the same key arrangement against a **fresh** node return `200 {"tasks":[]}` because `requireAppV23ActiveOrdinaryAgent` is a no-op before app-v23. Approval is a CEREBRUM/dashboard governance transaction, not a REST call Jack may perform; this arm is therefore **not** papered over in Jack. The separate design consequence — Jack shares the node’s `agent_key_file` (`<sage_home>/agent.key`) as its client key — is reported to core/jack-spec, not changed here. | Reproduced at the HTTP seam: signed `GET /v1/memory/tasks`, `GET /v1/agent/me`, `POST /v1/memory/submit` (`memory_type:task`) against the live node and against a fresh scratch node. Node source (upstream SAGE, not the reference tree) confirms `requireAppV23ActiveOrdinaryAgent` excludes Root and requires an active ordinary enrollment (`api/rest/server.go`, `api/rest/memory_handler.go`). | §5 (board); #185 (single store) | — (live node state) |

# Provenance — sage — #322 recall after `--continue`

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A live decisions-tier recall must outlive the embed round-trip** (#322 item 2). The tier's 1500 ms deadline sat below the observed dependency: a direct `POST /v1/embeddings` to the live `gte-Qwen2-1.5B` endpoint took **1.08 s** for a short cue and **1.15 s** for a ~700-char one, before the node hop and the second signed query. In the operator's `jack --debug` session (`da4a511d`, `~/.jack/debug/jack-38202.txt`) the trace logged `jack-sage-decisions: recall timed out; tier left empty` **103 times interleaved with 30 distinct SAGE memory ids from the same process** — the tier was slow, not dead, and most recalls were lost (note 17416 on #322), so a fact committed in an earlier session was usually never returned to the resumed one. The deadline is now 5 s — above the measured embed plus the hop, still bounded — so the tier can return the stored fact. | Jack's own debug trace (`~/.jack/debug/jack-38202.txt`) and a timed direct embeddings request; no reference source read. Witness: `crates/jack-cli/src/sage.rs::tests::a_slow_embed_round_trip_still_returns_the_stored_fact` drives the real adapter over a scripted node whose embed step takes 1.8 s (RED under the old 1500 ms bound, GREEN now). | `docs/spec/sage/sage-client.md` §7; `docs/303-s4-read-side-design.md` §2.5 | — (live wiring; no capture fixture changed) |

# Provenance — sage — #322 recall tool on the observed wire

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **`sage_recall` is a model-facing tool; there is no `sage_turn` write RPC on the bundled node** (#322 point 1). A scratch `sage-gui` v11.23.23 (pin sha `96c2975`) started locally from the bundled prebuilt on dynamically chosen ports in a private home (`SAGE_HOME`, REST `127.0.0.1:42073`) served, for signed requests: `POST /v1/memory/submit` -> **201** `{memory_id,tx_hash,status:"proposed",committed:true,committed_height}`; `POST /v1/embed {"text":…}` -> **200** `{"embedding":[1536 floats]}`; `POST /v1/memory/query` carrying that vector -> **200** `{"results":[{memory_id,content,memory_type,domain_tag,confidence_score,status:"committed",…}],"total_count":1}`, returning the fact just submitted; `GET /v1/memory/tasks` -> **200** `{returned,total,scan_capped,tasks:[]}`. The same signed client got `POST /v1/memory/turn`, `/task`, `/reflect` -> **405**, and `GET /v1/memory/{turn,task,reflect}` -> **404** `{"detail":"No memory found with ID <name>"}` — those paths are only the single-memory GET-by-id lookup, not write routes. Recall is therefore the observed `POST /v1/embed` + `POST /v1/memory/query` wire and needs no kanban write RPC; it is now advertised as `sage_recall`, while the loud refusal remains only for the three genuinely absent write tools. | Jack's own scratch node (bundled prebuilt `sage-gui` v11.23.23, commit `96c2975`), signed with that node's own 32-byte Ed25519 seed; no reference source read at all. Witness: `crates/jack-cli/src/sage.rs::tests::sage_recall_is_a_model_tool_and_returns_the_node_answer` (RED before the change: the tool was not registered) and `a_fact_committed_through_submit_comes_back_from_the_sage_recall_tool` (submit -> embed -> query through the real transport). Raw exchange log from the probe kept at `/tmp/jack322obs/wire-capture.log` (not committed; no capture fixture changed). | `docs/spec/sage/sage-client.md` §2.1, §2.5, §7 | — (live observation; no fixture changed) |

# Provenance — sage — #344 a signed request signs the path the request line carries

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **A signed request signs the path the request line carries, not the bare route suffix** (#344). `submit_once` requested `endpoint + /v1/memory/submit` but signed `/v1/memory/submit`; with an endpoint carrying a path prefix (`https://host/sage`) the node verified a path it was never asked for, answered 401, and the write was dropped — a dead-node shape. The same construction existed at every signed call site (embed, query, tasks read, register); all now sign `signed_path(url)`, which is behaviour-identical for a bare-origin endpoint. | Jack's own harness: `crates/jack-sage/tests/wire.rs::a_prefixed_endpoint_signs_exactly_the_path_it_requests` drives `sage_remember` against a one-shot mock at `http://127.0.0.1:<port>/sage`, captures the raw request on the **test thread**, and Ed25519-verifies the recorded signature over `POST /sage/v1/memory/submit` with the captured body/nonce/timestamp. A second assert shows the suffix-only construction does NOT verify — the fail-capable arm for the pre-fix defect (no revert sha needed). Unit arm: `crates/jack-sage/src/wire.rs::the_signed_path_is_what_the_request_line_carries` (bare origin, prefixed endpoint, query string, origin root, and an already-path input). No capture fixture changed. | `docs/spec/sage/sage-client.md` §2.4, §3 | — |

# Provenance — sage — #345 fenced 409, jittered held retry, degrading recall

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **A fenced 409 is retryable by its body, and held-retry sleeps are jittered** (#345). The write classifier discriminated on status alone (503 only); a fenced body arriving as a 409 was classified `Fail`, whose action is a fallback/second write — the double-write the fence exists to prevent. The discriminator is now the body's own fence evidence for a 409 OR a 503; a generic 409/503 stays `Fail`. Held-retry sleeps are `base + U(0, 750 ms)` from a seeded splitmix64 source, so sessions sharing one signing key do not retry the same node in lockstep. | Jack's own unit tests: `crates/jack-sage/src/submit_class.rs::a_fenced_409_is_held_and_retries_identically` uses the node's own fenced title/detail strings (as reported by issue #345 — the node's current submit source pairs them with 503); `a_generic_409_is_fail_not_held` keeps the verdict half. `crates/jack-sage/src/wire.rs::the_held_retry_delay_is_bounded_additive_jitter` asserts `delay ∈ [base, base+cap]` deterministically over a fixed seed, and pins both extremes through the pure function — never by sampling two sleeps and asserting they differ. No capture fixture changed. | `docs/spec/sage/sage-client.md` §3 | — |
| 2026-10-27 | **A failed recall query degrades the result instead of aborting the tool call** (#345). `sage_recall` ran embed → query and returned the query error; it now returns a `RecallEnvelope` with `semantic_degraded: true`, `recall_mode: keyword_only`, empty memories and a `filter_note` carrying the node's reason. An EMBEDDING failure is a different dependency and still surfaces as its own named error; an unreachable node still fails at the embed step. | `crates/jack-sage/tests/wire.rs::a_failed_query_degrades_the_recall_instead_of_aborting` answers the query with HTTP 500 and 403 under a CONFIGURED embedder (so a successful query would report `semantic_only`, degraded=false) and asserts the degraded marker, mode and note are actually returned. The embed/transport arms keep their existing witnesses: `embed_endpoint_error_is_named_as_the_embedding_dependency`, `node_unreachable_is_a_transport_error_naming_sage`. No capture fixture changed. | `docs/spec/sage/sage-client.md` §2.2, §7 | — |

# Provenance — sage — darwin `ETXTBSY` control arm (#357 S3)

The `sage_wipe_empties` suite's negative control plants Linux's open-for-write `ETXTBSY` failure.
On darwin it red — and the *way* it red is the measurement: the assertion that failed was the
`.expect_err(...)`, which panics only when the spawn returned `Ok`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **Darwin does NOT implement Linux's open-for-write `ETXTBSY` rule; the exec succeeds with a write handle open.** Job **114659** (`test-macos-census`, refs/merge-requests/833/head @ `572524da6f`, terminal `failed`, `allow_failure: true`) prints `test result: FAILED. 5 passed; 1 failed` for the wipe suite and `thread 'an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy' (...) panicked at crates/jack-cli/tests/sage_wipe_empties.rs:689:10`. `:689:10` is the `.expect_err("exec while a write handle is open must fail with ETXTBSY")` call, and `Result::expect_err` panics **only** on `Ok` — so the same file, same open write handle, was executed successfully. The earlier census (job **113742** @ `a5bce9d04b`) reds at the same site in `41.43 s`, so this is a stable platform difference, not a flake: macOS's `ETXTBSY` means the file is *being executed*, not that it is open for writing. (The trace carries `file:line` and no message body; the `Ok` reading comes from the panic SITE, which is why the arm asserts it explicitly rather than the MR assuming a green.) | Read `/jobs/114659/trace` and `/jobs/113742/trace` and quoted the row + panic site verbatim; read `crates/jack-cli/tests/sage_wipe_empties.rs` at `2c8471c9`. | `docs/spec/platform/darwin-liveness.md` §3 | — |
| 2026-10-28 | **The Linux contract is kept and darwin gets its own arm, under its own name.** The existing test is scoped `#[cfg(any(target_os = "linux", target_os = "android"))]` with its assertions unchanged; `an_open_write_handle_does_not_stop_the_spawn_on_darwin` (`#[cfg(target_os = "macos")]`) asserts the measured behaviour — the spawn returns `Ok` and the child exits 0 while the write handle is held — and documents that the hazard the rename helper defends against is Linux-only, so this control is vacuous on darwin. No assertion is deleted, weakened, or made unconditional; the suite keeps 6 tests on both platforms, so the census's anti-rename control (test COUNT) still holds. | `git diff` of this branch against `origin/main` (`2c8471c9`); the darwin measure is this branch's `test-macos-census` row, cited in the MR — **until that row is terminal the darwin arm is UNMEASURED**. | `docs/spec/platform/darwin-liveness.md` §3 | — |
| 2026-10-28 | **The two race controls stay *non-witnessing* on darwin — both still execute, both pass `busy == 0`, and that zero is true by absence of the cause, not by the fix holding under a live race.** Job **115327** (`test-macos-census`, `refs/merge-requests/834/head` @ `a4d3f0cf`, terminal `success`, `allow_failure: true` — a MEASUREMENT, not a gate verdict) prints in the wipe cell `test result: ok. 6 passed; 0 failed`, then `test reinstalling_the_executable_never_makes_a_concurrent_spawn_fail ... ok` and `test installing_the_executable_in_process_never_poisons_a_concurrent_spawn ... ok` — so neither control is `#[cfg]`-gated away; both run on macOS. Their assertion is `busy == 0` over 200 execs, while darwin raises no open-for-write `ETXTBSY` (row 1 of this table), so the count cannot rise from the cause each control is about: a zero there witnesses the *absence of the hazard on this platform*, not the rename fix surviving a live race. The darwin arm's doc comment states this explicitly and names both controls; a darwin arm that witnesses the race by other means is a separate item. | Read `/jobs/115327/trace` and quoted the per-test `... ok` lines and the `test result:` line verbatim; read `crates/jack-cli/tests/sage_wipe_empties.rs` at `a4d3f0cf` and confirmed no `#[cfg]` on either control. | `docs/spec/platform/darwin-liveness.md` §3 | — |

# Provenance — sage — #364 first-time setup: hold the node to app-v24 and report it by height

**Reproduced** in the issue: on the Mac mini (macOS bundle, main `2e43bb9`), a fresh home used only
through short `jack -p` turns ended each turn in seconds, the chain sat at height 8 after three
turns, and the store held 0 memories — every `remember_fact` was staged and then dropped with no
message saying why. Not macOS-specific: the teardown rule is the attacher lease (#218), which stops
the node when the last `-p` turn exits.

**Root cause, read from the pinned node's own source** (`sage-version.lock`: `v11.23.23`,
`96c29752…`): a first-party companion is admitted only once app-v24 is active
(`cmd/sage-gui/vendored_appv24_readiness.go:9`, wired at `cmd/sage-gui/node.go:938`); the upgrade
plan's activation height is `propose + 200` (`internal/abci/app.go`, `defaultUpgradeDelayBlocks`),
and a quiescent chain only advances because the in-process pending-plan pump heartbeats one block
every 5 s (`cmd/sage-gui/upgrade_pump.go`, `defaultPumpInterval`) — so the climb needs the node
RUNNING, which a short `-p` turn never allows. Before activation the node rejects a companion write
at execution (`internal/abci/appv24_memory_lifecycle.go:152`), and the old grace fence was a
15-minute wall clock that died with the sentinel the teardown removed.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **The observed state is the node's `/ready`, not a clock.** Jack reads two routes the pinned node serves: `GET /ready` on the REST listener (unauthenticated — `api/rest/server.go:731`, allowlist `api/rest/middleware/auth.go:88`), whose `vendored_agent.state` is `waiting_for_app_v24` until activation and `ready` after; and `GET /status` on the CometBFT RPC listener for `result.sync_info.latest_block_height` (a string). Both are read from the pinned source, not invented; the unit shapes are pinned by `sage_node::tests::parse_ready_reads_the_pinned_nodes_vendored_states` and `parse_height_reads_the_cometbft_status_shape`. | Read at `96c29752…` (the pin in `sage-version.lock`): `cmd/sage-gui/vendored_appv24_readiness.go`, `cmd/sage-gui/node.go:900-970`, `internal/metrics/health.go:279-400`, `internal/abci/appv24_memory_lifecycle.go:23-152`; graded locally by the two unit tests above and a real socket round-trip in `http_get_json_reads_a_loopback_json_body` | — | — (unit) |
| 2026-10-28 | **The last attacher no longer stops a node that is still in first-time setup.** `detach_on_exit` drops this process's claim and rewrites `attachers` to `[]`, keeping the node and sentinel alive; the node's own pending-plan pump reaches activation with no client attached. Normal teardown resumes as soon as the node reports the companion admitted. The hold is bounded by `SETUP_CAP_SECS` (30 min; the measured climb is ~200 blocks at 5 s ≈ 17 min), pinned by `sage_node::tests::the_first_setup_window_is_bounded_and_names_the_wait`. | Read at `96c29752…`: `cmd/sage-gui/upgrade_pump.go:33-37`, `internal/abci/app.go` (`defaultUpgradeDelayBlocks = 200`); the hold predicate is ONE function (`first_setup_pending`) shared by the message and the teardown so they cannot disagree | — | — (unit) |
| 2026-10-28 | **A not-yet-active turn says so with the real height, and a dropped fact is never silent.** `-p` and the TUI print `SAGE first-time setup: block N` before the turn; `remember_fact`'s note says the fact will NOT be queued; a turn-end commit failure carries the node's reason and the live height, and `-p` prints the receipt to stderr (`HookTurnObserver::notice`). | Implemented in `crates/jack-cli/src/{sage_node,sage,turn,interactive}.rs` and `crates/jack-core/src/{hooks,agent}.rs`; the wording assertion is `the_first_setup_window_is_bounded_and_names_the_wait` ("NOT stored" must be present) | — | — (unit) |
| 2026-10-29 | **A `/ready` body with NO verdict is UNOBSERVABLE, not "still activating".** `parse_ready` mapped any body lacking a `status` key to `Waiting`, which armed the teardown hold on a node Jack never bootstrapped: `sage_later_agent`'s stand-in answers every GET with its task-list JSON, so `detach_on_exit` cleared `attachers` and kept the pid alive. Executed census red: `timed out waiting for the first run to start its node; last sentinel: Some((82813, 0))` after 60 s. Fixed with a distinct `SetupState::Unknown` for the no-verdict arm — only a positive first-party `Waiting` arms the hold. | Executed: GitLab job 121450 `later.log:15` (MR !847 @ `3d977d21`); pinned by `sage_node::tests::parse_ready_treats_a_body_with_no_verdict_as_unobservable`; re-measured by the same macOS census row (`later` suite) on the fix | — | — (unit) |
| 2026-10-29 | **`GET /ready` is the ONE request Jack sends UNSIGNED, and that is by design.** The setup probe runs BEFORE the agent registers, and the pinned node's allowlist makes `/ready` unauthenticated (`api/rest/server.go:731`, allowlist `api/rest/middleware/auth.go:88`), so it carries no `X-Agent-Id`. A blanket "every request carries the one id" assertion therefore read two identities where there is one. Executed red: `sage_later_agent.rs:569`, `both sessions must send the ONE shared X-Agent-Id` with `("GET","/ready","<none>")` among the recorded requests. The assertion now exempts exactly that one route and still requires the one id on every other request. | Executed: GitLab jobs 121855, 121856, 121858, 121861 (MR !847 @ `6aa54467`); pinned by `later_session_joins_the_same_identity_and_board_without_setup_rerun` | — | — (unit) |
| 2026-10-28 | **NOT measured here:** the end-to-end acceptance — a fresh home, a sequence of short `-p` turns, and a remembered fact stored and recalled after ~17 min of node time — needs a real node run for that long. It is a CI acceptance row, not a unit test; this fragment claims only the state parsing, the hold predicate and the message/teardown coupling. | Declared gap; the acceptance row is proposed to the architect | — | — |

# Provenance — sage — #364: a short run's fact is a STORE only if it commits

Observation-backed provenance for the #364 store-witness fix. Evidence rev is this branch tip plus
the commits below on `jack-core/364-commit-witness`; every path below resolves at that rev. Base:
`origin/main` **`ccfe4175`**, this branch's merge-base. The merge sha is **pending** (the MR is not
merged).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **`--invoke-tool remember_fact` alone is a STAGE, not a store** (#364 B arm): the production wire config is `commit_on_remember: false`, so `sage_remember` pushes the request onto the transport's `Arc<Mutex<Vec<_>>>` buffer and returns the staging note. The tool then completes, `--invoke-tool` prints and exits, and the buffer dies with the process — nothing reaches the node. A recall in a SECOND process therefore cannot observe it, so the gate's "stored, then recall returned it" pair was measuring one process's buffer against another process's empty node | the two arms read in `crates/jack-sage/src/wire.rs` (`commit_on_remember: false` production path pushes to `staged`; `commit_on_remember: true` is the legacy call-time submit) and `crates/jack-cli/src/main.rs` (`invoke_tool` returned before any turn end existed); the gate's own store step is one `run_jack` call, so the stage had no later turn to flush it | — | `crates/jack-sage/src/wire.rs` (`"sage_remember"` arm), `crates/jack-cli/src/main.rs` (`invoke_tool`) |
| 2026-10-30 | **The single-tool run now takes the same verified turn end a real turn takes** (#364): `--invoke-tool-commit` commits every record the tool staged on the surface it staged into (`SageSurface::commit_staged`), and the result object carries `turn_end: {status, committed}`. The flag is a modifier of `--invoke-tool` — arriving without it is a harness error (exit 2), never a silently ignored flag | design realization; the committed path is the one `SageMemorySink::finish_turn(true)` already uses, over the same shared surface (`register_with` takes the caller's `SageSurface` clone, whose buffer is `Arc`-shared) | — | `crates/jack-cli/src/sage.rs` (`finish_tool_run`), `crates/jack-cli/src/main.rs` (`invoke_tool`, `--invoke-tool-commit`) |
| 2026-10-30 | **An offline surface never reports a successful turn end**: `CliTransport::commit_staged` answers `Ok(0)` off the live wire, so `finish_tool_run` refuses before reaching it — a stage that dies with its process must never read as "committed 0, all good" | executed unit test (`finish_tool_run_refuses_an_offline_surface`) and executed CLI test (`invoke_tool_commit_without_invoke_tool_is_refused`) | — | `crates/jack-cli/src/sage.rs`, `crates/jack-cli/tests/invoke_tool.rs` |
| 2026-10-30 | **The gate's store predicate is itself graded**: `--self-test` feeds `grade_store` synthetic results and requires the staged-only one (`status: ok`, `committed: 0`) and the pre-deferral shape (`no turn_end`) to be REJECTED and the committed shapes (plain and the live "Staged, NOT YET STORED …" note with `committed: 1`) ACCEPTED, so the predicate grades the TURN END, not the call-time note | `bash ops/fresh-node-activation-gate.sh --self-test` → `SELF-TEST ok — 36 checks`, including `staged-only store (committed 0) -> grade_store = no`, `no turn_end (pre-deferral wire) -> grade_store = no`, `deferred store committed (live shape) -> grade_store = yes`, `committed store -> grade_store = yes` | — | `ops/fresh-node-activation-gate.sh` (`grade_store`, `self_test`) |
| 2026-10-30 | **The read-back is a BOUNDED POLL to the recall verdict, not a one-shot sample** (#414): the store's `turn_end.committed: 1` is a jack-layer commit ACK, but `--sage-recall` reads consensus-committed memory, so a record can be committed and not yet queryable. The old arm sampled once ~0.5 s after commit (job 133561: `:110` store ok/committed, `:111` recall empty at +0.514 s, `:113` FAIL) — the same gate that refuses to trust a clock for `/ready` trusted a 0.5 s clock for read-back. The arm now re-queries under `--recall-bound` (default 60 s, a deadline not a tick), prints `recall: surfaced after Ns` (lag) or dies with `never surfaced within Ns` (drop), and runs a **never-stored negative control** in the same window so a phrase-present hit is only credible because an absent phrase is not matched | the defect is read from job 133561's trace lines above; the poll/control logic is graded by `--self-test` (`records+phrase -> recall_check positive = yes`, `empty -> recall_check absent (control) = yes`, `records, phrase absent -> absent(ctrl) = yes`, `withheld -> recall_check positive = no`), and the end-to-end surface/never-surface split is the CI row's run | — | `ops/fresh-node-activation-gate.sh` (`recall_check`, step 3), `docs/provenance/sage/364-short-run-store-witness.md` |
| 2026-10-30 | **Not observed**: the end-to-end arm — a built `jack` + `sage-gui` taking a fresh node to app-v24, then the committed fact coming back from a separate process's bounded recall poll (with the time-to-surface it prints) and the never-stored control staying absent. That is the CI row's run, not a local measurement, and no green existed for it at this rev | stated as a limit; the local evidence is the code path plus the grader's self-test | — | — |

# Provenance — sage — #382 the kanban task write route

The kanban board's **write** was declared "not part of the captured wire" and `sage_task` refused
loudly. The route is real; it had simply never been observed on the agent-signed wire. It was
established by watching the bundled node's **own** `sage-gui mcp` server make its calls through a
logging forward proxy, then confirming the route on the installed node by method status code.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A task create carrying an `idempotency_key` is REFUSED by a node below `app-v23`** (`409`, `title:"App-v23 required"`, `type:"https://sage.dev/errors/app-v23-required"`, detail *"Durable task idempotency requires app-v23. Upgrade the node before retrying with idempotency_key."*). Nothing is signed or committed, so the create retries the identical body without the key and the result states `idempotency:"unavailable: SAGE node below app-v23"` — a keyless create is **not** permanent-idempotent. | The bundled node (`sage-gui v11.23.23`, max-app-v28) stood up fresh by the shipped artifact in CI answered this verbatim; RED job `124908` (`kanban-e2e`, pipeline `7528`), trace line `[step6] sage_task create -> 'sage_task failed: SAGE node rejected: HTTP 409: {"detail":"Durable task idempotency requires app-v23…","status":409,"title":"App-v23 required","type":"https://sage.dev/errors/app-v23-required"}'`. Pinned by `crates/jack-sage/src/submit_class.rs::an_app_v23_required_409_is_its_own_class` and `crates/jack-sage/src/wire.rs::a_task_create_on_a_pre_v23_node_drops_the_key_and_says_so`. | `docs/spec/sage/sage-client.md` §5 | — |
| 2026-10-30 | **A task CREATE is the observed `POST /v1/memory/submit` with `memory_type:"task"` and `task_status:"planned"`** (#382). The body also carries `confidence_score:0.9`, the domain, `provider`, and an idempotency key derived from domain+content (Jack's `sage-task:<sha256>` form; the node treats the key as opaque). The response's `memory_id` is what a following advance targets. | The installed `sage-gui` v11.23.23 (commit `96c2975`) was run as `sage-gui mcp` (stdio) with `SAGE_API_URL` pointed at a logging proxy whose upstream was a stand-in node; a `tools/call sage_task {content,domain}` emitted exactly `POST /v1/embed`, then `POST /v1/memory/submit` with `{"confidence_score":0.9,"content":"[TASK] …","domain_tag":…,"embedding":[…],"idempotency_key":"mcp-<sha256>","memory_type":"task","provider":"beast-sage","task_status":"planned"}`, then a read-back `GET /v1/memory/tasks?domain=…&provider=…`. Pinned by `crates/jack-sage/src/wire.rs::a_task_create_submits_with_task_status_planned_and_returns_the_id`. | `docs/spec/sage/sage-client.md` §5, §7 | — |
| 2026-10-30 | **A task ADVANCE is the signed `PUT /v1/memory/{memory_id}/task-status` with `{"task_status":"<status>"}`** (#382). It is an agent-signed route, not the operator dashboard: an unauthenticated `PUT /v1/memory/probe-id/task-status` on the installed node answers **401** (route exists, signed auth required) while `GET`/`POST`/`PATCH`/`DELETE` on the same path answer **405**; the dashboard's `PATCH/PUT /v1/dashboard/tasks/{id}/status` answers **403** (operator-only) and is NOT the agent path. | Same scratch run: `tools/call sage_task {memory_id,status}` emitted exactly `PUT /v1/memory/probe-id/task-status` with `{"task_status":"in_progress"}`. The installed node's method probe gave `PUT=401` and every other method `=405` on that path. Pinned by `crates/jack-sage/src/wire.rs::a_task_advance_puts_the_status_route` and `a_task_call_without_content_or_a_complete_advance_is_malformed`. | `docs/spec/sage/sage-client.md` §5, §7 | — |

# Provenance — sage — #386 stale `embed-engine.json` on reinstall and the silent local-tier skip

Observed by the dogfood lane on 2026-10-30 while reinstalling main `b161f7d9` over an existing
prefix with `JACK_EMBED_LOCAL=fetch`: the installer printed "local embedder engine already
present — skipping", kept a record written by an older installer whose paths began `../../lib/…`,
and both local embedding tiers then failed. Jack fell to the remote embedder; the interactive TUI
showed no reason, only the sentinel showed `tier: remote`. Deleting the record and reinstalling
restored tier `gpu`. The rows below are the observations and the tests that pin the fix; no
reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A reinstall must not inherit the record an older installer wrote.** The observed stale record's paths (`../../lib/jack/…`) resolved OUTSIDE the prefix, so every local tier failed; the old installer's `[ -e "$EMBED_ENGINE_FILE" ]` branch kept it verbatim. The fix always writes a fresh record (atomic temp + `mv`) and validates an existing one only to SAY whether it is being rewritten (paths resolve) or replaced as STALE. | Issue #386's repro (reinstall over an existing prefix); the record shape and the `../../lib/…` path form are quoted from that observation. Pinned by `crates/jack-cli/tests/install_embed_record.rs::install_rewrites_a_stale_embed_record`. | `docs/spec/sage/sage-embed-tier.md` §2 | — (executes `install.sh --self-test-embed-record`) |
| 2026-10-30 | **The installer's validity predicate and always-write are directly executable.** `install.sh --self-test-embed-record` was run in a lane shell on this branch and printed all six arms `ok` (`a record whose paths resolve (ok)`, `the observed ../../ stale record (bad)`, `an absolute path (bad)`, `a path that does not exist (bad)`, `an empty record (bad)`, `reinstall replaced the stale record`) then `install-self-test: OK` with `EXIT=0`. Pure POSIX + temp files: no bundle, no network, no node. | Executed on this branch, 2026-10-30; exit code and the verbatim lines are quoted in the spec page §2.3. | `docs/spec/sage/sage-embed-tier.md` §2.1–2.3 | — (self-test mode) |
| 2026-10-30 | **The runtime sentinel record carries the tier report, so a skip is diagnosable.** Previously `embed` recorded only tier/url/model/pid/starttime; a remote fallback read as a bare `tier: remote` with no reason. The record now also carries `report` = the chosen tier followed by every loser's reason — the same string `start_embed` already printed to stderr. Pinned by `sage_node::tests::embed_record_carries_the_tier_report`. | This branch's source (`crates/jack-cli/src/sage_node.rs`, `embed_record`) and its unit test; the behavior contract ("TUI shows the chosen tier with the reason when a local tier was skipped") is the issue's Expected line. No reference source read. | `docs/spec/sage/sage-embed-tier.md` §3 | — (unit) |
| 2026-10-30 | **A skipped local tier is now visible on the ordinary screen, before the TUI takes over.** The notice line names the chosen tier, its URL, and the skip reason copied from `report`; it is silent when a local tier answered, and the `-p` turn path and an attacher (reading the owner's `report` from the sentinel) print it too. This is the previously-silent half of the issue: only the sentinel had carried `tier: remote`. Pinned by `sage_node::tests::a_skipped_local_tier_is_named_on_the_pre_screen_notice`. | This branch's source (`embed_notice_for`/`embed_notice`, wired at `interactive.rs` and `turn.rs` before the screen grab) and its unit test. The motivating silence is the issue's repro. No reference source read. | `docs/spec/sage/sage-embed-tier.md` §4 | — (unit) |
| 2026-10-30 | **NOT measured here:** a full `install.sh` over a real bundle with `JACK_EMBED_LOCAL=fetch`, and the Windows `install.ps1` reinstall branch. The self-test proves the predicate and the write; the fresh-bundle repro and the PowerShell installer are separate rows. | Declared gap; see the spec page §5. | — | — |

# Provenance — sage — sentinel rewrite is rename-atomic (#402)

The ownership sentinel `<config home>/sage/jack-node.json` is rewritten while other Jack processes
read it. A plain `fs::write` truncates the inode first, so a concurrent reader can open a
zero-length or half-written file and report "no sentinel" for a sentinel that exists. Filed by the
architect as #402, distinct from #382 (a refusal path with a different contract).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A sentinel rewrite is all-or-nothing for readers.** The writer creates a same-directory temp file (`jack-node.json.tmp.<pid>.<n>`), writes the full body, `sync_all`s it, then `rename`s it over the sentinel. Rename swaps the inode, so a reader that already opened the old inode keeps reading exactly the OLD complete document; a reader that opens after the rename sees the NEW complete document; no reader ever sees a torn body. The unit test is the deterministic inode test the issue asks for — hold an open handle on document A, rewrite to B, the SAME handle must still read exactly A; a fresh open sees B; and no temp file is left beside the sentinel (no sleeps, no race loop). | This branch's source (`crates/jack-cli/src/sage_node.rs`, `write_sentinel_json`) and its test `a_sentinel_rewrite_never_tears_an_open_read`; the motivating incident is the decision-tier test's bare-EOF flake on both of its undrafted runs. No reference source read. | — | — |
| 2026-10-30 | **The writer set is closed to `write_sentinel_json`, and the node process is not a writer.** The product's only writers of `sage/jack-node.json` are the five runtime call sites in `crates/jack-cli/src/sage_node.rs` — the spawn record (`spawn_and_wait`), attach and detach (`attachers` update), and the two reattach bookkeeping writes. The spawned SAGE node never writes the sentinel; `ops/*.sh` writes of that path are single-writer scratch fixtures in isolated homes, and tests seed it directly. So the rename covers every runtime write. | `grep -rn jack-node` across the tree, then reading each call site; the spawn path writes the record itself after `spawn_command`, and `crates/jack-sage` has no sentinel writer. No reference source read. | — | — |
| 2026-10-30 | **Not covered, by contract: concurrent read-modify-write loses an update.** Two Jack processes that both read `attachers` and both rewrite it still resolve last-writer-wins. Rename fixes the torn READ only; it makes no claim about the RMW lost-update race, which predates this change and is not this issue's witness. | Stated as a limit of the fix; the deterministic test asserts inode semantics, not lost-update ordering. | — | — |

# Provenance — sage — #404 the Windows smoke hangs because the surviving node holds the runner's stdout pipe

**Reproduced** on the private mirror (GitHub Actions `ihubanov/jack`, `.github/workflows/windows.yml`).
The `smoke` step runs two `jack -p` turns through `(& $bin … 2>&1 | Out-String)`. It was green in
**7 s** (`41025045003` @ mirror `06a90169`, both legs), and since the #364 activation merge
(`8a65cb0e`) it hangs for the step's full `timeout-minutes: 8` with **zero output** on every run
(`41031814982`, `41050086618`, `41053696683`, `41057478088`, `41096896524`; job `124204863078`
windows-2025 opened `17:25:16.56Z`, the next log line is `##[error] … timed out after 8 minutes` at
`17:33:16.63Z`). The step's `.github/workflows/windows.yml` blob (`cab28a42…`) is byte-identical in
the green and red mirror trees, so the smoke script is not the delta — the binary is.

**Root cause (read, not inferred from the symptom).** The delta between green and red is #364's
`detach_on_exit` keep-alive (`crates/jack-cli/src/sage_node.rs`): green stopped the node the turn
started, red leaves a first-time-setup node RUNNING after the `jack -p` process exits. Rust 1.86's
`std::sys::pal::windows::process` calls `Command::spawn` → `spawn_with_attributes(default, needs_stdin,
None)`, and its `CreateProcessW` passes `bInheritHandles = TRUE` with **no**
`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (its own source comments that "once an inheritable handle is
created, *any* spawned child will inherit that handle"; only the stdio it duplicates is serialised by
a mutex). The handle PowerShell hands `jack` for stdout is inheritable, so `sage-gui`, spawned with
startup `stdio = NUL`, still receives a **duplicate of that pipe handle**. While the node lived only
as long as the turn (green), the pipe's write end died with it and `Out-String` reached EOF; with the
node kept alive (#364) the orphan holds the write end, `Out-String` waits forever, and the buffered
output is never shown before the 8-minute kill. `Stdio::null()` alone does not prevent this because
it replaces the child's *three* std handles but says nothing about the other inheritable handles
already in the parent.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A long-lived SAGE node must not inherit this process's stdio.** Before spawning `sage-gui serve`, `spawn_detached` clears `HANDLE_FLAG_INHERIT` on the process's own stdin/stdout/stderr handles, spawns, then restores the flags. On non-Windows the plain `Command::spawn` is used unchanged (fork/exec passes only the given stdio). This is what stops a first-time-setup node that outlives the `jack -p` turn from holding the runner's stdout pipe open. | Read at `rust-lang/rust` tag `1.86.0`, `library/std/src/sys/pal/windows/process.rs` (`spawn_with_attributes(..., None)`, `crate::TRUE` for `bInheritHandles`); the green/red delta is the #364 keep-alive (`docs/provenance/sage/364-activation-hold.md`, `detach_on_exit`). Verifiable statically: the YAML is unchanged, `spawn_detached` is used on both platforms, and no Unix behaviour changes. | — | — (CI log) |
| 2026-10-30 | **NOT measured here, and not claimed as a measured root cause on Windows:** that the runner's actual pipe handle is inheritable and is duplicated into the node in the real step. That link is read from the Windows/Rust semantics above plus the green-vs-red delta; it cannot be executed on this host. The behavioural witness is the **first `windows.yml` run at a tree containing this change after the gated mirror sync** — it must print `WINDOWS SMOKE: turn=PASS node=PASS …` and finish in ~10 s instead of timing out. Until that run exists this fragment claims the mechanism, not the cure. | Declared gap; post-merge gate (#404 Done-when) | — | — |
| 2026-10-30 | **Same class, left unfixed and named:** a locally-started `llama-server` embedding tier (`crates/jack-sage/src/embed_server.rs`) is also spawned with `stdio = NUL` and also survives under the keep-alive, so it would leak an inheritable parent handle the same way. It is not the measured hang — the red smoke logs `no embedding tier answered … remote: not configured`, so no embed child exists in CI — and it is out of #404's scope. | Read from the red text-turn stderr (`jack: no embedding tier answered — recall has no semantic tier … remote: not configured`) | — | — |

# Provenance — sage — #436 S1 managed reranker (setup routes, shared sidecar)

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **The reranker is SAGE's managed sidecar, not Jack's spawn.** On the operator's node the managed sidecar answers on loopback **8082**; its setup status reports `running=true`, `managed=true`, and a test rerank scored **3.5** for a relevant pair against **−11.0** for an unrelated one. | Operator's node through its own `GET /v1/dashboard/reranker/setup/status` and a test rerank call (#436 note 23955). No oracle source read. | `docs/spec/sage/sage-rerank-tier.md` §2–§4 | — |
| 2026-11-02 | **The sidecar is one per device and survives a node restart.** `rerankd` adopts a healthy process already bound to 8082 instead of spawning a duplicate; a stored `reranker_managed=1` preference re-starts it at each node boot, and a guided `start` adopts the live process while persisting that preference. | Live setup-route status before/after a node start, and the node's boot log line naming the managed-sidecar start (#436 note 23955). | §2–§3 | — |
| 2026-11-02 | **SAGE never restarts a dead sidecar by itself.** With the managed reranker reported down, the node kept serving recall (RRF ordering) and emitted no restart; the supervisor restarted it through its own `setup/start` route. | `status` `running=false` stayed false until `POST …/setup/start`; recall kept answering throughout (#436 note 23955). | §3 | — |
| 2026-11-02 | **OFF arm on the pinned arm64 node (Jetson AGX Orin, CPU tier, n=40).** `POST /v1/memory/hybrid` RRF-only: **p50 193.6 ms, p95 293.2 ms** (min 120.0, max 310.3); vector control route p50 269.1 ms, p95 317.5 ms; 0 out-of-seed results both lanes; run wall 23.2 s. | Disposable SAGE deployment on the Jetson, own home/ports, private 117-memory export; pinned node `sage-gui-v11.23.23` sha256 `92dbc47d…`; reranker disabled (#436 note 23954). | §6 | — |
| 2026-11-02 | **ON arm UNMEASURED — the pinned node sends docs=100 per `/v1/rerank` call.** Not `top_k 10 × oversample 2 = 20`; every call exceeded the node's 30 s timeout and was cancelled by the client: **14/14 `client_cancelled`** at ~30.0 s, ON hybrid ~30.1 s. Aborted after 13/40 queries; no reranked ordering and no ON p50/p95 exist. | Same Jetson run, counting proxy + per-query `off.json` + node log (#436 note 23954). | §6 (open) | — |
| 2026-11-02 | **Jack sets no `SAGE_RERANK_*` environment** so the node's stored managed preference governs; the runtime drives `status → install-engine/download → start` and reports the sidecar log path (`<SAGE_HOME>/rerankd.log`). | `spawned_node_sets_no_rerank_environment` + `rerank_wiring` stand-in node exercising the setup routes (this MR). | §3–§5 | `rerank_wiring` (integration test) |

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-01 | **In-tree change (not a reference execution; #436 S2).** A memory the SAGE gate holds for review is visible from Jack with no dashboard: `GET /v1/dashboard/memory/review-queue?limit=N` reads the held rows (id, domain, tier, content, judge reason, `p_yes`, `held_at`) plus the node's `gate` status; `POST /v1/dashboard/memory/{id}/review` with `{"decision":"accept"\|"reject","note":…}` decides one | Read from the pinned node source the bundle ships (`l33tdawg/sage`, tag `v11.23.23`): the dashboard router registers both routes next to the dashboard's other memory reads, and the decision handler applies the verdict on the node's next voter tick | — | — |
| 2026-11-01 | The routes are **operator-only**, not agent routes: an unencrypted personal node admits the same-machine, same-origin browser shape (`Origin` equal to the request `Host`, plus `Sec-Fetch-Site: same-origin`) and treats a signed agent as a non-operator. Jack therefore sends the dashboard SPA's headers and **no** agent identity on these calls | Read the node's `authMiddleware` / operator-request predicates in the pinned source; the request the client really emits is asserted on the test thread in `crates/jack-sage/tests/review_wire.rs` (method, path, `Origin`, `Sec-Fetch-Site`, and the *absence* of an agent header) | — | — |
| 2026-11-01 | An **encrypted** dashboard (HTTP 401) is a loud rejection naming the reason, never an empty queue — the #436 rule that a held memory must not read as no memory. 403/404/501 are likewise named, and an unreadable body is an error rather than a parsed zero | The status mapping lives in `crates/jack-sage/src/review.rs`; `an_encrypted_node_is_a_loud_rejection` drives the real client against a 401 and asserts the reason is in the error detail | — | — |
| 2026-11-01 | The surface is reachable two ways with one parser: `/review [list \| accept <id> [note] \| reject <id> [note]]` in the TUI, and the hidden `--sage-review <action>` CLI. A session start with held memories prints the count on the ordinary screen before the TUI takes over, and prints a **loud** line when the queue could not be read | In-tree witness: `review_arguments_parse_into_the_three_shapes`, `one_held_memory_renders_its_id_reason_and_both_decisions`, `an_empty_queue_says_so_in_words`, and `an_unreadable_payload_is_named_not_blank` in `crates/jack-cli/src/sage.rs` run the pure parser/renderer with no node | — | — |

# Provenance — sage — #436 S1: the local reranker tier

Slice plan: issue #436 note 23063; config facts: note 23062 (SAGE maintainer's read of upstream at
`3e29fcff`). The rows below are this branch's implementation and the checks it carries; no
reference source was read for the SAGE behavior — the config note states it, and the pinned
`v11.23.23` binary is the thing that will be observed when the slice runs on a real install.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The pinned reranker GGUF ships beside the embedder and is skippable on its own.** `install.sh` fetches `bge-reranker-v2-m3-Q8_0.gguf` (635,676,416 B, sha256 `a43c7c9b…1aaa1d3`) next to the embedder GGUF and writes `<prefix>/etc/jack/rerank-engine.json` with the SAME verified engine binaries, only when the model's sha256 verified. A failed reranker download prints why and writes no record; the embedder record is untouched. | This branch's `install.sh` (`fetch_pinned_gguf` parameterised; the 2b-local-embed block writes both records). Not executed here (no download run on the lane's laptop); CI's install-smoke path runs the script. | `docs/spec/sage/sage-rerank-tier.md` §1 | — |
| 2026-10-30 | **The reranker is a second loopback llama-server with the rank flags, probed with a real rerank call.** `crates/jack-sage/src/rerank_server.rs` locates the record, tries GPU → CPU, launches `--embedding --pooling rank --rerank -ngl <99|0> -c 2048`, and accepts a server only when `POST /v1/rerank` returns one finite `[0,1]` score per document. An embedding-shaped body is rejected with that reason. | This branch's source and its unit tests (`launch_argv_carries_the_rank_flags`, `score_decoder_requires_one_finite_score_per_document`, `real_stub_server_answers_the_llamacpp_shape`) — CI-only; nothing built locally. No reference source read: the dialect/flags are from issue #436 note 23062. | `docs/spec/sage/sage-rerank-tier.md` §2 | — (unit) |
| 2026-10-30 | **`sage-gui` is told `KIND=llamacpp` + the loopback URL, and an absent reranker sets `SAGE_RERANK_ENABLED=0` explicitly.** The reranker starts BEFORE the node (the node reads `SAGE_RERANK_*` once at boot); with none started the switch is written to `0` so an inherited launcher value (`1`, `KIND=managed`) cannot reach Jack's node. Pinned by `sage_node::tests::spawned_node_carries_the_rerank_switch_both_ways` and the binary-level `crates/jack-cli/tests/rerank_wiring.rs` (a stub `sage-gui` records the env it was spawned with). | This branch's source (`spawn_command`, `start_rerank`) and both tests; CI-only. The leaked-launcher shape is issue #436's "Today, measured" paragraph. | `docs/spec/sage/sage-rerank-tier.md` §3 | `crates/jack-cli/tests/rerank_wiring.rs` |
| 2026-10-30 | **A stored dashboard preference cannot override the environment silently.** After boot Jack reads the node's own `GET /health` (`embedder.reranker`); on disagreement with what it configured it prints both sides and the stored-preference cause, POSTs `/v1/dashboard/settings/reranker` **signed as Jack's client identity** (the route is behind the node's Ed25519 auth), and re-reads — reporting `cleared` only when the second read agrees, `could NOT clear` otherwise, and `unverified` when `/health` is unreadable. An attacher on someone else's node reports but does not reconfigure. | This branch's source (`reconcile_rerank`, `parse_node_rerank`, `http_post_json_signed`) + the wiring test's `/health`-answering stub node; CI-only. The override mechanism (a stored `0` wins at boot) is stated in #436 note 23062. | `docs/spec/sage/sage-rerank-tier.md` §4 | `crates/jack-cli/tests/rerank_wiring.rs` |
| 2026-10-30 | **`GET /health` is unsigned BY DESIGN; `POST /v1/dashboard/settings/reranker` is NOT.** Read from the pinned node's own route table (`v11.23.23`): `/health` and `/ready` sit under its `Public endpoints (no auth)` block, while the settings route is registered inside the `r.Use(h.authMiddleware)` group. So the reranker probe is a legitimate identity-less request — the same class as the `#364` `/ready` setup probe — and the clear cannot be. The later-session identity test now names both public routes rather than treating `/health` as a second identity. | Node source read at the pinned sha (`api/rest/server.go:729-731`, `web/handler.go:1422-1423`); the red this closed was `test-macos-census` (job 144840) on `sage_later_agent.rs:755`. | `docs/spec/sage/sage-rerank-tier.md` §4 | — |
| 2026-10-30 | **No local reranker is loud on both session paths, and a failure is recorded.** The stderr line names every tier's rejection; the interactive and `-p` pre-screen notices carry it; the sentinel records `rerank: {tier:"none", reason}` so an attacher repeats it; `--debug` logs `jack-rerank:` lines. Teardown stops the recorded pid by identity (pid + starttime) with the node. | This branch's source (`start_rerank`, `rerank_notice`, `stop_rerank_locked`) and the wiring test's `no_local_reranker_is_loud_and_switches_the_node_off`; CI-only. | `docs/spec/sage/sage-rerank-tier.md` §5 | `crates/jack-cli/tests/rerank_wiring.rs` |
| 2026-10-30 | **A reranker line produced after the TUI takes the screen never adds a row to it.** The probe can answer mid-turn from a background thread; with the screen owned, that line goes to the `jack-rerank:` debug sink only. Nothing is written to stderr and nothing is queued for the transcript, so a missing reranker cannot shift the frame — it stays visible through the pre-grab startup report, `/status`, and the sentinel's record. | CI `tui-parity` job 147008 on !1041 p8103: the queued `[note] jack: no local reranker tier answered …` row painted at line 0 and the frame diverged from the reference; the arm went red on it. | `docs/spec/sage/sage-rerank-tier.md` §5 | — |
| 2026-10-30 | **NOT measured in this slice:** rerank scores on Jack's llama.cpp b11510, the p50 against `SAGE_RERANK_TIMEOUT_MS=2000`, and the on/off A/B on Jack's own queries. Nothing is built or run on this machine (no compiler, no model); the timeout is NOT raised without a measured p50. The A/B ships in a second MR with its run published (issue #436 note 23063's protocol-gap requirement). | Declared gap; see the spec page §6. | — | — |
| 2026-11-02 | **`/v1/rerank` scores are raw logits, so the probe's `[0, 1]` range check rejected every healthy server.** The pinned b11510 (`7367be3…`) + `bge-reranker-v2-m3-Q8_0.gguf` (`a43c7c9b…`) answered Jack's own probe payload with `-0.083 / -10.64`, and a real 20-document candidate list spanned `-11.04 … 10.65`; the old check called both "not a finite [0,1] score", so a working reranker read as "did not start" and the node silently kept RRF. `decode_scores` now requires only finiteness, and the probe's evidence is the ORDER: the document naming the probe must outrank the unrelated one (a wrong-dialect or unranked answer fails at once instead of burning the startup budget). | Measured on a macOS arm64 host with `install.sh`'s pins and the §2 argv (`-ngl 0`, `-c 2048`): the exact probe payload, a 30-call latency run (p50 281 ms, p90 327 ms, first answer 510 ms against the 2000 ms budget), and upstream `bench/judge-qualify --backend bge --kind llamacpp` (auroc 0.8278 vs the accepted b9870 record's 0.8272; ECE 0.1171; flip rate 0.0). The Metal tier (`-ngl 99`) OOMed on that host under CI memory pressure and is not measured. | `docs/spec/sage/sage-rerank-tier.md` §2, §6 | `crates/jack-cli/tests/rerank_wiring.rs` |
| 2026-11-02 | **`recall_mode: hybrid` is NOT evidence the reranker ran; the reranker itself is the witness.** The pinned node's hybrid path sorts its candidate pool by the reranker's scores and returns the top-K in that order, but its response carries neither a score nor a flag (the store's rerank pass returns records only; the REST `MemoryResult` has no similarity field), so a client cannot tell a reranked recall from an RRF one by reading the answer. Under `--debug` Jack now re-scores the returned records against the same query through the reranker's own `POST /v1/rerank` and prints `jack-rerank-evidence:` — in the reranker's own order → **WAS reranked**; not in that order → **the node did not rerank it** (a failed or timed-out rerank keeps RRF silently); no answer → **UNVERIFIED**. | This branch's source (`rerank_server::score_documents`, `sage::rerank_evidence`, `is_reranked_order`, `debug::enabled`) plus its unit tests (`score_documents_scores_every_document_of_the_call`, `rerank_evidence_accepts_only_the_descending_order_and_keeps_ties`): CI-only. The ordering and tie behaviour mirror the node's own rerank pass (stable descending sort, top-K of a `top_k × oversample` pool). A live `--debug` recall on jack-trial is the acceptance and is not yet run. | `docs/spec/sage/sage-rerank-tier.md` §5c | `crates/jack-cli/src/sage.rs` |
| 2026-11-02 | **SAGE's 2000 ms default was shorter than a real twenty-candidate call, so the node kept RRF on every hybrid recall; Jack now boots it with a measured 30,000 ms deadline.** Measured on the target (2 GB laptop, the §2 argv on the CPU tier, ambient loadavg 5.9→8.8) with twenty REAL memory records from Jack's own corpus (7,651 chars): n=10, **p50 22.8 s, p95 25.8 s, max 26.8 s** (ten candidates: n=5, p50 9.8 s). The fallback itself is witnessed in the A/B: its node's 20-candidate call was still working when the 2 s default expired — proxy wall 2011.6 ms, `client_cancelled`, and the sidecar logged `stop: cancel task` for all sixteen batch tasks 2.012 s after they started. 30 s is the measured p95 plus ~16% head room. | Direct timing of the pinned b11510 + `bge-reranker-v2-m3-Q8_0` (`-dev none -ngl 0 -c 2048 --threads 6`, `/tmp/m436/timings-real.json`), plus the A/B's own counting proxy in front of the sidecar (`/tmp/ab436/logs/rerank-proxy.jsonl`). CI-only for the code; the numbers are from this host, not inferred. GPU tier not measured (its card was held); the CPU bound is the conservative one. | `docs/spec/sage/sage-rerank-tier.md` §3, §6 | `crates/jack-cli/tests/rerank_wiring.rs` |
| 2026-11-02 | **The evidence is the node's OWN call, not a re-score probe.** The reranker's stderr is now `<config home>/sage/rerank-sidecar.log` (truncated per spawn); at default verbosity llama.cpp logs every slot task and `stop: cancel task` on disconnect, so the lines appended during one recall say `Completed`, `Cancelled`, `Mixed`, `InFlight`, or `NoCall`. Under `--debug` Jack snapshots the file length before the recall and classifies only that window — one line naming the outcome and the deadline, a bounded 500 ms wait for the terminal line, and `UNVERIFIED` when it cannot decide. **Supersedes the re-score row above**, which under load contended with the recall it described and hit its own 8 s read timeout on jack-trial (`read timeout`, refresh at 11.8 s), reporting neither outcome. | This branch's source (`rerank_server::classify_log`, `log_path`, spawn redirect; `sage_node::{rerank_watch_start, rerank_witness}`; `sage::rerank_evidence_line`) and unit tests on the MEASURED log lines (`the_sidecar_log_says_finished_or_cancelled`, `rerank_evidence_names_the_real_call_or_says_unverified`): CI-only. The cancel burst is the A/B's 2011.6 ms client-cancelled call; the completion lines are from the 20-candidate timing run. The end-to-end acceptance is `ops/rerank-recall-acceptance.sh` (exit 0 reranked / 1 fell back / 2 inconclusive, timeout-bounded), run against a real recall. | `docs/spec/sage/sage-rerank-tier.md` §5c | `crates/jack-sage/src/rerank_server.rs`, `ops/rerank-recall-acceptance.sh` |

# Provenance — sage — #436 S1b: recall rides the hybrid route by default

Slice plan: issue #436 note 23063; the route fact (the node's rerank pass lives inside the hybrid
search, so a `/v1/memory/query` recall can never be reordered by it) is from note 23062 and the
slice's own node read. No reference source was read for this branch.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **Recall posts `POST /v1/memory/hybrid` by default, for both the decisions tier and `sage_recall`/mid-turn recall.** The body is the same field set the vector lane carried (embedding, `embedding_provider` — preferring the stamp the embed step returned — `query`, filters). Hybrid is the only lane on which the node's cross-encoder reranker orders the results, so without this route the S1 tier changes no ordering. | This branch's `crates/jack-sage/src/wire.rs` (`recall_fetch`, `recall_body`, `post_recall`) and its unit tests `a_semantic_or_unstamped_node_recalls_through_the_hybrid_lane` / the dedicated-embedder arm of the egress tests; the jack-cli witnesses drive the real transport through the same call. CI-only; nothing built locally. | `docs/spec/sage/sage-rerank-tier.md` §5b; `docs/spec/sage/sage-client.md` §2.2/§2.4 | — (unit) |
| 2026-10-30 | **Fall-open, never a hard dependency: a node without the hybrid route (404/405/501) or one that refuses it falls back to `POST /v1/memory/query`, and the fallback is visible.** A node whose embed stamped the non-semantic `hash` space still takes the text lane. Only when both lanes fail does the recall degrade (the #345 arm). | `crates/jack-sage/src/wire.rs::a_hybrid_404_falls_open_to_the_vector_lane_and_says_so` (three refusal statuses, recorded request order embed→hybrid→query) and `a_hash_node_never_posts_hybrid`; the #345 test now scripts BOTH lanes failing so the degraded envelope cannot be reached by accident. CI-only. | `docs/spec/sage/sage-rerank-tier.md` §5b | — (unit) |
| 2026-10-30 | **The report names the lane that actually ran, not the one requested.** `recall_mode` is `hybrid`, `semantic_only` (vector lane or the fall-open) or `keyword_only` (text lane); a fall-open appends a `filter_note` naming the hybrid failure and the serving lane. `--debug` logs `jack-sage-recall: <status> via <recall_mode>`, and the decisions-refresh line carries a `via <mode>` suffix. `--sage-recall --json` emits the same `recall_mode`/`semantic_degraded` pair it already carried. | This branch's source (`RecallLane` + `WireQueryResponse::into_envelope`, `HookedSage::recall`, the decisions refresh line) and the tests above, which assert the reported value in each direction. CI-only. | `docs/spec/sage/sage-client.md` §2.2/§7b | — (unit) |
| 2026-10-30 | **The voice allow-list's `wire.rs` pins are re-anchored (+7) for the added `HYBRID_PATH`/`RecallLane` lines above them.** The pinned text is unchanged; only its line number moved. | `ops/publish-voice-allow.txt` re-read against this tree at `crates/jack-sage/src/wire.rs:90` (`OBSERVED_PROVIDER`) and `:93` (`OBSERVED_AGENT_DOMAIN`). | — | — |
| 2026-10-30 | **NOT measured here:** the A/B on Jack's own data must measure THIS route, and it runs off this laptop (Mac runner / the Jetson path), not on it. The b11510 score check and the p50 against `SAGE_RERANK_TIMEOUT_MS` remain S1 follow-ups. | Declared gap; see the spec page §6. | — | — |

# Provenance — sage — #436 the task submit / task-status write routes are removed

**Provenance class: `own design` (operator ruling, no reference source).** The operator's #436
ruling (2026-11-02) moves tasks out of SAGE memory; this fragment records the **removal** of the
two write routes Jack previously used. The observed routes themselves stay documented as historical
background in `docs/spec/sage/sage-client.md` §5 (they were captured under #382), but Jack no longer
emits either.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **No `POST /v1/memory/submit` with `memory_type:"task"`.** `HttpSageTransport::submit_body` returns `SageError::Malformed` for a task-tier record **before** the write lock, signing, or HTTP. `create_task`, the task idempotency-key derivation, and the `task_status:"planned"` submit field are gone. | `a_task_tier_submit_is_refused_before_it_reaches_the_node` (`crates/jack-sage/src/wire.rs`): a scripted recording server sees **zero** requests, and the error names the local store. **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |
| 2026-11-02 | **No `PUT /v1/memory/{memory_id}/task-status`.** `advance_task` and the `TASK_STATUS_ROUTE`/`TASK_STATUS_SEGMENT` constants are gone; a direct `call("sage_task")` on the wire is a loud `Transport` error naming #436 instead of falling through to a route. | `task_tools_are_not_on_the_wire` (`crates/jack-sage/src/wire.rs`): both task tools error and the recording server's request log stays empty. **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |
| 2026-11-02 | **The legacy board read survives only for migration.** `HttpSageTransport::legacy_task_rows` wraps the private signed `GET /v1/memory/tasks` read; it is called once by the first live session to import old rows. The ordinary `call("sage_backlog")` route is a loud #436 error, and the CLI serves the board from `jack-tasks`. | `the_legacy_migration_read_returns_the_tasks_envelope` and `task_tools_are_not_on_the_wire` (`crates/jack-sage/src/wire.rs`). **Measured in CI only** — this host never compiles. | `docs/spec/sage/sage-client.md` §5.1 | — |

