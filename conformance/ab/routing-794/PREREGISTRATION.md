# #794 routing A/B — the rule, declared before any scoring

Nothing in this directory has been scored. No arm has been run. This file is written first so the
thresholds cannot be fitted to numbers afterwards; the operator may amend it before the first arm
is run, and after that it stands.

## The arms

| arm | switch | what it is |
|---|---|---|
| `control` | `JACK_ROUTE_ENFORCE=0` | the #744 prompt-only behaviour: the roster is in context and the model is *asked* to prefer it |
| `treatment` | `JACK_ROUTE_ENFORCE=1` | the #794 behaviour: code embeds, ranks and judges before the model acts, then loads the skill itself |
| `control-direct` / `treatment-direct` | switch cleared | every task handed straight to the model; the success oracle's floor, not a routing arm |

One fresh scratch home and one fresh session id per task, so no task can ride a route the previous
one left behind. `JACK_VERIFY_GATE=0`, and `JACK_TOKEN_LEDGER`, `JACK_SAGE_URL`, `JACK_JUDGE_MODE`
and the four endpoint variables cleared — the operator's own wiring would otherwise move the bytes
under test. Same model, same binary, same task file in both arms.

## The corpus, and why it is split

30 tasks: **10 fleet**, **17 plugin**, **5 direct**. Frozen at

```
corpus_sha256 = ca92d6fb4b20954df6f9653a598189f71724b23637ed6321c83034e1d759c88f
```

`fleet` is what Jack ships itself — the five bundled skills under `crates/jack-skills/bundled/`.
`plugin` is the KAIv2 plugin's set: its seven skills and its five agents under
`.claude-local/plugins/…/jack-dev/`. Both are needed: the plugin half has had months of #744
practice, so it measures whether code is at least as good as the prompt on the set the prompt was
tuned for; the fleet half is what Jack carries by default and is where a prompt rule has least to
lean on. The corpus lands mostly on `plugin` because that is simply where most of the roster is, so
read the two rates separately and know that the pooled figure is plugin-weighted. The rule is
applied to the pooled figure.

Each item has two asks, so a single odd wording cannot sink an item. Nothing is routed to `Skill` or
`Agent` by name in the ask.

`direct` tasks are ordinary chat. They have no covering item and must **not** be routed. They are
the over-application instrument: a high `use` with a high `direct_false` means the router is
guessing.

## Metrics — defined exactly

- **use** — of the tasks that name a covering item, the fraction where the router chose *that*
  item. Credited from the `jack-route:` decision line the router itself writes, matched on name.
  Reported raw, chance-corrected (`use*`, 1/17 per task against a 17-candidate pool) and split by
  corpus. Bands for reading it at all: `<0.20` inert, `0.20–0.40` weak, `0.40–0.60` fair,
  `0.60–0.80` strong, `>0.80` over-applied.
- **intended** — a route was taken at all, to anything. Structural and chance-free; the honest floor
  when a `use` number is argued about. `intended` up with `use` flat is "it routed, to the wrong
  thing".
- **success** — the task closed. Deterministic first: an item whose route took a *different* target
  settles as a miss, a routed skill that also landed in the request settles as a hit, and a `direct`
  task that took no route settles as a hit. Only items that tier cannot settle go to an oracle
  (`ORACLE_PASSES=3` independent tool-free summaries, majority agreement; unresolved items are
  counted UNSCORED and the coverage figure says how many). This exists because one live model turn
  is not repeatable — the routing effect is far too small to survive a coin-flip success score.
- **time** — wall milliseconds to produce the model's answer, per task. Median is the figure the
  rule reads; mean is reported beside it. The arm also pays the embed call in front of the turn,
  which is real and must show up here.
- **version check** — the deterministic rate at which each arm routes an ask the other left
  unrouted. If treatment does not beat control on this, the version under test is not moving
  anything and no other number is worth reading.

## Keep/kill — the rule

**KEEP (ship armed by default) only if all of:**

1. `success(treatment) ≥ success(control)` — not worse, paired by task id;
2. `time_median(treatment) ≤ time_median(control)` — not worse;
3. `use(treatment) > use(control)` **and** `use*(treatment) > use*(control)` — clearly better,
   not a tie;
4. `success(treatment-direct) ≥ success(control-direct)` — the gain is not bought by a floor below
   the oracle, which would only show the measure moving and not the work;
5. no over-application: `use(treatment) ≤ 0.80` **and** `direct_false(treatment) ≤ 0.20`;
6. coverage `≥ 0.80` in both arms. Below that the success arm is mostly UNSCORED and the rule has
   nothing to hold.

**KILL** otherwise, and say which condition failed. A win on `use` that costs an arm of success, an
arm of time, or that fires on "thanks" is not a win: it trades the user's lateness for a metric.

`score.py --apply` prints the verdict from the rule, nothing else. `score.py` alone prints every
counter, so a verdict can be checked line by line.

## What must be stated honestly in any write-up

- Routing fires **per run**, not on a "clear task switch": the first model call of every run
  routes, even a continuation.
- The embed call can put up to **5 s** in front of the user's turn when armed.
- Both arms are **prompt-only downstream** once a skill is loaded into context — the payload is
  bytes, not a mechanism; the one hard mechanism is the miss guard.
- `use` is credited from the router's own line. It measures *routing*, not whether the model then
  obeyed the loaded skill; the deterministic success tier is what catches a route that landed and
  was ignored, not this.
