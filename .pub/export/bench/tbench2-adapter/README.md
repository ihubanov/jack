# Terminal-Bench 2.0 adapter for Jack

`jack_agent.py` exposes the `jack` CLI to [Harbor](https://github.com/laude-institute/harbor)
as an installed agent, so it can be scored on the same tasks as Terminus 2.

It lives here, under `bench/`, for two reasons:

* It is the **vehicle** for a measurement, not a conformance gate. `conformance/ab/` is the
  flag-gated A/B *instrument* — it measures a flag's effect and never infers a number. This
  adapter is what those runs point `import_path` at, alongside the `bench/tbench2-holdout`
  task list. Keeping the harness and the thing it drives apart is why they are not nested.
* It is tied to the Terminal-Bench task format (`task.toml`, `/logs/agent`, per-task
  `[agent] timeout_sec`), which is what the rest of `bench/` is about.

Bringing it in from the ignored scratch copy (`jack-spec/.tmp-glapi/jack_agent.py`) is
deliberate: a fix that lives only in an ignored directory cannot be reviewed or CI-checked.

## Usage

```toml
[[agents]]
import_path = "jack_agent:JackAgent"
model_name  = "Qwen/Qwen3.6-35B-A3B"
base_url    = "http://host.docker.internal:8081"
```

Put this directory on `PYTHONPATH` (or copy `jack_agent.py` next to the job file) so the
import path resolves. The container must be `linux/amd64` — the Jack binary is built
`x86_64-unknown-linux-musl` by `scripts/release.sh`. On an arm64 Mac that means the task image
runs under emulation.

## The in-container deadline (#621)

Harbor enforces the per-task agent timeout with
`asyncio.wait_for(agent.run(...), timeout=agent_timeout_sec)`. When that fires it abandons
the coroutine and tears the environment down, and the SIGTERM it sends never reaches the
`jack` process inside the container. A timed-out trial therefore wrote no terminal `result`
frame — no `graph_counts`, no `usage` — which is exactly the trial a planner A/B most needs
to count. In one 25-trial A/B, only 8 carried `graph_counts`, and every one of the 17 that
reported nothing had timed out.

The product side is fixed in !1629: a SIGTERM'd `--print --output-format stream-json` run now
emits a terminal frame with `stop_reason: "interrupted"`, `graph_counts` (zeros included) and
`usage`, then exits 143. This adapter's job is to make sure the signal actually arrives.

So the deadline is applied **inside the container**, a margin before harbor's:

```
printf ... | exec timeout --preserve-status -s TERM -k 10 <limit-30> jack --print ...
```

* **30 s inside the limit** — the margin is not slack for work; it is the guarantee that the
  in-container timer fires first, so jack's own cancellation path wins the race and gets to
  write the frame. It has to cover jack's teardown (`STOP_TEARDOWN_DEADLINE` = 5 s,
  `crates/jack-cli/src/turn.rs`) plus emitting the frame, so 30 s leaves ~25 s of headroom.
* **`-k 10`** — SIGKILL at `limit-20 s` if TERM were ever ignored, still 20 s inside harbor's
  kill.
* **`exec`** — replaces the pipeline stage with `timeout`, so `timeout` forks `jack` directly
  and the TERM lands on the `jack` process rather than an intermediate shell.

### How the limit is read

Harbor **cannot** give it to an import-path agent: `Trial._init_agent` injects
`agent_timeout_sec` into the constructor only for the oracle agent. `run()` receives just
`instruction`, `environment` and `context`.

The two inputs it *can* see are both on the host filesystem, and they are composed with
harbor's own formula (`min(base, max) * multiplier`, mirroring `_resolve_timeout_sec`):

| input | source | harbor's use |
|---|---|---|
| `[agent] timeout_sec` | `<task dir>/task.toml` | the task's budget |
| `agent.override_timeout_sec` | `<trial dir>/config.json` | wins over the task value |
| `agent.max_timeout_sec` | `<trial dir>/config.json` | cap |
| `agent_timeout_multiplier` | `<trial dir>/config.json` | scale (falls back to `timeout_multiplier`) |

`environment.environment_dir` is `<task dir>/environment`, so the parent holds `task.toml`;
`config.json` is written in `_init_result()` before the agent runs, so both are readable by
the time `run()` is called.

If either read fails, no deadline is applied and the run is unbounded **as before** — an
invented limit is worse than none, because a too-short deadline would cut short a run that
still had budget. A budget of 60 s or less uses half the budget instead of the fixed margin.

