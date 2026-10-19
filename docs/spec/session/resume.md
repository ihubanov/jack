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
