# Operator decision brief — Jack (M8 close-out)

**All decisions below are ANSWERED (2026-10-09) — see the decisions record at the top.** Each question section is kept for context:
**the question in one sentence → the options → what each option COSTS (concretely) → our recommendation
and why.** Everything already settled is listed at the end so nothing is re-litigated. Sources are the
issue threads; this brief is the single entry point.
---

## Decisions — ANSWERED (2026-10-09)

All four are answered; recorded with the decision, the date, and the **evidence** so the ledger stops
showing closed questions as open.

| Decision | Answer | Date | Evidence / command |
|---|---|---|---|
| **#106 — plugin ships?** | **EXCLUDE** `.claude-local/**` | 2026-10-09 | `ops/publish-export.sh` prunes it; `ops/publish-exclude.txt` is the ONE list (export **and** scanner); `ops/publish-gate.sh` enforces (MR !218) |
| **#106 — agent identity in `sage-signing-observed.json`?** | **KEEP the real identity** — the goldens stay verifiable | 2026-10-09 | scanner accepts the file by name; the private seed is not in the repo |
| **#112 — licence?** | **Apache-2.0 only** (patent-grant grounds) | 2026-10-09 | `licensing/apply.sh apache` — **APPLIED and merged** |
| **#112 — publish the repo?** | **PARKED 2026-10-12.** Not pending, not blocked on anyone; unparks only on the operator's word | 2026-10-12 | supersedes the 2026-10-09 HOLD. Reason given: *"we haven't proven it works end to end"* |
| **#117 — MSRV floor?** | **Lower to the MEASURED plain floor → `1.86`** (both-sides pinning) | 2026-10-09 | merged in **!217** |
| **#118 — rollups?** | **KEEP** committed + drift-checked (mechanism proven; de-committing UNTESTED; the merge-driver alternative eliminated by measurement, **!205**) | 2026-10-09 | `ip-provenance-report` drift job |
| **`--name` / `--add-dir`** | **KEEP as-is** | 2026-10-12 | operator ruling; generic flag names are not borrowed branding. The `--no-guardrails` precedent covers distinctive/branded names, not ordinary words |
| **`--dangerously-skip-permissions`** | **REMOVE it. Jack's own flag is `--no-guardrails`** | 2026-10-12 | operator ruling; a deliberate divergence from captured reference parity — `conformance/fixtures/core/cli-help.txt:13,20` and `docs/spec/core/cli-surface.md:66,73` change with it |
| **where development lives** | **GitLab stays the development home; GitHub is kept CONTINUOUSLY CURRENT with a fresh export on every green `main`** | 2026-10-12 | operator ruling; supersedes BOTH the earlier "move everything" choice and the same-day "per release" cadence — the operator wants to build from latest, not from the last tag |
| **the code explorer** | **BUILD OURS, named `jackdaw`.** The claude-local `code-explorer` MCP is NOT adopted | 2026-10-13 | operator ruling; #157. The configured one is third-party (`nirholas/claude-code`), `license: None`, and exists to serve the **reference's** source — the tree `clean-room-guard.sh:47` denies reads under |
| **vendor names in Jack's own text** | **SCRUB.** Jack is not a fork; its user-facing text names no vendor. `LICENSE`/`NOTICE` are the entire attribution surface | 2026-10-13 | operator ruling; amends `JACK_REWRITE_PLAN.md:27`, which had *permitted* it — see the four classes and the DO-NOT-SCRUB list in #153 |
| **beast / beast-sage scope** | **CORE of Jack — not deferrable, not optional; ships in the public repo** | 2026-10-12 | operator ruling; closes the open question at `JACK_REWRITE_PLAN.md:375`; `jack-beast` is already absent from `ops/publish-exclude.txt`, so it ships today — this makes that deliberate rather than incidental |
| **#139 — M8 evidence on a version bump?** | **A version-string-only bump does NOT invalidate the M8 clean-container PASS** — advance `gate_sha` by ruling, NO re-run | 2026-10-12 | operator ruling; `docs/gates/m8-clean-container-gate.evidence`. The exemption is on the container-gate **assertions** (installs / no-toolchain / the `-p` nonce turn), which the version string cannot change — NOT on byte-identity: the version IS compiled in, so the shipped bytes differ (a stated compromise). Also motivated by the no-local-builds rule: the v0.2.0 artifact can only come from CI, whose `build` job is blocked by this very lint check |
| **`ops/shift-log.md`** | **EXCLUDE** from the publish surface | 2026-10-09 | in `ops/publish-exclude.txt`; the gate enforces |

The question sections below are kept **for context** (why each was asked); they are no longer open.

### Publication constraint — unenforced, on purpose for now

The export is `git archive HEAD` — a **tree, no history** — so a repo seeded from the export has **no
prior history**. This is **not a gate gap**; it is an **unenforced constraint on the publication step**:
the risk exists only if someone publishes by **pushing or mirroring *this* repo** instead of consuming
the export — a mirror carries this history and the excluded paths (`.claude-local/**`,
`ops/shift-log.md`) regardless, and a later `git rm` does not un-ship them. **Nothing currently prevents
that.** Recorded in `docs/release/packaging.md`. **Publication stays operator-reserved; no push script
is built.**

---

> **A related flag (not a decision):** this brief is an **internal artifact**. If the answer to
> #106 is `redact` and the plugin ships, someone should also decide whether
> `docs/operator-decisions.md` **ships too** — a public reader does not need our decision minutes.

---

### Development stays on GitLab; GitHub is kept continuously current — ruled 2026-10-12

> *"maybe better would be to keep develop on GitLab and push to GitHub on new version?"*
> *"I was more like thinking of using GitLab for my personal development... but keep it up to date
> with GitHub, so I always build on latest version"*

Two rulings on the same day, and the **second amends the first**: the *place* was settled (GitLab
develops, GitHub publishes) and then the *cadence* changed. **Per release is dead; the target is
continuously current.** The reason is the operator's own: they build from GitHub, so a snapshot that
is one tag old is a snapshot of the wrong thing.

**The shape:**

| | |
|---|---|
| **GitLab** (internal) | the development home — the fleet, the board, the MRs, every correctness gate, `ops/jack_ops.py`, the guard hooks |
| **GitHub** `ihubanov/jack` (private) | kept current: a fresh export committed on top on **every green `main`**, tagged only when a release is cut. Testers read, build, download and file issues here |

**What does NOT change, and is the whole reason this is safe:** every publish is a **fresh export**
(`ops/publish-export.sh`: `git archive HEAD` + prune) that has passed `ops/publish-gate.sh`
*including the content scan*. It is never a push or mirror of this repository. Continuous sync
changes **how often** that export is built, and nothing about what may be in it.

**Why continuous rather than per release:**
- the operator builds from GitHub — "latest" has to mean latest, not last tagged;
- a manual publish step between merge and availability is a step that rots; nobody remembers it on
  the fourth release;
- a tester on `main` can report against the code we are actually working on, which makes their
  reports worth mirroring.

**What continuous cadence costs, and what pays for it:**

| cost | what covers it |
|---|---|
| a leak merged to `main` reaches GitHub in minutes, with no human beat in between | the gate is **blocking**, and the content scan now reads the host at runtime (`00b73c5`). A refused sync leaves GitHub on the previous good tree and pings the operator |
| the gate only catches **known** leak classes — an unknown one rides the automation | a **new-top-level-path tripwire**: a sync that would introduce a top-level path absent from the previously published tree is refused until it is reviewed. Cheap, and it covers the whole category (`internal/`, `secrets/`, `.env.d/`) rather than one string |
| GitHub history becomes one commit per merged MR, not per release | that is an improvement for a tester: a readable diff per change instead of per version. Releases are still marked — by **tags**, not by being the only thing published |

**The two costs that survive unchanged from the earlier ruling:**
1. **Tester issues land on GitHub while work happens on GitLab.** Somebody must triage and mirror the
   real ones onto the board. Automate it or own it deliberately; an unwatched tracker is worse than
   no tracker.
2. **A tester cannot contribute a patch through this path.** A pull request against a snapshot has
   nowhere to flow back to. If that becomes wanted, it needs a decided answer — it does not have one
   today, and "testers only" is the current scope.

