# Spec: the gate census — what a gate verdict is, and what it obliges

**Area:** `ci` · **Issues:** #217 (a skipped gate and a passing gate look identical), #197/#198 (the
artifact/staleness gates this contract borrows its shape from), #156 (a canceled gate is
indistinguishable from one that never ran)
**Status:** OBSERVED — every claim below is read off `ops/gate-verdict.py`, `.gitlab-ci.yml`, the
committed fixtures under `ops/gate-verdict-fixtures/`, or a live API read captured in
`p9397-main-census.json` (see **Fixtures**). Nothing here was inferred from a pipeline badge.
**Deliverable scope:** this page is the CONTRACT only. It does **not** widen the enumeration, and it
does not touch `gate-verdict.py` or `.gitlab-ci.yml` — §7 records what the widening would take.
**Vintage:** tree `cfd83081` (main). Every job name, line number and count below is a property of
that tree; a later `.gitlab-ci.yml` edit invalidates the counts, not the rules.

---

## 1. The defect this page exists to close

A pipeline's colour is computed from **pipeline** status, not from whether each gate ran. A gate that
`rules:` filtered out is simply **absent from the job inventory**, and an absent gate makes the
pipeline green for exactly the same reason a passing gate does. The badge cannot tell the two apart.
This is #217, and it is not hypothetical — it is recorded three times on real main pipelines:

| fixture | pipeline | pipeline status | the two artifact gates |
|---|---|---|---|
| `p4136-absent.json` | 4136 | **success** | **ABSENT** from a 13-job inventory |
| `p4158-absent.json` | 4158 | **success** | **ABSENT**, second instance |
| `p4127-failed.json` | 4127 | failed | **both FAILED** (jobs 33104 / 33105) |

`p4136` and `p4158` are green while the gate never ran. `p4127` is the same window with the gate
present and red. "Which is the newest pipeline on the ref that *contains* the gate" is the question
that has a verdict; on 2026-10-15 the answer was a red one that newer, greener, gate-less pipelines
had already hidden.

**The rule this page fixes in place:** a gate verdict is a statement about *one named job on one
named pipeline*. It is never a statement about a pipeline's colour, and a green pipeline badge may
never stand in for one.

## 2. What a gate verdict is — nine states, not five

`ops/gate-verdict.py:92-94` defines the states as exit codes, and the docstring at `:30-48` defines
what each one asserts. The issue asked for the "skipped is not passed" distinction and named five.
The tool that shipped implements **nine**, because the four later ones each close a hole the
original five left open — `STALE` is the hole #198 measured, and `ADVISORY_PASS`/`ADVISORY_FAIL`
matter because at least one verdict-bearing job in this tree is `allow_failure: true` (§3).

| code | state | asserts | what it obliges a reader |
|---|---|---|---|
| 0 | `PASSED` | the newest pipeline containing the gate ran it and it **passed**, and no release input changed between that pipeline's sha and the tip | this gate has spoken for the tip |
| 1 | `FAILED` | that pipeline ran the gate and it **failed** | treat as red; the only state besides `ERROR` the `gate-verdict` job itself fails on (§6) |
| 2 | `NEVER_RAN` | no pipeline on the ref contains the gate at all | **the gate has no verdict.** A green badge says nothing about it |
| 3 | `NO_VERDICT` | the job exists but measured nothing: `skipped` / `canceled` / `manual` / `empty` | **nothing was measured.** The tool always names which cause |
| 4 | `IN_FLIGHT` | the job is queued or running | no verdict **yet**; re-read, do not arm |
| 5 | `STALE` | the gate passed, but a release input changed after the verdict sha and no newer pipeline covered it | the verdict **does not speak for the tip** — a fresh run is owed |
| 6 | `ERROR` | API / config / git failure | **unknown, not green.** The answer is missing, so treat it as a block |
| 7 | `ADVISORY_PASS` | `success` + `allow_failure: true` | an **observation**, not a gate verdict — it could not have blocked anything |
| 8 | `ADVISORY_FAIL` | `failed` + `allow_failure: true` | it ran and failed and the pipeline stayed green |

Two consequences the state list makes explicit, and one it does not:

- **`NO_VERDICT` always names its cause** (`:45-47`), because absence alone never decides green here.
  The fleet has seen ABSENT produced two ways — `rules: changes` not matching, and a pipeline
  canceled before the job was created (`p5190`/`p5194`) — and canceled vs skipped must not share a
  message. The self-test enforces that (`:740-745`).
