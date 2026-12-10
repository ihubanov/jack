# M8 CLEAN-CONTAINER INSTALL GATE — the shipped artifact installs and runs where no Rust exists

**Issue:** #97 (M8 gate) · **Area:** `area::ci` · **Owner:** jack-core · **Status:** design
**Consumes:** the release artifact produced by **#99** (static binary + installers) — one tarball.
**Runner:** `ops/m8-clean-container-gate.sh` (wrapper) → `ops/m8_clean_container_gate.py` (driver).
**Governing plan:** `JACK_REWRITE_PLAN.md` §7 M8 (acceptance: *"a clean machine installs and runs
Jack from one artifact"*) and §6.2 (distribution: `cargo build --release` → static binary;
generic package `jack-<tag>-linux-x64.tar.gz`).

> Run BY THE ARCHITECT. This is the **two-party rule**: jack-core authors the runner but is not
> the party that judges it — the architect re-runs the single command and reads the verdict
> (exit 0 = PASS). Clean-room: the runner **executes** only Jack's own artifact inside a stock
> container; it reads no reference source and reproduces no reference behavior.

> **THE LIVE TURN REQUIRES A MODEL ENDPOINT — and that is deliberate (#198, #106).** The one real
> `-p` turn inside the container needs a reachable gateway, and A0 **hard-fails** when the endpoint
> is unset or unreachable — it must **never skip**. Two readers this protects: **outside this
> network**, the live-turn gate's absence is not a defect in your fork — it cannot run without an
> endpoint, and this repo is meant to be published, so the half that *gates* (the five-field
> drift-check, `m8-evidence-drift`) is the half that runs anywhere; **inside**, do **not** "fix" an
> A0 failure by making it skip — an absent endpoint reading as a pass is exactly the vacuous-pass
> failure (#106). The live turn is the **internal release check** the operator/architect runs; do not
> ask for a gateway allowlist for CI (operator ruling 2026-10-14: the runner is rejected by source
> address, and no allowlist is to be added).

## What gates, and where (#196 / #198) — the ONE residual assertion

> **REMOVED 2026-10-29 (own MR; measured on the #367 window, p7234-p7256).** The `m8-gate-staleness`
> job and `ops/m8_gate_staleness.sh` are DELETED. It was 0-for-20: at the 2026-10-28T17:30:50Z
> sample, 11 failed / 4 canceled / 8 pending-null (31.0 runner-min over 12 measured rows); re-read
> terminal at 2026-10-29T01:27:47Z, 16 failed / 4 canceled (46.1 runner-min over 16 rows), and
> `allow_failure: true` meant it never gated. It could only ever report INDETERMINATE because
> `verdict_runner_sha:` was never an evidence field, so no regeneration could green it. Everything
> below that describes that check is a historical record; the live m8 evidence checks are
> `m8-evidence-drift` and `m8-evidence-staleness`.

The evidence has **seven** values. **Five are GENERATED** by `ops/m8-evidence-generate.py` from the
pipeline that built the artifact and drift-checked by the **`m8-evidence-drift`** job
(`gate_sha`, `artifact`, `artifact_sha256`, `artifact_source_sha`, `gate_runner_sha`). Two are
**measured by the manual A5 re-run**, not derivable: the **`nonce`** (proves a real turn happened)
and **`container_image`** — the *resolved* digest of the base image, which only a container engine
can produce (`image_digest()` → `image inspect`), and the drift job deliberately has none (#198
flaw 3: pinning the digest as a string would defeat the point, since it is recorded precisely to
catch the mutable TAG resolving differently).

**`gate_sha` is the newest commit touching EITHER axis** (the release surface or the gate runner),
**not** the pipeline's own commit (#198 flaw 1: recording the pipeline's own sha is self-referential —
`--write` at A, commit to B, red at B, for ever after). It moves exactly when the surface or the
runner moves, which is when the evidence *should* go stale, and committing the evidence does not
perturb it.

Both shas are read with **`--no-merges`** (#198 flaw 4). `git log -1 -- <path>` is checkout-dependent:
history simplification can report a *merge* that merely combines two branches as the newest "touch" of
a path in a merge-result graph (what CI checks out) and not in a local one — the same tree, two
answers, a RED nobody can fix from the branch. CI hit exactly this (a merge that `git show --stat`
proves touches the runner **not at all**). Excluding merges makes each value the newest commit that
actually *changed* the file. The job also sets `GIT_DEPTH: "0"` so a shallow clone cannot cut the
traversal off before the axis commit.

**Two kinds of wrong, and they are not treated the same (#198 ruling, operator, 2026-10-14).**
`--check` does NOT return one verdict; it splits by WHAT KIND OF WRONG, and **one CI job carries
each kind** — a single job cannot split them, because `rules:allow_failure` takes only a boolean and
the job-level `allow_failure.exit_codes` object is IGNORED when `rules:` is present (measured on main,
pipeline 3867). So `--check --only git` and `--check --only artifact` are two jobs:

```
DRIFT  = FALSIFICATION — a GIT-AXIS field (gate_sha, gate_runner_sha) disagrees with what THIS tree
                         derives. A false git claim. `--write` clears it (no measurement).
                         job `m8-evidence-drift` (`--only git`) -> BLOCKING on every pipeline, main
                         and MRs included.
STALE  = STALENESS     — ONLY the artifact trio (artifact, artifact_sha256, artifact_source_sha)
                         disagrees. The evidence is still TRUE about the artifact it was MEASURED
                         against, merely stale for the one just built.
                         job `m8-evidence-staleness` (`--only artifact`) -> allow_failure off-tag;
                         BLOCKING on CI_COMMIT_TAG (and the tags-only publish path — where it ships).
```

**Why the split is forced, and why `STALE` must never say "regenerate".** `--write` rewrites the
artifact trio while **preserving** `nonce` and `container_image` (both measurements of the live A5 run,
`derive()`/`render()`). So following "regenerate, then commit" on a *stale* file yields a file whose
nonce and image digest came from an A5 run against the OLD artifact while `artifact:` names the NEW
one — a PASS asserted for an artifact the gate never saw. **The only honest clear of STALENESS is a
fresh A5 run against THIS artifact, recording `nonce` + `container_image` from that same run.**
The second reason: the tarball name carries the merge's short sha, so a trio-blocking main is red *by
design* after every code merge — a check that is red by design trains everyone to ignore red (#197).

`ops/m8_gate_staleness.sh` no longer checks the release surface or the gate runner: both are caught
by `m8-evidence-drift` **from the branch**, naming the drifted field. What generation cannot answer —
and the only thing left to check — is whether the **manual A5 verdict** was taken under the **current**
gate runner. `--write` regenerates the `gate_runner_sha` field while leaving the old nonce, so a
`--check` green can sit over a **provisional** verdict, silently. The check is therefore:

```
STALE  iff  verdict_runner_sha (MANUAL)  !=  gate_runner_sha (GENERATED)
```

**`verdict_runner_sha` is a manual field**: it records the gate-runner commit the current nonce was
minted under, and is set **with** the nonce on every A5 re-run. A gate proving a real model turn
happened must not be synthesisable from git metadata.

The drift job **never walls a pipeline it cannot satisfy (#198 flaw 2).** Its `needs: [build]` is
`optional: true`, so an evidence-only commit — which creates the job (it is in `changes:`) but no
`build` — still runs `--check` against the git-derived fields and leaves the artifact lines exactly
as committed. And the artifact-bound fields are derived **only on the shipping pipeline** (the
default branch or a tag): a branch/MR pipeline rebuilds the tarball from its *own* commit
(`jack-…-g<short-sha>`), so its artifact can never equal the committed one — comparing it there would
red every code MR. Both are the #196 lesson applied to this job: a check whose verdict does not
depend on the branch must not block the branch.

**Where it blocks (#196).** `m8-gate-staleness` is BLOCKING on a **tag/release** pipeline — a
provisional verdict must stop a ship — and **reporting** (`allow_failure: true`) everywhere else,
**including MR pipelines**: the check is branch-independent, so blocking an MR on it is the wall this
reduces. Its rule is **unfiltered** (no `changes:`), so it fires on every pipeline.

The two `--check` jobs are **not** unfiltered. `m8-evidence-drift` inherits `.evidence-shared`'s
12-path `changes:` list (as of `35f87e12`, unchanged through `d8c6f3a0`) — the evidence file,
`ops/m8-evidence-generate.py`, the
two gate scripts (`ops/m8_clean_container_gate.py`, `ops/m8-clean-container-gate.sh`), `install.sh`,
`bootstrap.sh`, `scripts/release.sh`, `Cargo.toml`, `Cargo.lock`, `licensing/**/*`, `crates/**/*`, and
`.gitlab-ci.yml`. `licensing/**/*` is not an m8 file: it is a release-input surface that
`SUBJECT_FILES` in `ops/m8-evidence-generate.py` names, so the `gate_sha` axis is derived from it.
It was the entry whose absence was the defect — until it was added on 2026-10-22 an edit under
`licensing/` fired no check — so do not prune it as unrelated to the m8 check.
`m8-evidence-staleness` does **not** inherit it: it re-declares the list wholesale, because its
`rules:` must also carry the tag case — so a path added to one copy and not the other silently stops
firing that half of the check. **This document is in neither copy**, so on a pipeline whose filter
narrows, a commit that edits only this file runs **no** evidence check.

The filter narrows on **MR pipelines** and on **incremental pushes to an existing ref** (diff vs
`before_sha`). On a **push that creates a new ref** there is no diff base, every listed path counts
as changed, and both jobs run regardless of what the push touched. Measured at `cd6ee38e`: the MR
pipeline `5889` created neither job, while the push pipeline `5888` — same sha, `before_sha`
all-zero — created both, `m8-evidence-drift` (76303) and `m8-evidence-staleness` (76304). "This file
runs no evidence check" is therefore a claim about a narrowing pipeline, not about every pipeline.

**The narrowing is a function of the INCREMENT, measured on three incremental pushes** — one
branch, three commits, each with a real `before_sha`, all pipelines created 2026-10-23 UTC:

| increment | push @ sha | diff | `m8-evidence-drift` | `m8-evidence-staleness` | `licence-coherence` |
|---|---|---|---|---|---|
| licensing only | `5912` @ `2fd93d29` | one new file under `licensing/` | **created, `76965`, af=false — RED** | **created, `76966`, af=true — success** | `76943` success |
| docs only | `5916` @ `fdffa564` | one new file under `docs/` | **absent** | **absent** | **absent** |
| evidence only | `5917` @ `649ca6ac` | `docs/gates/m8-clean-container-gate.evidence` only (±1 line) | **created, `77053`, af=false — success** | **created, `77054`, af=true — success** | **absent** |

Three things the table pins, each of which a future change can falsify:

1. **A licensing-only increment is compared, and drift names the field.** `76965` reds with
   `DRIFT — 2 key(s) compared (git: 2, artifact: 0); artifact present; artifact axis out of scope
   (--only git)`, `committed: gate_sha: 0f3ae9bc…` vs `derived: gate_sha: 2fd93d29…`. The derived
   value is `git log -1 --no-merges -- <SUBJECT_FILES> <RUNNER_FILES>` — the newest commit touching
   an **axis path** (here the licensing commit, which on this arm happens to also be `HEAD`; the
   comparison is against the derivation, **never** against `HEAD`). So the git axis does see a
   `licensing/**/*` change: it moves the derived `gate_sha`.
2. **The staleness green on that same push is N/A, not a pass.** `76966` succeeds with
   `N/A — 0 key(s) compared (git: 0, artifact: 0); artifact present: non-shipping pipeline — a
   branch/MR tarball is a throwaway built from its own commit and is never compared`. A green
   `m8-evidence-staleness` off the default branch must **never** be read as "the licensing subtree
   was seen": it compared zero keys.
3. **The evidence file is a CREATION path, not a DERIVATION path.** The evidence-only increment
   creates both jobs — it matches the list — but moves neither axis sha, so drift greens: the
   `--write`, commit, red-for-ever loop of #198 flaw 1 does not occur. The generator's own self-test
   asserts the line `iteration: gate_sha is stable across an evidence-only commit (no
   self-reference)`.

The docs-only arm does **not** mean "no job fires on a docs-only push": `ip-publication` (`77037`)
and `publish-surface` (`77038`) were **created** on `5916`. The claim is scoped to the two m8
evidence job names, absent because `docs/**/*` is deliberately not a member of the list. Censuses at
read time: `5912` 24 jobs (`22 success / 2 failed`, the second being the unfiltered
`m8-gate-staleness` `76947`, af=true — the operator-side residual, not a branch row), `5916` 9 jobs
(`77034`–`77042`), `5917` 11 jobs. Creation-time job sets only; no status is claimed from an absent
job.

### The two-epoch STALE measurement — committed side FROZEN, derived side tracks HEAD (#198)

`m8-evidence-staleness` (`--check --only artifact`, `allow_failure: true` off-tag) was read on two
successive main pushes. It reports the same disagreement in both, with a **different derived side
each time**:

| pipeline | push @ sha | job | verdict line | committed | derived |
|---|---|---|---|---|---|
| `5908` | `35f87e12` | **76869** (af=true) | `STALE — 3 key(s) compared (git: 0, artifact: 3); artifact present` | `artifact: jack-v0.2.0-g19953d8-linux-x64.tar.gz` | `artifact: jack-v0.2.0-g35f87e129-linux-x64.tar.gz` |
| `5936` | `55f778a9` | **77608** (af=true) | `STALE — 3 key(s) compared (git: 0, artifact: 3); artifact present` | `artifact: jack-v0.2.0-g19953d8-linux-x64.tar.gz` | `artifact: jack-v0.2.0-g55f778a92e-linux-x64.tar.gz` |

Two epochs, one committed artifact. Between the pipelines the committed `artifact:` did not move —
it is the `g19953d8` tarball (`artifact_source_sha: 19953d86…` in the evidence) — while the derived
`artifact:` names the tarball **each pipeline built**, so it moved with `HEAD`. That is what STALE
means here: the evidence is still TRUE about the artifact it was measured against, and out of date
only as a description of the newer builds. It is **not** a bad artifact, a bad build, or a git-axis
claim — the sibling `m8-evidence-drift` job (`--check --only git`) was `success` in **both**
pipelines (**76868**, af=false; **77607**, af=false).

**The remedy is not `--write`, and nobody should run it on this file.** `--write` rewrites the
artifact trio while PRESERVING `nonce` and `container_image` — the two A5 measurements — producing a
file that asserts a PASS for an artifact the clean-container gate never saw. The only honest clear
is an A5 re-run against the artifact the evidence should name, recording `nonce` +
`container_image` from that same run. Until then the row reds on every shipping pipeline that
builds a different sha — i.e. every code merge — and is non-blocking only by `allow_failure: true`
off-tag; it is BLOCKING on `CI_COMMIT_TAG`.

**Both STALE verdicts have been exercised inside a pipeline, not only in a hand run.** The
`m8-gate-staleness` job runs `bash ops/m8_gate_staleness.sh --self-test` unconditionally before the
live check (`when: on_success`, `allow_failure: true`), and `m8-evidence-drift` runs
`python3 ops/m8-evidence-generate.py --self-test` as its first script line. Measured instance:
pipeline **5973** @ `caabe67d`, job **78815** (`m8-gate-staleness`, af=true, finished 04:57:03Z)
prints `ok: verdict under the current runner is OK (exit 0)`, `ok: verdict under an OLDER runner is
STALE (exit 1)`, `ok: missing gate_runner_sha -> INDETERMINATE`, `ok: missing verdict_runner_sha ->
INDETERMINATE`, then `SELF-TEST PASS`, and only then runs live and exits 3 with `INDETERMINATE: no
'verdict_runner_sha:' line in docs/gates/m8-clean-container-gate.evidence.` — that job's red was the
operator residual, not an untested branch. The artifact-trio half has a LIVE witness too, on a
pipeline that actually built: `m8-evidence-staleness` job **78935** on main push pipeline **5979** @
`f10a889c` (af=true, finished 05:57:31Z) runs `python3 ops/m8-evidence-generate.py --check --only
artifact` as its first script line and compares **three artifact keys** —
`STALE — 3 key(s) compared (git: 0, artifact: 3); artifact present`,
`committed: artifact: jack-v0.2.0-g19953d8-linux-x64.tar.gz` vs
`derived: artifact: jack-v0.2.0-gf10a889c2-linux-x64.tar.gz` — then exits 1. That is the
artifact-STALE cell exercised end-to-end in production, with no `--write`, not a self-test. The
generator's `--self-test` (36 assertions at this read, including `git axes agree, trio differs ->
STALE (not DRIFT)` and `the STALE remedy does NOT recommend --write`) remains the harness check, and
is the first script line of `m8-evidence-drift`; that job is path-gated on `.evidence-shared`, so its
ABSENCE from a pipeline says nothing about the branch under review.

**Classify a red by the JOB NAME plus a message-line grep, never by the trace tail** — the two STALE
verdicts are not the same measurement. `m8-gate-staleness`'s `STALE` (exit 1) compares
`gate_runner_sha`, the runner/git axis; `m8-evidence-staleness`'s `STALE` compares the artifact
trio. `INDETERMINATE` (exit 3) exists only in the first — `ops/m8_gate_staleness.sh` is
OK/STALE/INDETERMINATE, `ops/m8-evidence-generate.py` is OK/DRIFT/STALE — so an
`INDETERMINATE: no 'verdict_runner_sha:' line` message is the operator residual on the
gate-staleness job, never a branch or artifact verdict.

The durable discriminant is **`grep -E '^(INDETERMINATE|STALE|OK):'` over the job trace, inside
`step_script`; no match is UNMEASURED**, not a verdict. Do not use a tail offset and do not read the
last line: on a red the trace ends with `ERROR: Job failed: exit code 1`, several physical lines
after the verdict, and the cleanup lines between them are not a fixed count — measured on jobs
75201 (p5852) and 75293 (p5854), where the verdict sits well above the tail.

### The sync design — Design B, and what it costs (#198)

`docs/gates/m8-clean-container-gate.evidence` used to be a **hand-maintained mirror of a moving
target**: a human re-ran the gate, a human edited seven fields, and a third script checked the file
against git history. It went stale four times in one day. The rule this repo already applies — a
generated file is regenerated, never hand-maintained — now applies to this file, and #198 is that
decision. **Design B: the split sync is adopted; Design A (fully automatic) is OFF.**

**Why B, and what the question actually rested on.** The tempting reading is "the runner cannot nest
a container, so a live gate in CI was impossible". That is not what was measured. The
`supervisor/probe-runner-cap` probe is recorded on #198 (notes 5767 and 5797, rounds 1 and 2, run as
pipelines 3778 / 3779, jobs 24849 / 24883, both `success`) and its round-2 output is unambiguous:

```
NESTED_OK
NO_CARGO_IN_CONTAINER
  GET <endpoint>/v1/models -> 403
```

A docker client installs from apt in `rust:1-bookworm`, reaches the **host** daemon over the mounted
socket (server 29.3.0, overlayfs), starts a nested `debian:bookworm-slim`, and `cargo` is absent
inside it — the property the whole gate rests on, measured in CI rather than assumed. So **Design A
was technically available**; the blocker was the model endpoint, which answered `403` from the
runner against `200` from the laptop. Source-address blocked, not a timeout and not a refusal.

The decision to stop there is the operator's, and his reason is **portability, not incapacity**
(`docs/operator-decisions.md:878-895`, #198 note 5800): *"the six-field sync sounds most appropriate
to me... this CI won't pass on GitHub for example..."* A gate that needs a reachable model endpoint
cannot pass on a public mirror or a contributor's fork, and this repo is meant to be published. **A
check a fork can never satisfy is not a check for them — it is a wall.** The half that gates has to
be the portable half, so the live turn stays the internal release check and **no gateway allowlist is
requested** (`docs/operator-decisions.md:894-895`).

Two honesty notes on that evidence, because this doc is read by both kinds of reader:

- **Config-level, and labelled as such.** `.gitlab-ci.yml` contains zero `services:`, zero
  `docker:dind`, zero `DOCKER_HOST` and zero `docker run` — no job in that file runs a nested
  container. That is a statement about **this file only**. A shell-executor runner could have docker
  available outside it, which is exactly why the question was settled by a probe instead of by grep.
- **Cited, not re-measured, at this read.** The probe output above is quoted from the #198 record.
  The job objects themselves were not re-readable from the writer's shell on 2026-11-12, so treat the
  probe as a *recorded* measurement carrying its own evidence lines, not as something this read
  performed.

**The derive-and-drift half is CI-enforced today, in two jobs split by KIND OF WRONG.** One job
cannot carry both, because `rules:allow_failure` takes only a boolean and the job-level
`allow_failure.exit_codes` object is ignored once `rules:` is present (`.gitlab-ci.yml:3131-3133`,
measured on pipeline 3867). So:

| job | at | script | posture |
|---|---|---|---|
| `m8-evidence-drift` | `.gitlab-ci.yml:3174` | `--check --only git` (`:3185`) | **BLOCKING on every pipeline**, main and MRs included (`:3172-3173`; no `allow_failure`) |
| `m8-evidence-staleness` | `.gitlab-ci.yml:3207` | `--check --only artifact` (`:3237`) | tag arm `if: '$CI_COMMIT_TAG'` blocks (`:3219`, `allow_failure: false` at `:3215`); `changes` arm reports off-tag (`:3235`) |

Both are `interruptible: false` (`:3181`, `:3216`): **a canceled gate is indistinguishable from an
absent one**, and `publish` has a non-optional `needs:` on the staleness job, so a silently skipped
gate must never be the thing that lets a tag upload (`:3204-3206`).

**Exactly two fields stay manual — and there are FIVE generated fields, not six.**
`ops/m8-evidence-generate.py:106-112` — the `GENERATED` tuple — holds exactly five: `gate_sha`,
`artifact`, `artifact_sha256`, `artifact_source_sha`, `gate_runner_sha`. The evidence carries seven
values; the other two are **measured**, never derived:

- **`nonce`** — the proof that a real model turn happened. `ops/m8-evidence-generate.py:51-52`: "a
  gate proving a real model turn happened must not be synthesisable from git metadata." Deriving it
  would not be a gate; it would be a rubber stamp.
- **`container_image`** — the **resolved** digest of the base image, which only a container engine
  can produce (`image inspect`). `ops/m8-evidence-generate.py:52-54` and #198 flaw 3: it was
  originally derived as the runner's `DEFAULT_IMAGE`, a **mutable tag** that can never equal the
  recorded resolved digest, so it joins `nonce` as measured. Pinning it as a string would defeat the
  point, since it is recorded precisely to catch the mutable tag resolving differently.

**`verdict_runner_sha` is NOT one of them, and must not be added back.** It was never a real
evidence field — `docs/gates/m8-clean-container-gate.evidence:3-6` records that the deleted
`m8-gate-staleness` check read this file for it, that it never existed, and that the check could
therefore only ever report INDETERMINATE with no regeneration able to green it. It is a job name's
ghost, not a field (`:28-35` above, `.gitlab-ci.yml:988`). Any sentence that lists it beside `nonce`
as a live manual field re-introduces the exact confusion that produced a 0-for-20 job.

**A KNOWN CONTRADICTION, in THREE places — FIXED in !1313, listed here as the record of where it
stood.** The "six" reading survived from before #198 flaw 3 corrected it, and it was not confined to
the ruling record:

| says SIX | line (as it stood before !1313) | what it claims |
|---|---|---|
| `docs/gates/m8-clean-container-gate.evidence` | `:9-13` | "**Six** of the seven values below are derivable … (`gate_sha`, `artifact`, `artifact_sha256`, `artifact_source_sha`, **`container_image`**, `gate_runner_sha`); only `nonce` requires the live A5 turn." |
| `docs/operator-decisions.md` | `:887-890` | "The **six** values derivable from the pipeline …" listing `container_image` |
| `docs/provenance/ci.md` | `:67` (fragment `docs/provenance/ci/198-m8-evidence-sync.md:1`) | "**Six** of its seven values — … `container_image` … — are now derived" |

The shipped code (`ops/m8-evidence-generate.py:106-112`, five), this document (`:37-44`) and the
*next* provenance row (`docs/provenance/ci.md:68`, "five generated + two manual") all say five.

**The evidence header is the sharpest instance, and it is self-perpetuating.** It is the file's own
description of the generator it is fed to, so it contradicts its reader in the file the reader reads.
And it cannot be regenerated away: `render()` replaces only the generated fields and preserves every
comment (`ops/m8-evidence-generate.py:238-240`), so no amount of `--write` will ever correct it. A
human must edit it, which is precisely why it is written down here instead of being fixed inside a
docs-only MR — hand-editing a "DO NOT HAND-EDIT" file, or regenerating a provenance rollup, is a
different change with a different blast radius and belongs to whoever owns that file.

So a reader arriving from any of the three should expect the count to be **five** by the time they
reach code, and should not "restore" the sixth field on the authority of a comment.

**Never clear a STALE by regenerating.** `--write` rewrites the artifact trio while **preserving**
`nonce` and `container_image`, so running it on a stale file asserts a PASS for an artifact the A5
gate never saw. STALE has its own job and its own remedy for exactly this reason: a fresh A5 run
against the artifact the evidence should name, recording `nonce` + `container_image` from that run.
`ops/m8-evidence-generate.py --self-test` asserts this (`the STALE remedy does NOT recommend
--write`, 36 assertions at the read above).

**Prerequisites: satisfied.** #198's deadlock half was #196 + #197, and both are now `closed`. #196
(axis 1 hard-blocking merge requests) and #197 (a docs-only merge cancelling the build for the code
change before it) are the two ways the evidence could not be refreshed; neither gates today.

**EXPLICIT NON-GOAL — the pipeline must never auto-commit the evidence to `main` as a bot push.**
#198's words: *"A gate verdict that writes itself into the repo without a pipeline anyone reviewed is
how an unreviewed green becomes permanent."* Generate it, diff it, fail loudly, and let a human push
the regenerated file — the cost is one commit, and the benefit is that the verdict stays reviewable.


---

## 1. The one command

```
bash ops/m8-clean-container-gate.sh
```

From a clean checkout of the jack repo. The architect re-runs exactly this and nothing else. It:

1. resolves a container engine (`docker`, else `podman`), a stock base image, the **#99 release
   artifact** (§3), the **model endpoint**, the **model**, and the **provider wire adapter**;
2. **pre-flights the turn's inputs (A0):** `M8_GATEWAY_URL`/`JACK_BASE_URL` must be **set** and
   **reachable** (TCP connect), `JACK_MODEL` must be set, and `M8_PROVIDER`/`JACK_PROVIDER` must
   name a known adapter. An unset or dead input is a hard `FAIL` **before any container run** —
   the gate never runs a turn that cannot have happened (the #106/#193 lessons);
3. records the artifact's SHA-256 and the base image's **resolved digest**;
4. runs ONE container built from that image, with **no host filesystem mounted except a scratch
   directory holding the artifact** — no toolchain, no cargo cache, no bind of the host's
   `$HOME`/`PATH`;
5. inside that container: **proves cargo/rustc/rustup are absent** (§2), extracts the tarball,
   runs the artifact's own installer, then runs the **installed** `jack` by PATH — `jack --version`,
   `jack --trust-workspace` for the fresh HOME (#188/#518), then one real `-p` turn that must echo
   a fresh nonce minted by the runner (the container also refuses a blank endpoint or provider var:
   it exits 31/32 rather than run a silent no-op);
6. on the host, evaluates the recorded probe + outputs against the assert set (§5) and prints
   `M8 CLEAN-CONTAINER GATE: PASS` or `FAIL: <first failing assertion>`. Exit 0 = PASS.

| Var | Default | Meaning |
|---|---|---|
| `JACK_ARTIFACT` | *(required)* | path to the #99 release tarball (`jack-<tag>-linux-x64.tar.gz`) |
| `JACK_ARTIFACT_URL` | — | if set and `JACK_ARTIFACT` unset, `curl` the tarball to scratch |
| `M8_IMAGE` | `debian:bookworm-slim` | stock base image; its **resolved digest** is recorded and judged against |
| `CONTAINER_ENGINE` | auto (`docker`, else `podman`) | the engine the architect re-runs with |
| `M8_GATEWAY_URL` | — | model endpoint for the one real `-p` turn; the gate's own override (A0) |
| `JACK_BASE_URL` | *(required if `M8_GATEWAY_URL` unset)* | model endpoint; **must be set AND reachable** (A0) |
| `JACK_MODEL` | *(required)* | model the gateway serves; **must be set** (A0, the #193 lesson) |
| `M8_PROVIDER` | — | wire adapter the gateway speaks; gate's own override (A0b) |
| `JACK_PROVIDER` | *(required if `M8_PROVIDER` unset)* | `anthropic-wire` or `openai-compat`; **must be selected explicitly** — the binary's default wire 401s against an OpenAI-only gateway (A0b) |
| `JACK_API_KEY` | inherited | passed into the container for the turn |
| `M8_GATE_TIMEOUT` | `240` | seconds for the container run |
| `M8_PREFIX` | `/work/prefix` | install prefix handed to the artifact's installer |

`bash ops/m8-clean-container-gate.sh --self-test` is the CI-safe mode: it executes the runner's
ELF reader, probe parser, artifact validator and assert engine against **positive AND negative**
samples and exits non-zero if the gate could be satisfied vacuously. It needs no container, no
gateway, and no artifact. The negatives include the unset/unknown **provider** (A0b), a **trust
refusal** with no marker (A4b), the **0-byte / absent artifact** (§5 non-vacuity)
and the **needs-cargo** failure branch — a cargo-needing artifact leaves no completion sentinel
and echoes no nonce (§5.1), and both are rejected.

`bash ops/m8-clean-container-gate.sh --negative-control` is the **failure-branch proof** (needs a
container engine; no gateway): it crafts an artifact whose `jack` passes the static-ELF check but
whose run shells out to `cargo`, runs the full gate against it, and exits 0 **iff the gate FAILS
it for the right reason** (§5.1).

**Input pre-flight (A0, the #106/#193 lessons).** A redaction that moves an endpoint into an env var
nothing supplies can leave a gate reporting PASS over a run that did nothing. The gate therefore
refuses to run at all unless the endpoint is **set** and **reachable**, the model is set, and the
**provider** is explicitly selected and known (A0b — the binary's default anthropic wire 401s
against an OpenAI-only gateway, and a 401 read as an A5 nonce failure blames the artifact):

```
FAIL: no model endpoint: set M8_GATEWAY_URL or JACK_BASE_URL to the gateway base URL.
      Refusing to run a turn against an unset endpoint -- that would be a silent no-op, not a PASS
FAIL: model endpoint gw.internal:8080 (from 'http://gw.internal:8080') is SET but UNREACHABLE:
      [Errno 111] Connection refused. Refusing to run a turn that cannot have happened
FAIL: no provider: set M8_PROVIDER (or JACK_PROVIDER) to the wire adapter the gateway speaks. ...
FAIL: unknown provider 'openai' (from M8_PROVIDER); expected one of ['anthropic-wire', 'openai-compat']
```

The container independently refuses a blank `JACK_BASE_URL` (exit 31) or `JACK_PROVIDER` (exit 32)
rather than run the turn, records the provider it actually ran (`out/provider.txt`), and **A5 makes
a missing nonce a hard FAIL** — a turn that never executed cannot pass. All are exercised by
`--self-test`.

---

## 2. The clean container — how "no Rust" is proven

A mock or an in-process check **cannot prove the absence of a toolchain**; only a real container
run can. The gate's whole point is to catch an artifact that secretly shells out to `cargo` or
that is not actually static:

- **Stock image, recorded digest.** The base is a general-purpose Debian userspace, not a
  dev image. The runner records the repo digest (`docker image inspect --format
  '{{index .RepoDigests 0}}'`) and the config id; the architect can pull the exact same image
  and re-run.
- **Nothing from the host is mounted but the scratch dir.** No `$HOME`, no `PATH` bits, no
  `/usr/local/cargo`, no target dir. The container's `PATH`, `HOME` and filesystem are the
  image's alone.
- **The absence probe runs in the SAME container that installs and runs Jack**, before the
  install. It records, into the mounted scratch:
  - `path_cargo` / `path_rustc` / `path_rustup` — `command -v` result, must be `ABSENT`;
  - a scan of every `$PATH` directory for a file named `cargo`/`rustc`/`rustup`;
  - `cargo_home` / `rustup_home` — `$HOME/.cargo` / `$HOME/.rustup` presence, must be `ABSENT`;
  - a filesystem-wide `find / -xdev` for `cargo`/`rustc`/`rustup`, must find `NONE`.
  The host judge FAILS on any hit. `cargo` invoked by the artifact would therefore not exist.
- **An empty container cannot hide a compiler the run needs.** If the binary were dynamically
  linked against a loader or a library absent from the slim image, or if it spawned `cargo`, the
  install/run step fails and the gate FAILS. This is why the shipped binary must be static (§5
  A2).

The container is started `--rm` with `--network host` (so the local gateway is reachable) and
the scratch dir mounted read-write; every run is torn down and the scratch removed unless
`--keep`.

---

## 3. The artifact contract (consumed from #99)

The gate consumes exactly one file — the #99 release tarball — and requires this layout; a
violation is a **FAIL, never a skip** (this is where the gate and #99 are coupled):

| Requirement | Why |
|---|---|
| tarball named `jack-<tag>-linux-x64.tar.gz` (or `*-linux-*.tar.gz`) | the generic-package shape (§6.2) |
| a regular file named `jack` inside | the shipped binary under test |
| a POSIX-sh installer named `install.sh` (or `install`) inside | "install", not merely "extract" — the run must resolve `jack` by PATH after running the artifact's own installer |
| `jack` is an ELF **x86-64 (`EM_X86_64`)** with **no `PT_INTERP`** | static: it must run in a slim image with no Rust and no dynamic toolchain (§2) |
| the installer honours `PREFIX` (installs `${PREFIX:-$HOME/.local}/bin/jack`) | the gate installs into an isolated prefix in the container |

> **Dependency (flagged):** this contract belongs to issue **#99** (static binary + installers,
> parallel jack-core owner). Until #99 publishes an artifact with a static `jack` and an
> `install.sh`, the live gate cannot PASS; that is the honest verdict, not a stub. The runner
> names the missing piece. The contract is also posted on #99.

---

## 4. Install + run sequence (inside the container)

| Step | Command (inside the container) | Recorded |
|---|---|---|
| probe | `command -v cargo|rustc|rustup`, `$PATH` scan, `$HOME/.cargo`/`.rustup`, `find / -xdev` | `out/probe.txt` |
| extract | `tar -xzf "$ARTIFACT" -C src` | `out/layout.txt` |
| copy out | `cp <jack> out/jack.extracted` (host reads ELF) | `out/jack.extracted` |
| install | `PREFIX=<prefix> sh <install.sh>` | `out/install.txt` |
| resolve | `command -v jack` (PATH, after install) | `out/jack.path` |
| version | `jack --version` | `out/version.txt` |
| trust | `jack --trust-workspace`; marker only after exit 0 (#188/#518) | `out/trust.txt` |
| endpoint guard | `[ -n "$JACK_BASE_URL" ]` else `exit 31` | `out/endpoint.txt` |
| provider guard | `[ -n "$JACK_PROVIDER" ]` else `exit 32`; records it | `out/provider.txt` |
| turn | `jack -p "<prompt with fresh nonce>"` | `out/turn.txt`, `out/turn.err` |
| sentinel | `echo OK` | `out/ran` |

---

## 5. The PASS assertion set

Nonce is `M8-<secrets.token_hex(6)>`, minted per run; `sha256` is the artifact digest.

- **A0 — endpoint set and reachable.** Exactly one of `M8_GATEWAY_URL`/`JACK_BASE_URL` is
  non-empty, and a TCP connection to its host:port succeeds **before any container run**. Unset or
  unreachable is a hard FAIL (no silent no-op); the container's own blank-var guard (exit 31) is a
  second line of defence.
- **A0b — provider selected and forwarded.** `M8_PROVIDER` (gate override) or `JACK_PROVIDER`
  must name a known adapter — `anthropic-wire` or `openai-compat` — before any container run; the
  gate forwards that value as `JACK_PROVIDER` and `out/provider.txt` must record the same one.
  Selection is explicit, never sniffed from the URL (the binary's own contract). The binary's
  default wire 401s against an OpenAI-only gateway, and that 401 used to surface as an A5 nonce
  failure against a good artifact (!1249).
- **A1 — artifact.** `JACK_ARTIFACT` exists, is non-zero bytes, is a readable tar, and contains
  a `jack` file and an install script; its SHA-256 `sha256` is recorded. **A 0-byte or absent
  artifact FAILS.** (This is the M5 zero-byte-capture lesson made an assertion.)
- **A2 — static x86-64.** `out/jack.extracted` parses as a 64-bit little-endian ELF with
  `e_machine == 0x3E` and **no `PT_INTERP`**. A dynamic or non-x86-64 binary FAILS.
- **A3 — toolchain provably absent.** Every probe line is `ABSENT`, the `$PATH` scan is empty,
  `cargo_home`/`rustup_home` are `ABSENT`, and the filesystem-wide find yields `NONE`.
- **A4 — installed.** `out/install.txt` exists (the installer ran), `out/jack.path` resolves to a
  path, and `out/version.txt` matches `^jack .+`. The runner runs the **installed** binary via
  PATH, never the extracted path.
- **A4b — workspace trusted.** `out/trust.txt` carries `trust=OK`, written only after
  `jack --trust-workspace` exits 0 in the turn directory. A fresh HOME starts with an empty trust
  list by design (#188), so without this step the first `-p` turn is refused and A5 can never be
  reached (#518, !1249). A trust refusal is a RUNNER defect, not an artifact one.
- **A5 — one real turn.** `out/ran` contains `OK` **and** `out/turn.txt` contains the fresh nonce.
  Only a real model call to the asserted endpoint can produce it. A **missing nonce is a hard
  FAIL, never a skip** — if the turn never executed, the gate fails here.
- **A6 — the judge is AVAILABLE, with no host interpreter (#516).** `out/host_python.txt` is
  `ABSENT` (the image is python-free, and a host python3 is a FAIL here so the run keeps proving
  self-containedness), the installed `lib/jack/python/bin/python3` runs and prints a version, and
  `jack-hunch --selftest` exits 0 **and prints an answer**. "Installer exit 0" alone is not this
  assertion: before #516 the image had no python3, so the installer died at the judge step and no
  turn was reached.
- **A7 — provenance of the run.** The base image's resolved **digest** and the engine version are
  printed in the verdict; both are recorded so the architect can reproduce.

PASS = A0, A0b, A1–A4, A4b, A5, A6, A7. Failure prints the first miss plus the offending recorded
line and the scratch paths (kept on failure) so the architect can cite the observation.

### 5.1 Negative control — proving the FAILURE branch

A gate that passes only against a good artifact is half a gate: what makes this one real is that
the container has **no Rust toolchain and no cargo cache**, so an artifact that *secretly needs
cargo* must **FAIL**, loudly (exit ≠ 0), rather than pass. The runner proves that branch:

```
bash ops/m8-clean-container-gate.sh --negative-control
```

This crafts a deliberately bad artifact and runs the ordinary gate against it:

- `jack` is a **static x86-64 ELF** (so it passes A2 — the failure must come from the missing
  toolchain, not the ELF check) that, on `-p`, `execlp`s `cargo` and exits 127 when it is absent;
- a normal `install.sh`, so A1/A4 proceed exactly as with a good artifact;
- the toolchain-absence probe is clean (A3 passes) — the container genuinely has no `cargo`.

The container therefore aborts at the run step and never writes the `ran` sentinel. The gate
FAILS at A5 with the container's own stderr, e.g.:

```
FAIL: container sentinel 'ran' missing: install/run did not complete (exit 127;
      turn.err tail: execlp cargo: No such file or directory)
```

`--negative-control` exits **0 only if the gate FAILED for the right reason** (run-stage
sentinel/nonce, or non-static ELF if no C compiler is available for the static control); it exits
1 if the gate wrongly passed, or rejected the artifact for an unrelated reason. This is the
discriminating evidence that the clean-container condition is real. The same negatives are
mirrored in CI via `--self-test` (no container needed).

---

## 6. Independence — why the architect gets the same verdict

- **One command, self-contained inputs.** The runner reads only its own CLI/env, the artifact,
  and the container engine; it imports no state from the jack-core session or worktree.
- **The image is pinned by recorded digest.** The verdict names the exact image digest; a
  different image means a different, recorded run.
- **Fresh nonce every run.** A verdict cannot be replayed from a prior PASS.
- **Recorded artifacts, not narration, decide.** PASS is a set of raw-line / ELF-structure checks
  over files the container wrote to the mounted scratch; the architect reads the same files.
- **The author is not the judge.** jack-core owns the runner; the architect runs it and reads
  exit 0/1. The runner is committed and diffable.
- **CI executes `--self-test`,** so the decision code (and its negatives) is exercised on every
  pipeline, not just locally.

---

## 7. Does NOT cover

- **One architecture.** `x86_64` only — no `aarch64`, no other machine.
- **One libc.** The container is `debian:bookworm-slim` (glibc userspace, for the installer's
  `sh`); the jack binary is asserted static (no libc at run time), but **no musl/alpine base and
  no other libc/distro** is exercised.
- **No cross-compilation was exercised (say it plainly).** The gate proves the *artifact* runs
  without a toolchain; it does **not** cross-compile anything, does not use a cross toolchain or
  foreign target, and does not compare a native build to the shipped one. Whether the artifact was
  cross-compiled is neither asserted nor demonstrated.
- **No OS matrix.** No macOS, no Windows, no other Linux distro/architecture; Linux only.
- **No toolchain absence beyond this container.** It proves *this* stock image lacks
  cargo/rustc; it does not audit the artifact for shelling out to other build tools, nor scan for
  every possible compiler name.
- **Single artifact form only.** The `.tar.gz` path only — no `.deb`, `.rpm`, npm/pip,
  cargo-binstall, or container-image distribution.
- **Gateway-dependent.** A5 needs a reachable model gateway (`JACK_BASE_URL`) speaking the
  selected provider wire (`JACK_PROVIDER`); offline
  install/run is not exercised.
- **Not a supply-chain check.** No signature/checksum/attestation of the artifact beyond its
  recorded SHA-256; no provenance of the base image beyond its digest.
- **No installer semantics at large.** Idempotency, uninstall, permissions, shell-completion
  install, and upgrade paths are out of scope; only "install, then run by PATH from a clean
  prefix".

---

## 8. Stub-proof argument (the observations a stub cannot fabricate)

A stub gate — or a stub artifact — cannot manufacture these concrete observations:

1. **The resolved base-image digest** (e.g. `debian@sha256:…`) of a stock public image, plus the
   **absence probe exiting clean inside that exact container** while the same container then
   installs and runs the binary. A stub that asserts "no cargo" only in-process fabricates
   nothing here; a run in a real image that did contain Rust would be caught by the probe.
2. **The ELF structure of the shipped bytes**: `EM_X86_64` with **no `PT_INTERP`**. This is read
   from the artifact's own file header, not from a claim about it.
3. **The fresh model nonce** (`M8-<hex>`) minted by the runner and passed **only** in the `-p`
   prompt: it appears in `out/turn.txt` only if the installed binary actually contacted the
   gateway. A stub that prints canned text cannot know it.
4. **The artifact SHA-256 and the binary's version line**, both recorded from the bytes under
   test.

Together these mean: the gate cannot PASS against an empty/absent artifact (A1 negative in CI
`--self-test`), against a non-static binary (A2), or in a container that has Rust (A3).

---

## 9. Provenance

Observation rows for this design live in `docs/provenance/ci/97-clean-container-gate.md`. The
artifact contract is owned by #99; the runner's `--self-test` is the CI-executable evidence that
the gate is non-vacuous, and the live container run is the architect's to perform.
