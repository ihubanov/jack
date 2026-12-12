# "all-on" A/B — gate mapping and what this run can actually measure

**Status: PREPARED, NOT QUEUED. Blocker 1 is now RESOLVED; blocker 3 still stands.** Nothing
here has been launched.

The `ab4` done-check A/B is **CLOSED** as of 2026-11-18T15:14:27Z (`finished_at`,
`n_running_trials: 0`), all three arms final:

| arm | valid | pass | mean |
|---|---|---|---|
| `ab-base` | 25 | **14** | 0.560 |
| `ab-thinking-off` | 25 | **8** | 0.320 |
| `ab-donecheck-on` | 25 | **10** | 0.400 |

Paired over the same 25 tasks: **base 14 → done-check 10, Δ = −4** (7 lost, 3 gained). The
25th task `train-fasttext` timed out (`AgentTimeoutError`, 3600 s) in **both** arms, so it
contributes 0 to both and moves neither side of the delta. **The −4 is not attributable to
the gate**: 2 of the 7 losses are provider `HTTP 502`s, 3 are degraded 2317 B timeouts/non-zero
exits, and only 2 (`model-extraction-relu-logits`, `mteb-leaderboard`) are clean-exception
losses — and of those, `model-extraction-relu-logits` is the judge-unreachable case below.
Against 3 gains that include one timeout-to-pass flip, the arm does not separate the gate's
mechanism from harness noise.

## The gate mapping the plan's wording implies, measured against the tree

> **Superseded for the switch name by #609 (2026-11-20). Read this box before the table.**
>
> The table below is a *historical measurement at `144331f7`* and is left intact because its
> numbers were true at that sha. The name it calls non-existent has since been replaced: the graph
> pilot is now **ONE switch, `JACK_GRAPH`, ON by default**, covering the planner split and the
> worker pool together. `JACK_GRAPH_PLANNER` and `JACK_GRAPH_WORKERS` are no longer product knobs —
> they survive only as deprecated aliases (a falsy value turns the whole pilot off, with a
> one-line debug note; a truthy value does nothing). The fixed pool *size* those names suggested is
> **retired**: the width is computed per round from how many ready subtasks are mutually
> independent, bounded by `JACK_GRAPH_MAX_WORKERS` (default and ceiling 8). There is deliberately no
> reachable state with one half on and the other off.
>
> **Consequence for every arm in this directory:** you can no longer isolate planner from workers,
> and you cannot pin a pool size — only CAP one. A "two executors" arm permits but does not promise
> two: on a plan that declares no disjoint write sets the computed width is 1. Report
> `graph_counts.max_width_used`, which is the measured width, and never the number you asked for.
> Any older text here that says an arm
> "turns the planner on with the pool shut" is describing a configuration that no longer exists.

The plan names three switches: `JACK_VERIFY_DONE_CHECK=1`, `JACK_GRAPH_PLANNER=1`,
"Stage 0 gate on". At `144331f7` only the first existed. Measured at `144331f7` (`origin/main` as of
12:23Z 2026-11-18) and on the A/B binaries (`94051a4e` sha `db35f236d2c8b736`;
`de0bed0d` sha `6fd23f98…`):

> **Correction (2026-11-18):** an earlier version of this file cited `main-ro` `a30bfc76` as
> "(= `origin/main`, 0 behind)". That is stale — `git rev-list --count a30bfc76..144331f7`
> is **7**. The switch table below was re-measured at `144331f7` and is unchanged, but the
> ancestry rows in "What is merged vs. what is wired" are, and have been corrected. The
> `agent.rs` line reference was also wrong (6578 → **6581**).

| plan's switch | real variable | evidence (as measured at `144331f7`) |
|---|---|---|
| `JACK_VERIFY_DONE_CHECK=1` | **exists**, opt-in default **OFF** | `crates/jack-core/src/verify.rs:205`; present in binary strings |
| `JACK_GRAPH_PLANNER=1` | at that sha: **did not exist**. **Now:** deprecated alias for the pilot | since #609 the product switch is `JACK_GRAPH` (ON by default) resolved once in `crates/jack-core/src/planner.rs` (`GraphSwitch`); a falsy alias turns the pilot off, a truthy one does nothing |
| "Stage 0 gate on" | **no separate flag** — Stage 0 is gated by the same done-check | `agent.rs:6581` `let derived = if settings.done_check {…}`; `prove_goal` (`agent.rs:6596`) runs only on those derived criteria |

So at `144331f7` "all-on" **was** `JACK_VERIFY_DONE_CHECK=1`, and the `JACK_GRAPH_PLANNER` line in
the yamls was a **no-op**. That is no longer the situation: `JACK_GRAPH` is a real, wired switch and
it is ON unless told otherwise, so an "all-on" arm and an unconfigured run are now the *same*
configuration. A meaningful arm has to CAP pool width (`JACK_GRAPH_MAX_WORKERS`, and read
`max_width_used` to see what was actually reached) or opt out (`JACK_GRAPH=0`); setting
`JACK_GRAPH=1` alone buys nothing but explicitness.

