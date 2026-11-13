# Resume and finished objectives — what a cold start may re-arm

**Status:** contract for `#556`. Written by **reading this tree at `origin/main` `00107091`** and by
**measuring the two debug logs the issue names, on this machine**. Nothing was compiled and no test was
run (`#412`); no `--resume` was driven. Every code assertion carries a `file:line` and was re-read
before it was written down. Where a claim cannot be read from the tree or the logs, the page says so
(§7) instead of inventing a number.

**Cross-references, not duplicated:** `docs/spec/session/resume.md` §3 (`:44-53`) already states that
field-by-field replay is not established and that messages-only replay is what `--resume` carries.
That section is the gap §6 needs and is cited rather than restated. The re-seat frame is
`docs/spec/core/turn-brief-survives-fold.md` §9 and `docs/provenance/core/470-reseat-only-on-drop.md`.

The issue reports that a `--resume` cold start re-armed finished objectives and re-served `#289` as
live work at "once a second". **This page asserts no loop rate and does not describe a loop as
established.** The measurement in §5 is the reason: the resumed process restored four objectives and
then built no model request at all. What this page pins is the contract the tree actually implements,
so that a future change cannot quietly turn "finished context" back into "live work" — and it states
exactly what evidence is still missing.

---

## 1. (a) What survives a `--resume`, and what does not

A cold-start resume is two independent restores meeting in one request: the **transcript** (CLI side)
and the **done ledger** (dynmem side). Each row is what the tree shows.

| Carried across `--resume`? | What | `file:line` that shows it |
|---|---|---|
| **YES** — replayed in full | The transcript: every user, assistant and tool record of the prior session | `crates/jack-core/src/session.rs:477-479` (`history()`); `crates/jack-cli/src/session.rs:192` (`resume` opens the existing transcript); `crates/jack-cli/src/turn.rs:257-268` (`let mut messages = history`, **no truncation**); contract at `turn.rs:205-208`; interactive path `crates/jack-cli/src/interactive.rs:1459-1461` |
| **YES** — newest 12 for this sid | The done ledger (`ThreadState::resolved`) | `crates/jack-core/src/agent.rs:1880-1884` (cold-start constructor, before the first request); `crates/jack-dynmem/src/thread.rs:411-428`; `crates/jack-dynmem/src/done.rs:129-146` |
| **YES** — append-only, no prune | The done **file** on disk, which accumulates every retire for the project | `done.rs:112-124` (`append_done`: `create(true).append(true)`); `done.rs:133` (read-only open). No prune, truncate or rotate path exists for this file |
| **YES** — newest 8 for this sid | **Live pins** (the *unfinished* objectives) | `thread.rs:453-466` (`restore_open`); armed at `agent.rs:1881-1884`, restored at `agent.rs:1892`; `open.rs:168-190` |
| **NO** — starts empty | **Standing slots** | `thread.rs:330`; neither restore touches them |
| **NO** — starts empty | **Seen set** (the at-most-once-per-turn guard) | `thread.rs:333`; neither restore touches it |
| **NO** — reset to 0 | The turn counter | `thread.rs:334` |
| **NO** — newest 12 kept | Done records beyond `MAX_RESOLVED` | `thread.rs:69` (`MAX_RESOLVED = 12`); `done.rs:142-144` (`drain` the older) |
| **NO** — cut at write time | A done text longer than 1500 chars | `done.rs:28` (`DONE_TEXT_CAP`), applied in `DoneRecord::from_pin` |
| **NO** — reconstructed empty | `topic` / `turn` / `touched` on a restored pin | `done.rs:62-71` (`to_pin`: `topic: String::new()`, `turn: 0`, `touched: 0`) |
| **NO** — cut at render time | Any injected done line past 160 chars, at a word boundary | `thread.rs:73` (`RESOLVED_WIDTH`); `format_resolved` |

**The line to hold on to:** of the pin collections the tier injects, the cold start restores **two**,
and they never swap sides — `resolved` comes from the **done** file (finished work, context only) and
`pins` comes from the **open** file (unfinished work, live). No third collection is restored.

