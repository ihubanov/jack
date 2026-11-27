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
