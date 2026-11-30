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

**`#640` — reasoning agent, three arms.**

| arm | env |
| --- | --- |
| `off` | (nothing) |
| `on` | `JACK_REASONING_AGENT=1` |
| `on-map` | `JACK_REASONING_AGENT=1`, `JACK_DIRECTIVE_NAME_MAP=1` |

Every arm of both sets also carries `JACK_VERIFY_DONE_CHECK=1` and `JACK_SAGE_MEMORY_GATE=1`,
because the `#592` control ran with both (`conformance/ab/graph-planner/592-ab611-split-queue.sh:168`).
A pair that dropped them would differ by more than the switch under test. `on-map` is judged
against `on`, not against `off`: `mapped` is a subset of `applied`, so comparing it to the control
would say nothing about the name map.

The control is **absent, not falsy** — the rule `build_arm_envs` already enforces in the frozen
instrument. A switch set to `0` is a different environment from one never set, and only the absent
form is the shipped default.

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
| `harbor_smoke.py` | the same gate one layer down: 2 trials per arm THROUGH harbor, from the prefix |
| `analysis.py` | per-arm per-task counts, repeats aggregated, seeded paired CI |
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

**2. Pass the two activation gates before spending a block.** The first proves the switches reach a
process; the second proves the arm keys and the prefix reach jack *inside a harbor container* and
that the counters still arrive on the trial's terminal frame:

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

## What this directory does not do

It does not launch, build, fetch a node, or spend a block. It does not say whether either switch
helps — that is read against the pre-registration, not here. `gate.sh`'s closing line says so.