---

## 2. (b) A restored objective is done context ONLY — never a live pin

This is the load-bearing section. Done-when 1 asks that a restored, finished objective not be re-armed
as live work. **The dynmem tier already does this**, in two independent places — a future change must
break *both* to regress.

**Invariant point 1 — the restore never writes a pin.** `restore_done` (`thread.rs:411-428`) has
exactly **one** write to state: `self.resolved = restored` (`:418`). It does not append to `pins`,
`standing` or `seen`, and structurally cannot: `restored` comes from `DoneLog::restore`
(`done.rs:105-107` → `done.rs:129-146`), which returns `Vec<Pin>` assigned wholesale to `resolved`.

**Invariant point 2 — a *finished* objective never enters the live pin set.** `ThreadState::new`
(`thread.rs:322-338`) starts `standing`, `pins`, `resolved` and `seen` all empty (`:330-333`). After
#556 the cold start restores **two** collections, and the split between them is the invariant:

- `restore_done` (`thread.rs:426-443`) fills `resolved` only.
- `restore_open` (`thread.rs:453-466`) fills `pins` only, from the **open** file, capped at `MAX_PINS`.

The `pins` writer on a live path remains `observe_turn`'s `self.pins.push(pin.clone())`
(`thread.rs:696`); a restored pin arrives through `restore_open` and nowhere else. The rule that keeps
the two apart is enforced at restore time: `open.rs:168-190` filters the open records against the
**done ids** (`open.rs:193-206`), so an objective that reached the done file is dropped even if it also
sits in the open file.

**Which retirements write done, and which do not.** `observe_turn` has four ways a pin leaves the live
set, and only the first one is a *finish*:

| Retirement | Done write? | Open remove? | Correct, because |
|---|---|---|---|
| Completion-supersede (the reply delivered it) | **yes** — `record_resolved` at `:653` | yes, `:716` | it is finished, so it belongs in the done ledger |
| Topic switch (`:658-663`) | no | yes, `:716` | it was not finished, only made irrelevant; the done ledger must not claim it was delivered |
| Abandonment past `stale_turns` (`:665-672`) | no | yes, `:716` | same — untouched is not delivered |
| Cap eviction via `evict_one` (`:759`) | no | yes, `:716` | same — displaced by relevance, not finished |

So only the supersede path has two writes to order, and it orders them done-first: `record_resolved`
(`:653`) appends to the done file (`:731`) before the same turn removes the id from the open file
(`:716`). That ordering makes a crash between the two writes a **duplicate** (filtered at restore)
rather than a **loss**. The other three retire a pin from the open file with **no** done write, which is
why a crash there cannot resurrect finished work: the pin simply leaves both files, and nothing in the
done ledger claims it was delivered.


The prior rule — "the live pin set starts empty and is filled only from a live turn" — was true before
#556 and is **no longer** the contract. The replacement, so a future change cannot quietly break it:

> A restored **done** objective is rendered only through `done_ledger`; a restored **open** objective
> is a live pin and may be rendered through `rank_pins`. The boundary is the done file: anything in it
> is context, anything not in it and still open is live work.

**Two further supports a regression would also have to defeat:**

- **Render side.** `inject_pins_first` (`thread.rs:836-856`) orders standing → ranked pins → done
  ledger, handing `resolved` to `done_ledger` at `:852` and `pins` to `rank_pins` at `:851` — never
  the reverse. The groups-aware sibling is reached through `ThreadState::inject`
  (`thread.rs:480-498`), which passes `resolved: &self.resolved` into `ThreadParts` at `:492` and
  calls `inject_heads_first`. Both product inject sites stay on this split:
  `agent.rs:5017` (`inject_pins_first`, `st.resolved()` at `:5021`) and `agent.rs:4627`
  (`st.inject(...)`).
- **Framing.** The ledger is one item, `thread://done` (`thread.rs:787`), with
  `source: RecallSource::Resolved` (`:792`) and `is_prompt: false` (`:795`), under a header reading
  "… for reference, **NOT pending work** …" (`RESOLVED_HEADER`, `:81`).

