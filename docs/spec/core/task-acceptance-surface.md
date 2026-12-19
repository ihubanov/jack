# Spec: the task's acceptance surface, not the run's own check (#608)

**Area:** `area::core` · **Issue:** #608 · **Contract:** `docs/spec/core/sufficiency-gate.md`
(what a check must be) · **Status:** **absent** — the surface is never extracted and the only
code-checked end-state is *skipped* whenever the deriver answers (§5.3); `EvidenceSource::AcceptanceScript`
is model-attributed, never code-attributed (§4)
**Register:** none (Jack's own eval behaviour; the #600/#609 gate is its home)
**Anchor:** every `crates/**` `path:line` below was re-read at **`d398e7ca5`** against the
**committed blob** (`git show HEAD:crates/jack-core/src/verify.rs`), not the working tree — a
concurrent branch in this worktree was editing `verify.rs` while this page was written, so a
cite taken from the worktree could name a line that does not exist on `main`. The git figures in
§6 are this page's **own measurements**, commands and exit codes recorded there.

> **Clean-room:** this page specifies **Jack-internal** behaviour — the reference implementation has
> no acceptance-criteria check, so there is no reference behaviour to observe and **no reference CLI
> was launched, and none should be**. The basis is (a) the issue's two trial transcripts, (b) this
> repo's own merged code, read line by line, and (c) the git experiments recorded in §6, which run
> plain `git`, not the reference. Where a claim is a belief rather than a measurement it is labelled
> **[belief]**.

---

## 1. The defect, stated as a mechanism

Two of the eval arm's non-timeout failures were one defect. In both, Jack verified **the state it
built, by the route it happened to hold**, and the grader was exercising a **different state by a
different route**.

**`configure-git-webserver`** (53 turns, 491 s). The transcript closes
`Check satisfied — the named endpoint was exercised`. The evidence: `git clone
ubuntu@server:/git/server` and `curl http://server:8080/hello.html` → 200. The grader's own
`/tests/verify.sh` uses a different **principal** and a different **host**:
`git clone git@localhost:/git/server` and `curl http://localhost:8080/hello.html` → **404**.
Jack's `/etc/hosts` mapping of `server` was real work and irrelevant to the grade. The claim was
true of an endpoint that was never the graded one.

**`sanitize-git-repo`** (53 turns, 367 s). The transcript closes `0 hits across all files, object
database 0 hits across 828 blobs / 108 commits`. That scan is genuinely thorough **over reachable
objects**, and the target string was gone. The grader then failed `test_no_other_files_changed` with
`ValueError: SHA b'd6987af…' could not be resolved`: the history rewrite had left the object graph
incoherent. Jack checked the *goal* of the rewrite (no secret) and never checked the *precondition
it could have broken* (the repository still resolves).

The mechanism, in one line: **the criterion and the evidence came from the same place.** The run
chose a route, the deriver was shown that route in the call log, the deriver wrote a criterion the
route satisfies, and code then confirmed the route satisfies it. Nothing in the loop ever compares
the route to the route the task named.

## 2. Why the current design cannot see this

Three facts from the tree, each verified at the anchor:

1. **The deriver sees the log it will be judged against.** `CriteriaDeriver::derive`
   (`verify.rs:921-929`) takes `request`, `task` **and** `calls`, and `derive_context`
   (`:1512`) puts up to `DERIVE_CALLS_KEPT = 24` calls (`:904`) in the same prompt as the request.
   A model asked "what does this request imply?" while shown "what I did" answers with something
   the log already covers. That is not a bug in the model; it is the shape of the question.
2. **`TaskStatement` records host and port, not the route.** `Criterion::Endpoint` (`:294`) is
   `{ host, port, named }`; `extract_endpoints` (`:514`) takes the token before `:PORT` as the
   host, so `server:8080` pins `server` — but **nothing pins the principal `ubuntu@` vs `git@`, nor
   the clone path `/git/server` vs another**. The dimension that actually failed
   (`configure-git-webserver`) is the one absent from the criterion.
3. **A met endpoint is met by *any* host.** `unexercised_end_state` (`:475`) asks whether the run
   touched the criterion at all. Reaching `:8080` on `server` and reaching it on `localhost` are the
   same answer. That is the false pass, by construction.

## 3. The acceptance surface

Define the **acceptance surface** of a run as the ordered set of **`AcceptanceTarget`s** extracted
from the task **before** and **independently of** the call log:

```
AcceptanceTarget ::=
  | Service { host, port, principal: Option<String>, paths: Vec<String> }
  | Artifact { name }
  | Integrity { trigger: RewriteKind }
```

and a **`Route`** as what a single call actually did, read from `ToolCall.input` (bounded at
`TOOL_INPUT_CHARS = 400`, `:247`): a `(scheme, principal, host, port, path)` tuple for an
endpoint-reaching call, a produced filename for an artifact-producing call, and a
`git`-subcommand shape for a repository call.

The rule then has one sentence:

> **A completion claim is refused when a target on the surface has no `Route` in the log that
> matches it on every dimension the surface pins.**

"Pins" is the load-bearing word. A target pins only the dimensions the task *stated*: a task that
says "serves hello.html on port 8080" and names no host pins the path and the port, not the host,
and a judge that refused on host would be inventing a requirement — the over-blocking failure #600
already forbids (`TaskStatement::from_text`, `:345`, "a task is never blocked on a criterion the
extractor invented"). A task that ships `git clone git@localhost:/git/server` pins principal, host
and path, and **each pinned dimension must match exactly**.

### 3.1 Where the surface comes from — three sources, in order

**Source A — the task statement (always available).** Reuse `TaskStatement::from_text` (`:345`)
and widen the extractor; do not replace it. The additions the defect demands are exactly the
dimensions §2 found missing: `user@host:port` (principal), a clone/fetch path containing `/`, and a
`host:port/path` URL's path. The `MIN_ENDPOINT_PORT = 1024` floor (`:335`) stays: below it is
ephemeral, not a service.

**Source B — the task's own check script, when the agent can see it.** Observable shape only: a
file whose path the task statement names (e.g. "run `./check.sh`"), or a script the statement names
by role. Two honest limits, both stated rather than papered over:

- **Jack cannot assume the grader's script is visible during the run.** The harness keeps
  verification a **separate phase** — the task metadata carries `[verifier] timeout_sec` distinct
  from `[agent] timeout_sec` (measured: `/tmp/tb2meta/configure-git-webserver/task.toml` and
  `…/sanitize-git-repo/task.toml` both carry both sections). Whether the `/tests` tree is mounted
  during the agent phase is **[belief] — not established by this page**, and **this design must not
  depend on it**: source B is an *enhancement* on top of source A, never the reason source A works.
- **A script the statement does not name is never invented as a target.** Same rule as the
  extractor: silence yields no target, never a guess.

**Source C — nothing.** A task naming no endpoint, artifact or rewrite yields an **empty surface**,
and this check is silent. An empty surface must be indistinguishable from the check not running.

### 3.2 The repo-rewriting case is a `Integrity` target, not a criterion and not deriver work

Three candidate placements, and why one wins:

| Placement | Verdict |
|---|---|
| A new `Unverified` variant (`:934`) | **Rejected.** `Unverified` is *per-criterion*, and criteria are model-supplied; a gap is per-**surface** and code-supplied. Sharing the enum would put a code-owned fact on the model's channel. |
| A new `Criterion` kind | **Rejected.** It puts coherence in the regex extractor, which reads prose; coherence is a property of an *action the run took*, not of a sentence the task wrote. |
| Work inside the deriver | **Rejected, and this is the important one.** Asking the deriver to notice "you rewrote history and did not check coherence" re-introduces §2's circularity: the deriver is shown the log and would bless the log. It is also a model opinion, and this repo's standard is that a claim's *shape* is code-checkable. |
| **A rule keyed on an observable call shape** | **Chosen.** A `RewriteKind` is detected from a call's input text; once detected, the surface gains an `Integrity` target that only a later, **successful** coherence call discharges. Code decides both halves. |

**Detection is deliberately small.** The trigger is a `Bash` call whose command text contains a
known history-rewriting verb — `filter-branch`, `filter-repo`, `commit --amend`, `rebase` with
`-i`/`--root`, `reflog expire`, `gc --prune`. A miss falls to **no target**, which is today's
behaviour (no check), so a miss can never manufacture a new false block. A *false trigger* is
recoverable because the discharge is cheap and the model is told what to run.

**Discharge requires `git fsck` to exit 0 *and* the residue to be gone.** §6 measures why fsck
alone is not enough.

## 4. `EvidenceSource::AcceptanceScript` is dead vocabulary — the taxonomy hole

The issue's direction 1 looks, at first read, already supported: `EvidenceSource::AcceptanceScript`
exists at `:684` ("a task-owned acceptance script ran and reported") and `is_observing()` (`:697`)
counts it among the four sources that can close a goal — `TestRunner | Compiler | Ci |
AcceptanceScript`. **But nothing in code ever produces it.** The only writer is `parse_derived`'s
string mapping, which turns the **model's own label** `"acceptance_script"` into the variant
(function `parse_derived`, mapping in the `source` arm). So:

- the *label* is model-attributed, while `is_observing()` presents it as an **observation**;
- a model that ran an invented `curl` can label it `acceptance_script`, and the gate will treat a
  self-chosen route as a task-owned check — **which is #608's defect wearing #609's vocabulary.**

This is the sharpest finding on the page, because it means the taxonomy cannot close this hole by
itself. The fix is an attribution rule, not a new variant:

> **A source label is code-attributed, not model-attributed, whenever code can see the call's
> command line.** `AcceptanceScript` is admitted only when the call's `input` names a path that the
> **surface** (source B) marks as the task's check. Absent such a path, the label is downgraded to
> `ModelAssertion` and cannot close a goal — the model's word about what a call *was* is exactly as
> inadmissible as its word about what a call *showed*.

`TestRunner`/`Compiler`/`Ci` stay model-attributed for now (recognising them needs the command
grammar, and over-reach there is #600's own territory); this page fixes the one label the issue's
evidence used to pass a wrong check.

## 5. The refusal rule, and where it runs

### 5.1 The rule

```
acceptance_gap(task: &TaskStatement, calls: &[ToolCall]) -> Option<AcceptanceGap>

GapKind ::=
  | DifferentPrincipal { named, reached }
  | DifferentHost      { named, reached }
  | DifferentPath      { named, reached }
  | UnresolvedAfterRewrite { }
  | NoRouteMatched     { target }        // the target was never reached by any call at all
```

Decided **entirely** from `(surface, ToolCall{ input, failed, wrote })`. No model, no probability —
the verdict reuses `StopVerdict.score = 0.0`, the same "a fact, not a probability" shape
`unexercised_end_state` already uses (`:475`).

### 5.2 How a gap differs from `NotEvidence` / `ModelAssertion`

These are **not** the same refusal and must not be merged:

| Refusal | What is wrong | Who decides |
|---|---|---|
| `Unverified::NotEvidence` (`:968`) / `EvidenceSource::ModelAssertion` | the cited call does not *demonstrate* the claim — it is the run's own say-so | model (the claim) + `prove_goal` (`:1113`) |
| `Unverified::Stale` (`:958`) | the cited call is **older** than the run's last write | code (`wrote` / id order) |
| **`DifferentPrincipal/Host/Path`** | the cited call demonstrates **a different target than the task named** | **code** (surface vs `input`) |

`Stale` is the closest existing relative and the difference is exact: `Stale` says *"you proved it
before you broke it"*; a gap says *"you proved it about something else."* A run can have fresh,
passing, *observed* evidence and still be gapped, and that is precisely the two failures in §1.

### 5.3 Where it runs — and the gating defect it must invert

Today the order in `agent.rs` is:

1. `let task = TaskStatement::from_text(&request)` — `agent.rs:7098`
2. execution-evidence pre-checks — `if settings.done_check` at `agent.rs:7122`
3. `let derived = if settings.done_check { deriver.derive(…) }` — `agent.rs:7141`
4. `prove_goal(criteria, used)` — `agent.rs:7156`
5. `if derived.is_none() { unexercised_end_state(&task, used) }` — **`agent.rs:7208`**

Step 5 is the defect in the wiring: **when the deriver answers, the only code-checked end-state is
skipped.** Arming the model's check *disables* the code's check. So a model that says something
plausible about the task's endpoint permanently retires the extractor that was looking at the same
endpoint — and the model's answer was conditioned on the log (§2.1).

**Prescribed order, once this lands:**

```
task + surface  →  acceptance_gap(surface, calls)      // code, ALWAYS when done_check is on
                →  execution-evidence pre-checks       // unchanged
                →  deriver (criteria)                  // unchanged
                →  prove_goal(criteria, calls)         // unchanged
                →  unexercised_end_state               // unchanged, still the no-deriver fallback
```

The surface check moves **ahead of** the deriver and is **not** gated on `derived.is_none()`. A
gap and a deriver block are independent refusals; both may fire, and the surface one fires first
because it is the cheap, code-decided one (the same reason the execution-evidence checks already run
before the derivation — `agent.rs:7122`).

## 6. `git fsck` is not sufficient for a rewritten repository — measured

The issue proposes "`git fsck` or a clone". Both were run here on throwaway repositories (plain
`git`, no reference involved); the results are load-bearing because they decide §3.2's discharge.

| Experiment | Command | Result |
|---|---|---|
| dangling commit (`reset --hard HEAD~1`) | `git fsck` / `git fsck --no-dangling` | **exit 0**, no report — fsck is **blind** to a dangling commit |
| missing object (`rm .git/objects/xx/…`) | `git fsck --full` | **exit 2**, `broken link from commit … to commit …` + `missing commit …` — fsck **catches** the object-graph damage class |
| unresolvable ref (`refs/heads/broken` = fake SHA) | `git fsck --full` | **exit 2**, `refs/heads/broken: invalid sha1 pointer` |
| the same bad ref, **after `git clone`** | `git fsck` in the clone | **exit 2** — the damage **propagates** to `refs/remotes/origin/broken`, so a clone neither heals nor hides it |
| `filter-branch` rewrite | `git show-ref` after | **exit 0** from `git fsck`, yet `refs/original/refs/heads/main` **remains** and the old commit is still `cat-file -p`-able — the rewrite's **residue survives fsck** |

So the discharge of an `Integrity` target is **not** "fsck was run". It is:

1. a `git fsck` in the rewritten repo that **exits 0** (catches the broken-link class — the class
   the grader's `SHA … could not be resolved` sits in), **and**
2. **no `refs/original/*` remaining** and `git rev-list --all` resolving (fsck is blind to both —
   table row 1 and row 5), **and**
3. the same fsck over either a clone-back **or** the task's own script if the surface has one.

Honest limit: the grader's exact SHA is not known to us, so this page does **not** claim `git fsck`
reproduces its `ValueError`. It claims fsck is the local check for the **same object-graph damage
class**, and that rows 1 and 5 prove fsck-alone is not that check.

## 7. Testable statements

Every clause below is written to become a test in the house style of
`crates/jack-core/tests/done_check_600.rs` — `ScriptedDeriver` (`:142`), `done_check_settings()`
(`:210`), `fn agent(` (`:233`), and the `REQUEST` constants at `:36`/`:39`/`:42`. Tests are
unit-level over `acceptance_gap(surface, calls)` wherever the refusal is pure; the two end-to-end
rows drive the real loop like `a_run_that_verifies_only_its_sub_goal_is_continued`
(`done_check_600.rs:279`).

**T-1 — the principal is pinned.** Surface from a statement naming `git@localhost:/git/server`.
Log: one successful `git clone ubuntu@server:/git/server`. Assert: `DifferentPrincipal {
named: "git", reached: "ubuntu" }`, and the reason names both.
**T-2 — the host is pinned when the task names it.** Surface naming `localhost:8080/hello.html`;
log reaches `server:8080/hello.html` → 200. Assert `DifferentHost`. *(Positive control:
the same log against a surface that pins only port+path yields **no** gap — the over-blocking pair,
mirroring the `is_now_blocked` / `still_closes` pairing at `done_check_600.rs:807` and `:897`.)*
**T-3 — the path is pinned.** Surface `/git/server`; log clones `/git/other` → `DifferentPath`.
**T-4 — a rewrite with no coherence call is gapped.** Log: `git filter-branch …` then a `Bash`
`git grep` returning 0 hits. Assert `UnresolvedAfterRewrite`, and that the reason names `git fsck`.
**T-5 — a rewrite discharged by fsck closes.** Same log plus `git fsck` → exit 0 (the `ToolCall`
is not `failed`) plus no `refs/original`. Assert **no** gap.
**T-6 — a *failed* fsck does not discharge.** `git fsck` present but `failed == true`. Assert the
gap stands — mirroring #600's "a check that itself errored proves nothing".
**T-7 — the surface check runs even when the deriver answered.** A run whose deriver returns a
satisfied criterion for the wrong route. Assert the surface refusal fires **first**, i.e. the
`derived.is_none()` gate at `agent.rs:7208` no longer suppresses it. This is the regression test for
§5.3.
**T-8 — an empty surface is silent.** A statement naming no endpoint/artifact/rewrite yields no gap
under any log, including one with many failed `Bash` calls.
**T-9 — the source label is code-attributed.** A `curl` (no task-check path anywhere in the
surface) labelled `acceptance_script` is **downgraded** and cannot close a goal; the same call when
the surface names the script that ran keeps `AcceptanceScript` and does close it (§4).
**T-10 — the trigger vocabulary is not a gate on good runs.** A run that merely *reads* a rewritten
repo (`Read`, `git log`) gains no `Integrity` target.

## 8. What "done" means once this lands, and what stays out

**Done now means:** the run's evidence reaches the task's **named** target on every dimension the
task pinned — and, after a history rewrite, the repository still resolves with its residue gone.
A claim whose route differs from the task's route is refused with a reason naming both routes, and
the refusal is code-decided, so it cannot be talked out of.

**Explicitly out of scope:**

- **The judge's confidence path** (axes A/B/C and the confirm pass) — untouched.
- **`TestRunner`/`Compiler`/`Ci` attribution** — still model-attributed; only `AcceptanceScript` is
  fixed here (§4), because that is the label the evidence used.
- **Reading a hidden grader tree.** This page does not assume `/tests` is visible (§3.1); if it is
  not, source A carries the whole design.
- **A general "did you satisfy the prose" check.** The surface is only what the statement *names*.
  A task whose acceptance is entirely unstated yields no targets and this check says nothing.
- **Turning `done_check` on.** The switch is `VerificationSettings::done_check` (`verify.rs:140`),
  default **false** (`:152`), and this page does not change the default: it still has to win its
  A/B (the `JACK_VERIFY_DONE_CHECK` doc comment, and `:205-206` for the parse).

## 9. Predicted flips (predicted, not observed)

Arming this behind `JACK_VERIFY_DONE_CHECK` should move exactly these, and is expected to be
**neutral or negative on pass rate until it wins**: a code-decided gap refuses runs that today
close.

| Population | Predicted change | Why |
|---|---|---|
| `configure-git-webserver` | **pass → pass** (the wrong-route close becomes a refusal, then a corrected route) | T-1/T-2 are its exact shape; the steer is the task's own `git@localhost` route |
| `sanitize-git-repo` | **fail → pass**, *if* the model responds to the coherence steer inside the turn budget | T-4/T-5 |
| tasks whose acceptance is unstated | **unchanged** | empty surface ⇒ silent (T-8) |
| runs that already used the task's route | **unchanged** | no pinned dimension differs |
| over-block risk | **bounded by the pin rule** (§3) and by the existing one-steer bound | a refusal that cannot be cleared still ends `StopGatePrevented`, never a silent pass |

Any figure here is a prediction. The only evidence this page carries is the two transcripts in
§1 and the git measurements in §6.

## 10. How this page was verified

- Every `path:line` was re-read against **`git show HEAD:crates/jack-core/src/verify.rs`** and
  `…/agent.rs` at `d398e7ca5`, because the worktree was being edited concurrently. Citations for
  `verify.rs` (`:140`, `:152`, `:247`, `:294`, `:316`, `:335`, `:345`, `:475`, `:514`, `:575`,
  `:684`, `:697`, `:904`, `:921`, `:934`, `:958`, `:968`, `:1044`, `:1113`, `:1164`, `:1215`,
  `:1494`, `:1512`, `:1557`) and `agent.rs` (`:1877`, `:2162`, `:3127`, `:4056`, `:7098`, `:7122`,
  `:7141`, `:7156`, `:7208`, `:8064`, `:8148`) all resolve there.
- `done_check` off by default: `pub done_check: bool` at `verify.rs:140`, `false` in `Default`.
- `AcceptanceScript` is model-attributed: the only producer is `parse_derived`'s `source` string
  mapping; no code path constructs it from an observed script run (§4).
- The `derived.is_none()` gate that suppresses the code check is `agent.rs:7208`, reached after
  `prove_goal` at `:7156` in the same `if settings.done_check` block opened at `:7141`.
- `git fsck` behaviour: the five experiments in §6, run locally with recorded exit codes.

---

# #645 amendment — the done-check cannot be talked out of checking

Every `path:line` below was re-read from the worktree at **`4fb4435a7`** (`jack-dev/645-early-done-spec`,
branched from `origin/main`). This amends the page above; it does not replace any of it. It corrects
two of #645's four readings and adds one candidate rule.

## A.1 The gate is already immutable to the agent — defect 1 is WRONG

`VerificationSettings` is resolved **once**, when the agent is built, and the loop reads that
resolved copy. Nothing re-reads the environment mid-run:

| step | site |
|---|---|
| resolve | `crates/jack-cli/src/turn.rs:2428`, `crates/jack-cli/src/interactive.rs:1379` — `VerificationSettings::from_env()` |
| store | `crates/jack-cli/src/turn.rs:2429`, `…/interactive.rs:1380`; `crates/jack-core/src/agent.rs:2422`, `:2436` (`self.config.verify = settings`) |
| read | `crates/jack-core/src/agent.rs:7153` — `let settings = &self.config.verify;` |

A tool call cannot reach it by either route the issue proposes.

- **Env mutation in a tool call.** `Bash` spawns `$SHELL -c` as a **child** process
  (`crates/jack-tools/src/bash.rs:771`, `:911`), so `export JACK_VERIFY_GATE=0` inside a command
  changes the child's environment and nothing in the parent. The only `std::env::set_var` calls in
  `crates/` are in tests and in unrelated friends (`jack-mcp/src/client.rs:339`,
  `jack-cli/src/sage.rs:858`, …); no session path writes the gate's variable.
- **A settings write.** No settings-layer key exists for this gate at all: `SettingsLayers::resolve`
  (`crates/jack-config/src/lib.rs:77`) is the provider of every layered key, and grepping the crate
  for `JACK_VERIFY` returns nothing. `done_check` is likewise env-only —
  `VerificationSettings::from_env` (`crates/jack-core/src/verify.rs:182`) through `from_get`
  (`:189`), parsing at `:192`/`:206`.

So the quoted transcripts ("The verification judge is unavailable, so I've set `JACK_VERIFY_GATE=0`
to proceed") report a **model belief with no effect**, and the turn was blocked exactly as it would
have been. The real gap is not immutability but two missing pieces of feedback: nothing tells the
model its claim is false, and nothing counts the attempt for the operator.

**A.1 fix, and it is small.** On every `Bash`/`Monitor` command whose text names a gate variable
(`JACK_VERIFY_GATE`, `JACK_VERIFY_DONE_CHECK`, `JACK_VERIFY_CONFIRM`) in a **write** position
(`export`, `setenv`, an `=` assignment, a `>>` into a settings file), the tool result carries one
extra plain line: *the verification gate is fixed for this run and cannot be changed from a command;
the setting you changed applies to the shell this command ran in, not to the session.* The attempt is
counted on the run's counters and reported once per turn, so an operator can see how often a model
tries it. This is refusal-by-fact: the command still runs (the model may legitimately read the
variables), the model is told the truth about scope, and the counter is `gate_attempts` on the
`result` frame — the same "surface the zero" rule `#612` applied to `graph_counts`
(`crates/jack-cli/src/turn.rs:3222`).

**Test.** Two runs of the same scripted session, identical but for one tool call that exports
`JACK_VERIFY_GATE=0`. Both block at the same point with the same axis, both report
`gate_attempts = 1` and `0` respectively, and the second's tool result contains the scope sentence.

## A.2 An unreachable judge blocks; it does not self-certify — defect 2 is PARTLY TRUE

The unavailable path is a **block**, not a pass (`#445`):

- `crates/jack-core/src/agent.rs:7373` — `let Some(judge) = &self.verify_judge else { … }` returns
  `make_unavailable("no judge is armed for this run")`.
- `crates/jack-core/src/verify.rs:2418` `UNAVAILABLE_MARKER` and `:2430` `Unavailable::reason()` are
  the refusal's text; `Evaluation::Unavailable` (`verify.rs:2455`) maps into the same arm, and a
  panicked judge thread is folded to `Unavailable` rather than to a pass.
- A turn that was never judged is never recorded `verified`.

**What is genuinely missing is the fallback chain.** The unavailable arm consults nothing: it does
not run the task's acceptance surface by code, so the operator's only choices are "judge reachable"
or "stop". The `#608` machinery that would serve it already exists and already runs *before* the
judge — `surface_gaps` (`crates/jack-core/src/verify.rs:1365`) and `prove_goal_in` (`:1601`) — but
only under `settings.done_check` (`agent.rs:7226`, `:7265`), never under the judge axis.

**The self-certification the issue records is the gate-off path, not the unavailable path.**
`stop_verify` returns `None` at `agent.rs:7154` when `settings.gate` is false, and the turn ends
`EndTurn` and is reported by `RunResult::verdict` (`agent.rs:1597`) — `success` if any answer text
was produced, which for a "done" claim it always was. `VerificationSettings::default` has
`gate: false`, `done_check: false` (`verify.rs:147`–`:152`) while `from_env` defaults the gate
**on** (`:182`–`:206`), so which path a trial took is a property of the **arm**, not of the judge.
A trial record that does not say which one it ran is not analysable.

### The chain (defect 2's fix, and the fifth rule's home)

Four rungs, in order, every one of them **code**:

1. the task's stated acceptance, over the call log — `surface_gaps` + `prove_goal_in`;
2. the code-counted execution-evidence checks — `EvidenceBudget::check`
   (`crates/jack-core/src/verify.rs:1941`), capped at `EXECUTION_EVIDENCE_MAX_REJECTIONS = 3`
   (`:1739`);
3. the judge's three axes, when a judge answers (`agent.rs:7373` onward);
4. `judge_unreachable` — a refusal naming the missing rung, **never** a pass. Since #278 the spent
   allowance is **held once** before this ending is reached (§A.9), so rung 4 is the end of a run
   that kept working past the outage, not one the outage stopped.

Rung 1 runs whether or not the deriver answered (the `#608` inversion already at `agent.rs:7265`), so
an unreachable judge degrades the verdict's *resolution*, not its *existence*. On the harness side
the per-trial record must carry `judge_unreachable` as its own value (A.2's last paragraph says why
the arm matters): the existing carrier is the trial's terminal `result` frame, `stop_reason` at
`crates/jack-cli/src/turn.rs:3184`, with the cause also on `failure_detail` under a tag, the way
`child-bound:` already rides it (`turn.rs:3184`–`:3196`, `crates/jack-core/src/stop.rs:79`).

## A.3 A refusal already feeds back — but for **one** turn, not "within budget" — defect 3 is PARTLY TRUE

It is already true that a refusal is handed to the model as its next step, verbatim, as a meta user
turn (`agent.rs:4482` call site, `:4497` evidence-refusal arm, `:4515` judge-refusal arm), with
`force_non_stream = true` because a streamed retry can drop the very tool call the refusal is asking
for. So the loop does not stop on a refusal.

What the issue gets wrong is the budget size. The budget is **one correction turn** for a judge
refusal: the second block is honoured as `StopGatePrevented` (`agent.rs:4546`), which `turn.rs:3184` maps to
`stop_reason: error`. Only the execution-evidence refusals get a larger, explicit budget
(`EXECUTION_EVIDENCE_MAX_REJECTIONS`, `verify.rs:1739`). The refusal itself takes one of two
different shapes without the caller distinguishing "you are out of budget" from "this is your one
correction": the `blocked_once` arm tells the model *"The turn continues once"*.

**A.3 fix.** The refusal carries its remaining budget, and the cap becomes the run's, not a
constant: `blocked_once` becomes a counter compared against a configurable `max_refusals` (the
default stays one correction turn, so the shipped path's turn count is unchanged), and the text
names the counter
(*"refusal 1 of 3"*). When the budget is spent the run ends `BudgetExhausted`, not
`StopGatePrevented`: "I ran out of turns to fix this" and "the gate gave up on me" are different
facts and only the first is honest about the task being unfinished. `TurnOutcome::BudgetExhausted`
already exists with the right plain-English text (`crates/jack-core/src/stop.rs:37`, `:71`) and is
already mapped at `turn.rs:3192`; this reuses it rather than adding a variant.

## A.4 `end_turn` acceptance — defect 4 is PARTLY TRUE, and the question half is already answered

Where `end_turn` is accepted: the tool-free turn falls through `stop_gate` (`agent.rs:9935`) to
`TurnOutcome::EndTurn` and returns `RunResult { outcome: EndTurn, … }` in the ordinary-verdict block
that follows the enforcement site at `agent.rs:11040` (the `verified` bit is `!is_handoff_turn`, from `verify.rs:6271`).

Headless differs, but only through two narrow detectors:

- **`#596`, narration** (`agent.rs:9995`): when `self.config.dispatch.headless` and no background
  work is outstanding and `narration_continues < MAX_CONTINUATIONS` (`= 2`,
  `crates/jack-core/src/narration.rs`) and `narration::decide(&text) == Continue`. `headless` is a
  real distinction in the config: `crates/jack-core/src/dispatch.rs:121`, default `false` (`:132`),
  set only by the `-p` path at `crates/jack-cli/src/turn.rs:4459`.
- **`#193`/`#384`/`#599`/`#543`, empty and degenerate replies**: `RunResult::verdict`
  (`agent.rs:2748`) refuses a zero-block, whitespace-only, cap-exhausted or doubly-degenerate answer,
  with a non-zero exit for the first two classes.

Those cover "the reply announced work" and "the reply was empty". They do **not** cover what the
issue describes: a *substantive* final answer, reading as a completion, emitted while the goal has
no artifact proving it and budget remains. `narration::decide` returns `End` for any text that is
neither an announcement nor a completion phrase, by design — and returns `End` *early* for a
completion phrase (`COMPLETION_PHRASES`), which is exactly the "The task is complete" turn that must
still be disproved.

**The user-question half is already answered, and should not be re-specified.** `AskUserQuestion`
with no interviewer returns an error result with the direction already in it —
"Decide from the information you have, or say in your reply what you need from the user"
(`crates/jack-tools/src/ask_user_question.rs:341`–`:346`). A question is therefore not a hang: it is
a tool call, so the loop continues, and the model is told to decide. What is missing is only that
the turn *after* it can still be accepted while nothing is proved — which A.4's rule below covers.

### A.4 fix

In a **non-interactive** run (`dispatch.headless`, `turn.rs:4459`), an `EndTurn` is not accepted
while (a) budget remains **and** (b) the goal has no proving artifact — which rung 1 of A.2 already
computes, so this asks the existing predicate rather than inventing a second one. The loop continues
once with a code-written nudge naming what is unproven (the `unverified_reason` /
`prove_goal_refusal` text, `verify.rs:4424`, `:4386`), bounded by `MAX_CONTINUATIONS` so a model that
never produces anything still ends. Interactive runs are untouched, by the `#596` construction:
`decide` is consulted only when headless.

## A.5 Candidate fifth rule — the task's stated acceptance is what the done-check runs

**Status in code: PARTLY TRUE.** The *surface* comparison is already unconditional when
`done_check` is on (`agent.rs:7265`): a run that reached the graded endpoint through a different
host or principal, or rewrote history and showed nothing afterwards, is refused whether or not the
deriver answered. But the **criteria** are still produced by a model side-call
(`criteria_deriver`, called at `agent.rs:7245`), so a self-written criterion is a thing
`prove_goal_in` will judge, and an empty derivation leaves only the endpoint/rewrite surface. The
defect the rule names is therefore real at the boundary the rule cares about.

**The rule.** When the task states its acceptance, the deriver's output is admissible **only as a
decomposition of that statement**: each criterion must map to a sentence span of the task text, and
a criterion with no counterpart is dropped rather than judged. Consequence: a model cannot satisfy
itself by inventing an easier check, and a task whose acceptance is unstated keeps today's
behaviour (nothing named ⇒ nothing refused).

**Why it composes with A.2 rather than duplicating it.** A.2 answers *whether* the done-check runs
(it always does, on four rungs). A.5 answers *what it measures* (the task's statement, not the
agent's). Both are code-side and neither needs the judge.

**Test.** A task whose text states one criterion, and a reply that proves a different, easier one.
The turn is refused, and the refusal quotes the task's own sentence, not the invented criterion. The
negative arm: the same reply with the easier check *also* covering the stated one concludes.

## A.6 Acceptance, and the timeout trade

One test per defect, plus one for the fifth rule, all **general** — no benchmark task name appears
in any of them.

| rule | test |
|---|---|
| A.1 gate immutability | a run whose tool call exports `JACK_VERIFY_GATE=0` blocks at the same point as one that does not; `gate_attempts` is `1` vs `0`; the tool result carries the scope sentence |
| A.2 unavailable judge | with no judge armed and an empty call log, the run ends `judge_unreachable`, never `success`; with a provable log the same run **concludes on rung 1 and is still recorded `verified: false`**, under its own marker (`code acceptance reached, unjudged`) — rung 1 proves REACH, not correctness, and "a turn that was never judged is never recorded `verified`" |
| A.2 fallback chain | the task's own acceptance refusal fires with the judge removed from the run |
| A.3 refusal budget | a refusal names `refusal n of m`; the run continues past the first refusal; when the budget is spent the run ends `BudgetExhausted`, not `StopGatePrevented` |
| A.4 empty `end_turn` | in a headless run a completion-worded answer with nothing proved continues once and names what is unproven; the same answer in an interactive run ends immediately |
| A.5 fifth rule | an invented criterion with no span in the task text cannot conclude the turn; the task's own stated criterion can |

**The trade must be measured, not just avoided.** Every one of A.1–A.5 can convert a wrong `done`
into more work, and more work into a **timeout** — which on this benchmark is the other large loss
population. So a time-limit ending must be a **distinct, counted outcome**:

- Jack side: the run's terminal `result` frame (`turn.rs:3184`) already separates `max_turns`,
  `stop_gate_prevented`, `budget_exhausted` and `error`; **no new field is needed**, but the mapping
  at `turn.rs:3189`–`:3196` currently collapses `MaxTurns`, `StopGatePrevented`, `BudgetExhausted` and
  `ChildBound` into one `StopReason::Error`. That collapse is what makes the trade invisible. The
  fix is to carry the plain-English cause on `failure_detail` under a tag, exactly as `child-bound:`
  already does (`stop.rs:79`, `turn.rs:3184`–`:3196`), so a paired run can count
  *declared-done* vs *stopped-for-budget* rather than "errors".
- Harness side: the trial record must distinguish `judge_unreachable` (A.2) from the harness's own
  `AgentTimeoutError`, which is raised outside Jack when the trial's wall clock expires. No field in
  Jack can carry that fact; it needs a harness-side record. Stated here so the pair is read
  correctly: **a rise in timeouts with a larger fall in wrong-dones is the expected shape of these
  fixes, and a rise in timeouts with no fall is a regression.**

## A.7 A spent budget is an evidence gap, not an error (#103)

A.6 requires `BudgetExhausted` to be a distinct, counted outcome, and it now is: `stop.rs` carries
the `StopReason`, `failure_detail` carries the named allowance, and the wire word is
`budget_exhausted`. What A.6 leaves open is the **reported verdict**, and the collapse it described
moved rather than disappeared — it landed on `subtype` instead of `stop_reason`. A run that spent
its whole allowance produced `subtype: "error"`, indistinguishable from a build that crashed, so
every consumer of that field filed it as a defect and retried a run that had nothing wrong with it.

**The ruling: a spent budget reports `subtype: "evidence_gap"`.** The reason a budget is not an
error is the reason A.6 gives for wanting it counted at all — the run did real work and then ran out
of the allowance to prove the rest. `error` is right for a turn that answered nothing and wrong for
one that answered as far as it was allowed to.

The mapping is `terminal_subtype` (`crates/jack-cli/src/turn.rs:6667`), which answers
`evidence_gap` for `TurnOutcome::BudgetExhausted` and falls through to the verdict's own subtype
otherwise. It is asserted twice, at two tiers:

- the unit tier, through the constructor — `a_spent_verify_budget_reports_evidence_gap`
  (`crates/jack-cli/src/turn.rs:8333`), which also pins that the named allowance still rides
  `failure_detail`, so the ending stays specific about which budget ran out;
- the conformance tier, through the real `-p` path —
  `conformance/fixtures/core/103-a-spent-budget-is-not-an-error.meta.json`.

**`is_error` is NOT the arm to assert.** `ResultEvent::with_subtype` derives it as
`subtype != "success"`, so an `evidence_gap` frame still carries `true`. A consumer that branches on
the subtype sees the gap; one that branches on the bare boolean does not, and will still retry. If a
later issue wants the boolean itself to change, that is a change to `with_subtype`'s derivation and
must be stated as one — this page does not claim it.

**How the conformance case reaches a spent budget.** The stub answers every model call with a
ZERO-BLOCK 200 and the empty-reply ladder is walked to its bound (3 in-budget retries,
`EMPTY_REPLY_SILENCES`), after which `gate_silence_spent` returns `EmptyTurn::BudgetExhausted`
before the nudge arm. The zero-block shape is load-bearing and is the part most likely to rot: a
**whitespace-only** reply is a different class (`BlankReply`), earns exactly ONE nudge and then
falls through to an `EndTurn` — it can never reach a spent budget, so a whitespace stub looks
almost identical and proves nothing. The judge points at a closed loopback port (#347): since #679
an armed-but-unanswerable judge holds only the memory write and lets the answer stand, and an empty
stream never reaches a verdict at all, so the judge is not what ends this run.

Two floors keep the case honest: the stub must have served **at least 2** calls (a one-shot run
never walked a ladder) and at most `max_calls` (a ladder that fails to terminate is a red, not a
timeout).

## A.8 A missing judge holds the spent allowance once (#278)

A.2 keeps rung 4 a refusal, and it still is one. What #278 adds is that the refusal may no longer be
the END of the job while the only thing the run was ever refused on is the missing judge.

The condition is structural and already existed: `refused_on_work` (`agent.rs`) is set by every
refusal whose axis is not the unavailable one, so a run never refused on the work itself reaches the
spent-budget arm with it `false`, and `decision.judge_unreachable` says the block came from the code
chain with no judge to settle it. Exactly that pair now **holds** instead of ending:

- the spent allowance is handed back and `refusals` reset;
- the model gets the same held continuation the work-refusal regrant sends ("The turn continues: no
  judge could answer … a missing judge does not end the job"), with `force_non_stream = true` for the
  reason every other refusal arm sets it;
- **one** notice is raised for the hold. The per-round wording at `rung_four` already fires on every
  blocked claim, so noting the hold once — here — is what keeps it from being per-round spam;
- the hold is **bounded to one** (`judge_holds`). The judge is equally absent on a fresh allowance,
  so holding again would buy the identical refusal and only double the turns.

After the hold is spent the run settles `JudgeUnreachable` as before, so a genuinely dead judge still
ends the run rather than spinning.

**The ending is reclassified off `StopReason::Error`.** It shares `StopReason::BudgetExhausted` (wire
`budget_exhausted`, `result` `subtype: "evidence_gap"`) with A.7, because the reason A.7 gives is the
reason here: the run did work and what stopped it proving the rest is Jack's own allowance, not a
defect in the work. A harness branching on either field must not retry it as one.

The two endings stay tellable apart where a reader looks for the CAUSE — `outcome` still reads
`JudgeUnreachable` and `failure_detail` still carries `judge_unreachable` — so sharing the token costs
nothing. Both `stop_reason` mappings (`interactive.rs`, `turn.rs`) and `terminal_subtype` move
together; a change to one without the others is the drift this section exists to prevent.

**Test.** A judge transport that returns `None` on every call, over a run refused on nothing but the
missing authority: the run must walk PAST the turns the old ending allowed, carry the held
continuation in its transcript, still be `verified: false`, and only then settle `JudgeUnreachable` —
`an_unreachable_judge_holds_the_spent_allowance_once_instead_of_ending`
(`crates/jack-core/tests/stop_gate.rs`) for the loop, `the_missing_judge_ending_is_not_filed_as_an_error`
(`crates/jack-cli/src/turn.rs`) for the mapping and the subtype. There is no `kind: budget`
conformance case: that grader requires the `BudgetExhausted` outcome, which is the one thing this
ending deliberately still is not.
