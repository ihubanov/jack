# Bench queue: #711 (companion) and #640 (reasoning agent)

Ready-to-run harbor job configs for the two A/Bs whose binaries do not exist yet, plus the
activation gate that must pass before either block is spent.

This directory adds **no product code and no Rust**. It is the queue: what each arm sets, what
counters prove the arm was armed, how the trials are scored, and what CI can check without a
binary, a model, or a node.

## Why a gate and not just a config

Two A/Bs already ran on this repository and produced nothing, for one reason: **the arm was
never armed.** A switch that never reaches the process and a switch that reaches the process and
does nothing produce the same score, so scoring cannot tell them apart. Only the counters can.

So for each set there is a `smoke.py` that spends 2-3 trials per arm and **fails** unless the ON
arms show non-zero action and the OFF arms show zero:

| set | ON arm must show | OFF arm must show |
| --- | --- | --- |
| `#711` | `steers` or `interrupts` non-zero | both zero |
| `#640` plain ON | `directives_applied` non-zero | no `reasoning_directives` field |
| `#640` name-map | `directives_mapped > 0` **and** `directives_malformed` lower than plain ON | no field |

It emits no effect size, no CI and no verdict. Its closing line says so, because an activation
check that looked like a result would be read as one.

## The arms

All of them come from `arms.py`, which is the only place an arm is defined. The renderer, the
smoke gate and the analysis all import it, so an arm cannot be rendered one way and judged
another.

**`#711` — companion (S1-S4 as one group).**

| arm | env |
| --- | --- |
| `off` | (none of the four) |
| `on` | `JACK_COMPANION`, `JACK_COMPANION_MEMORY`, `JACK_COMPANION_STEER`, `JACK_COMPANION_INTERRUPT` = `1` |

**`#640` — reasoning agent, six arms.**

| arm | env |
| --- | --- |
| `off` | (nothing) |
| `on` | `JACK_REASONING_AGENT=1` |
| `on-map` | `JACK_REASONING_AGENT=1`, `JACK_DIRECTIVE_NAME_MAP=1` |
| `on-og` | `JACK_REASONING_AGENT=1`, `JACK_REASONING_REWRITE_OUTCOME_GROUNDED=1` |
| `on-cf` | `JACK_REASONING_AGENT=1`, `JACK_REASONING_REWRITE_COUNT_FILL=1` |
| `on-exf` | `JACK_REASONING_AGENT=1`, `JACK_REASONING_REWRITE_COUNT_FILL=1`, `JACK_REASONING_EXPLORE=1`, `JACK_REASONING_TRAINING=1` |

`on-og` is #752 candidate 1, the outcome-grounded lesson rewrite. It is a fourth arm of THIS set
rather than a set of its own, and the reason is reachability rather than taste: the rewrite is
reached only from `record_task_end`, which returns `Skipped(GateOff)` unless the reasoning window
is on (`crates/jack-core/src/reasoning.rs:1831`; `is_on()` is `gate` alone, `:386-388`), and
`BASE_ENV` pins `JACK_REASONING_AGENT=off`. A standalone `off`/`on` pair differing by the rewrite
switch alone would therefore be **inert in both arms** — exactly the failure this whole directory
exists to prevent. It also gives the "same task set and attempts as #640" by construction: it is
the same cell, the same task list, the same repeat count and the same
`nvidia/DeepSeek-V4.1-Flash-NVFP4` endpoint, because none of that is restated per arm.

Its pair is `on` -> `on-og`, judged against `on` and never against `off`, for the same reason
`on-map` is: the rewrite is a treatment ON TOP of the armed agent, so an `off`-based comparison
would measure the window and say nothing about the rewrite.

`on-cf` is #752 candidate 2, the code-side count fill, and it is a fifth arm for the same
reachability reason: `apply_count_fill` runs on the set the writer has already had accepted, inside
`record_task_lessons`, which is behind the same window gate. Its pair is `on` -> `on-cf`, and it is
judged against `on` — the shipped writer with no fill — not against `on-og`. The two #752 arms are
deliberately kept apart rather than folded into one: `on-og` changes what the writer is **shown**,
`on-cf` changes what is **stored** afterwards, so an arm carrying both could not say which produced
a movement. Comparing the two candidates to each other would answer "which mechanism is stronger",
a different question from "does either beat the shipped writer".

