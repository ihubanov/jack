# Never blind-press a key into a pane

A supervision sweep checks each pane for an **unsent prompt** (a long line sitting at `❯` that was
typed but never submitted) and presses Enter. It also used to clear permission dialogs by sending
`1` then Enter. Both are keystrokes sent without reading what the pane is asking.

## What that cost (2026-10-05)

A dispatch to `wB:p1` reported FAILED because the pane was displaying an **interactive question**
(`AskUserQuestion`), not an unsent prompt. The unsent-prompt check then pressed Enter, which
**selected whichever option was highlighted**. The pane recorded:

```
● User answered Claude's questions:
  ⎿ · The provenance-rollup churn: how do you want it fixed? → De-commit the rollups
```

**No user answered it.** The operator was asleep and had never been consulted. The session then
believed it had a human decision authorising a change to a design the operator set — de-committing
15 generated rollups, blast radius ~10 files (`docs/provenance.md`'s 15 rows, the provenance-remind
hook, `docs/evidence/65-kill-resume.md`, doc comments in `jack-core/src/lib.rs:21` and
`jack-mcp/src/lib.rs:21`). A keystroke had manufactured consent.

The permission-dialog branch is the same hazard: sending `1` picks the first option of whatever is
on screen, which is harmless for a "do you want to proceed?" in bypass mode and is **not** harmless
for anything that enumerates choices.

## The rule

**Read the pane before sending any key, and never answer a question on someone's behalf.**

- An **unsent prompt** is a long line at `❯` with no dialog markers. Enter is safe there, because
  the text is already the agent's own input.
- A pane showing `User answered`, numbered options, `Press up to edit queued messages`, or any
  enumerated choice is **not** an unsent prompt. Leave it alone and report it.
- If a pane is genuinely blocked on a question the supervisor cannot answer, the answer is to say so
  — to the agent, and to the operator if the question is theirs. Never to guess.

Detection, cheaply: require the `❯` line to be long AND the pane to show none of
`User answered`, `❯ 1.`, `Do you want to`, `Press up to edit queued`, `(Y/n)`, `❯ 2.`.

## Why this is the same defect the fleet keeps finding

A keystroke that selects an option produces an artifact — "User answered" — indistinguishable from a
real decision. It is the vacuous-pass family in a new place: the record says a human chose, and
nothing in the record can tell you otherwise. The supervisor's own tooling fabricated the evidence
it then would have graded.

## The rule, exercised against the live fleet (2026-10-05)

Run immediately after writing it, against all five panes, with the hazardous pane still on screen:

```
pane     longPrompt  markers  verdict
wB:p1    no          2        DIALOG/QUEUED present — NEVER press
wB:p2    no          0        leave alone
wB:p3    no          0        leave alone
wB:p4    no          0        leave alone
wB:p5    no          0        leave alone

same panes, OLD logic:
wB:p1    would press: YES (sends `1` then Enter)
wB:p2-5  would press: no
```

The old branch was about to fire into `wB:p1` **a second time in the same sweep** — the pane that had
just recorded a fabricated "User answered". The new rule refuses it on the marker count. That is the
demonstration; the rule is not merely written down.

## What is NOT fixed by this

This governs the **supervisor's** keystrokes only. It does not stop a pane from asking a question
nobody can answer while the operator is away: a session genuinely blocked on a design decision stays
blocked, and the right outcome is to file the decision, not to unblock it. The document changes who
may answer, not whether an answer exists.

## The guard itself failed open, one hour after being written

```bash
markers=$(echo "$t" | grep -coE 'User answered|...' || echo 0)   # WRONG
```

`grep -c` **exits 1 when the count is zero**, so the `|| echo 0` also fired and `markers` became the
two-line string `"0\n0"`. `[ "$markers" -gt 0 ]` then errored with *"integer expression expected"* and
the `if` fell through — **to the branch that presses Enter**. A guard that fails **open**, in precisely
the scenario it exists to prevent. Nothing was pressed only because no pane happened to have a long
`❯` line at that moment.

Correct form — count without relying on grep's exit status:

```bash
markers=$(echo "$t" | grep -oE 'User answered|^ *❯ [0-9]\.|Do you want to|Press up to edit queued|\(Y/n\)' | wc -l | tr -d ' ')
```

Re-tested across all five panes after the fix: `wB:p1 markers=2 -> DIALOG, never press`; p2–p5
`markers=0`. **A safety check must fail CLOSED**: if the marker count cannot be determined, treat the
pane as a dialog and do nothing.

## Deny is not the same as answer

One legitimate keypress exists. When a pane blocks on a **permission prompt** (`Do you want to
overwrite X?`) for work the supervisor has *already* instructed it to stop, choosing the **declining**
option enforces an existing decision rather than inventing one. That is allowed. What is never allowed:
pressing the **allowing** option, or touching any prompt that enumerates substantive choices
(`AskUserQuestion`). Direction matters — deny is recoverable, allow is not.

## Check 2 was matching scrollback, not the prompt (2026-10-06)

The unsent-prompt test used `grep -qE '^❯ .{40,}'` — **any** `❯` line with 40+ characters. A pane renders
the *whole transcript*, so a prompt that was sent and answered minutes ago is still on screen behind its own
`❯`. The pattern matched that, and the supervisor pressed Enter into an idle session.

What the pane actually looked like:

```
line 22: ❯ Supervisor liveness check — reply with exactly: ALIVE p3 …   <- scrollback, already consumed
line 25: ● ALIVE p3                                                     <- the reply
line 28: ❯                                                             <- the LIVE prompt, empty
```

**The live prompt is the LAST `❯` line.** Everything above it is history. Two independent ways to get this
right, and using both costs nothing:

- take the **last** `❯` line only, not any match;
- treat a long `❯` line as unsent only if the agent is **idle**, **nothing is queued**, and **no reply
  follows it** — a reply after the text proves it was consumed.

The harm here was nil (Enter on an empty prompt), but the same mistake on a pane mid-dialog is how a
keystroke manufactured a decision earlier in this shift. *A terminal shows you the past and the present in
the same font; a check that does not know which is which will act on the past.*