- **`STALE` asks git history, not the job inventory** (`:47-48`). That is what closes the coverage
  hole: a gate can be green on a sha that no longer represents the tip.
- **`ADVISORY_*` is a distinct axis from the other seven.** Codes 0-6 answer "did it run, and what
  happened"; 7-8 answer "would it have counted". The docstring says so directly at `:41-43`:
  `ADVISORY_PASS` "is an observation, not a gate verdict"; `ADVISORY_FAIL` "ran and failed, and the
  pipeline stays green". An arming script that reads exit codes must map 0 **and** 7 to "the gate
  measured something" and 1 **and** 8 to "it measured a failure" — collapsing 7 into 0, or 8 into 1,
  re-creates the original ambiguity in the opposite direction.

**What a verdict is NOT.** It is not a pipeline verdict (§1). It is not a statement about a
different ref: `--ref` defaults to `main` (`:89`) and a verdict is scoped to the ref it was asked
about.

## 3. Which jobs are verdict-bearing — the rule, and the measured census

**The rule:** a job that runs on the release-input predicate is **verdict-bearing**. Its result is
the kind of thing that must have a recorded verdict, and a green pipeline badge may never stand in
for one. The predicate is `.gitlab-ci.yml:2077-2084` (`.release-inputs: &release-inputs`): a MR draft
skip (`:2079-2080`), a tag rule (`:2081-2082`), and a `changes:` list (`:2083-2084`) naming the
installer, ops and bundle surface plus `crates/**/*`, `Cargo.*`, `.gitlab-ci.yml` and the
`conformance/fixtures/**` trees.

The rule alone is not countable, because a job reaches the predicate **two ways** and the two do not
print the same number. Measured on `cfd83081` (method in the table below):

| measurement | count |
|---|---|
| real `rules: *release-inputs` assignments | **14** |
| distinct blocks owning the anchor | **14** = 13 real jobs + the `.artifact-gate` template |
| lines matched by `grep 'rules: \*release-inputs'` | **19** — 14 assignments + **5 comment lines** that quote the anchor |
| real jobs that **inherit** the anchor via `extends: .artifact-gate` and define no own `rules:` | **9** |
| real jobs that extend `.artifact-gate` but **overwrite** `rules:` with a narrower own subset | **1** (`fresh-node-activation-gate`) |
| **verdict-bearing on the full anchor** | **22** = 13 direct + 9 inherited |
| also running on a release-input **subset** | **23** |

`19` is not a count of jobs, or even of assignments: **5 of those 19 are comment lines** quoting the
anchor (`:2500`, `:2848`, `:2879`, `:2919`, `:2969`), and the 14 that are real assignments resolve to
13 real jobs plus the template. Conversely, **9** real jobs never say `rules: *release-inputs` at all
and are verdict-bearing regardless, because `extends:` carries the anchor in — `.artifact-gate:2727`
sets `rules: *release-inputs`, and a job that extends it without defining `rules:` keeps it. **A grep
for the anchor overcounts by 5 comment lines and still misses 9 inheriting jobs.** Any future widening
must use the transitive set, not the grep.

The one job that is neither is worth naming because it looks like a member and is not:
`fresh-node-activation-gate:3054-3059` extends `.artifact-gate` **and** defines its own `rules:`
(`:3059-3079`), a narrower `changes:` subset. Under `extends`, a job's own `rules:` **replaces**
the parent's, so it runs on its own subset rather than the full anchor. It is verdict-bearing in
spirit (it gates the artifact surface) but it is **not** a full-anchor member, and it is
`allow_failure: true` (`:3057`) — observed in the census capture as `status=success af=true`. This
is the concrete case that makes `ADVISORY_PASS` (§2) load-bearing: one of these jobs genuinely
cannot block, so a contract with only `PASSED`/`FAILED` would report it as a blocking pass.

The 22 full-anchor jobs, all `stage: build`, all `allow_failure: false` in the capture:

```
build                      build-macos                bundle-sandbox-gate
bundle-session-smoke       bundle-session-smoke-macos bundle-smoke
bundle-smoke-macos         dynmem-resident-budget     hunch-zipapp
install-smoke              kanban-e2e                 openai-adapter-gate
plugin-confinement         plugin-payload-kinds       sage-bundle
sage-node                  sage-node-darwin           sage-url-ownership
skills-advertised-gate     surface-coverage-gate      vendor-voice-gate
workspace-trust-gate
```
plus `fresh-node-activation-gate` on its own subset, `allow_failure: true` — 23 that run on some
release-input predicate.

