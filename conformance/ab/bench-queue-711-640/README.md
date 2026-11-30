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
| `#640` plain ON | `directives_applied` non-zero | no `turn-summary` line |
| `#640` name-map | `directives_mapped > 0` **and** `directives_malformed` lower than plain ON | no line |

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

This is the one real difference between the two sets, and it is a fact about the tree, not a
choice:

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
- **`#640`** directive counts exist on **no frame field**. They are rendered by
  `task_end_summary` (`crates/jack-cli/src/turn.rs:2829`) into a `jack: reasoning: turn-summary`
  line, which `write_task_end_lessons` emits **to the debug sink** and returns from early while
  the agent is off. The sink is armed by `--debug`/`--debug-file`
  (`crates/jack-cli/src/main.rs:1710`, `jack_provider::debug::install`) — **not** by an env var:
  `JACK_DYN_MEM_DEBUG_FILE` only redirects the path, and the env-alone path installs no provider
  sink, so a `turn-summary` line would go nowhere.

One consequence worth stating plainly: **the stock benchmark adapter passes neither flag**, so a
`#640` trial launched straight from a rendered yaml yields no directive counts. `smoke.py` is what
reads its evidence — it invokes `jack` directly with `--debug-file`, which is why the `#640`
activation check is meaningful even though a scored harbor run needs the adapter to gain those two
flags first. The rendered yaml says this in a comment at the exact spot a launcher would look.

For `#640`, an OFF trial has **no `turn-summary` line at all**. That absence is the OFF arm's
zero and is never converted into zeros — a rendered `0` would claim "armed and fired nothing",
the opposite of what happened.

## Files

| file | role |
| --- | --- |
| `arms.py` | the arm definitions, the judging pairs, and where each set's evidence lives |
| `render_jobs.py` | renders one harbor yaml per arm from `arms.py` |
| `smoke.py` | the activation gate; 2-3 trials per arm, fails on an inert or leaking arm |
| `analysis.py` | per-arm per-task counts, repeats aggregated, seeded paired CI |
| `gate.sh` | CI: proves all of the above still works, with no binary and no model |
| `../jobs/` | where `render_jobs.py` writes the yamls (generated, not committed) |

## Running it

**1. Render the yamls.** Both the binary and its sha256 are required arguments: the artifact under
test does not exist until `#698` finishes, and a yaml carrying a plausible-looking hash would be
worse than one carrying none.

```sh
python3 render_jobs.py \
    --binary ~/Documents/jack698/binaries/jack-<sha>\<sha256> \
    --jobs-dir ~/Documents/jack698/tb/jobs \
    --out ../jobs
```

It prints the exact `harbor run` line for each arm. **The supervisor launches; this directory
never does.**

**2. Pass the activation gate before spending a block.** On the Jetson, where a binary and an
endpoint exist:

```sh
python3 smoke.py --set 711 --jack ~/Documents/.../target/debug/jack --trials 2
python3 smoke.py --set 640 --jack ... --trials 3
```

Exit `0` is ACTIVE. Exit `3` is INCONCLUSIVE and names which arm failed and why — inert (ON never
fired) or leaking (OFF moved, so the arms differ by more than the switch).

**3. Score the queue.**

```sh
python3 analysis.py --jobs-dir ~/Documents/jack698/tb/jobs --set 640
```

Each of the three steps has a `--self-test` that needs no binary, no model and no harbor. Those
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
- **Unmeasured is never zero.** Everywhere: an absent counter block, an absent `turn-summary` line,
  a trial with no `result.json`, a rate over zero valid trials.

## What this directory does not do

It does not launch, build, fetch a node, or spend a block. It does not say whether either switch
helps — that is read against the pre-registration, not here. `gate.sh`'s closing line says so.