`on-cf`'s activation witness is the debug sink and nothing else: armed, `apply_count_fill` writes
`#752 count fill: <kind>=taken:..,blocked:..,worked:..,rate:../..,next_failed:.. ... filled=..|none`
and with the switch absent the function is never reached, so no such line exists. The adapter
already passes `--debug-file /logs/agent/jack-debug.log` on every arm, so the queue collects it
with no extra flag. No terminal-frame counter can see this switch — it changes what is stored, not
what a run consults. The shipped-binary test `crates/jack-cli/tests/reasoning_count_fill_752.rs`
pins both directions against a real `jack --print` run.

`on-exf` is #752 candidate 3, training-time exploration, and it carries the fill **too** — that
pairing is the treatment, not an oversight. The peer measured the fill on its own as a null: a
`PREFER` can only be counted for a kind the agent actually **took**, so a kind no lesson mentions
is never taken, the fill has nothing to count, and the set never learns the kind works. Exploration
supplies the takes the fill counts (peer measurement: exploration plus fill moved DS tools 56 -> 78
and recovery 85 -> 102, where the fill alone moved nothing). An `on-exf` arm without the fill would
therefore reproduce the null rather than test the finding. Its pair is `on` -> `on-exf`, against
the shipped writer, and `on-cf` stays in the set so that null remains readable here.

Its activation witness is again the sink: armed, `consult` writes
`#752 explore: forced=<label> kind=<kind> situation=<match_text>` at the forcing site, and with the
switch absent `exploration_pick` returns before it can force anything, so no such line can appear.
Forcing is further bounded to `RunKind::Training` — and since #788 the run kind does not default to
training: an ordinary session is `RunKind::Interactive`, which still learns but is never steered, so
a real task is not hijacked by a stray `JACK_REASONING_EXPLORE`. That is why this arm also sets
`JACK_REASONING_TRAINING=1`; without it the switch would be armed and force nothing, and the arm
would silently measure an inert null. The gate is `RunKind::may_explore`
(`crates/jack-core/src/reasoning.rs`), deliberately narrower than the `may_write` the lesson writer
takes.

Every arm of both sets also carries the **`#698` r2 base env**, copied key-for-key from the
reference yamls of the one run that produced a valid result:

```
JACK_VERIFY_STOP_GATE_RELAY=0   JACK_VERIFY_DONE_CHECK=1
JACK_JUDGE_MODE=library         JACK_JUDGE_CHILD=/opt/jack-judge/bin/jack-hunch
JACK_JUDGE_MANAGED_CONFIG=/opt/jack-config/judge-managed.json
JACK_REASONING_AGENT=off        JACK_SAGE_MEMORY_GATE=off
```

Two of those are worth stating explicitly, because an earlier revision of this directory got them
from the `#592` control instead and was wrong on both counts:

- **`JACK_SAGE_MEMORY_GATE` is `off`, not `1`.** `#592` pinned it on; `#698` pinned it off. The
  gate is not the memory-tier switch (`JACK_SAGE_MEMORY_TIER` is), and leaving it on makes the
  managed local judge fetch a sidecar before the first turn.
- **The library judge is provisioned.** `#592` had no judge at all. `#698` ran with
  `JACK_JUDGE_MODE=library` against a mounted child and managed config, so the renderer emits
  those three mounts (`/opt/jack-judge`, `/opt/jack-config`, `/opt/jack-lessons`). Render them
  without the trees and the renderer *drops* the three keys rather than point them at paths that
  do not exist — library mode is fail-open, so a missing child judges over HTTP while the yaml
  says `library`.

`JACK_REASONING_AGENT` sits in the base as `off` and is the `#640` treatment; the ON arms raise it
to `1`, which is the one key that pair is about. `on-map` is judged against `on`, not against
`off`: `mapped` is a subset of `applied`, so comparing it to the control would say nothing about
the name map.

The control is **absent, not falsy** — the rule `build_arm_envs` already enforces in the frozen
instrument. A switch set to `0` is a different environment from one never set, and only the absent
form is the shipped default.

## How `#752`'s pairs are read — and what "closing the tools gap" means here

