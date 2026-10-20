# Surface plan — the 59 declared gaps, sized (#198 follow-up)

**Question this answers:** *when is Jack FULL-BUILT?* The honest answer needs the declared gap
(`conformance/surface-gaps.txt`, #156) turned into work with a **defensible** number, not a feeling.
Every one of the **59** declared gaps lands in **exactly one** of four buckets below — no TBD.

**Basis for the numbers** (measured off the board, not invented): **16 merge requests landed today,
2026-10-14**, between `03:50:38` and `12:29:26` — a span of **8.65 h**, so **≈1.85 MR/h**, i.e.
**16 MRs per 8-hour fleet-day**. A "fleet-day" here = one 8-hour fleet working day at *today's* rate.
Everything below is `MRs ÷ 16`, rounded to one decimal. If the fleet runs longer than 8 h/day the
days shrink proportionally; the MR counts do not change.

> CORE 25 / DELIBERATE NON-GOAL 15 (the *scope* ruling) is `docs/surface-scope.md`. This plan is a
> different axis: it re-cuts the same 59 items by **what the work actually is**, so it can be sized.

## Counts

| bucket | items | what it is |
|---|---|---|
| **A — ACCEPT-AND-IGNORE** | **10** | a flag Jack parses and deliberately no-ops; ignoring is CORRECT |
| **B — SMALL AND REAL** | **18** | behaviour Jack must actually have, ≤1 MR each |
| **C — SUBSYSTEMS** | **27** | `mcp` / `plugin` / `agents` / `auth` — each a milestone |
| **D — NOT OURS** | **4** | the reference's behaviour Jack should never implement |
| | **59** | |

## A — ACCEPT-AND-IGNORE (10)

A flag Jack **accepts** (it appears in `--help` and does not error) and **does nothing** with, because
doing nothing is the correct behaviour for a local-gateway build. Once accepted, the surface gate sees
it present and **counts it implemented** — so a wrong A is a lie that reports as done; each one is
justified on its own line below.

| flag | why ignoring it is correct |
|---|---|
| `--chrome` | Claude-in-Chrome integration — Jack is not a browser client and ships no Chrome bridge |
| `--no-chrome` | the negation of the above; same reason |
| `--ide` | auto-connect to a vendor IDE extension — Jack has no IDE extension to connect to |
| `--tmux` | creates iTerm2/tmux panes — a terminal-emulator-specific integration Jack does not drive |
| `--from-pr` | resumes a session linked to a **GitHub** PR — a hosted-service integration; Jack's sessions are local |
| `--max-budget-usd` | a **hosted-billing** cost ceiling; Jack's endpoints are local and cost nothing to meter |
| `--betas` | Anthropic **API beta headers** — a vendor wire feature the local gateway decides, not the client |
| `--file` | downloads **Anthropic file-API** resources at startup; Jack has no vendor file store to fetch from |
| `--bare` | a minimal mode defined by *skipping* vendor subsystems (keychain, OAuth, LSP, attribution) — Jack runs none of them, so the mode is already its default |
| `--mcp-debug` | **DEPRECATED in the reference itself** ("use `--debug` instead") — accept it; `--debug` is the behaviour |

## B — SMALL AND REAL (18)

Behaviour Jack must actually have. Each is implementable inside **one MR**.

| flag | behaviour |
|---|---|
| `--debug` | debug mode (verbose diagnostics) |
| `--debug-file` | write the debug log to a file |
| `--effort` | model effort/reasoning level — a control Jack already resolves |
| `--fallback-model` | fallback model on overload — Jack has a provider layer |
| `--json-schema` | structured-output validation — a `--print` contract |
| `--include-partial-messages` | stream-json partial-message events |
| `--include-hook-events` | surface hook events — hooks are a Jack subsystem |
| `--allowed-tools` | tool allowlist (kebab) |
| `--allowedTools` | tool allowlist (camelCase twin) |
| `--disallowed-tools` | tool denylist (kebab) |
| `--disallowedTools` | tool denylist (camelCase twin) |
| `--tools` | select the available tool set |
| `--system-prompt` | replace the system prompt — Jack has one (#129) |
| `--append-system-prompt` | append to it |
| `--setting-sources` | which settings layers to load — Jack has layer precedence |
| `--worktree` | create a git worktree for the session |
| `--messaging-socket-path` | expose the UDS messaging server Jack already has (peering) |
| `--disable-slash-commands` | implies **slash commands**, which ship with the CORE-25 S-issues |

## C — SUBSYSTEMS (27)

Each is a **milestone, not an MR**. A subcommand is ~1 MR each, but a *subsystem* also needs
infrastructure the subcommand list does not show (a plugin loader, an MCP config store, a marketplace
protocol), so the MR count below is the floor, not the ceiling.

| subsystem | items | smallest useful slice |
|---|---|---|
| **plugin** | `plugin` (cmd) · `--plugin-dir` · `plugin/{disable,enable,install,list,marketplace,uninstall,update,validate}` | **load the dev fleet's own plugin** from `--plugin-dir` — the one plugin the operator actually touches — before marketplace/install exist |
| **mcp** | `mcp` (cmd) · `--strict-mcp-config` · `mcp/{add,add-from-claude-desktop,add-json,get,list,remove,reset-project-choices,serve}` | `mcp/list` + `mcp/add` over the config Jack already reads (`--mcp-config`), since `jack-mcp` (the client) exists |
| **agents** | `agents` (cmd) · `--agent` · `--agents` | list the agents Jack already has; `--agent` selects one |
| **auth** | `auth` (cmd) · `auth/{login,logout,status}` | **RULED 2026-10-14 — permanent NON-GOAL** (see the RULING below): there is no account to log in to. Bucket-C entry withdrawn; no implementation MRs. Still work in one narrow sense — each surface must refuse BY NAME (non-zero + a `JACK_*` pointer), because a silent non-goal is RED. |

## D — NOT OURS (4)

Behaviour the reference performs that Jack should **never** do. Jack omits the command (or refuses it
with a named reason); the surface gate declares it a deliberate non-goal.

| command | why Jack should never implement it |
|---|---|
| `install` | installs the reference's **native auto-updater build**; Jack ships a signed tarball (#99/#100) |
| `update` | drives that same auto-updater; Jack's update is "install the new tarball" |
| `doctor` | health-checks the **auto-updater** — a subsystem Jack does not have |
| `setup-token` | mints a long-lived token for the reference's **subscription** login; Jack has no subscription |

`auth` was listed in C above only until the operator placed it. Ruled 2026-10-14 (RULING, below):
its home is **D** — a permanent non-goal, zero implementation MRs — and it remains work only in the
narrow sense that each surface must refuse BY NAME (non-zero exit + a `JACK_*` pointer); a silent
non-goal is RED.

## Effort — MRs and fleet-days

| bucket | MRs | fleet-days @ 16/day | basis |
|---|---|---|---|
| A | **2** | **0.1** | one MR accepts the ten no-op flags + help; one exercises them so the gate counts them present |
| B | **18** | **1.1** | one MR per flag, by construction (18 flags) |
| C | **27–35** | **1.7–2.2** | 19 subcommands + 4 commands + 4 coupled flags, ≈1 MR each, plus subsystem infrastructure (the floor is 27) |
| D | **1** | **0.1** | one MR: omit/refuse the four commands and declare them non-goal |
| **total** | **48–56** | **≈3.0–3.5** | `MRs ÷ 16` at today's measured rate |

**The number to defend**: **≈3 fleet-days (48–56 MRs)** to close all 59 declared gaps, at the rate the
fleet actually ran today (16 MRs, 2026-10-14, 8.65 h). The bound is C: a *subsystem* can need more
than one MR per subcommand once its protocol is written (a marketplace, a config store), so treat
3.5 as the floor of the *upper* bound and re-measure C after its first slice lands. A+B+D alone —
everything that is not a subsystem — is **21 MRs ≈ 1.3 fleet-days**.

## Rules this plan holds itself to

- **All 59 placed.** A=10, B=18, C=27, D=4 → 59. None left as TBD.
- **Nothing reclassified into A to shrink the count.** A is exactly the ten flags already ruled
  deliberate non-goals; no CORE flag was moved there. An A entry asserts "ignoring this is CORRECT" —
  the surface gate will count it as implemented — so each carries its own reason.
- **If one could not be classified it went to C** with what to observe. (The only such item was
  `auth`; it has since been placed — ruled 2026-10-14 as a permanent non-goal in D, see the RULING
  below.)
- **Nothing here is an operator decision.** The two calls that were his are recorded as settled:
  whether `auth` is C or D — **D**, permanent non-goal, ruled 2026-10-14 (see the RULING below) — and
  whether Jack should *accept* the A flags versus merely declare them (landed as bucket A, !298; see
  the LEDGER below), not asserted here.

## Non-coverage

This plan sizes and sorts; it implements nothing and changes no gate. It does not re-open the
scope ruling (`docs/surface-scope.md`: CORE 25 / NON-GOAL 15), does not decide the plugin
config-home question (#161), and does not estimate the *flagship* features the 59 gaps do not name
(the agent loop, the TUI, MCP transport) — those are not surface gaps.

## RULING — auth is a permanent non-goal (operator, 2026-10-14)

> "It's designed to use openai and anthropic compatible llm endpoints... not user/pass product for
> accessing llms we provide... users will use their own llm endpoints... either local or from
> providers like open router etc..."

Settled: **login / logout / token-setup / any account or subscription flow = NON-GOAL, permanently.**
Jack is not a product that fronts LLMs we host, so there is no account to log in to. The bring-your-
own-endpoint config **is** the auth story — `JACK_BASE_URL` / `JACK_API_KEY` / `JACK_MODEL`
(`crates/jack-config/src/lib.rs:126,129,132`); the #153-class-2 removal of the vendor-named fallbacks
stays. `auth` therefore leaves the "C or D?" question: it is **D**, and its bucket-C entry is withdrawn.

Under the bucket-D ruling a non-goal may sit in `non-goal` **only if the gate DEMONSTRATES the
deliberate absence BY EXECUTION** — so this is not zero work: `jack auth` (and `auth/login`,
`auth/logout`, `auth/status`) must exit non-zero **and name what Jack does instead** (a `JACK_*`
pointer). A non-goal that is absent but silent is RED.

### CORRECTION — the ruling moves a row, it does not shrink the surface

His sentence has a second half the plan never accounted for: "**openai AND anthropic** compatible".
Jack speaks only the Anthropic Messages wire (`encode_request`, `crates/jack-provider/src/wire.rs:69`
always emits an Anthropic body, `x-api-key` at `:100`), yet `crates/jack-provider/src/lib.rs:4` and
`:55` BOTH document `openai-compat` as an adapter that exists. Declared in two places, implemented in
neither. Filed as **#206**.

| new row (#155 accounting) | status | note |
|---|---|---|
| `openai-compat` wire adapter | **MISSING — real work, never a non-goal** | needs a captured turn from a real OpenAI-compatible endpoint first, on the runner, never the operator's laptop |

It is NOT one of the 52 flags; it is a new row that GREW while the auth row shrank. Out of scope here:
implementing #206, touching `JACK_BASE_URL`/`JACK_API_KEY`/`JACK_MODEL`, the `anthropic-version` /
`anthropic-beta` headers (keep-list #130).

## LEDGER — as of 2026-10-14 (lane 3: keep this number honest)

- **A (10 flags) and D (4 commands): LANDED** in !298 (green pipeline, ledger recomputed against current main). A2's exercise test and the four refusals are boot-checked on the shipped artifact.
- **auth: RULED non-goal** (operator 2026-10-14) and demonstrated by execution in !306 — refused by name, silent-absence REDs the gate.
- **The gate now prints three counts** per kind — `implemented | missing | non-goal` — with `missing` excluding declared non-goals; `--self-test` PASSES with the silent-non-goal negative control.
- **Surface totals (measured against the shipped artifact at `6931412`):** flags **33/52** implemented, commands **4/8**. `#164`/`#165` landed part of bucket B on main independently (tools + debug flags); `#206` (`openai-compat`) added a NEW missing row.
- **Remaining effort: ~45–53 MRs** (the 48–56 of the plan, less A=2 and D=1), i.e. **≈2.8–3.3 fleet-days** at 16 MRs/fleet-day.
- **Open issues: 47** (was 56 at the last sweep; 9 closed on merged-MR + a named passing gate).
- **NOT yet folded in: jack-spec's corrected audit** of which open issues are really done. Until it lands, the 47 is the raw board, not the audited number — do not treat it as final.

### FOLDED IN — jack-spec's corrected audit (#155, 2026-10-14 17:44), and the divergence it exposes

Jack-spec re-audited the board by **executing** the shipped binary and gate scripts, not by reading MR
text. Its totals, which supersede the raw board count above:

| shape | count | note |
|---|---|---|
| **GENUINELY DONE** (closed with a demonstration) | **5** — #140 #183 #188 #201 #204 | its own audit closures |
| **PARTLY DONE** (adjacent MR landed; remains named) | **~21** | #133 #147 #149 #154 #156 #157 #176 #180 #181 #185 #187 #189 #190 #192 #196 #197 #198 #199 #200 #202 #205 |
| **UNTOUCHED / MENTIONED-ONLY** | **~23** | #158 #161 #164–#172 #174 + #158… and the 11 with no merged MR: #148 #159 #160 #162 #177 #178 #179 #182 #184 #203 #206 |

**The divergence IS the defect.** The raw board showed **47**; the audit separates those into ~21
partly-done (an MR cited the issue while doing adjacent work) and ~5 genuinely done — so the *raw*
count over-states "open work that is actually untouched" by roughly the partly-done set. The plan's
**~45–53 MRs** is a *unit* count (MRs to build), not an *issue* count, so the two are not the same
denominator; but the ledger must never imply the raw 47 is 47 units of untouched work. It is not.

**Also folded, and it changes a claim on the board:** jack-spec's **#207** finding — with `SAGE_API_URL`
set (it is, in the operator's shell) Jack connects to the **foreign** node `127.0.0.1:8099`, so every
"the board is X" claim read through that path may be reading another tool's brain, not Jack's. Escalated.

## THE REMAINING-WORK NUMBER — audited, 2026-10-14

**Source of truth: jack-spec's audit, executed against the SHIPPED binary and the shipped gate
scripts (`~/.local/libexec/jack-bin`), not inferred from MR text.** That is why this number, not the
raw board, is the one to plan against.

| state | count | what it means for planning |
|---|---|---|
| **done** | **5** | closed **with a demonstration**, not a merged-MR citation: #140 #183 #188 #201 #204 |
| **partly done** | **~21** | an MR landed adjacent work; the row **stays open** with its remainder named (#133 #147 #149 #154 #156 #157 #176 #180 #181 #185 #187 #189 #190 #192 #196 #197 #198 #199 #200 #202 #205) |
| **untouched** | **~23** | no merged MR, or an unchanged context citation: the ~12 mentioned-only (#158 #161 #164–#172 #174) + the 11 with no merged MR at all (#148 #159 #160 #162 #177 #178 #179 #182 #184 #203 #206) |
| *(not work)* | 2 | #155 is this accounting itself; #112 is PARKED by the operator |

**Three counts, kept honest.** The number of *issues* is **~44 that are not done** (21 + 23); the
number of *MRs to build* is the plan's **~45–53** (a unit count, not an issue count — they are not the
same denominator). **The raw board shows 47 open; that is NOT 47 units of untouched work** — roughly
the 21 partly-done rows inflate it, and an MR that *cites* an issue is not that issue done. The audit
is the number; the board is the index.

**Dated and attributed:** jack-spec, 2026-10-14, artifact-backed (executed the shipped binary). Folded
here by jack-architect the same day. If this number moves later, it must move by **what actually
merged**, not by what was mentioned — anything else is the ledger lying in the direction of done.