**The hole a future change could open, named so it cannot be opened quietly.** `to_pin` reconstructs
each restored pin with `kind: PinKind::Objective` (`done.rs:67`). That is harmless **only because**
`resolved` never reaches a renderer that filters on kind: `render_groups`
(`crates/jack-dynmem/src/groups.rs:167-181`) collects `PinKind::Objective` heads from the slice it is
*given* and renders the first as "the active objective, in full". Feed `resolved` into
`ThreadParts.pins` and `done.rs:67` turns every finished objective into an active one at full body.
Hence the rule:

> A restored objective is rendered **only** through `done_ledger` (`thread.rs:782-799`) and **never**
> through `rank_pins`/`render_groups`. `resolved` must never be passed into the `pins` slot of
> `inject_pins_first` (`:836-856`) or the `pins` field of `ThreadParts` (`thread.rs:480-498`).

---

## 3. (c) Done-when 2 — recognising that a restored objective's work is finished

**There is no merge lookup anywhere in the restore path.** `restore_done` (`done.rs:129-146`) opens the
file, filters by `sid`, keeps the newest `n`, and maps `DoneRecord::to_pin`. No tracker, MR or
`merged_at` reference exists in `crates/jack-dynmem/src`'s restore path; the module's own contract
(`done.rs:1-16`) describes persistence and session scoping only.

**So the contract is: the done file is the truth.** An objective counts as finished because a previous
session retired it, and the only thing that retires is the judge's check-2 verdict —
`ThreadJudge::supersedes` (`thread.rs:119`), consumed at `thread.rs:611`, which then calls
`record_resolved` (`:673-690`). That is a **model judgement about a turn**, not a merge lookup.

What that implies, stated plainly so it is not read as a gap to be "fixed" by guessing:

- An objective whose MR merged but which was never retired through the supersede path is **not in the
  done file**, and so is **not recognised as finished**. Restoration cannot help.
- An objective finished outside the ledger leaves a **stale** done line that stays "done" forever: the
  file is append-only with no prune (§1), and the newest 12 are what restore. Reopened or reverted work
  restores as finished.
- Done-when 2 as written asks for merge recognition. **The tree does not implement it and this page
  does not contract for it.** Whether to add a merge lookup is an operator decision (§6).

---

## 4. (d) Done-when 3 — the re-seat must log *why*, at a bounded rate

**First, the string in the issue is not a Jack log line.** `Re-seated` (capitalised, hyphenated) has
**zero hits in the whole tree** — a content grep over `crates/` and `docs/` finds nothing, and it
appears zero times in either named log (§5). It must not be used to search a debug file.

The real re-seat lines, all under a `jack-fold:` prefix, each naming the reason:

| Line | Emitted at |
|---|---|
| `jack-fold: #434 ask-kept sid=… reason=carried dropped=false already_delivered=false …` | `agent.rs:4217-4223` |
| `jack-fold: #434 ask-reseat-skipped sid=… reason=results-bearing` | `agent.rs:4226-4228` |
| `jack-fold: #434 ask-reseat-skipped sid=… reason=unfolded-midturn` | `agent.rs:4251-4253` |
| `jack-fold: #416 ask-reseated sid=… blocks_above=…` | `agent.rs:4269-4272` |
| `jack-fold: #434 ask-reseated sid=… after_tool_round=true …` | `agent.rs:4279-4283` |

**The rate, stated as a bound and not as an observation.** `reseat_live_ask` is called **once per
constructed request** (`agent.rs:4002`), and its body emits **at most one** line (`:4218`, `:4227`,
`:4252`, `:4270` or `:4280`). The debug sink appends
(`crates/jack-dynmem/src/debug.rs:133-137`, `create(true).append(true)`). Therefore:

> **Bound:** the number of re-seat lines for a session is ≤ the number of model requests it built, and
> a request emits at most one. A turn's requests are bounded by `--max-turns`
> (`docs/spec/core/cli-surface.md`), so this log cannot outrun the request rate.