**The census capture**, `ops/gate-verdict-fixtures/p9397-main-census.json`, records pipeline **9397**
(main `cfd83081`, `source=push`, terminal `success`, **45 job rows**: 44 `success` + 1 advisory
failure, `m8-evidence-staleness` `af=true`). It is the first fixture in the set with a **full**
inventory in which all 23 are present rather than filtered out, so it witnesses that the set above
is what a release-input push actually dispatches — not merely what the YAML parses to.

## 4. How the census is read, and what it must never assert

The tool reads two endpoints, both paginated at 100 with a 20-page bound (`:307-313`):

- `/projects/:id/pipelines?per_page=100&page=N` — the candidate list for the ref.
- `/projects/:id/pipelines/:pipeline/jobs?per_page=100&page=N` (`:321-322`) — the per-pipeline job
  inventory. This is the **only** source of "did the gate run".

It never reads the pipeline badge (`:22`). That restraint is the whole design: the badge is the
artefact under suspicion, so a verdict derived from it would inherit the defect.

**What the census must never assert** — the discipline of this section is the same as
`docs/spec/plugins/marketplace-source.md` §6 and the #429 audit:

- **A count is not a verdict.** "22 of 22 present" is not "22 passed". The inventory says a job
  exists; only its `status` says what happened.
- **An absent job is `NEVER_RAN`, never green.** No row for a gate ⇒ it has no verdict.
- **`started_at: null` distinguishes queued from skipped.** A `created` row with null `started_at`
  is `IN_FLIGHT` (`p5313-created.json`), not `NO_VERDICT`; the self-test pins that (`:735-737`).
- **A pipeline's colour is not admissible evidence**, in either direction (§1).
- **A retried job replaces its original in the default read.** Reading the default inventory after a
  retry shows the retry, not the original; `include_retried=true` is required to see both. This is
  measured in `docs/provenance/ci/217-post-merge-witness-census.md` and is why a census must name the
  endpoint it read — the same document records that a job retry reopens a pipeline **without
  clearing `finished_at`**, so only `status` closes it.
- **A census is a reading with a timestamp, not a standing fact.** `observed_at`, `sha`, `ref` and
  `pipeline_id` are the identity of a fixture, and the README at `ops/gate-verdict-fixtures/` is
  explicit: "Do not re-resolve a pipeline id to mean 'the truth now'". `p5296-passed.json` is
  recorded as observed-success and later observed-canceled on the same id — the same fixture asserts
  the state at its own observation date, and neither reading is wrong.

## 5. What the enumeration covers today — the gap, stated precisely

`.gitlab-ci.yml:3424,3426` run the tool on **exactly two** names:

```
python3 ops/gate-verdict.py --gate surface-coverage-gate
python3 ops/gate-verdict.py --gate vendor-voice-gate
```

Both are in the 22. **So the census covers 2 of 23 verdict-bearing jobs; 21 have no recorded
verdict anywhere, and 20 of those are full-anchor members.** This is not "unfixed" — it is "fixed for
two and the contract for the rest was never written down". That is what this page supplies.

**A census is not a contract.** Recording a verdict for a job does not make the job's absence
fail anything; §6 is the part that decides what the recorded verdict is allowed to gate.

## 6. The arming gap — read this before trusting a green `gate-verdict` job

The `gate-verdict` job (`.gitlab-ci.yml:3373`) is correctly built for what it does: `.post`,
`interruptible: false`, `dependencies: []` so it downloads no artifacts, and a `--probe` that names
the responding route so a red run explains its own route rather than leaving it ambiguous. Its
enforcement block is `:3429-3432`:

```sh
if [ "$st" -ne 0 ]; then exit 1; fi
case "$sc" in 1|6) exit 1;; esac
case "$vv" in 1|6) exit 1;; esac
exit 0
```

**It fails on `1` and `6` only.** That is `FAILED` and `ERROR`. `NEVER_RAN (2)`, `NO_VERDICT (3)`,
`IN_FLIGHT (4)` and `STALE (5)` all fall through to `exit 0` — so the job can be **green while its
gate never ran**, which is #217's defect one level up: the recorder of the verdict does not enforce
the verdict's absence.

