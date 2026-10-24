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

**Wire channel, interactive (A6, measured 2026-10-24).** The interactive path is a different code
path from `-p`, and A5 left it blocked. A pty drive at 120×40 now measures it. Two **harness** faults
had to be fixed first, and each read as a negative result: an `ANTHROPIC_API_KEY` in the child
environment stops the TUI at a `Detected a custom API key in your environment` dialog and makes no
model call; and the input prompt is painted with ANSI cursor-forward sequences **between characters**,
so a byte-literal match on `? for shortcuts` never fires even though the prompt is on screen.
Stripping ANSI before matching resolves the second. Neither is reference behaviour.

| probe | **A6a** — team config on disk (the A3 kill shape) | **A6b** — same session, `teams/probe253d/config.json` moved aside (the A2 clean-exit shape) |
|---|---|---|
| request | `POST /v1/messages?beta=true`, 200 704 B | `POST /v1/messages?beta=true`, 200 897 B |
| messages | 11 | 13 |
| `system` / `tools` | 30 432 B / 92 tool definitions | **byte-identical** to A6a |
| team name `probe253d` | **9** in `messages`, **0** in `system`, **0** in `tools` | 9 / 0 / 0 |
| ended-note tokens (`was ended`, `no longer exists`, `has ended`, `[teams-ended]`) | **0** | **0** |
| continuation scaffolding | `Continue from where you left off.` as a second `text` block on the `tool_result` turn (message 4), answered `No response requested.` (message 5) | same block at the same index |

The only body difference between the arms is the exchange A6a itself appended to the transcript
(messages 0–9 are identical, and the two extra messages are A6a's `R4` turn and its reply). Removing
the team registry therefore changes **nothing** on the wire, and the resume does **not** re-create
`teams/<name>/config.json`. Every `probe253d` occurrence is replayed transcript content — the original
prompt, the `TeamCreate` input and its `tool_result`, the `Agent` input and its `Spawned
successfully.` result — not an injected note. The one `terminated` occurrence in each body is inside
the **`TeamDelete` tool definition** (`"Reports which teammates were force-terminated."`): tool
capability text carried by every session, not a note about this team.

**Where this leaves the note.** The `teams-ended` note is now absent on all three channels measured:
the resumed **transcript** (A1–A4), the **non-interactive** request body (A5), and the **interactive**
request body (A6). Nothing derived from the on-disk team registry reaches any of them. Jack's own note
therefore remains an **authored** behaviour (`docs/provenance/core/253-teams-ended.md`) — its specific
wording is still unobserved — but it is no longer compensating for an unmeasured area: the reference
resume is silent about ended teammates on every wire path this page probes.