`#752` contributes THREE pairs to this set, and they are read the same way because they are the
same kind of claim about different mechanisms: `on` -> `on-og` (candidate 1, what the writer is
SHOWN), `on` -> `on-cf` (candidate 2, what is STORED afterwards) and `on` -> `on-exf` (candidate 3,
which options the agent TAKES, plus that fill). All are judged against `on`, the shipped writer, and
never against each other or against `off`.

The criterion, as pre-registered for ALL THREE pairs: **the treatment arm closes at least half the
tools gap that `on` shows against the one-run baseline, with no recovery loss.** The two halves of
that sentence are different measurements and are NOT averaged into one number:

- **"half the tools gap"** is a paired difference in the `conformance/ab` sense — the same
  `analysis.py` bootstrap over tasks measured in both arms, with the diff taken on the tasks in the
  tool-shaped categories (`software-engineering`, `debugging`, `file-operations`,
  `system-administration`). Half, not "any improvement", because neither mechanism can plausibly
  recover a capability the agent never had: one changes what the WRITER is told, the other changes
  which of the writer's own counts become a stored `PREFER`, and neither changes what the loop can
  do. A smaller movement is a null on this hypothesis, not a weak win.
- **"no recovery loss"** is the guard rail, and it is a SEPARATE claim rather than the complement
  of the first: the same paired read restricted to the `debugging` category must not go negative.
  Read it twice over, once per mechanism, because the two ways it can bite are different:
  a writer told to name concrete triggers can plausibly over-fit — lessons that fire on the exact
  step that failed last time and stay silent on the next novel one — and the code-side fill can
  write a `PREFER` from counts that a *later, different* situation does not bear out. Either way
  the cost lands on recovery first. A gain on the wider set with a loss here is a fail, not a
  partial.

**Both halves need a category split that `analysis.py` does not print today.** This is stated
rather than assumed: `analysis.py`'s paired block (`:1108`ff) walks `arms.PAIRS` over the whole
task list and reads no category at all. The data for the split exists and is pinned —
`bench/tbench2-holdout/holdout.json` carries a `category` per task — so reading the criterion costs
a filter, not a re-run. Written down here so the reader of a finished block knows that the split
must be applied before the criterion can be judged, and does not mistake the whole-set mean for it.

**What this directory does NOT claim.** The activation proof for the rewrite itself lives in the
merged shipped-binary test (`crates/jack-cli/tests/reasoning_task_end_write_640.rs`): armed, the
rewrite message gains the "Outcome-grounded evidence:" block; off, it is byte-identical. Nothing in
the smoke gate can re-prove that, because the block is rendered into the lesson-writer prompt and
is written to no counter and no sink line (`crates/jack-core/src/reasoning.rs:11081`). The smoke
gate earns its place for `on-og` by the different claim that keeps this pair from being inert
twice over: BOTH sides must show `directives_applied > 0`, which proves the shared agent arm is
live on each.

## Where each set's evidence lives — and why it changes the plan

**Both sets read their counters off the terminal `result` frame**, and neither needs an adapter
flag. The adapter tees the stream to `/logs/agent/jack.txt`, so a stock harbor trial carries them:

- **`#711`** counters (`companion_steer`, `memory_duty`) are attached to every terminal `result`
  frame, zeros included (`crates/jack-tui/src/stream_json.rs:643,652`). The adapter tees the
  stream to `/logs/agent/jack.txt`, so a stock harbor trial carries them. **Nothing extra needed.**

  **The result frame is the arming evidence; the `jack-companion` debug lines are not.** Those
  lines (`jack-companion: ...` from `crates/jack-core/src/companion.rs:181`, and
  `jack-companion-steer: ...` from `crates/jack-core/src/companion_steer.rs:822`) go to the debug
  sink and report per-event judgement — what the desk saw and how it ruled. They say nothing about
  delivery or counting, and they are written whether or not an action was taken. The counters that
  decide activation ride the frame, and are present **with zeros** when the desk was armed and
  fired nothing. Grading the debug lines instead is how an earlier run reported the companion
  "armed" while the frame it was actually graded on read zero.
- **`#640`** directive counts ride the same frame as `reasoning_directives`, built the same way
  (`crates/jack-tui/src/stream_json.rs`). They used to exist only on the
  `jack: reasoning: turn-summary` debug line, which the stock adapter never collects — so a scored
  `#640` trial could see its scores and not whether the agent had done anything. That gap is what
  the frame field closes.

