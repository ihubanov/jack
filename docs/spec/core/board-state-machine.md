# Spec: The GitLab board — `state::` vocabulary, architect-only closure, and the auto-close trap

**Area:** `area::core` · **Issue:** #541 · **Status:** RULED vocabulary (§1, from the plan); guarded
mechanism (§3, in-tree and self-tested); **transitions and closure authority still OPEN** (§4)
**Seam:** the coordination surface itself — GitLab labels + the two closing guards
**Guards:** `…/jack-dev/hooks/no-closing-keywords.sh` (session), `ops/mr-closing-guard.sh` (CI)
**Self-tests:** both, run in CI — see §3.3

> This page is **not** an observation of the reference CLI. It records the coordination surface Jack's
> fleets run on, whose only written home today is the dev lane being retired. Three things are kept
> apart throughout: what the plan **ruled**, what was **measured** on the live board, and what is
> **unmeasured**.
>
> Do not conflate this board with the two others: `docs/spec/core/task-board.md` is Jack's **local**
> store, and `docs/spec/sage/sage-lane-identity.md` is the **SAGE** board. This page is the GitLab
> board — the one `JACK_REWRITE_PLAN.md` §10 calls the source of truth.

---

## 1. The vocabulary and the columns (RULED, `JACK_REWRITE_PLAN.md` §10)

The label vocabulary is ruled at `JACK_REWRITE_PLAN.md:487`:

| label | meaning |
|---|---|
| `state::needs-spec` | no spec page + fixture yet; must not be implemented |
| `state::ready` | spec page and fixture exist and are linked; unclaimed |
| `state::in-progress` | claimed and being worked |
| `state::in-review` | an MR is open against it |
| `state::blocked` | waiting on something outside the lane |
| `state::done` | acceptance verified green and closed by the Architect |

The columns are ruled at `:490-491`: `Triage → Needs-spec → Ready → In-progress → In-review → Done`,
plus a persistent **Blocked** lane. Milestones are the plan phases M0–M8 (`:484-486`); CE has no
Epics, which is why the plan lives in labels and columns.

**Definition of Ready** (`:493-495`) — an issue leaves `needs-spec` only when: acceptance criteria are
written; the `docs/spec/` page and `conformance/fixtures/…` it must satisfy are linked; an owning role
is assigned.

**Definition of Done** (`:496-498`) — acceptance met; conformance suite green in CI; MR reviewed by ≥1
other role; a provenance line appended; **the issue is closed by the Architect only (never
self-closed)**.

The vocabulary and the two definitions are *ruled*. What is **not** specified anywhere in the tree is
which transitions are legal, and who may perform each — see §4.

---

## 2. What the live board actually looks like (OBSERVED 2026-11-11)

The plan describes the board as the source of truth. Measured against project 13 this session, it is
not yet that, and the gap matters for everything below:

- **73 open issues carry no `state::` label at all.** Enumerated over the open set, any label beginning
  `state::` absent. A board cannot witness the state of an issue that was never on it.
- **A merge does not move an issue by itself.** #456's spec MR merged as `8686cbc6` carrying
  `Relates to #456`; the issue stayed `opened` with its previous label until it was relabelled by hand.
  So the premise behind the closing-line amendment (§3.4) — that a linked MR moves the board — is
  **false for the `Relates to` form**, which is the form every MR in this repo uses.
- **#535 is an example of both facts at once**: its spec page is merged on `main`
  (`docs/spec/plugins/plugin-command-dispatch.md`, 283 lines, `ff879748`), yet it carried no `state::`
  label and so was invisible to the ready queue. It was relabelled `state::ready` while writing this
  page.
- The `needs-spec` queue is **empty** (0 issues), and the open `area::spec` and `role::architect`
  queues are also empty — this page is the first issue filed against the gap.

---

## 3. The auto-close trap (the mechanism that defeats §1's closure rule)

### 3.1 What the server does

GitLab's **instance** `issue_closing_pattern` is case-insensitive and matches **anywhere** — an MR
description, a commit message, or the merge commit GitLab generates. A closing keyword near an issue
reference closes that issue on merge, with no Architect involved. Project 13 has
`merge_commit_template = null`, so the merge commit is GitLab's default; the trigger is the instance
pattern, not any project template (verified: `merge_commit_template`, `squash_commit_template`,
`issue_branch_template` all `null`).