That is a structural bound and the strongest statement the tree supports. This page does **not**
contract for "once a second", does not repeat it, and does not cite it as a fact about either log.

---

## 4a. The interrupt stops a resumed turn at once — the chain, and why no re-entry follows

The third acceptance point is that Ctrl+C ends a resumed turn immediately rather than letting it run —
or re-run — to completion. The chain is in the interactive driver, and it is one keystroke wide:

| Step | Where |
|---|---|
| The interrupt races the in-flight turn future | `interactive.rs:2487` (the `Interrupt`/`Quit`/`None` arm) |
| The lead's own model call is **dropped**, not awaited | `turn_cancel.cancel()` at `:2500` |
| Every foreground child and its in-flight tool call is cancelled | `cancel_foreground_tasks(&tasks)` at `:2528` |
| The lead's own foreground shell group is signalled | `jack_tools::kill_foreground_children()` at `:2547` |
| The turn loop **breaks** — the turn is over | `break None` at `:2549` |
| A prompt folded into the dead turn is un-marked delivered, so it gets its own turn rather than being lost with the abandoned one | `queued_prompts.clear_delivered()` at `:2710` |

**Why the interruption is not followed by an automatic re-run.** After `break None` the outer loop
(`:1909`) picks its next turn from exactly two sources: a prompt the user queued
(`take_queued_turn`, `:1916`) or a finished background report (`:1923`). Neither is repopulated by the
turn that was just abandoned — the cancel path only *clears* the delivered marks (`:2710`), and it
writes no prompt into the queue. So there is nothing for the loop to seize, and it waits on the input
channel. A resumed session therefore stops when the operator presses Ctrl+C and stays stopped.

**What this does not claim.** This is a reading of the interrupt path, not a driven keystroke on this
machine (§7). The evidence that the operator's own loop stopped is the same pane transcript §6 names;
what is contracted here is that the *mechanism* to stop it exists and leaves nothing behind that would
restart a turn by itself.

---

## 5. (e) Done-when 5 — the repro, measured on this machine

Both logs were **measured here**, not taken from the report. The measurement corrects the issue's own
counts and rules out the reported loop for the resumed process.

### `~/.jack/debug/jack-3275130.txt` — the RESUMED process

23 lines, `2026-11-12T13:35:40.018Z` → `13:39:52.076Z` (**4m12s**). Line-by-line, all 23 read:

- Its **only** session-tier line is line 22:
  `[thread] sid=8736f59d-017e-4766-84a7-9569d9336588 tid=main done-restore: 4 finished objectives seq=5`
  at `13:35:44.901Z`. That is `restore_done`'s own emit (`thread.rs:419-426`, body at `:424`).
- **Zero** `request final_user` lines. **Zero** `tool-call` lines. **Zero** re-seat lines. **Zero**
  `Re-seated`.
- The remaining 22 lines are startup only: debug-mode banner, judge/embed/rerank placement, SAGE
  `replaces_arm` repeats, a hunch smoke test, and `[store] unnamespaced_rows=764`.
- Then a **4-minute silence** ended by `[#18] jack-teardown: teardown: lock=0ms total=5ms`.

**What this proves:** a `--resume` cold start did restore finished objectives (4 of them) as the
session's first tier action, before any model request.

**What it does not prove, and this is the crux:** that the resumed session *re-served* anything. **It
built no model request and ran no tool.** A replayed transcript (H1) requires a request to be built to
reach the model, and the empty-pin window (H2) requires a request to be built to matter — neither
happened in this process. So the reported "real commands each second" is **not in this log at all**,
and the operator's Ctrl+C/SIGTERM story is consistent with a session that *appeared* stuck while
producing no work, which is not the same as a loop.

### `~/.jack/debug/jack-4101396.txt` — the long prior process, same sid `8736f59d`

20 062 lines, `2026-11-11T16:34:55.819Z` → `2026-11-12T13:35:38.891Z`. It also carries a
`done-restore: 3 finished objectives` line, so it too began as a cold start that restored.