The one asymmetry is deliberate: for `#640` the block is **present-with-zeros when the agent is
armed** and **absent when it is off**. With the switch off no directive call is ever made, so five
zeros would claim a measurement nobody took — and an OFF trial would become indistinguishable from
an armed-but-silent one, which is exactly the confusion the activation rule exists to prevent. For
`#711` the blocks are always attached, because both arms do measure.

So a `#640` OFF trial has **no `reasoning_directives` field at all**. That absence is the OFF
arm's zero and is never converted into zeros — a rendered `0` would claim "armed and fired
nothing", the opposite of what happened.

## Files

| file | role |
| --- | --- |
| `arms.py` | the arm definitions, the judging pairs, and where each set's evidence lives |
| `render_jobs.py` | renders one harbor yaml per arm from `arms.py`, mounting an installed prefix |
| `install_bench_prefix.sh` | installs a CI bundle into a prefix on the bench host, then pins + health-checks it |
| `smoke.py` | the activation gate; 2-3 trials per arm, fails on an inert or leaking arm |
| `judge-gate.sh` | the pre-launch judge gate: one container with the job's mounts, fails unless the judge answers AND a verdict is counted |
| `harbor_smoke.py` | the same gate one layer down: 2 trials per arm THROUGH harbor, from the prefix |
| `analysis.py` | per-arm per-task counts, repeats aggregated, seeded paired CI |
| `fixtures/ab815/` | clean-room job dirs + expected readings that pin the AB scorer |
| `gate.sh` | CI: proves all of the above still works, with no binary, prefix or model |
| `../jobs/` | where `render_jobs.py` writes the yamls (generated, not committed) |

## Running it

**0. Install the prefix.** The arm must see the same artifact `#698` scored: the CI linux-x64
bundle installed into a prefix inside a linux/amd64 container, so `jack` sits beside `sage-gui`
(the managed memory node) and `hunch.pyz` (the library judge). A single bind-mounted binary is
what `#728` exists to stop — both arms would run brainless, and the companion's S2 memory duty and
the verify gate both touch memory, so that would measure a different system.

```sh
# on the bench host
conformance/ab/bench-queue-711-640/install_bench_prefix.sh \
    --ci-job 304765 \
    --prefix ~/jack592/prefix-<sha256>
```

It refuses a bundle that carries no `install.sh` (a binary-only artifact cannot make a prefix) and
runs the bundle's own `bundle-pin-check.sh` / `bundle-health-check.sh` against the result, so a
tree that installed but cannot answer is caught here rather than at trial time.

**1. Render the yamls.** The prefix is a required argument and is checked: a directory without
`bin/jack` and `bin/sage-gui` is refused, because that is the brainless mount in another spelling.

```sh
python3 render_jobs.py \
    --prefix ~/jack592/prefix-<sha256> \
    --jobs-dir ~/jack592/tb/jobs \
    --out ../jobs
```

It prints the exact `harbor run` line for each arm. **The supervisor launches; this directory
never does.**

**2. Prove the judge is ALIVE in a container, then pass the two activation gates before spending a
block.**

**(2a) Every harness arm must pass `judge-gate.sh` first.** This is the step that comes before all
the others, and it is not optional. On 2026-12-04 a Qwen4 arm ran six trials with the judge dead
inside the container while the host-side smoke was green — the container is a different machine and
`JACK_JUDGE_MODE=library` is fail-open, so a missing child or an unwritable config degrades to "no
judge" without failing the run. An arm launched with the judge dead is an arm scored on its verifier
alone:

```sh
# on the bench host, once per prefix + judge config, before rendering a block
bash judge-gate.sh \
    --prefix ~/jack592/prefix-<sha256> \
    --judge-tree ~/jack592/judge-prefix-661-35A \
    --judge-config ~/jack592/judge-config-661-35A \
    --base-url http://172.30.40.9:9510 --model nvidia/DeepSeek-V4.1-Flash-NVFP4
```