**Hard rules for the sync, so they are not re-litigated per implementation:**
- **never** `git push --mirror`, never a branch push of this repo, never `--force` on the target;
- the sync commit's parent **must** be GitHub's current tip — if the tip is not the last commit this
  tool pushed (a human committed there), **refuse**, do not force;
- **idempotent**: if the fresh export is byte-identical to the published tip's tree, do nothing and
  exit clean — a per-merge trigger must not manufacture empty commits;
- the internal source sha goes in the **local ledger, not the published commit message**.

**Already done:** `ihubanov/jack` is seeded (private, one commit, 468 files, verified clean —
no excluded paths, zero hits for the internal host or domain). The sync mechanism itself is **#151**.

### Standing delegation: do not block on the operator where precedent exists — 2026-10-13

> *"and please push the proposal... I don't want to be blocker"*

**Two decisions came from this one message, and they are not equally direct. Stated separately so the
operator can pull back whichever they did not mean:**

| decision | what authorised it |
|---|---|
| **#155 surface-scope split — APPROVED as submitted** | **Directly.** *"please push the proposal"* refers to this proposal; it was the open item named as waiting on them |
| **#162 WebFetch denylist purpose-scoping — APPROVED** | **Extended by the supervisor** from *"I don't want to be blocker"* plus a stated recommendation (*"My recommendation is to do it"*). #162 was marked `state::blocked` on the operator because it **loosens a guard we deliberately built**, so this is the weaker of the two authorisations. If the operator meant only the proposal, this is the one to reverse |

**The standing rule, from here:** decide anything covered by existing precedent in this file and
proceed; escalate only what is genuinely reserved — a milestone completing with verified evidence,
the fleet dead or unrecoverable, something destructive, irreversible or outward-facing, or a
decision the operator has reserved to themselves. **The escalation list does not grow because a
question feels weighty.**

**What this delegation does NOT license, because it is the failure this file just suffered:** writing
a ruling nobody made. Deciding under delegation and recording it as *"decided by the supervisor under
the 2026-10-13 delegation"* is correct. Recording it as *"ruled by the operator"* is a fabrication,
regardless of how confident the decision is. The distinction is the whole point.

### `jackdaw` — Jack's own code explorer, and why the existing one was refused — ruled 2026-10-13

> *"We also need to have the code-explorer/sage/squire as built-in mcps/plugins same we have in
> claude-local... these are developed/added by us not official claude, so we can use freely!"*
> *"ok on jack-explorer... we can even change the name to something more cool"*

The premise held for **two of three**, and the third mattered:

| ask | ruling |
|---|---|
| **Squire** | **ADOPT.** `@sniffski/squire` 1.29.0, author `ihubanov`, **Apache-2.0** with a LICENSE file. Ours outright. Apache-2.0 §4(d) means Squire's NOTICE content travels into Jack's `NOTICE` |
| **SAGE** | **ADOPT — already #147.** Adds one requirement: a **built-in**, not an MCP the user wires by hand |
| **code-explorer** | **REFUSED.** Build ours instead, named **`jackdaw`** |

**Why `code-explorer` was refused** — three independent reasons, each sufficient. What is actually
configured in `~/.claude-local/.claude.json` is `claude-code-explorer-mcp` 1.1.0, repository
`github.com/nirholas/claude-code.git`, **`license: None`**, described as *"MCP server for exploring
the Claude Code source code"*, rooted at the reference tree:

1. **not ours** — a third party's repo, not `ihubanov/*`, so the stated premise does not apply;
2. **no licence at all** — unlicensed third-party code cannot be redistributed, let alone bundled
   into the repo we are about to hand to testers;
3. **its purpose is the one thing this project exists not to do.** `clean-room-guard.sh:47` sets
   `REF` to that same tree and **denies** reads under it, with a CI self-test proving the deny on
   normalized and unnormalized paths. Bundling it would ship, inside Jack, a tool whose job is to
   defeat Jack's own clean-room guard — against the plan's first stated driver, *"legal / open-source
   freedom"*.

**`jackdaw`** is the replacement and is strictly better than adopting: a jackdaw is the corvid that
collects and caches things, it carries "jack" without being a compound, and "gathers and retrieves"
is the function. Written by us over `crates/`, never forked or adapted from the refused package.

**The one invariant that must be tested, not asserted:** `jackdaw`'s root is Jack's own tree and it
must **refuse** a root resolving inside the reference tree. Without that test, a single environment
variable turns our own tool into the thing refused above.

### Jack is not a fork — scrub the vendor from its own voice — ruled 2026-10-13

> *"'a fork of Claude Code' — Man WTF is this bullshit... jack is not a fork anymore!!! We need to
> scrub claude code from here..."*

Unambiguous, and it overrides `JACK_REWRITE_PLAN.md:27`, which had explicitly **permitted**
*"user-facing text may say 'a fork of Claude Code'"*. That permission is why line 1 of `jack --help`
read `Jack, a fork of Claude Code` and why no sweep flagged it: **a permitted trace does not look
like a defect** to a scanner or to a reviewer. The plan row is amended in the same change.

**The measurement matters more than the ruling, because "scrub" means four different things here and
one of them would break the product.** Measured on the shipped binary (`9904300456`) and the tree:

| class | examples | call |
|---|---|---|
| **1. Jack in its own voice** | `about = "Jack, a fork of Claude Code"`; `"No other Claude Code sessions are running on this machine."`; `"This fork refuses to connect to…"`; the `CLAUDE.md` mention in a user message | **SCRUB.** No cost, no decision needed |
| **2. Legacy env fallbacks** | `JACK_MODEL`→`CLAUDE_MODEL`→`ANTHROPIC_MODEL`, same for `_API_KEY`, `_BASE_URL`, `_CONFIG_DIR`; `CLAUDE_LOCAL_ALLOW_ANTHROPIC` | **REMOVE.** `JACK_*` is already primary everywhere, so these are pure parity baggage — the same divergence precedent as `--no-guardrails` |
| **3. Config dir and sockets** | `DEFAULT_CONFIG_DIR_NAME = ".claude-local"`, `/tmp/claude-local-<uid>`, `/etc/claude-code/` | **FIX — and this one is a real bug, not branding.** The plan already specified `.jack` / `~/.jack`; the code drifted. As shipped, Jack shares a config dir **and a socket namespace** with an unrelated installed tool, so peer discovery can cross between them |
| **4. Load-bearing — DO NOT SCRUB** | `anthropic-version` / `anthropic-beta` HTTP headers; `DENYLIST = ["anthropic.com","statsig.com","sentry.io"]`; the egress purpose label `inference:anthropic-sdk-client` | **KEEP.** The headers **are** the Messages API wire format — delete them and every request fails. The denylist strings exist to **block** those hosts: scrubbing them would quietly re-enable telemetry egress. A careless scrub makes Jack *able* to phone home |

**The trap in this task is class 4.** An agent told to "scrub claude code" will cheerfully delete a
required HTTP header and a security denylist, and the result still compiles. The gate therefore has
to assert those strings are **present**, not absent — the inverse of the rest of the scrub.

**The two reserved keys are now RULED IN — scrub them too (operator, 2026-10-13: *"yes scrub those
too"*).** `claudecode/toolUseId` (the MCP `_meta` key) and `claude_code_version` (the status-JSON
key). Both are **external compatibility** surfaces, so this is an interop break taken deliberately:
an MCP server written against the reference may read that `_meta` key, and anything parsing Jack's
stream-JSON reads that field name. Jack has no users yet, which is exactly why now is the moment and
not later. Note `stream_json.rs:106` already emits the **value** `"jack <version>"` — only the key
was still vendored.

**The renames have a tail, and getting it wrong destroys evidence rather than code.** Three kinds of
file mention these keys and they must be treated differently:

| file kind | example | what happens to it |
|---|---|---|
| **Jack's emitted code** | `crates/jack-mcp/src/lib.rs:268`, `crates/jack-tui/src/stream_json.rs:69,327` | **rename** — this is the scrub |
| **Captured reference fixtures** | `conformance/fixtures/mcp/bridging.json:19` | **DO NOT EDIT.** It is a capture of the reference's wire traffic. Editing it to match Jack turns evidence into a tautology — the fixture would then "prove" whatever Jack does |
| **Provenance rows** | `docs/provenance/mcp.md:11,14`, `docs/provenance/mcp/000-legacy.md` | **DO NOT EDIT.** Each row records *what was observed of the reference*. Rewriting one falsifies an observation |