- `Architect: your next item is #289` appears on exactly **174** `request final_user` lines — the
  asks — which **confirms the issue's count**; the bare string occurs on 186 lines in total, the
  extra 12 being non-request lines that quote it.
- First ask `2026-11-11T22:07:12`, last ask `2026-11-11T23:17:07`.
- **Asks at or after the `!1311` merge (`2026-11-12T05:51:13`): 0.** Every `#289` mention of any kind
  after the merge is also **0** of 272 total.
- **Densest 60-second window: 10 asks** (matches the issue).

**What it proves:** the `#289` ask was re-delivered many times *before* the merge, in a different,
long-running process — and never after the work was finished. **What it does not prove:** that a
resumed session re-served `#289` as live work. The asks stop 6h44m before the merge.

### Unverifiable without the operator's pane transcript

Whether *any* process re-served `#289` after `!1311` merged, and at what rate. `jack-3275130.txt` has
no request lines; `jack-4101396.txt` ends before the merge. **Done-when 5 is therefore still open**:
the repro must be re-recorded with a resumed-session log that contains at least one `request` line.

---

## 6. (f) Which vector this page settles, and on what evidence

**H1 — transcript replay: mechanically CONFIRMED, not observed.** `--resume` loads the whole transcript
and sends it as context: `turn.rs:255-266` sets `messages = history` with no truncation,
`history()` reads every record (`session.rs:477-479`), and the contract at `turn.rs:205-208` states it.
The `#289` asks are **user turns**, so they are replayed as conversation. Decisively, the dynmem tier
cannot be the source of an old ask: `record_tier` judges only the **last** text-bearing user turn
(`agent.rs:5285-5290`, a `.rev().find`), so on a resumed turn it pins the **new** prompt, never a
replayed ask. An old ask can reach the model **only** through the transcript.
One bound: the fold engages above `DEFAULT_BUDGET` = `DEFAULT_CONTEXT_WINDOW / 2` = 100 000 tokens
(`crates/jack-dynmem/src/virtualize.rs:30`, `:35`); below it the replay is verbatim and complete.

**H2 — empty live pin at cold start: the state fact was CONFIRMED, and #556 closes it.** Before the
change, pins started empty (`thread.rs:332`) and the restore filled only `resolved` (`:418`), so the
resumed session's opening request carried **no live pin** beside a done ledger that says "NOT pending
work" — nothing named a current objective, which is exactly the `#470` shape. `restore_open`
(`thread.rs:453-466`, called at `agent.rs:1892`) now restores the session's **unfinished** objectives
into `pins` before the first request, so the opening request carries a live objective again. The
empty-pin window is gone for a session that had open work; a session with **no** open objectives still
starts empty, which is correct rather than a gap.

**Verdict this page records.** H1 is the vector that *can* re-serve an old ask; H2 is the vector that
removes the counterweight that would stop it. **Both are mechanically live; neither is observed
operating**, because the resumed process built no request (§5). The contract is written to cover both —
H2 in §2 (the rule and its two invariant points), H1 by cross-reference to
`docs/spec/session/resume.md` §3, which owns the replay half. `#556` should not duplicate it.

**Not settled by reading, and the test that would settle it:** whether either vector produced the
operator's reported loop. The settling evidence is a `--debug` from a **resumed** session containing a
`request final_user` or `tool-call` line carrying a `#289` ask **at or after** the `!1311` merge — or
the operator's pane transcript. Until that exists the loop is a hypothesis, not a finding.

---

## 7. Not established — do not infer

- **No loop rate is claimed.** "Once a second" is unsupported: the resumed process built zero requests,
  and the densest 60-second window in the long log holds 10.
- **Nothing was measured at runtime.** No resume was driven; the two logs were re-read, nothing more.
- **Nothing was compiled or tested on this laptop** (`#412`). CI builds and tests.
- **Merge recognition (§3) is absent, not broken.** The page records the absence; it does not contract
  a mechanism.
- **`Re-seated` is not a log line.** Zero hits in the tree and zero in both logs (§4).
- **Done-when 5 remains open** — the repro is not yet re-recorded with a usable log (§5).