It starts one throwaway container **with the job's own mounts**, runs one tiny `jack --print`, and
passes only if the startup smoke reports the judge AVAILABLE *and* `judge counters` records a real
verdict (`verdicts >= 1`). The smoke line alone is not enough: the probe runs on the inner transport
before the counting wrapper, so it can answer while every counted call fails. Exit 0 is alive; a
non-zero exit prints the child's exit code and the last stderr lines and is a **do not launch**.
`--platform` defaults to `linux/arm64`; pass `linux/amd64` elsewhere.

It activates the judge and nothing more — it is not an A/B result, and it does not cover a judge
that dies mid-block, which is why `judge_health.py` still runs over the finished trials.

**(2b) The two activation gates.** The first proves the switches reach a process; the second proves
the arm keys and the prefix reach jack *inside a harbor container* and that the counters still
arrive on the trial's terminal frame:

```sh
# (a) the switches reach a process -- on the Jetson, where a live binary and an endpoint exist
python3 smoke.py --set 711 --jack ~/Documents/.../target/debug/jack --trials 2
python3 smoke.py --set 640 --jack ... --trials 3

# (b) the keys and the prefix reach jack inside harbor -- on the bench host
python3 harbor_smoke.py --set 711 \
    --prefix ~/jack592/prefix-<sha256> \
    --jobs-dir ~/jack592/tb/smoke-jobs \
    --task build-cython-ext
```

Exit `0` is ACTIVE. Exit `3` is INCONCLUSIVE and names which arm failed and why — inert (ON never
fired) or leaking (OFF moved, so the arms differ by more than the switch). `harbor_smoke.py` applies
`smoke._judge`, the same rule, so the two harnesses cannot disagree about the same bytes.

**3. Score the queue.**

```sh
python3 analysis.py --jobs-dir ~/Documents/jack698/tb/jobs --set 640
```

Each script has a `--self-test` that needs no binary, no prefix, no model and no harbor. Those
are what `gate.sh` runs in CI.

## How this yaml relates to the `#698` r2 reference

The rendered OFF yaml is the `#698` r2 OFF yaml. It differs in exactly four ways, and each is
deliberate rather than drift:

| field | r2 | here | why |
| --- | --- | --- | --- |
| `job_name`, `jobs_dir` | r2's own | `bench-<set>-<arm>` | one job per arm per set |
| `import_path` | `jack_agent_699:JackAgent` | `jack_agent:JackAgent` | the `_699` adapter exists only on the bench host, not in this repo; see below |
| `task_names` | all 89 tbench tasks | the 25 in `bench/tbench2-holdout/tasks.txt` | the frozen hold-out, fixed order |
| `n_attempts`, `n_concurrent_trials` | `1`, `1` | `2`, `2` | the 2-repeat rule, scored in one job instead of two launches |

Everything else — the agent block, `base_url`, `model_name`, the cache declarations, the seven-key
base env and all six mounts — is byte-identical, and `gate.sh` re-derives the env comparison from
`arms.BASE_ENV` so the two cannot drift apart again.

The one entry above that is **not** a free choice is `import_path`. r2 imported
`jack_agent_699:JackAgent`, a patched copy of the adapter that lived only on the bench host; this
repository has never contained it (`git log --all -S'jack_agent_699'` is empty). The stock
`jack_agent:JackAgent` here differs from it in how the environment reaches the in-container
process, which is precisely what `harbor_smoke.py` exists to prove: it runs arms through real
harbor and reads the companion counters back out of the trial frames. Run it before spending a
queue, and if the ON arm comes back inert, the adapter is the first place to look.

## The scoring rules this encodes

- **Fixed task order and a seed.** `render_jobs.py` reads the fixed order from
  `bench/tbench2-holdout/tasks.txt` rather than keeping its own copy, so the queue and the
  hold-out cannot drift. A shuffled order would move a task's position between arms and let a warm
  endpoint or a cold cache pose as a treatment effect. The bootstrap is seeded, and the seed is
  printed with every interval so two tables can be told apart.
- **2 repeats, aggregated per task — never one trial picked.** With one repeat a flake is
  indistinguishable from a break, and `pass_any`/`pass_all` cannot be computed at all. `analysis.py`
  reports **both** reductions for every arm and every pair, because a verdict that flips between
  them is the finding.
- **`reward_valid is True` is the only validity signal.** An invalid trial is excluded from the
  rate and counted separately. Folding it in would charge the treatment for the runner.
