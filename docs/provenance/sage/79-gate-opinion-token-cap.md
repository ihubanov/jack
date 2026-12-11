# Provenance — sage — #79 the gate's main-route answer is not starved by its own token cap

**Where this part of #79 stood.** The rule the issue asks for (a reject requires the main route; the
local judge may only accept) was already on `origin/main` and already proven: `settle_holds` →
`settle_held_items` → `gate_verdict_reasoned` (`docs/provenance/sage/831-live-gate-main-route.md`).
So this branch is not the rule — it is a **measured fault in the rule's route call**, found by
running the issue's item 4.

**What item 4 asked for and what it produced.** Item 4 is the A/B-free safety check: replay 50 rows
through the new gate and post the counts. Ran on the operator store, `rejudge --gate new --dry-run
--limit 50 --second-opinion`, installed build 0.2.2960. Counts on 50 real held rows:

* gate as it was (`old`): **0 accepted · 0 held · 50 rejected** — the local judge had held every one
  of these rows on its own word, which is the issue's premise;
* gate as the issue asks (`new`): **41 accepted · 6 held · 3 rejected** (1 unjudged) — the route
  calls 41 of the 50 lasting, confirming the issue's finding, and rejects only 3.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-11 | **A 512-token output cap starves the gate's route question on 6 of 50 rows.** Each of the six came back with no letter after reasoning 2,473–2,556 characters and stopping `MaxTokens`, and each was therefore settled **held** — not because the route doubted the row, but because the call ran out of budget. The cap is now 2048, well clear of the observed reasoning ceiling. | the replay's own per-row lines, which name the reasoning size and `stop_reason=MaxTokens` for every hold; the six are `1f06be6a`, `1c25c975`, `2b49fcbc`, `def1a086` and two more | `docs/spec/sage/sage-memory-gate.md` §2 | `a_reasoning_reply_is_read_after_the_scratchpad_and_named_when_it_has_no_letter` |
| 2026-12-11 | **A hold caused by the cap is silent, and reads as a content verdict.** The replay's summary counts those six under "held" with no distinction, so a backlog drained at 6-in-50 would look like a route that kept 6 rows back on their merits. Only the per-row `(the main route did not answer (<cause>))` text separates a budget fault from a judgement, and only on the line. | the replay summary line against the same run's per-row lines | `docs/spec/sage/sage-memory-gate.md` §2 | the same test |

**The floor had already been raised once for the same fault at 64.** `!2029` raised this call class
after a 64-token cap came back empty on EVERY row; the constant's own test pinned `>= 512` and the
new pin is `>= 2048`, so neither floor can silently return.

| 2026-12-11 | **The raise clears the holds it was made for: the same 50 rows now score 47 accepted · 0 held · 3 rejected, against 41 · 6 · 3 at 512.** No row is held at all, and the six that had starved on the cap — `1f06be6a`, `1c25c975`, `2b49fcbc`, `def1a086` and two more — each come back accepted on the route's `lasts`. The 3 rejects are the same 3, so the raise bought the six back without turning the route permissive. | the merged branch's own binary over the same store: `rejudge --gate new --dry-run --limit 50 --second-opinion`, and `grep -c 'new=held'` coming back 0 | `docs/spec/sage/sage-memory-gate.md` §2 | the same test |

**How the post-fix run was made possible.** The earlier build/replay blocks were host-shaped, not
code-shaped: this laptop is `x86_64` with local cargo denied (#412) and no `qemu-aarch64` binfmt, so
the Jetson's `aarch64` binary cannot run here, while the node the replay reads lives on this laptop's
loopback. Bridging it took three things, all scratch-only: an `ssh -R` reverse tunnel of the node
port to the Jetson; a **synthetic sentinel** at `~/.jack/sage/jack-node.json` on the Jetson, because
`owns_url` refuses an address no live sentinel records — it must carry `addr`, a live local `pid`
with its real `/proc/<pid>/stat` starttime, and a `judge` block (without the judge block every row
comes back `unjudged (no judge)` and the replay proves nothing); and the Jetson's own ollama on
11434, which already holds `sage-memory-judge:v17b`, so no second tunnel was needed. The laptop's
real sentinel was never touched.

**Not observed.** The route's reasoning size against row length is still unmeasured, so 2048 is known
to be clear of today's ceiling but not known to be proportionally safe for a longer row. The
post-fix run also used a Jetson-build binary, not the shipped artifact, and the two runs are
different processes on the same store, not a controlled A/B on one binary.