Read from the script, not from a live green-with-`NEVER_RAN` run — no such run is recorded, and §8
says so. The consequence for the contract is direct: **a green `gate-verdict` job is evidence that
the tool ran, not evidence that the gates ran.** An arming script must read the printed
`verdicts: self-test=… surface-coverage-gate=… vendor-voice-gate=…` line (`:3428`), or call the tool
itself, and treat 2/3/4/5 as non-green.

## 7. What widening would take (not done here — recorded so the next lane starts with facts)

- **No code change to the tool.** `--gate` is free-form (`:928`, a `help=` string, not a
  `choices=[]` allowlist). Verified: `--gate install-smoke` — a full-anchor member that is *not*
  enumerated — returns `VERDICT: PASSED — the gate ran and passed`, exit 0, against pipeline 9397.
  A verdict-bearing job needs only to be named.
- **The work is in `.gitlab-ci.yml`**: one `--gate` per job, plus the exit-code policy that decides
  whether 2/3/4/5 fail the job, plus whether a job that `allow_failure:true` may ever gate arming
  (it may not — that is what `ADVISORY_*` encodes).
- **This MR deliberately does not do it**, per the #429 docs-only precedent and the scope of this
  issue. If the contract cannot be written without widening, this page should say so — it does not:
  the states, the set and the reading are all defined without touching the enumeration.

## 8. UNMEASURED — do not read these as settled

Stated as `UNMEASURED` in the discipline of `docs/spec/plugins/marketplace-source.md` §6. None of
these is asserted anywhere above:

- **UNMEASURED: a live green `gate-verdict` job whose gate printed `NEVER_RAN`.** §6's claim is a
  reading of `:3429-3432`, not an observed run. The code path is unambiguous, but no captured job log
  is cited because none was read for this page.
- **UNMEASURED: the census for the other 21 jobs on any pipeline.** Only `surface-coverage-gate`,
  `vendor-voice-gate` and `install-smoke` were probed live. The 23-name set is measured from the YAML
  and from one full-inventory capture; their individual verdicts are not.
- **UNMEASURED: whether `gate-verdict` itself is a release-input job.** It runs on
  `CI_PIPELINE_SOURCE == "push" && CI_COMMIT_BRANCH == CI_DEFAULT_BRANCH` (`.gitlab-ci.yml:3395-3397`)
  — a different predicate from `.release-inputs`. Whether it should be in the verdict-bearing set is
  left to the widening lane.
- **UNMEASURED: `STALE` behaviour on a rewritten ref.** `:435` and `:459` implement two `STALE`
  paths (non-ancestor sha, and release-input movement); only the second is demonstrated by a fixture
  in `ops/gate-verdict-fixtures/`.
- **UNMEASURED: any cost or runtime effect of naming 21 more gates.** No timing was collected.

**Two counts the brief carried, measured and corrected — NOT unmeasured.** These are listed
separately on purpose: they are counted facts, and leaving them under the `UNMEASURED` heading would
be the very error this page is about. Recorded so the next lane does not re-litigate them:

- **`docs/spec/` subdirectory count: 19 at `cfd83081`, not 20.** Counted with
  `ls -d docs/spec/*/ | wc -l` before this page was written; this page creates the 20th, `ci/`, so
  the count is 20 *after* this MR. The brief's 20 was off by one against the base commit.
- **Fixture count: 10 `.json` captures → 11.** `ops/gate-verdict-fixtures/` held 10 plus a
  `README.md` before this MR; the new census capture is the 11th, and a row was added to the
  README's index table for it.

## 9. Fixtures

- `ops/gate-verdict-fixtures/p4136-absent.json` — green badge, gates absent (§1).
- `ops/gate-verdict-fixtures/p4158-absent.json` — second instance.
- `ops/gate-verdict-fixtures/p4127-failed.json` — same window, gates FAILED. The three together are
  the whole defect.
- `ops/gate-verdict-fixtures/p9397-main-census.json` — **new in this MR**, captured by
  `ops/gate-verdict.py --record` against the live API for pipeline 9397 (`cfd83081`, main push,
  `success`, 45 rows). It is a full-inventory witness for §3, not a defect fixture.
- The existing `p5246-*`, `p5296-*`, `p5299-*`, `p5305-*`, `p5313-*`, `p5214-*` fixtures remain the
  controls for `PASSED`, `ADVISORY_FAIL`, `NO_VERDICT` (skipped), `NO_VERDICT` (canceled) and
  `IN_FLIGHT`; the self-test arms at `:719-745` exercise them.