**So the rename forces a declared conformance divergence**, the same mechanism `--no-guardrails`
needed: Jack emits `jack/toolUseId`, the captured fixture still says `claudecode/toolUseId`, and the
conformance case must be marked as an **intentional divergence with a reason** — exactly what
`conformance/fixtures/core/cli-help.meta.json` does. Without that mechanism the scrub either turns
the conformance suite red or, far worse, someone makes it green by editing the capture.

### #112 is PARKED, not pending — 2026-10-12

> *"I don't want to make it public yet... we haven't proven it works end to end... can we just pin
> this for some later time and don't consider it pending?"*

**Treat publication as out of scope until the operator raises it.** It is not an open question, not
a blocker, and not something to report as outstanding. Nobody should ask about it.

The reason is a correctness bar, not scheduling, and the same day's evidence supports it: a
conformance suite read `25 passed, 0 failing` while the TUI could not echo a keystroke, and three
subsystems turned out implemented-tested-and-called-by-nothing (`first_set` #127, the SAGE kanban
#140, `contains`-only tool fixtures #135). **The unpark question is "has anyone used this end to
end", not "is the export clean".**

**A standing offer, not a request.** The publish machinery itself — `ops/publish-export.sh`, the
exclusion list, `ops/publish-gate.sh` — has never been run for real, so it is unproven in exactly
the way the operator objects to. It can be rehearsed against a **private** repo at any time, which
proves the pipeline without exposing anything and is fully reversible. This needs the operator to
name a host and namespace. **Do not create any repository anywhere without that.**

### Jack's CLI may deliberately diverge from the reference — ruled 2026-10-12

Operator asked why Jack uses official Claude Code's `--dangerously-skip-permissions` and pointed out
that other CLIs name this themselves (qwen uses `--yolo`). **Ruled: Jack's own flag is
`--no-guardrails`, and the Anthropic-named flag is REMOVED, not kept as an alias.**

**This is a divergence from observed reference behaviour, chosen on purpose.** Up to now the rule has
been to reproduce what was observed; the captured help text at
`conformance/fixtures/core/cli-help.txt:20` contains the reference's flag verbatim. That fixture now
changes because the operator decided Jack's surface should be Jack's, not because the observation was
wrong.

**The precedent this sets, stated so it is not over-read:** conformance fixtures record *what the
reference does*. They are not a promise that Jack must do the same thing on its own user-facing
surface. Where the two conflict, an explicit operator ruling wins and the fixture is updated with a
note saying why. This does **not** licence a session to diverge on its own judgement — wire formats,
protocol shapes and tool-output contracts remain parity-bound, and a divergence needs a ruling
recorded here.

**Scope of this precedent — asked and answered the same day.** The operator was asked whether
`--name` and `--add-dir` (#142) should also be renamed, since those are official Claude Code flags
too. **Ruled: keep them.** The line is *borrowed branding*, not *shared vocabulary*: a distinctive
name like `--dangerously-skip-permissions` is Anthropic's and goes; ordinary descriptive words like
`--name`, `--add-dir`, `--model`, `--verbose` are the common language of CLIs and stay. Do not
rename a generic flag and cite the `--no-guardrails` ruling for it.

**Deterrent note, recorded because it was weighed.** The reference's flag is long and ugly on purpose;
the friction is the safety feature. `--no-guardrails` was chosen over a short memorable form (`--yolo`)
to keep that friction. Implementations should not add a short alias later without a new ruling.

### beast / beast-sage is core — ruled 2026-10-12

**Operator:** *"beast-sage is our advancement developed over claude's code... We need that as part of
the core of jack."*

**What the plan said before this ruling.** `JACK_REWRITE_PLAN.md:145` lists `beast / beast-sage` as a
**Crown jewel**, and M7 delivered `jack-beast` (1,983 lines, milestone closed 12/12). But `:375`
carried it as an **open question** — *"How much of SAGE/beast is in scope for v1 vs deferred... a v1
that ships core CLI + MCP + peering + TUI, with beast/SAGE in..."* — i.e. the plan of record allowed
it to be dropped from v1. And the **README does not mention beast or SAGE at all**: the project's
public face is silent about the one part that is original work.

**Ruled:** core. It ships, it is not deferrable, and the documents must present it that way. The
question at `:375` is closed.

**A consequence worth stating, because it inverts today's other problem.** Plan §2's clean-room rule
— reproduce only *observed* reference behaviour — is what produced a TUI nobody could type into
(M5 re-opened, same day). **That rule does not apply to beast-sage at all.** There is no reference to
observe: it is the operator's own advancement built over Claude Code, not a reimplementation of
anything. So extending it is unconstrained by §2, and "we did not observe it" is not available as a
reason to leave any part of it unimplemented. The §2 inversion still pending for *user-facing*
behaviour (#134) is a separate question and does not gate beast-sage work.

**Not decided here:** how far to extend it, and in what order. That is the roadmap work this ruling
unblocks, tracked separately.

## 1. #106 — does the `.claude-local/**` dev plugin ship in the public repo?

**Question:** the `jack-dev` plugin (the fleet's roles, hooks, board skills — `.claude-local/**`) carries
internal identifiers (the GitLab host, the reference-tree path); does it ship, or is it excluded?
**Answer with one word: `exclude` or `redact`.** Single command either way: `ops/publish-scope.sh exclude`
/ `ops/publish-scope.sh redact`.

| Option | What it does | Cost |
|---|---|---|
| **`exclude`** (recommended) | drops `.claude-local/**` from the publish surface (the scanner's SKIP already covers it) | the dev-fleet tooling is simply **not published**. Nothing else changes; the gate is green as-is. |
| **`redact`** | ships the plugin with its identifiers replaced (reference path, GitLab host, gateway IPs, **and the encoded project path** (the URL-encoded group/project form — see #106)) and un-skips `.claude-local` so the gate actually covers it | the plugin **ships**; its hooks are the fleet's *build* tooling, not the product, so a public reader gets 27 files of dev harness. The scanner verifies the redaction (watched to fail on a planted leak). |

**Recommendation: `exclude`.** The public repo is the Rust product, not the dev fleet's harness; excluding
removes the whole leak class at once and keeps the gate unconditional. `redact` is fully safe and verified
too — it is just more surface for no product value.

**Beside it, a second (separate) choice:** `conformance/fixtures/beast/sage-signing-observed.json` carries
the agent's **public identity + real signatures on purpose**, because the public key is what lets a reader
**verify the committed goldens** (the private seed is not in the repo).
- **Keep the goldens verifiable** → accept the public identity in the repo (the scanner exempts this file by
  name). **Cost:** the agent's public key is public — which it is by definition.
- **Pseudonymise consistently** → the canonicalisation can then only be re-derived by **repeating the
  capture**. **Cost:** the committed goldens stop being independently checkable.
**Recommendation: keep verifiable** (a public key is not a secret; a checkable golden is worth more).

---

## 2. #112 — the §9.2 LICENSE pick, and authorisation to create/publish the public repo

**Question:** which licence — **`dual`** (MIT OR Apache-2.0) or **`apache`** (Apache-2.0 only) — and do you
authorise creating and publishing the public repository?

| Option | Cost |
|---|---|
| **`dual`** (MIT OR Apache-2.0) | Rust-ecosystem default; maximal adoption. The MIT half carries **no patent grant**. |
| **`apache`** (Apache-2.0 only) | one longer file; supplies an **explicit patent grant** (§3), a trademark clause (§6), and unambiguous contribution terms (§5). |

**Recommendation: `apache`.** Jack exists to **reimplement wire protocols implemented by other projects**
(the Anthropic Messages API, MCP, `herdr-agent-stream/1`) — where a **patent grant is the material term**,
and MIT is silent on patents. `dual` is the safe default if ecosystem familiarity outweighs that.

**Already mechanical (do not re-litigate):** #114 wired the licence so the pick is **one command** —
`licensing/apply.sh <dual|apache>` propagates the variant from one place, and a gate catches **both
manifest drift and licence-text drift** (watched to fail in both directions). Choosing is answering, not
drafting.

**Authorisation:** creating/publishing the public repo is a release act reserved to you; the brief cannot
be actioned into a public push without your word.

---

## 3. #118 — the provenance-rollup churn: keep committed rollups, or de-commit them?

**Question:** the per-area provenance rollups (`docs/provenance/<area>.md`) are **generated + committed +
drift-checked**. That is what makes the IP verdict trustworthy (it cannot be hand-edited), but it imposes a
**conflict tax** — every branch that writes a fragment must regenerate the rollup, and merges conflict on
it. Keep them, or **de-commit** the rollups and re-point the ~10 consumers to the fragments?

| Option | What it does | Cost |
|---|---|---|
| **Keep committed + drift-checked** | rollups stay as generated artifacts; CI fails on drift | the **conflict tax** continues: regenerate-on-fragment-write, resolve rollup conflicts on merge |
| **De-commit the rollups** | remove `docs/provenance/<area>.md`; ~10 consumers re-point at `docs/provenance/<area>/*.md` | **the "generated + drift-checked" property is lost** — the rollup is no longer a committed artifact CI can verify. That property is exactly what makes a clean IP result *mean* something (a hand-edit can't green it). |

**We are honest about two things here:**
- **GitLab ignoring `.gitattributes` merge drivers server-side is now MEASURED, not hypothesised — the
  merge-driver option is ELIMINATED.** A throwaway probe: branch A with `.gitattributes`
  `experiment/merge.txt merge=union` (**the built-in `union` driver**) plus a change to that file; branch B
  changing the same file; MR B→A reported `detailed_merge_status=conflict, has_conflicts=true`. Union would
  have concatenated both sides with **no** conflict, so the directive was ignored. Using the **built-in**
  driver was the sharp choice: if GitLab will not honour one it ships with, a custom regenerating driver is
  refuted *a fortiori*. A **second, independent** ground buries it: at driver time the incoming side's
  **fragments are not in the tree**, so a regenerating driver is unsound locally too. Attribution: the
  supervisor proposed it, p1 refuted the server-side half, a probe then refuted **both** halves with
  evidence. Probe closed, branches deleted, main untouched.
- **De-committing remains UNTESTED as a fix** — and it is now the **only remaining candidate**, a stronger
  position than one-of-two guesses, but **only-remaining-candidate is not known-to-work**. Eliminating the
  middle option is *not* validation of this one.

**Recommendation: keep** until de-committing is **tested** — the drift-check is a load-bearing safety
property (it is why the IP verdict is trustworthy), and trading it for a *hypothesised* conflict saving is
not a fair trade yet.

**There is no free lunch here.** The tax has two halves: (a) *remembering* to run
`ops/provenance-build.sh` after editing a fragment — which a hook (the `provenance-remind.sh` pattern)
**can** automate; and (b) two branches both regenerating the rollup, producing a **merge conflict on the
committed file** — which a hook **cannot** touch, because the conflict is computed **server-side by
GitLab** and a hook runs on the author's machine. (b) is the half that was actually measured: **~2 hours
of pipeline resets on !189 from two rebases**, not time typing a command. So the conflict **persists for
as long as the rollup is committed** — a hook does not remove it.

---

## 4. #117 — is `rust-version = "1.87"` the right declared MSRV floor?

**Question:** the workspace declares `rust-version = "1.87"`, but the `msrv-tightness` job (run with
`--ignore-rust-version`, so it *measures* rather than *obeys* the declaration) shows **both feature sets
build on 1.86** — the declared floor is **higher than the code requires**. The number is
**operator-reserved** (`.gitlab-ci.yml:280`), so the fleet measured it and must not change it. **Do you
lower the floor, or keep 1.87 as policy?**

| Option | Cost |
|---|---|
| **Lower the floor** to what the code supports | **the true minimum is UNMEASURED.** 1.86 is proven *buildable*; nothing has been bisected below it, so "1.86" was only an **upper bound** at decision time. **RESOLVED (2026-10-09):** the walk-down was
done — pipeline **3391** shows 1.85 is **refused** (`requires rustc 1.86`), so **1.86 is the tight
floor**, pinned from both sides. |
| **Keep 1.87 as a POLICY floor**, deliberately above the technical requirement | perfectly normal — but `msrv-tightness` is then **wrong by construction**: it will fail forever against a floor that is *intentionally* loose, so it must be **reframed or removed**, and the project **loses the both-sides pin** it just built (#111 was the other side: "declared 1.75, needed 1.87"). |

**Recommendation: no strong view** — both are defensible, and the supervisor holds none. What must
change: **1.87 must stop being presented as a *tested* minimum when the measurement says it is not.**
If you keep 1.87, call it policy and reframe/remove the tightness job; if you lower it, know the floor is
unmeasured.

**SUPERSEDED (2026-10-09) — the minimum is now ESTABLISHED.** The caveat that stood here (“1.86 is
proven buildable, the true minimum UNKNOWN; ‘lower it to 1.86’ is not ‘the floor is 1.86’”) held when
written and **no longer does**, so it is struck, not current: `msrv-tightness` on `rust:1.85-bookworm`
(pipeline **3391**) shows jack-cli **does not build plainly on 1.85** — `refused: requires rustc 1.86`
— for **both** feature sets, and reports *“1.86 is the tight floor.”* So **1.86 is the floor, pinned
from both sides** (1.85 refused → 1.86 builds). See the decisions table above.

> **Do not merge !206 to make the red go away.** The red *is* the deliverable: merging as-is leaves a
> permanently-failing job; softening it to pass returns #117 to the tautology it started as. It is in
> **Draft** and should stay there until you answer.

---

## What is already DONE (do not re-decide)

- **#114 — the licence pick is mechanical and gated.** `licensing/apply.sh` propagates the chosen variant
  from one place; the gate catches **both** manifest drift and licence-text drift (watched to fail both ways).
- **#115 — the real registry install path was proved ONCE**, against the actual generic-package URL. What it
  found: the documented one-command install **needs auth on a private instance** — it is unauthenticated
  only once the registry is public.
- **#106 — the scanner is stronger.** It now catches the **encoded project path** (URL-encoded group/project — see #106) and a
  bare **64-hex identity** in identity context (without flagging digests); the **bare project/product name was ruled NOT a leak** (it is the reference's
  public name — distinct from the *encoded* project path (URL-encoded group/project), which **is** a leak the
  scanner now catches) and recorded.

## The one dependency between the three

**If the licence answer is `apache`, #114's gate is what makes it safe** (the licensed artifact and its text
are drift-checked); **if `dual`, the repo already agrees** (both texts are present). And the **one-command
install works unauthenticated only once the registry is public — which follows from #112** (authorising the
public repo). So #112 is the upstream of the install story; #106 and #118 are independent of it.

---

*Sources: the three issue threads (#106, #112, #118) and their notes. This brief is the single entry
point; each issue links here.*

---

## Surface scope — three-bucket split (#155) — **RULED 2026-10-13 (operator: "please push the proposal")**

The reference CLI has **52 flags / 8 subcommands**; Jack has **21 / 0** — 32 flags and all 8
subcommands missing (#155). Every missing item is sorted into CORE / NON-GOAL / NEEDS-RULING in
**`docs/surface-scope.md`**.

**Ruled by the operator 2026-10-13**, in these words: *"and please push the proposal... I don't want
to be blocker"*. The split below is approved **as submitted** — CORE **25**, DELIBERATE NON-GOAL
**15**, and the three former NEEDS-RULING items (`--messaging-socket-path`, `--strict-mcp-config`,
`--include-partial-messages`) ruled **CORE**, which is the placement `docs/surface-scope.md` argued for.

> **History, kept deliberately.** As first merged in `0b50336` this section *claimed* this ruling
> before it existed — headed *"RULED … NEEDS-RULING 0"* while its own closing paragraph still read
> *"my lean is CORE … if confirmed"*. That attribution was struck in `63b5c5b` and the ruling was
> then actually obtained. The sequence is left visible because this file's only value is that a row
> in it is settled: an invented approval here silently converts an open question into a closed one.
> **Role sessions do not write this file; the supervisor records what the operator actually said.**

The items below are the **proposed** deliberate non-goals, one line of reason each — recorded because
an undocumented non-goal is indistinguishable from an oversight, which is exactly how this gap went
unnoticed.

| item | reason |
|---|---|
| `auth`, `setup-token` | subscription auth for a hosted service; Jack talks to a local endpoint |
| `install`, `update`/`upgrade` | drive the reference's native auto-updater; Jack ships a signed release tarball (#99/#100) |
| `doctor` | health-checks that auto-updater — a subsystem Jack does not have |
| `--chrome` / `--no-chrome` | vendor Claude-in-Chrome tie-in |
| `--ide` | auto-connect to a vendor IDE extension |
| `--tmux` | iTerm2/tmux pane integration (terminal-emulator-specific) |
| `--from-pr` | resume a session linked to a hosted (GitHub) PR |
| `--bare` | a "minimal mode" defined by skipping vendor subsystems Jack does not run |
| `--betas` | Anthropic API beta headers |
| `--file` | Anthropic file-API resource downloads |
| `--max-budget-usd` | hosted-billing cost ceiling |
| `--mcp-debug` | deprecated in the reference itself ("use `--debug` instead") |

The three former NEEDS-RULING items (`--messaging-socket-path`, `--strict-mcp-config`,
`--include-partial-messages`) are ruled **CORE**. CORE = **25**, nothing is left unplaced.

**Status: RULED. `docs/surface-scope.md` is now the declared surface**, and it is the input to
`ops/surface-coverage-gate.sh` (#156) — the gate goes green only when the measured gap and this
declared gap agree item by item.

---

## 2026-10-13 — Config home: a CLEAN BREAK from `.claude-local`, no read-through

**RULED by the operator, 2026-10-13**, in their own words: *"yes clean break, stop reading
.claude-local entirely"*.

### What prompted it

The operator asked where their installed Jack stood and whether it would start its own SAGE.
Measuring the binary on their PATH (`jack 0.2.0`, main `00b73c5`) answered a question they had
not asked:

```
$ jack --dump-config mcpServers
{"docx":{...".claude-local/mcp-servers/docx/server.py"...},
 "duckdb-tj":{..."TJ_PROJECT_DIR":"<redacted: a local project path>"}}
```

Jack read the operator's **personal** `~/.claude-local/settings.json` and reported their own MCP
servers as its own configuration. This is not a cosmetic string: `resolve_config_home()`
(`crates/jack-config/src/lib.rs:87-92`) terminates at `LEGACY_CONFIG_DIR_NAME = ".claude-local"`.

The vendor scrub was ruled earlier the same day and recorded as #153, but #153 — along with #155,
#157 and #162 — sat **open and unassigned**. The decision had been recorded and the code had not
been staffed. That gap is the supervisor's, not a role session's.

### The ruling

`~/.jack` is the **only** config home Jack reads or writes. There is **no** legacy read-through
of any kind — not as a fallback, not behind a flag, not with a printed notice.

| Path | Before | After |
|---|---|---|
| `~/.claude-local` | live fallback, actually read | **not read at all** |
| `~/.claude` (official Claude) | read-through (`UPSTREAM_CONFIG_DIR_NAME`) | **not read at all** |
| `<cwd>/.claude-local` | `PROJECT_SETTINGS_DIR` | `<cwd>/.jack` |
| `/etc/claude-code/*` | managed settings + content | Jack's own managed path |
| `~/.jack` | returned first by a function **nothing called** | the single resolved config home |

`LEGACY_CONFIG_DIR_NAME` and `UPSTREAM_CONFIG_DIR_NAME` cease to exist as **live** constants
rather than being re-pointed. `jack_config_home_candidates()` returning a candidate *list* is now
the wrong shape — a clean break has exactly one config home — so it collapses to a single
resolver. A one-element `Vec` kept to preserve the signature does not satisfy this.

Two conflicting definitions existed (`jack-config/src/lib.rs:48` and
`jack-core/src/session.rs:35`); one survives.

### The accepted consequence

The operator's existing `~/.claude-local` content becomes **invisible** to Jack. This is real
content, not a hypothetical: `~/.claude-local/skills/` holds `ntfy-notify`, `unifi-udm-edit`,
`owasp-top10`, `shodan-*`, `burp-*` and others, and `settings.json` holds the `docx` and
`duckdb-tj` MCP servers. The operator accepted this when ruling.

Nothing is migrated on their behalf and nothing is auto-copied — silently copying a personal
config into `~/.jack` is not what was asked for. A migration helper may be **proposed** as a
separate issue; it is not part of #153 and is not covered by this ruling.

### The gate is a NEGATIVE assertion

This is the point of the MR, and the direction matters. In a `HOME` that **has** a populated
`~/.claude-local` (a `settings.json` with `mcpServers`, plus `skills/`) and **no** `~/.jack`, the
built binary must report **no** claude-local servers and **no** claude-local skills:

- `jack --dump-config mcpServers` must **not** contain `docx` or `duckdb-tj`
- the skills dump must **not** contain claude-local's skills

A test that only checks `~/.jack` is *preferred when present* is a **vacuous pass** here: the
whole ruling concerns what happens when `~/.jack` is absent and `~/.claude-local` is sitting
right there. The absence must be asserted with the legacy directory populated.

### Unaffected (restated so the scrub cannot over-reach)

`anthropic-version` / `anthropic-beta` (`crates/jack-provider/src/wire.rs:89,90`) are the Messages
API wire format. `DENYLIST` and `PURPOSE_INFERENCE` (`crates/jack-sandbox/src/egress.rs:23,35`)
**block** vendor telemetry — scrubbing them re-enables egress; #162 re-aims that denylist and must
re-aim `vendor-voice-gate`'s direction-B check at a still-blocked purpose in the same MR, never
weaken it. `conformance/fixtures/mcp/bridging.json:19`, `docs/provenance/mcp.md:11,14` and
`docs/provenance/mcp/000-legacy.md` are **evidence** of observed reference behaviour and are not
edited.

**Status: RULED. Dispatched to jack-core on #153**, superseding the supervisor's earlier
fallback-with-notice proposal, which was never implemented.

---

## 2026-10-13 — Built-in vs user-local: the operator's personal content never ships

**RULED by the operator, 2026-10-13**, on being shown which of their files the clean break would
hide: *"These are my personal, so I don't want them built-in to jack"* — referring to
`ntfy-notify`, `unifi-udm-edit`, `owasp-top10`, `shodan-*`, `burp-*`.

This is a **separate** rule from the clean break. "Jack does not read `~/.claude-local`" says
nothing about what Jack *ships*; without this, the obvious next move — "then let's bundle the
operator's skills so they don't lose them" — would have been wrong in the opposite direction.

### The two categories

| | Built-in (ships in Jack's source and release, present for every user) | User-local (`~/.jack/`, one person's own, never shipped) |
|---|---|---|
| What qualifies | written **for Jack as a product**, and the operator asked for it by name | anything personal, environment-specific, or credential-bound |
| Current members | `jackdaw`, Squire, SAGE (#147) | the operator's skills and MCP servers |
| Who puts it there | us, in-repo | the operator, by their own hand |

**Not built-in, and not to be ownership-checked as port candidates:** `ntfy-notify`,
`unifi-udm-edit`, `owasp-top10`, `shodan-*`, `burp-*`, `ai-colleague`, and the official
marketplace. #157 previously listed `ai-colleague` and the official marketplace as needing "the
same ownership/licence check" — that item is **struck**: the question is not whether we *may*
ship them, it is that we are **not shipping** them regardless of the answer. Licence does not
decide this; scope does.

Several of these are credential-bound (`ntfy-notify` carries push credentials, `shodan-*` and
`burp-*` carry API keys, `unifi-udm-edit` reaches the operator's own network). A built-in that
expects a personal credential is a defect even when the licence permits it.

**Squire stays built-in**, and the reason matters so it does not get "tidied away": it is in
scope because the operator asked for it by name as one of Jack's own MCPs
(*"developed/added by us not official claude, so we can use freely"*, 2026-10-13) and it is theirs
under Apache-2.0 — **not** because it was found installed in `~/.claude-local`. Presence in
claude-local is not an argument for shipping anything.

### Consequence for the clean break

Reinforces it: nothing migrates, nothing auto-copies, **and** nothing gets bundled instead. If
the operator wants a personal skill available to Jack they place it in `~/.jack/skills/`
themselves. Jack ships no mechanism that reaches into `~/.claude-local` to do it for them.

**Status: RULED.** #157 amended; the ai-colleague/marketplace ownership-check item struck as out
of scope rather than answered.

---

## 2026-10-13 — The claude-local inventory, ruled: four calls plus herdr-web parity

**RULED by the operator, 2026-10-13**, on `docs/claude-local-inventory.md` (`a036351`):
*"yes add SubagentStart, task board is CORE, ship board/team/peers also yes on vendor command
worth a clean-room rebuild... takeover and herdr-browser are also nice to have, since jack must
also have the same herdr-web features we built for claude-local"*.

| # | Question | Ruling |
|---|---|---|
| 1 | `SubagentStart`, the one hook event of claude-local's 10 that Jack lacks | **ADD** — full 10/10 parity |
| 2 | Task board (`tasks/<uuid>/`), absent from Jack entirely | **CORE** |
| 3 | Which of the 8 ours-licensed bundled skills ship | **`board`, `team`, `peers` ship**; **`takeover`, `herdr-browser` nice-to-have**; `open-brain`/`openBrainUrl` fold into #147; `scaffold` still unexamined |
| 4 | Vendor-derived commands worth a clean-room rebuild | **YES** |

### On #4, the supervisor's reading, stated so it can be cut

The operator said yes without naming a subset. I am taking it as approval of the four I proposed
— **`remember`, `verify`, `orchestrate`, `loop`** — each **gated on its own provenance row citing
an execution of the reference, never its source**. If a narrower set was meant, cutting from this
list costs nothing; nothing has been built. The other 14 vendor-derived commands are **not**
approved by this ruling.

### The new requirement: herdr-web feature parity

*"jack must also have the same herdr-web features we built for claude-local"*. This promotes herdr
integration from the two nice-to-have skills to a **requirement on Jack**, and it is cross-repo:
the work is partly in Jack and partly in `herdr-web` (public, `ihubanov/herdr-web`).

claude-local's own herdr surface is **4 files, 1439 lines**, all confirmed in the live fork diff,
so **all of it is ours and free to use**: `src/server/herdr/{herdrProtocol,herdrTuiPane,herdrUi,herdrUiCore}.ts`.

Where `herdr-web` special-cases claude-local today — the measured parity list:

| Location | What | Jack's need |
|---|---|---|
| `src/server/transcript.ts:38-47` | `TRANSCRIPT_ROOTS` = `CLAUDE_CONFIG_DIR`, `~/.claude`, `~/.claude-local`, each `+/projects` | **must include `~/.jack`** |
| `src/server/bridge.ts:289` | registration envelope, which claude-local advertises | Jack must advertise it |
| `src/server/bridge.ts:635` | ctrl+a handling — claude-local's Ink input does not honour it | Jack's TUI needs its own entry |
| `src/server/send-queue.ts:198` | bracketed-paste swallow workaround for the Ink prompt | Jack's composer needs its own |
| `src/web/app.js:1256` | `pane.list`'s `agent_session` is never set by claude-local | Jack should set it |
| `src/server/fleet.ts:124` | `GENERIC_TITLES` — **not** an allowlist, cosmetic only | add `"jack"` |

### A SEQUENCING HAZARD this exposes, which nothing had caught

`TRANSCRIPT_ROOTS` is built from `~/.claude-local/projects`. The clean break (#153) moves Jack's
transcripts to `~/.jack/projects`. **The moment #153 lands, herdr-web stops finding Jack session
transcripts** — the fleet's own visibility into Jack regresses as a direct consequence of a change
being made for correctness.

This is not a blocker and must not be used as one: `transcript.ts:39` honours
`HERDR_WEB_TRANSCRIPT_ROOTS`, so the gap can be bridged by configuration the same day. But it must
be handled **in the same change window as #153**, not discovered afterwards. #153 does not depend
on herdr-web; herdr-web depends on #153.

Also unverified and not to be assumed: `transcript.ts` has a `SKIP` set of "Claude Code
bookkeeping" record types. Whether Jack's transcript record types (e.g. the `queue-operation`
entries it writes) are parsed or skipped correctly by herdr-web **has not been measured**.

### Corrections to the inventory this ruling was made on

Two readings in my own measurement were wrong and are fixed here rather than left to mislead:
`fleet.ts:124` is `GENERIC_TITLES`, cosmetic, **not** an agent-kind allowlist as I first read it;
and the `herdr-web-jack` checkout is a clone on branch `jack/picker` carrying
terminal fixes, with **nothing jack-aware in `src`** — it is not prior art for this work.
`jack-herdr-web.sh`, which an earlier note recorded as the durable allowlist shape, **does not
exist** anywhere on this machine.

**Status: RULED.** `docs/claude-local-inventory.md` moves to RULED. Issues to be created and
sequenced by jack-architect; the herdr-web parity work is cross-repo and needs its own issue
against `ihubanov/herdr-web` as well as Jack-side work.

---

## 2026-10-13 — TUI mouse parity is CORE; the border fix ships ahead of it

**RULED by the operator, 2026-10-13**: *"The TUI needs to implement the complete mouse
functionality from claude-local as well.. because right now it's selecting also the frame `|`"*.

Filed as **#173**. This adds mouse support to the declared surface, where it was previously
absent from `docs/surface-scope.md` altogether — neither CORE nor non-goal, simply unconsidered.

### Two pieces of work, in this order, and the order is the ruling's substance

**1. The border fix — ships first, on its own.** `crates/jack-tui/src/tui.rs:237` uses
`Block::bordered()`, which draws all four sides, so every transcript row is flanked by `│` cells
and a drag copies them. The reference **never boxes selectable content**: `src/screens/REPL.tsx`
uses `borderStyle` exactly twice and both are a **top rule only**
(`borderBottom={false} borderLeft={false} borderRight={false}`), with chrome additionally marked
`noSelect={true}`. Bordered boxes are retained for **dialogs**, so `tui.rs:295`'s bordered
permission modal matches the reference and is **not** part of the bug.

**2. SGR mouse tracking — clean-room, after.** DEC 1000/1002/1006, wheel scroll, a disable
opt-out, a clicks-ignored/wheel-still-works mode, and the `tmux -CC` auto-disable.

### Why the order is not a preference

Enabling DEC 1000/1002 makes the **application** the consumer of mouse events, which takes native
drag-selection away from the terminal. claude-local's `src/utils/fullscreen.ts` carries escape
hatches for precisely this conflict — a disable-mouse env var, a separate clicks-disabled mode,
and an auto-disable under `tmux -CC` where alt-screen plus mouse tracking is *unrecoverable*
(double-click corrupts terminal state, the wheel is dead).

So landing mouse capture before or without the border fix would make the reported symptom **worse**.
The border fix is one line, is the actual complaint, and is correct regardless of what happens to
mouse capture. It must not be bundled into the mouse work.

### Licence and naming

`src/utils/fullscreen.ts` (203 lines) is **VENDOR-DERIVED** — present in the fork-import commit
`e68bd97`, verified against the live diff. **Clean-room only**: reimplement from observed
behaviour with a provenance row citing an **execution** of the reference, never its source.
Env vars are `JACK_*` — `JACK_DISABLE_MOUSE`, never `CLAUDE_CODE_DISABLE_MOUSE`.

Jack has **zero** mouse handling today (`grep -i mouse crates/jack-tui/src` → 0 hits) and does not
enter the alternate screen, so this is new construction rather than a repair.

### Carried into #173 as an open question, not an assumption

The installed `0.2.0` re-verification failed `the composer prompt is drawn` and `the cursor is
parked in the composer` (5/7) while the same checks passed 7/7 against the CI artifact, with the
`❯` rendering **below** the frame. That looks like pty geometry in the second run rather than a
regression, but it is **untested**. jack-tui is to determine which it is and say so plainly; if it
is a real regression it outranks the border fix.

**Status: RULED.** #173 dispatched to jack-tui.

---

## 2026-10-13 — The lead's voice is a product requirement, not a style preference

> *"Also lead must be clear short and simple in it's communication with the user"*

Said after the operator twice rejected long answers in this session: *"man wtf is this book you are
writing me... Can you fucking be simple and short please!!!"* and *"Man what's not delivered
yet?!?!? WHY!??!!?"* — the second being a long report that buried the one fact he was asking for.

### The ruling

The free lead (#180, plan §0 `:49`) has a **communication contract**, alongside its scheduling
contract. The lead keeps an uninterrupted conversation with the user, and that conversation must be
**clear, short and simple**. A lead that stays responsive but answers in reports has not delivered
the property — it has moved the blocking from the agent loop into the user's reading.

### What this means concretely, for Jack

1. **The lead answers the question that was asked**, then stops. Status questions get a handful of
   lines, not sections.
2. **A teammate's report is folded in, not forwarded.** Plan `:51` already says the lead "folds in
   only what a teammate chooses to report"; this ruling adds that the fold is a **summary**, not a
   relay. Sub-agent output must not reach the user at its original length.
3. **Evidence on request, not by default.** The lead still measures before it speaks — this does not
   relax grading on artifacts — but the measurement belongs in the log, and the conclusion in the
   reply. Citations (`file:line`, pipeline ids, shas) appear when the user asks for proof or when a
   claim would otherwise be unfalsifiable.
4. **Scope-at-completion survives this.** Naming what is still uncovered in the same message as
   "done" is a correctness rule, not verbosity, and stays. One line is enough.

### Acceptance

This is testable and must not be left to taste: a conformance or gate check on lead output length
and shape for a status-class turn. Added to **#180** as an acceptance criterion so the free lead
cannot be called delivered while the lead writes reports.

### Non-coverage

Nothing here constrains the **log**. `ops/shift-log.md` and provenance rows stay long and complete;
they are the place the detail goes so the reply does not have to carry it. This ruling also does not
change role-session-to-supervisor briefs, which are machine-to-machine and stay explicit.

**Status: RULED.** Recorded against #180.

---

## 2026-10-13 — SAGE is the single task store, and a done task is never deleted

> *"If sage will handle all I don't want two things doing same... plus deleting task done, removes
> all traces from this was was ever being done... that's why sage doesn't 'forget' these shits..."*

### The ruling

1. **One store: SAGE.** The task board is SAGE-backed. There is no second store doing the same job.
2. **Tasks are never deleted.** A finished task moves by **status**, never by removal. The record
   that a thing was once planned, claimed, worked and finished is the point of the board, not
   residue to be cleaned up. SAGE's refusal to forget is a **designed property**, not a gap.

### This corrects an argument I made

Asked whether disk was needed at all when SAGE already holds the board, I gave four reasons. The
first was *"SAGE can't delete — `TaskRequest` has no delete surface, so finished tasks accumulate
forever."* That reads the absence of delete as a defect. It is the opposite: the accumulation **is
the audit trail**, and `TaskRequest`'s `status` field is the whole mechanism. Argument withdrawn.

The offline/local-first reason was already withdrawn earlier — SAGE runs on localhost, so "HTTP
node" was misleading. Of the four, the two that survive are narrower than I made them sound:

- **Indeterminate writes are real** (`submit task outcome indeterminate (tx … may still commit): do
  not resubmit; reconcile by tx_hash`, hit twice in the fleet on 2026-10-13). This is an
  **idempotency** problem, handled by `TaskRequest.idempotency_key`, **not** a reason for a second
  board. Reconcile against SAGE; never write a competing record.
- **Identities are approval-gated** (plan `:609`). That is a reason for the **transport** to fall
  back to local peering, which the plan already specifies. It is not a reason for the **store** to
  fork.

### Consequence for #175 / !260 — must be re-aimed before merge

`!260` builds a `jack-tasks` crate writing `<config-home>/tasks/<id>/` as a store. Under this
ruling that is the second thing doing the same job. Re-aim it:

- **SAGE is authoritative.** Reference parity may keep the *surface* (the CLI shape, `--dump-*`
  accounting), but the *record* lives in SAGE.
- Any local files are a **pending-write journal or cache only**: reconstructible from SAGE, never
  authoritative, and never the thing a reader consults for truth. If a local file can disagree with
  SAGE and win, it is a second store and is wrong.
- **No delete path anywhere.** Status transitions only.

**#140 is now a hard prerequisite for #175, not a sibling** — the board cannot be SAGE-backed while
`sage_task`/`sage_backlog` are refused at `jack-cli/src/sage.rs:128` and unadvertised.

### Non-coverage

Whether the reference's on-disk `tasks/<uuid>/` shape must still be reproduced for conformance
parity at all — as opposed to dropped — is **not settled here**. jack-core is to state which it
chose and why in the MR, and the choice must not create a second authoritative store either way.

**Status: RULED.** Recorded against #175, #180 and #140.

## 2026-10-14 — Jack's face: "more hacky look and feel"

**Operator, verbatim:** *"Make jack more hacky look and feel"*

That is the whole instruction, and it is a **direction, not a spec**. It is recorded here so no
role session re-opens the question of *whether* Jack should have its own visual identity — it
should, and that is the operator's call, already made.

**What is NOT his.** Every concrete choice — palette, status-line contents, banner size, how a tool
call is laid out — is the supervisor's proposal, written up in #190, and may be argued with freely.
Nothing in #190's detail may be cited as an operator ruling. If a specific needs his word, the
answer is **AWAITING OPERATOR**, not a guess.

**Open and unasked:** whether he wants a theme *switch* or one opinionated default. Not asked, not
decided, do not pick it for him.

**Constraints that outrank the look.** These are prior rulings and the look does not get to break
them:

- Selection must keep working (#173). A frame that breaks drag-selection is a regression, not a
  style, and `JACK_DISABLE_MOUSE` stays mandatory.
- No vendor voice, no vendor names (#146, #154). This is Jack's face, not an imitation of another
  tool's — do not copy a banner, spinner vocabulary or status-line layout.
- Never render a secret. The endpoint **host** may appear; tokens and keys may not, anywhere,
  including debug paths.
- The lead stays **clear, short and simple** (ruling `486339a`). The UI must not become where
  padding goes.
- Correctness before cosmetics: #186 (the renderer drops the rest of a turn after a tool call) and
  #189 (no markdown rendering; collapsed newlines) land **before** #190.

**Status: RULED** on the direction. Recorded against #190; #186 and #189 are its prerequisites.

## 2026-10-14 — The M8 evidence syncs by GENERATION, and the live-turn gate stays internal-only

**Asked:** whether the #97 clean-container gate should become fully automatic in CI — which needed
the GitLab runner allowed through to the model endpoint, since the gate's A5 assertion makes one
real turn and the runner gets `403` where the laptop gets `200`.

**RULED — the six-field sync, not full automation.** In his words: *"the six-field sync sounds most
appropriate to me... this CI won't pass on GitHub for example..."*

So:

- **`docs/gates/m8-clean-container-gate.evidence` is a GENERATED file.** The six values derivable
  from the pipeline that built the artifact — `gate_sha`, `artifact`, `artifact_sha256`,
  `artifact_source_sha`, `container_image`, `gate_runner_sha` — are regenerated and drift-checked
  against that artifact, so they can never disagree with what shipped. It is not hand-edited. This
  is the same rule already in force for the provenance rollups and `Cargo.lock`.
- **`nonce` and the A5 verdict stay a manual re-run.** A gate whose job is to prove a real turn
  happened must not be synthesisable from git metadata.
- **No allowlist entry on the gateway.** The runner is not being let through, and nobody is to ask
  for it as part of this work.

**His reason is the load-bearing part, and it outranks the convenience:** a gate that depends on a
reachable model endpoint cannot pass anywhere that has no endpoint. The repo is intended for
publication, so a check a public mirror or a contributor's fork can never satisfy is not a check —
it is a wall for everyone outside this network. The portable half must be the half that gates.

**What this does NOT license:** the live-turn gate is not being weakened or dropped. A0 already
hard-FAILS when the endpoint is unset or unreachable rather than skipping quietly (#106), and that
stays — an absent endpoint must never read as a pass. The gate remains the internal release check,
run by hand, and it must be documented as requiring an endpoint so nobody outside mistakes its
absence for a defect.

### Corrections to the count in this ruling

One figure above is stale and is corrected here rather than rewritten, so the record of what was
decided — and when — stays intact. **`container_image` is NOT derivable, so the number is FIVE, not
six.** At the time of this ruling it was believed derivable from the pipeline that built the
artifact; it cannot be, because the only image name the drift job can see is the runner's
`DEFAULT_IMAGE`, a mutable TAG that can never equal the resolved digest while `image_digest()` needs
an engine the drift job does not have. It therefore joins `nonce` as a MEASURED (manual) field:
**five generated + two manual** (#198 flaw 3; `ops/m8-evidence-generate.py:2`, `:4-5`, `:32` all say
five).

The sixth field named above, `container_image`, is still required in the file — it is just measured
by the A5 gate rather than derived from git, exactly like `nonce`. Nothing else in this ruling
changes: the portable half still gates, A0 still hard-fails on an absent endpoint, and the live-turn
gate stays internal-only.

**Status: RULED.** Recorded against #198; #196 and #197 remain prerequisites — they are the
deadlock, and generation prevents staleness arising without unlocking it once it exists.

## 2026-10-14 — SAGE ports are SELECTED FREE at start, not moved to different constants

**Asked:** nothing. The supervisor had already issued an instruction on #195 — *move both CometBFT
ports off SAGE's defaults* — and the operator read it and replaced it unprompted:

> *"Also can we have some sort of free port select for SAGE?"*

**Status: RULED, and it supersedes the supervisor's instruction.** It is recorded here because it
overrode a decision already given to a role session, and because the reasoning generalises well
beyond ports.

**Why his direction is better, stated plainly so nobody re-derives the worse one.** "Move the ports
off the defaults" swaps one set of hardcoded numbers for another. It fixes the one collision that was
observed and leaves the class intact: the next tool on the host picks the new pair, or SAGE changes
its defaults, and Jack breaks again in exactly the same way. An invariant of the form *"our constants
happen not to clash with theirs"* degrades the moment the environment changes, and it degrades
**silently** — which is precisely how #195 arose. REST was asserted not to be claude-local's port;
the CometBFT pair was never checked, and Jack's RPC had been set to another node's P2P port.

A port chosen **because it was observed free** cannot be a port something else holds, by
construction. That is a different kind of claim from a lucky constant, and it is the kind that
survives a changing host.

**What this licensed, as built in !280:** all four ports (REST, TLS, CMT RPC, CMT P2P) selected by
binding port 0 and releasing; mutual distinctness by construction, each selection told what is
already taken; discovery from the node's **own sentinel** rather than a constant, so the address is
Jack's by construction and not by two numbers agreeing; a fixed-port override kept for anyone with
firewall rules, and an explicitly-set override **verified free** so a held one fails loudly instead
of being silently reused; the probe-to-bind race handled by bounded retry with a **named** error
(#195.4) rather than a 30-second timeout that hides the cause.

**What it did NOT license:** relaxing the foreign-brain refusal. `node_is_jacks()` still requires a
live sentinel pid **and** a live port — dynamic selection is not a reason to accept "something is
answering". The gate's assertion changes shape with the design: from *"Jack's port is not
claude-local's"* (true for the port that was checked) to *"every port was verified free at
selection, the four are distinct, and none fell back to a hardcoded value"*, negative-controlled by
injecting an occupied port.

**The general rule, for the next time this shape appears:** prefer an invariant that holds by
construction over one that holds by coincidence, and treat "these numbers happen not to clash" as an
unverified assumption wearing a constant's clothing.

## 2026-10-14 — ONE opinionated default theme, not a theme switch

**Asked:** the supervisor put it to him directly, having recorded it as unasked since #190 was
filed:

> *"Still your call, and I'm not guessing it: theme switch, or one opinionated default?"*

**His answer, in full:**

> *"one opinionated default"*

**Status: RULED.** There is **no theme switch, no theme config key, no `--theme` flag, and no
palette table.** Jack ships one look and that look is a decision, not a preference the user is
asked to make.

**What this settles, so nobody re-opens it:** a theme system is the kind of feature that looks free
and is not. It doubles every visual assertion (each gate must now hold under N palettes or quietly
cover only one), it turns every colour into a lookup that can be misconfigured, and it answers a
question the operator did not ask. He asked for the UI to look good and be intuitive — a switch
does neither, it delegates both back to him.

**It does NOT license shipping something arbitrary.** One default means the single look carries the
whole burden of being right, which is a higher bar than a switch, not a lower one. Two constraints
follow and both are already pinned elsewhere:

- **Legibility is not optional.** The one theme must be readable on a light terminal and a dark one,
  because the user's terminal background is not ours to choose and there is now no second theme to
  escape to. Respecting the terminal's own default background — rather than painting our own — is
  the cheap way to get this right; a palette that assumes dark is a palette that is wrong half the
  time.
- **Parity first, style second.** The observed reference main screen
  (`conformance/fixtures/tui/pty/main-ui.txt`) is the oracle for *structure* and *affordances* —
  state shown beside the command that changes it, an empty state that teaches, the composer bounded
  by rules above and below. The operator's "hacky" look is a separate axis applied **on top of**
  that, and the provenance fragment must say which of the two any given choice came from.

**Sequencing unchanged:** #190 stays behind #200. Theming a layout that is about to change produces
a prettier version of the wrong screen.

---

## The three operator specs are followed closely — 2026-10-17

> *"Man I provided you 3 files... AGENTIC_HARNESS_SPEC.md, HARNESS_AGENT_PROMPTS.md, TUI_ARCHITECTURE_SPEC.md — I want them closely followed please! Use as much as possible out of them!"*
>
> *"I already provided you prompts to use for the fleet..."*

**Status: RULED.** `docs/AGENTIC_HARNESS_SPEC.md`, `docs/HARNESS_AGENT_PROMPTS.md` and `docs/TUI_ARCHITECTURE_SPEC.md` are the operator's own specifications and the primary source for what Jack builds.

- **Prompts:** the text in `HARNESS_AGENT_PROMPTS.md` is used **verbatim**. Only the spec's own `{{PLACEHOLDERS}}` are substituted. A golden test pins every fenced block in the assembled prompt. Paraphrases already on main are replaced (#230).
- **TUI:** the layout, components, affordances and behaviours in `TUI_ARCHITECTURE_SPEC.md` are built as written. The "hacky" look is a style applied to that structure, not a replacement for it.
- **Harness:** the behaviours in `AGENTIC_HARNESS_SPEC.md` are built as written, with one earlier ruling kept: dynamic memories replaces conversation compaction (M13).
- **Deviations:** any departure needs a written reason in the matching register row (`docs/harness-implementation-plan.md`, `docs/tui-implementation-plan.md`, `docs/prompt-assembly-plan.md`). An unexplained deviation is a defect. Where a spec and an earlier convention in this repo disagree, the spec wins and the conflict is noted in the register. *(This last sentence is the supervisor's reading of "closely followed", not the operator's words.)*

---

## Two spec-vs-code questions settled — 2026-10-21

Relayed by the supervisor. The operator's words:

> *"1. no cut but full sounds better to me... why cutting it?"*
> *"2. One key per user"*

**Status: RULED.**

- **#258: mid-turn peek (AGENTIC_HARNESS_SPEC.md §4.7).** The queued user prompt is folded into the turn **whole, never truncated**, and is deduped once per run (the #252 fix). The spec text "truncated to 2,000 chars, once per turn" is amended to match. The operator questioned the cut itself, so no character cap is added back.
- **SAGE setup §5 assertion 4: keys.** **One signing key per user** (this restates the 2026-10-18 ruling, #238). Sessions are told apart only by their minted registration, and concurrent writes are serialized. The assertion is rewritten to say that; per-session keys are not a goal.

---

## Tasks live in Jack's own store; the SAGE judge goes on for everything else — 2026-11-02

**Status: RULED (#436).**

- **Jack keeps its tasks in its own store, not SAGE memory.** SAGE's managed judge judges every
  memory domain, and a task submitted through `POST /v1/memory/submit` is judged like any other
  memory. Keeping tasks local removes them from the judge's input, so the judge can be default-on
  for the rest (`docs/spec/core/task-board.md` §1, `docs/spec/sage/sage-client.md` §5.1).
- **Jack stops writing lifecycle noise.** `"Turn ended (…)"` observations and the session-end
  lifecycle observation are dropped **before** the submit, mirroring SAGE's own
  `isLowValueObservation` (`docs/spec/sage/sage-client.md` §5.2).
- **The client surface and the never-delete rule stand.** `sage_backlog`/`sage_task` keep their
  names, schemas, ids and status words; a task moves by status and is never deleted.