If the image has no `timeout` binary (it is coreutils, alongside the `stdbuf` this already
needs), the command falls back to the un-deadlined pipeline in-shell rather than failing the
trial.

## Verifying

The module is self-checking, without a container:

```sh
python3 -m py_compile bench/tbench2-adapter/jack_agent.py
python3 bench/tbench2-adapter/jack_agent.py --selftest
```

`--selftest` asserts the deadline arithmetic on multiple real budgets (900 -> 870,
3600 -> 3570, 1800 -> 1770, 1200 -> 1170, 2400 -> 2370), that the margin stays inside every
budget and above jack's 5 s teardown, that the generated command contains `exec timeout
--preserve-status -s TERM`, and — when the Harbor task cache is present on this host — that
`task.toml` parsing returns the real per-task values.

## The judge must be alive before any A/B (#802)

In the 2026-12-04 speed A/B, **no trial in 112 got a Hunch verdict**. Every judge-gated
behaviour — done-check, stop-check, verify gates, memory-gate decisions — was therefore OFF in
both arms, and nothing in the results said so. The A/B measured the arms without the judge.

So a cell now records what its judge did, and a cell is not trusted until that is checked.

### What the judge was

The managed config carried `one_token` against a reasoning backend (`Qwen/Qwen3.6-35B-A3B`)
and named no `reasoning` key. On that backend a constrained read returns **no content at all**
— measured: `max_tokens=1` gives `finish_reason=length` and an empty `content`, and even
`max_tokens=64` spends the whole budget on `reasoning_content`. The verdict token is never
emitted, so the child errors and the smoke reports the judge unavailable in ~1.4 s.

The real off-switch is `chat_template_kwargs.enable_thinking=false`, which jack builds in
`thinking_off_body` — but only reaches the child through `env_with_thinking_off`, which is
reachable only via `plan_for`, i.e. only when `JACK_JUDGE_PROVIDER_AUTO` is **on**. That flag
defaults off, so the fragment never shipped. Hunch's own `reasoning: "off"` is
`reasoning_effort: none`, which #679 already measured as *not* the off-switch on this wire.

**Before an A/B:** set `JACK_JUDGE_PROVIDER_AUTO=1` (on a reasoning backend) or name the
backend's own thinking-off switch. Do not launch a judge-gated arm on the default.

### Per trial

`populate_context_post_run` records four siblings of `jack_result`:

| key | meaning |
|---|---|
| `judge_unavailable` | `True` configured and never answered · `False` it answered · `None` no judge configured |
| `judge_health` | the same, as the word `unavailable` / `alive` / `off` |
| `judge_calls` | calls that reached the transport |
| `judge_verdicts` | calibrated verdicts actually produced |

Three-valued on purpose: a deliberately judge-off arm is a legitimate configuration and must
not read as broken, so `None` stays distinguishable from `True`.

### Per cell — the gate

```sh
python3 bench/tbench2-adapter/judge_health.py report <trial-dir>...   # a reading, exits 0
python3 bench/tbench2-adapter/judge_health.py gate <trial-dir>... --require 0.95
```

`gate` exits non-zero when the alive share is below `--require`, and names the share first in
its line (`1/4 alive (25%), 1 unavailable, 2 off`) because that share is the reading's caveat.
An `off` trial does **not** count as judged. `python3 judge_health.py selftest` checks the
classifier without a container or a job.

Read-only: neither command launches or touches a job, so both may be run against a finished
run's directory.

### Per run — the share beside the columns

```sh
python3 bench/tbench2-adapter/judge_health.py cells <jobs-dir>                     # every cell
python3 bench/tbench2-adapter/judge_health.py cells <jobs-dir> <cell>... --require 0.95
```

`cells` reads a whole jobs dir the way `analyze.py` does — one line per cell, named by cell — so
the share sits beside the columns it qualifies instead of in a separate reading someone has to
remember to run. Every cell prints, including an empty one: the failure that matters is a cell
that ran with its judge dead and otherwise looks completely normal.

`--require` gates the **run** on the **worst** cell, not the average — an A/B is only as
judge-alive as its weakest arm, and averaging would let one healthy arm cover for a dead one. A
jobs dir with no cells is not a pass. Exit is non-zero below the requirement.

Pass `--require 0.95` before trusting any judge-gated comparison, and if it fails, fix the judge
before reading the timing columns at all.