## What is merged vs. what is wired

Measured with `git merge-base --is-ancestor <sha> 144331f7` — **all four exit 0**, so all
four are in `origin/main` as of 12:23Z 2026-11-18. (The earlier text said CAS/lease was
not an ancestor and the graph store was in `a30bfc76`; both statements were about the stale
sha and are superseded.)

- **#609 Stage 0** — merged (`1a86fe7e`, `8e65b9cb`). Gates on `done_check`, see above.
- **#610 graph store** — merged (`998b6a6c`).
- **#610 CAS/lease** — merged (`b28f02c3`).
- **#609 Stages 1–3** — **still not wired**, and the orphan has moved rather than closed.
  At `144331f7` the graph now lives in the `jack-graph` crate: `crates/jack-graph/` exists
  and `[workspace.dependencies]` declares it (`Cargo.toml:46`), but **`jack-core` does not
  depend on it** — `crates/jack-core/Cargo.toml` contains no `jack-graph` line, and the
  only `jack_graph` occurrence anywhere in `crates/` is a *comment*. That comment
  (`crates/jack-core/src/lib.rs:63`) claims *"Core depends on it and imports
  `jack_graph::{Graph, Journal, ...}` directly"* — there is no such dependency edge and no
  `use jack_graph`. The comment asserts wiring that does not exist; that is a defect in its
  own right and must not be read as evidence the graph is connected.

**Consequence for attribution, stated before the run:** this A/B measures the
**evidence-gated completion path (#600 + #609 Stage 0)**. It does *not* measure the
persistent graph, the adaptive planner split, or multi-worker CAS. A result here must not
be reported as "all #609 stages".

## The yamls

`job-ab-allon-flash.yaml` and `job-ab-allon-qwen.yaml`, mirroring the live
`job-ab-donecheck-on.yaml` shape exactly (agent `jack_agent:JackAgent`, dataset
`tasks/terminal-bench-2`, docker, read-only binary mount, `n_attempts: 1`).

**Before launch, fill in the binary mount.** Both yamls carry
`source: /tmp/jshare2/jack-<BUILD>` as a placeholder. Point it at the actual staged binary
and record its sha256, exactly as the queue scripts do (`binary under test: … sha256=…`).
A run whose mount is not pinned to a named sha is not reportable. The two older staged
binaries, verified by `file`: both are `ELF 64-bit LSB pie executable, x86-64, static-pie linked` —

| binary | sha256 (short) | commit | contains #609 Stage 0 / #610? |
|---|---|---|---|
| `jack-94051a4e` | `db35f236d2c8b736` | 2026-11-17 19:34Z | **No** — all four shas are non-ancestors |
| `jack-de0bed0d` | `6fd23f98e078ce66` | 2026-11-18 05:45Z | **No** — all four shas are non-ancestors |
| **`jack-144331f7`** | **`4a672ecc5d74e7e8…`** | **2026-11-18 14:42Z** | **Yes** — contains `1a86fe7e`, `8e65b9cb`, `998b6a6c`, `b28f02c3` |

**The binary to mount is now `jack-144331f7`** — the CI artifact for `main` @ `144331f7`
(pipeline `10613`, `build` job `257284`), no laptop build required. The tarball
`jack-v0.2.0-g144331f75fec-linux-x64.tar.gz` was downloaded and its shipped sha256
`38fa0509dfcefd0a…` verified **OK**; the extracted binary is staged on the Mac at
`/Users/sniffski/Documents/jack592/binaries/jack-144331f7`, 14,145,704 B, sha256
`4a672ecc5d74e7e86913edb137cf057849593ad124026f4e5b6c317e2dfee98d` (verified byte-identical
by re-hashing on the Mac after transfer). Artifacts expire 2026-11-25T12:43Z.

**Measured on that binary, and it settled the naming question for that sha:** `JACK_VERIFY_DONE_CHECK`
= 1 occurrence, **`JACK_GRAPH_PLANNER` = 0**. So on `jack-144331f7`, "all-on" was only the
done-check flag. **`jack-144331f7` therefore must not be the mount for a graph/planner arm** — mount
a build at or after #609's single switch, or the arm is inert (#604).

Concurrency matches each model's existing configs: Flash `2`, Qwen `1` (the Qwen endpoint
has 8 slots shared with other lanes).

## Blockers to launch — as of 2026-11-18, this run cannot measure what it claims

Verified read-only; nothing here has been acted on.