### 3.2 The incident that proves it

**#78 was auto-closed by MR !138** (title `fix(tui): composer row flips the last M5 GAP — gate PASSES
(#78)`, merged 2026-10-05). The MR linked the issue correctly with `Relates to #78` *and* carried a
closing keyword in prose, which was enough. This is the whole reason either guard exists: the failure
is not hypothetical and it bypassed the Architect.

### 3.3 The two guards, and why there are two

| | session hook | CI job |
|---|---|---|
| file | `…/jack-dev/hooks/no-closing-keywords.sh` | `ops/mr-closing-guard.sh` |
| seam | `PreToolUse(Bash)`, registered `hooks.json:35` | `.gitlab-ci.yml:428-440`, stage `lint` |
| sees | the **Bash command** being authored | `CI_MERGE_REQUEST_TITLE` / `_DESCRIPTION` |
| covers | sessions that loaded the plugin | **every** MR pipeline |
| rule | `closing` `:35`, `allow_line` `:38`, `authored` `:41` | `KW` `:23`, `check()` `:28`, allow filter `:37` |
| self-test | — (no `--self-test`) | `bash ops/mr-closing-guard.sh --self-test` |

Both were narrowed **2026-10-17** (`75de40e7`, merge of `jack-core/229-closes-guard`) so that each
implements the *same* rule: a closing keyword is permitted **only** on an exact, case-sensitive,
standalone description line, and denied everywhere else.

The duplication is deliberate and load-bearing: the session hook only protects sessions that have the
plugin loaded, so a lane running without it would author the trigger freely; the CI job sees exactly
the title+description GitLab will act on, but only where the plugin is loaded. Neither alone is
sufficient.

### 3.4 What the rule permits, and the conflict inside it

Permitted, in an MR **description** only, alone on its line:

```
Closes #12
```

Denied everywhere else: an MR **title**, `git commit`/`git merge` messages, mid-sentence prose, wrong
case, and trailing prose after the reference. `Relates to #N` is the normal form and is never
restricted.

That permission comes from an **amendment**, recorded in both files' headers as a *supervisor ruling,
not an operator decision* (`no-closing-keywords.sh:14`; `ops/mr-closing-guard.sh:11-17`): *every new MR
must carry `Closes #N` on its own line in the description so the board actually moves.*

**That amendment contradicts §1's Definition of Done.** §10 says the issue is closed by the Architect
only, never self-closed. The amendment lets the MR author declare closure, and the guards **implement
the amendment** — so today an author can close an issue through a permitted closing line, with no
Architect. This is the open decision in §4.

### 3.5 A coverage gap between the two guards (OBSERVED by reading both)

The CI job checks **only** the MR title and description. The session hook checks **only** `Bash`
commands. A closing keyword in a **commit message** pushed directly is therefore caught by the hook
(inside a plugin-loaded session) but is **invisible to the CI job** — and a commit message is one of
the places GitLab evaluates the pattern. The two guards are not equivalent in coverage; they are
equivalent only in the *rule* they apply.

**UNMEASURED:** whether the CI job's absence of a commit-message check has ever let a trigger through
on this instance. No occurrence was found, and absence of an occurrence is not proof the gap is
unreachable.

---

## 4. The open decision — transitions and closure authority

Neither is specified in the tree. The plan rules the *vocabulary* (§1) and the *DoD sentence*; it
states no transition table, and it does not reconcile that sentence with §3.4's permitted closing
line. This page therefore records the decision as **open** rather than inventing a ruling.

**Candidate (a) — closing means "ready to close".** A permitted closing line is a *request*: the issue
enters `state::in-review` and the Architect closes. §10 survives intact; the amendment's stated purpose
(the board moves without a human) does not.

**Candidate (b) — split authority by type.** The author may close `type::spec` / `type::docs`; the
Architect keeps `type::feature` / `type::infra` and every milestone gate. §10 survives for the work
that must be verified; the amendment delivers its purpose where verification is cheapest.

**What is not in doubt**, and is safe to implement either way: the vocabulary (§1), the DoR (§1), and
the guard rule (§3). Only *who may perform the `→ done` transition* is unsettled.

---

## 5. What an implementation must match

1. **Use the six `state::` labels and no others.** They are the ruled vocabulary; a free-form status
   word is invisible to every query and board (§1).
2. **Do not treat an unlabelled open issue as "not started".** 73 were unlabelled; the label is
   evidence of a transition, not of a state (§2).
3. **Never author a closing keyword outside a permitted standalone description line** — not in a title,
   not in a commit message, not in prose. Cite `Relates to #N` for anything else (§3.4).
4. **Keep both guards.** One guards sessions with the plugin; the other guards every MR pipeline. Do not
   delete either as redundant, and do not "simplify" them into one seam (§3.3).
5. **Know the guards do not cover commit messages on the CI side** (§3.5). Do not claim the trap is
   fully closed.
6. **Do not claim a merge closes an issue.** Measured: it does not, for a `Relates to` MR. Relabel as an
   explicit step (§2).
7. **Treat `state::done` as verified, never claimed** — the DoD requires conformance green and the
   Architect's act (§1, §4).

---

## 6. Evidence index

Everything below was read or run at `origin/main` this session; no reference source was consulted.

| Ref | What it establishes |
|---|---|
| `JACK_REWRITE_PLAN.md:487` | the `state::` vocabulary |
| `JACK_REWRITE_PLAN.md:490-491` | the board columns and the Blocked lane |
| `JACK_REWRITE_PLAN.md:493-495` | Definition of Ready |
| `JACK_REWRITE_PLAN.md:496-498` | Definition of Done, incl. architect-only closure |
| `no-closing-keywords.sh:5` | the instance pattern is case-insensitive and matches anywhere |
| `no-closing-keywords.sh:14` | the amendment is a supervisor ruling, not an operator decision |
| `no-closing-keywords.sh:35,38,41` | the closing / permitted-line / authoring regexes |
| `hooks.json:35` | the hook is registered on `PreToolUse` |
| `ops/mr-closing-guard.sh:23,28,37` | the CI side's keyword, check, and allow filter |
| `ops/mr-closing-guard.sh:52-53` | self-test allow cases; both branches are exercised |
| `.gitlab-ci.yml:428-440` | the job, its `merge_request_event` rule, and its self-test step |
| `75de40e7` | the 2026-10-17 narrowing (merge of `jack-core/229-closes-guard`) |
| MR !138 / #78 | the auto-close incident that motivated both guards |
| project 13 settings | `merge_commit_template` / `squash` / `issue_branch` all `null` |
| live API reads | 73 unlabelled open issues; #456 unmoved by merge; #535 unlabelled then relabelled |
| `bash ops/mr-closing-guard.sh --self-test` | `SELF-TEST PASS` — standalone permitted; title/prose/wrong-case/trailing-prose denied |

---

## 7. UNMEASURED

- **The instance `issue_closing_pattern` itself.** `GET /application/settings` returns **403** to this
  token. The guards' behaviour and the #78 incident are the evidence; the server-side regex is
  inferred, never read.
- **Whether a closing line closes on a squash or rebase merge.** Only the merge-commit path is
  implicated by #78.
- **Whether a cross-project issue reference triggers the pattern.**
- **Whether a trigger in a commit message has ever landed** (§3.5). None found; that is not proof.
- **Which of §4's candidates the operator wants.** Forbidden to infer: the plan states a DoD that the
  amendment contradicts, and both are on record.

---

## 8. Revision

2026-11-11 — first version (#541), written because the architect lane's entire job is the close-and-gate
cycle and no `docs/spec/` page covered any `state::` transition; the rule lived only in the retiring
dev lane's plugin prose (`skills/milestone-gate/SKILL.md:3,5`, `agents/jack-architect.md:22`). Records
the ruled vocabulary and DoR/DoD, the measured state of the live board, the auto-close trap with both
guards and their coverage gap, and the closure-authority conflict as **open**. No reference CLI source
was read.