- **Unmeasured is never zero.** Everywhere: an absent counter block, an absent
  `reasoning_directives` field on a trial with no `result` frame, a trial with no `result.json`,
  a rate over zero valid trials.

## The A/B scorer, and the fixtures that pin it

`analysis.py`'s AB mode scores two harbor job dirs — arm R and arm J — in one command and prints,
per task, a binary pass and a second number from `verifier/ctrf.json`. Both reductions, the seeded
paired interval and every exclusion are computed by that mode; the rules below are what it encodes
and what `fixtures/ab815/` exists to hold still.

**The test fraction is secondary, and stays out of the pass rate.** The pass rate is the verdict:
`reward_valid` plus the verifier's reward, reduced over valid repeats. The test fraction — the share
of `results.tests[]` whose `status` is `passed` — is the resolution under that verdict, and it is
reported on its own line rather than averaged into the pass. Folding it in would let a task that
went 9/10 on the tests and still lost the reward read as almost a pass, and it would make the
primary metric change scale whenever a task's test count changed. It is the number that says
"closer" when the verdict says "no", and nothing more.

**An invalid trial leaves BOTH metrics AND the pairs.** A trial is invalid on any of four reasons,
and they are counted per arm, by reason, so the exclusion is auditable rather than a number:

| reason | the trial's own evidence |
| --- | --- |
| `reward_valid_false` | `result.json` says `reward_valid: false` |
| `no_reward` | no `verifier_result.rewards.reward` |
| `listed_invalid` | its dir name is in `INVALID-<arm>.txt` |
| `judge_unavailable` | `agent/jack-debug.log` has `STARTUP SMOKE FAILED`, or a judge block with zero verdicts |

`judge_unavailable` is the `#815` signature: a judge that never answered scores the arm on a
verifier alone and looks like a treatment effect if left in. The rule is `judge_health`'s (the
module the adapter's own gate uses), not a second reading of the sink, so the two cannot disagree
about what a dead judge is. Two neighbouring states are deliberately NOT invalid, because blaming
them would charge an arm for the operator's configuration: a judge left deliberately OFF writes no
judge line at all, and a trial with no debug sink cannot be judged on the rule and is counted as
`unjudgeable` instead. Both counts are printed beside the invalid ones.

An invalid trial is dropped from its arm's rate, from the test fraction, and from the pair — a pair
only keeps tasks measured on both sides, so an invalid repeat drops the whole task for both arms.

`INVALID-<arm>.txt` sits in the job dir, one trial-dir name per line, `#` comments allowed. It is
written by hand after reading the run; the other three reasons are read from the trial itself.

**Load is flagged, never excluded.** `LOAD-WINDOWS.txt` (passed with `--load-windows`) carries the
other work on a shared host as `2026-12-05T22:51Z START` / `2026-12-05T22:53Z STOP` pairs. A trial
whose agent window overlaps any interval is FLAGGED and stays in the numbers — a build beside a
trial is a reason to look, not a reason to drop. Trials with no agent window are counted as
`unflaggable` rather than assumed clean.

**An absent test file is unreported, never zero.** `tests: []`, a missing `ctrf.json`, or a trial
with no `verifier/` at all leaves the fraction `unreported`; the test mean is over the trials that
actually reported, and that count is printed beside it so it can never be read against the wrong
denominator. A zero would claim "every test failed", which is exactly what a missing file does not
say.

`fixtures/ab815/` is the clean room: tiny synthetic job dirs, no benchmark data, one case per rule,
each rule exercised in BOTH arms. `EXPECTED.md` records the expected reading per case, says next to
each number whether it is counted or excluded, and derives the arm means by hand — so the values
are calculated, not copied off a run. `run.sh` greps those expectations out of the doc itself and
fails on any drift; `gate.sh` runs it, then corrupts one value in a temporary copy and requires it
to go red, because a fixture runner that can only pass is decoration.

**What the fixtures do not claim.** They say the scorer's arithmetic is the arithmetic the doc
derives. They do not say either arm helps, do not cover harbor's own collection, and are not a
substitute for a green `harbor_smoke.py` on the bench host — the trials are hand-written to
harbor's shape, not produced by it.

## What this directory does not do

It does not launch, build, fetch a node, or spend a block. It does not say whether either switch
helps — that is read against the pre-registration, not here. `gate.sh`'s closing line says so.
