# Spec: Session resume — what "context preserved" means observably

**Area:** `area::session` · **Issue:** #71 (feeds #69) · **Status:** M4 observation
**Reference under test:** `claude-local` @ `77c0428`
**Oracle:** the observed CLI entrypoint, `--session-id` to create a session then `--resume <id>` to
continue it; a fact is planted in turn 1 and queried in turn 2. No source read.
Fixture: `session/resume.json`. Layout/record shapes: `session/session-store.md`.

---

## 1. The observable test for "context preserved"

Run a turn that establishes a **fact only that turn knows**, then **resume the same session** in a
new process and ask for it:

| Step | Invocation | Observed |
|---|---|---|
| **t1** | `-p "Remember the codeword ZEBRA-42 and reply with just OK." --session-id <SID>` | result `"OK"` |
| **t2** | `-p "What was the codeword I told you? Reply with just the codeword." --resume <SID>` | result **`"ZEBRA-42"`** ✅ |

**t2 recalled the fact** — so resuming reconstructs enough prior conversation for the model to
reference it. **This is the pass condition for #69's gate:** a resumed turn answers correctly about a
fact **only the earlier turn established** (here, an arbitrary codeword the resumed process could
not otherwise know).

**Observation:** fixture `session/resume.json`.

---

## 2. What is reconstructed

- The **transcript** (`projects/<slug>/<SID>.jsonl`) is the source of truth
  (`session-store.md` §2–§4). `--resume <SID>` **appends** the new turn to the same file
  (`session-store.md` §5): the prior records are the replayed conversation.
- The model-facing message list is rebuilt from the stored records (user + assistant turns, and,
  per §4.2/§4.3, assistant `tool_use` + `user` `tool_result` blocks) so the resumed turn sees the
  earlier exchange.

**Observation:** the codeword recall in §1 requires the earlier user+assistant exchange to be
present; `--resume` is what carries it.

---

## 3. Not reproduced / open questions

- **Exactly which record fields are replayed** — messages only? system blocks? `usage`? — is not
  isolated here; only "the fact survives" is established. (A field-by-field replay test is a
  follow-up; the spec does **not** claim system/usage are replayed.)
- **Partial resume** (offset/`--fork-session` transcript reconstruction) — `session-store.md` §5
  covers the file semantics; the *model-facing* reconstruction for a fork is not separately probed.
- **Cross-`cwd` resume**, resume of a **tool-heavy** multi-turn session, and compaction/truncation
  effects on reconstruction — not established.
- **`--continue`** vs `--resume <id>` reconstruction equivalence — not compared.

---

## 4. Resume after an unclean exit (a restart)

A **clean** end and a **killed** session are different resume shapes, and the difference is visible on
disk. Measured 2026-10-24 on `claude-local` `1.0.0-local+gb2309bcde.dirty.20261022`; scratch config,
one session per arm, no source read.

| Arm | Shape | Observed |
|---|---|---|
| **A1** | turn ends normally (`FINAL`, `end_turn`), then `--resume` | resume appends only the new prompt; no synthetic records |
| **A2** | same, with a team created (`TeamCreate` + a spawned `w1`) | identical to A1 — **and the team directory is gone**: `~/.claude-local/teams/<name>/config.json` exists while the turn runs and is removed by the clean exit |
| **A3** | team live (config lists `team-lead`, `w1`) → leader SIGKILLed mid-turn (`Agent` tool_use issued, no turn end) → `--resume` | resume appends **exactly two** synthetic records — `user: "Continue from where you left off."` then `assistant: "No response requested."` — and then the new prompt. **No record names the team, the teammate, or its ending.** |
| **A4** | control for A3: no team at all, killed mid-turn the same way → `--resume` | resume appends the same continuation scaffolding (`assistant: "No response requested."`); nothing team-related, as expected |

**What this establishes.** (1) A clean exit **reaps** the on-disk team registry, so a resume after a
clean end has no team state to report on — only an unclean kill reproduces "the teammates ended with
the restart". (2) In that restart shape the resumed *conversation* carries no `teams-ended` note; the
only injected content is the generic continuation exchange, and the control arm shows the same
continuation without any team.

**Wire channel (A5, measured 2026-10-24).** The first attempt at this channel captured **zero
requests**, and the cause was the harness, not the reference: the `claude-local` launcher sources its
own `.env.profile` **after** the caller's environment, so an exported `ANTHROPIC_BASE_URL` is
overwritten and the gateway is never addressed. Driving the entrypoint the launcher ends in
(`node <launcher>/dist/cli.mjs`) against `conformance/tools/capture_gateway.py` on `127.0.0.1:8788`,
with a scratch `HOME` / `CLAUDE_CONFIG_DIR`, does capture the body. In that shape the resumed request
(`POST /v1/messages?beta=true`, 133 214 B):

| probe | result |
|---|---|
| `teams-ended` occurrences in the whole body | **0** |
| system blocks | 4, byte-identical to a **fresh** turn's apart from the billing-header hash and the `cwd`/memory paths |
| messages | 9 — the replayed transcript (`TeamCreate` call, the `Agent` spawn, its `Spawned successfully.` tool_result) plus the continuation and the new prompt |
| every `teammate` / team-name string | traced to the **original prompt text** and to the `TeamCreate`/`Agent` tool records; none is an injected note |

**Declared limit (after A5).** The note is absent from the resumed **transcript** and from the
**request body** of a non-interactive `--resume -p` turn. The **interactive** resume path — the shape
the original observation describes — is **still not measured**: a pty drive reached the first-run
theme picker and made no model call before its 60 s bound, so that arm is **blocked**, not negative,
and this page claims nothing about the interactive path's wire content. Jack's own note therefore
remains an **authored** behaviour (`docs/provenance/core/253-teams-ended.md`), not an imitation of an
observed one.
