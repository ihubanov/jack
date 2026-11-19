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