1. ~~**No binary contains the code under test.**~~ **RESOLVED 2026-11-18.** `1a86fe7e`,
   `8e65b9cb` (#609 Stage 0), `998b6a6c` (#610 store) and `b28f02c3` (CAS/lease) are all
   non-ancestors of `94051a4e`/`de0bed0d`, but pipeline `10613` for `main` @ `144331f7`
   succeeded and its `build` job `257284` produced the artifact now staged as
   `jack-144331f7` (see the table above). Note the *newer* main `ed59ec1b` (pipeline `10616`,
   `build` job `257472`, 49,412,264 B, expires 2026-11-25T13:10Z) also has an artifact if a
   later commit is wanted — but at `ed59ec1b` `crates/jack-core/Cargo.toml` **still** has no
   `jack-graph` line, so a newer binary does not change the attribution caveat.
2. **The mount is not a pin.** `source: /tmp/jshare2/jack-<BUILD>` is a literal placeholder;
   under `set -euo pipefail` it does not resolve. Two further problems with the path itself:
   the scratch-on-disk rule forbids `/tmp`, and `/tmp` on the Mac is not the container's
   `/tmp` — the bind source must exist on the host at launch. The staged path above is
   on-disk under `~/Documents/jack592/binaries/` and is the value to pin.
3. **No judge exists, so the run is likely BLOCKED-no-measurement.** Nothing listens on the
   judge's default port `8791` on the Mac (`lsof -iTCP:8791 -sTCP:LISTEN` → empty) and no
   `hunch`/`judge` process is running. `jack_agent.py` forwards no `JACK_JUDGE_*` (only
   `JACK_MODEL`, `JACK_PROVIDER`, `JACK_API_KEY`, `JACK_BASE_URL`, `JACK_SAGE_MEMORY_GATE`),
   and inside a container `127.0.0.1` is the container. This is registered prediction **P0**:
   the arm's numbers are BLOCKED, never evidence either way. **This is now the only blocker
   that decides whether the run measures anything.** It is confirmed, not merely suspected,
   by the closed done-check arm: the exact string `judge is not configured` appears in
   **1 `ab-donecheck-on` trial** (`model-extraction-relu-logits`, reward 0.0, 2 occurrences)
   and **0 trials** of `ab-base` (25) or `ab-thinking-off` (25) — measured per-arm by
   `grep -ci` over every `agent/jack.txt`.
4. **The Mac is occupied.** As of 13:12Z four drivers were still armed (`81686`
   `592-ab4-queue-de0bed0d.sh`, `45746` `592-qwen-thinking-queue.sh`, `59909`
   `592-ab-597-qwen.sh`, `15617` `592-ab4-queue.sh`), though `ab-donecheck-on` has since
   finished. The de0bed0d queue would spend the host on a binary that cannot answer the
   question — a supervisor call, not this lane's.

## The hold-out is not equally comparable across the two models — measured

25-task hold-out, `terminal-bench/` prefix normalised:

| baseline | present | valid | pass |
|---|---|---|---|
| `jack-flash-full` | **25/25** | 25 | **12** (48%) |
| `jack-qwen` | **19/25** | 13 | **0** |

Six hold-out tasks have no Qwen baseline at all (`build-cython-ext`,
`fix-code-vulnerability`, `gcode-to-text`, `model-extraction-relu-logits`, `regex-log`,
`train-fasttext`). A Qwen arm can therefore only be scored on 19 tasks, and its baseline is
**0/13 on valid results** — it is not a paired comparison in the sense the Flash arm is.
Predictions for Qwen are written as a lower bound, not a verdict.

## Counting stall incidents — `stall-incidents.py`

`stall-incidents.py` is the durable form of the #120 criterion 2 recount. That criterion is a claim
about a COUNT ("every incident is counted, zero unexplained, each with a test"), and the 2026-12-11
count was taken with an ad-hoc script that was never committed, so nothing could re-derive it. This
tool re-derives it.

```
python3 conformance/ab/graph-planner/stall-incidents.py [LOGDIR ...] [--since WHEN] [--json PATH] [--no-fail]
python3 conformance/ab/graph-planner/stall-incidents.py --self-test
```

It counts the three shapes the criterion names — a subtask claimed and never finished, a parent
idling on a dead child, a lost lease — over `~/.jack/debug` by default, and prints the evidence for
each *explained* row so a zero can be re-checked rather than believed. `--since` defaults to the
criterion's `-48h` window. It exits 1 on an unexplained row, so it works as a check.

Read its `--self-test` before changing a pattern: the two false-positive shapes (a `stalled=0`
planner line; a `lost-lease` hit inside a Bash `command=`) are carried there with deny controls.

Known limit, printed on every run: a build that predates #131 writes no `swept=`/`already_claimed=`,
so on a window that old shape 3 can only be read off `lost=`. The tool reports which pool line
format it saw for exactly that reason.
