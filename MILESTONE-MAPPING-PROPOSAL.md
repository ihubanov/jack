# Proposed milestone mapping — the 44 unmilestoned open issues

**Status: PROPOSAL. Not assigned. `AWAITING OPERATOR`.**
Nothing in this file has been written to the board. It exists so the operator can rule on
44 assignments at once instead of us guessing each one.

## Why this exists

Of the 59 open issues on the board (project 13), **44 carry no milestone** and only **15** do
(9 Surface parity, 4 Plugins, 1 M5, 1 M8). A board where three-quarters of open work is
unmilestoned cannot show progress no matter how many MRs merge — which is what the operator
saw when 21 MRs landed and the milestones did not move. This proposes a milestone for each of
the 44.

## Existing milestones available (active)

| id | title | this proposal uses it for |
|----|-------|---------------------------|
| 11 | Surface parity (#155) | capability/behaviour parity with the reference CLI — flags, subcommands, hooks, MCPs, providers-as-surface, slash commands |
| 6  | M5 — TUI parity | anything that is the terminal UI's rendering/input/UX |
| 9  | M8 — Packaging, release, open-source hygiene | CI gates, build/pipeline integrity, release evidence |
| 10 | Plugins | plugin discovery/load/marketplace/install — **none of the 44 match** |

Also present but **CLOSED**: M7 “Crown jewels: beast / beast-sage / bridges” (id 8) and
M6 “Peering, teams, herdr” (id 7). Several of the 44 *topically belong to these* — see the
new-milestone note below. A closed milestone cannot carry an open issue, so those need a
decision, not a fit.

## The 44, proposed

Confidence: **H** = clear, **M** = defensible, **L** = a genuine judgment call (flagged).

### → Surface parity (#155) — 9 issues
| # | issue | conf |
|---|-------|------|
| 155 | Capability gap: 21 of 52 flags, 0 of 8 subcommands (the milestone's own umbrella issue) | H |
| 156 | ops/surface-coverage-gate.sh — declared-gap accounting for a missing subsystem | H |
| 157 | Built-in MCPs: Squire / SAGE / code-explorer | M |
| 174 | SubagentStart hook event (the 10th of 10 — full hook parity) | H |
| 177 | Clean-room rebuild: remember/verify/orchestrate/loop (4 commands) | H |
| 187 | Bundled skills compiled in but never advertised to the model | M |
| 192 | Behavioural parity harness vs the reference (ops/parity) — wire --self-test | M |
| 213 | An unimplemented slash command is SIMULATED, not refused | H |
| 216 | --dump-tools omits Agent and SendMessage (surface report disagrees) | H |

### → M5 — TUI parity — 10 issues
| # | issue | conf |
|---|-------|------|
| 149 | Restored session (--continue/--resume) renders none of its history | H |
| 189 | TUI renders no markdown (tables/lists/code arrive as literal pipes) | H |
| 190 | Make Jack's TUI look and feel hacky (operator request) | H |
| 199 | Tool result renders unbounded; Read gutter stripped from every tool | H |
| 200 | TUI has no mouse support; takes the alternate screen unconditionally | H |
| 202 | Folder-trust asks with a bare read_line; reference shows a dialog | M |
| 205 | The TUI pty gates (gate1-gate16) are named by NO CI job | M |
| 209 | gate16 (pty) is a load-sensitive flake — fixed tick budget | H |
| 212 | Ctrl-C cannot interrupt a turn in raw mode | H |
| 215 | The wheel no longer scrolls; alternate screen has no scrollback | H |

### → M8 — Packaging, release, open-source hygiene — 8 issues
| # | issue | conf |
|---|-------|------|
| 154 | ops/vendor-voice-gate.sh — vendor name in Jack's voice | H |
| 182 | LOG: two more gates drive the binary with a vendor env name | M |
| 184 | m8-gate-staleness deadlocks main: a red gate skips the build that produces it | H |
| 196 | m8-gate-staleness axis 1 is a WALL on MRs (verdict independent of the diff) | H |
| 197 | A docs-only merge can cancel the build for the code change before it | H |
| 198 | Keep the M8 evidence and the artifact in sync BY CONSTRUCTION | H |
| 203 | gate-wiring only checks conformance/gates — six ops/ gates run by no job | H |
| 217 | A skipped gate and a passing gate look identical (main red 7h) | H |

*Note: 184/196/198/217 are one family (the m8-gate-staleness / gate-visibility cluster); 154/182/203
are the gate-wiring cluster. Both belong under M8 as release-hygiene gates.*

### → NEW MILESTONE REQUIRED (do not force into the four)

**N1 — “M7 — Crown jewels: beast / beast-sage / bridges” is CLOSED; these need a home.** — 9 issues
The milestone that named this work is closed, so the work has nowhere to sit. Proposal:
reopen M7, or a fresh “Beast / SAGE integration”.
| # | issue |
|---|-------|
| 147 | Bundle Jack's own SAGE: its own brain, pinned version, attach-or-start |
| 148 | SAGE setup & governance: zero-question first run, onboarding agents |
| 180 | CROWN JEWEL MISSING: the free lead — run_in_background error path |
| 181 | The free lead is wired in the library and refused by the binary; M7 |
| 185 | SAGE board is a LIE: sage_backlog/sage_task bypass the node |
| 207 | Jack reads another tool's SAGE brain when SAGE_API_URL is set |
| 208 | H-01: the calibrated judge (probability over two constants) |
| 210 | H-57: signed SAGE memory-WRITE route in Jack's client |
| 218 | sage_node has attach-or-start but no stop — every node outlives Jack |

**N2 — “M6 — Peering, teams, herdr” is CLOSED; these need a home.** — 3 issues
Same problem as N1. Proposal: reopen M6, or a fresh “Peering / teams / herdr”.
| # | issue |
|---|-------|
| 176 | Ship the bundled skills board/team/peers; takeover/herdr-browser |
| 178 | herdr-web feature parity — Jack side (6 special-case locations) |
| 179 | herdr-web CROSS-REPO: TRANSCRIPT_ROOTS must include ~/.jack |

**N3 — Providers / model wire (no existing milestone)** — 3 issues
The provider layer (timeouts, deadlines, non-Anthropic wires) fits none of the four. Proposal:
new milestone “Providers & model wire”.
| # | issue |
|---|-------|
| 206 | Only the Anthropic wire exists; openai-compat documented as an adapter |
| 211 | A model call has no timeout — unresponsive gateway freezes the session |
| 214 | Model request path has no deadline (accepts and never answers) |

**N4 — Permissions & sandbox (no existing milestone)** — 2 issues
Also fits none of the four. Proposal: new milestone “Permissions & sandbox”.
| # | issue |
|---|-------|
| 162 | WebFetch cannot read docs.anthropic.com: denylist scoped by host (L — could read as Surface parity) |
| 219 | P-24 read-only is not enforced: Explore can write via Bash (verified behaviourally) |

## Tally
- Surface parity: **9** · M5: **10** · M8: **8** · Plugins: **0**
- New N1 (Beast/SAGE): **9** · New N2 (Peering/herdr): **3** · New N3 (Providers): **3** · New N4 (Perms): **2**
- **Total 44** ✓

## Where I am NOT confident (please rule)
1. **N1/N2 are not really “new” work** — they are work whose milestone (M7/M6) is *closed while
   its issues stay open*. The honest options are **reopen M7/M6** or **mint successors**. I have
   not assumed which.
2. **#162** (WebFetch denylist) could go to Surface parity (reference behaviour) or N4 (perm
   plumbing). **L**.
3. **#192** (parity harness) could go to M8 (it is CI infrastructure) as easily as Surface parity.
   **M**.
4. **#205** (TUI pty gates unnamed by CI) is simultaneously a TUI fact (M5) and a CI-gap fact (M8).
   Put in M5; say so if you want it in M8.
5. **Plugins gets zero** — none of the 44 are plugin issues, so that milestone stays as it is.
