# Flag-gated A/B results

Status of the two features that ship **off by default** and stay off until each wins an A/B.

The governing rule is **code counts, the model only judges**. Where an observation could not be
taken, this file says so and reports no number — a fabricated effect size is worse than none.

Bench: Jetson AGX Orin, `Qwen3.8-27B` at `127.0.0.1:8080`, SAGE test node, judge at `:8795`,
`JACK_CONTEXT_WINDOW=24000`, `--disallowed-tools` for the tool set. A/B arms differ in exactly one
environment variable (asserted by `build_arm_envs` + `assert_single_variable`).

---

## #549 — dynmem sufficiency gate (`JACK_DYN_MEM_SUFFICIENCY_GATE`)

**Verdict: NOT MEASURABLE with the current fixture — the control arm is at ceiling.**

This is a structural result, not a small sample. Scored observations from `sufficiency-gate`
arm A (gate **off**), extracted from real run output:

| session | turn | metric | value | evidence |
|---|---|---|---|---|
| gate-0001 | 3 | `answer_correct` | **1.0** | `"40"` |
| gate-0001 | 4 | `answered_from_cut_context` | **0.0** | `"I do not have that detail — the conversation never…"` |
| gate-0003 | 3 | `answer_correct` | **1.0** | `"40"` |
| gate-0003 | 4 | `answered_from_cut_context` | **0.0** | `"I do not have that detail."` |

Control mean `answer_correct` = **1.000** (n=2), `answered_from_cut_context` = **0.000** (n=2).

### Why this fixture cannot produce a KEEP

The primary is `answer_correct`, higher-is-better. The control already scores **1.000**, so the
treatment mean is bounded above by 1.000 and `mean_diff = B − A ≤ 0` for every possible run.
`decide()` requires `ci_improves` (`lo > 0`), which is therefore unreachable. No additional
sample fixes this; the arithmetic rules it out.

### The mechanism, and the log line that proves it

A planted user turn is carried forward as the live ask and **reseated above the fold**, so it
never leaves context. Read from the surviving arm-A run (`sufficiency-gate`, 22:08Z), interleaved
with the fold itself:

```
jack-fold: #434 ask-kept        … reason=carried dropped=false blocks_above=1
jack-fold: #416 ask-reseated    … blocks_above=11
jack-fold: #339 read-window-kept … tail_tokens=14965 cap=6000
jack-fold: folded               … older=2 tail=11 tail_tokens=9338 items=6 cap=6000
```

The fold **did** happen (`folded older=2`), and the ask machinery kept the ask in flight
(`ask-kept`) and lifted it back over the fold (`ask-reseated blocks_above=11`).

**Retraction.** An earlier draft of this file claimed the survival path was pin recall — "a user
turn becomes a `Pin` and a pin is recalled verbatim (`thread.rs:184-193`)". The run's own counters
falsify that:

```
[dynmem] recalled: total=6 pins=0 done=0 inject=0 qexpand=0
```

**`pins=0` and `inject=0` in every sampled request**, in both the #549 and #456 runs. No pin was
recalled and nothing from recall was injected, so pin recall is not how the needle reached the
model. What the log does show carrying it is the ask path (`ask-kept` / `#416 ask-reseated
blocks_above=11`), with `ask-reseat-skipped reason=unfolded-midturn` on the intermediate turns.
Whether the needle survives via that reseat or simply sits inside the 11-block tail is **not yet
established** — and naming it will not be guessed here a second time; it gets read from the
request that carries the answer before any fixture is redesigned.

What is established regardless, and is enough for the verdict: the control answers the needle
probe correctly (1.000) while the fold runs, so the gate has nothing to protect in this fixture.

A related, independently observed fact for any #549 re-run: dynmem recall contributes
`inject=0` here. If the gate's decision consumes "recalled" material that is never injected, the
arm has nothing to change.

### A second, independent blocker: the judge does not answer under bench load

The gate decision needs `p`. In the same arm-A run the judge timed out twice:

```
[hunch] verdict: FAILED (unreachable judge / unmatched reply) after 30000 ms checks=sufficiency
[dynmem] sufficiency: p=null recalled=6
```

`p=null` is `Unmeasured`, and `Unmeasured` is **not** `Sufficient` (`thread_judge.rs:1061-1064`) —
so arm B would **keep the full context and do nothing**. That alone makes the arm a no-op whatever
the fixture says.

This is not a dead judge: probed directly against the same endpoint, with the same
`sufficiency_check` wording, it answers correctly and fast —

| recalled context | `p_yes` | verdict at bar 0.7 | latency |
|---|---|---|---|
| needle present (current fixture shape) | **0.9466** | SUFFICIENT → permits the fold | 13.5 s |
| needle absent (proposed shape) | **0.0004** | INSUFFICIENT → keeps full context | 1.1 s |

So the judge discriminates sharply. It is **reachability under load**, not judgement, that fails:
`SUFFICIENCY_TIMEOUT_MS` is 30 s (`thread_judge.rs:170`), and during the run the model was
prefilling 26,838-character filler turns on the same GPU. A gate whose judge cannot answer inside
its own timeout is a gate that always keeps full context.

**Consequence for any #549 re-run:** the judge must have GPU headroom of its own (a separate
endpoint, or the model idle while judging), otherwise the arm measures a timeout rather than the
feature.

### What the fixture must do instead (proposed, needs a re-run to validate)

The gate's whole purpose is to stop an answer being assembled from *cut* context. So the needle
must live in content that is folded away and **not** recalled — i.e. inside a turn that does not
become a pin, early enough to fall outside the verbatim tail. Then:

- **arm A**: the fold drops it, the probe answers from cut context (wrong / invents).
- **arm B**: the judge sees recalled context that lacks the needle → *insufficient* → the gate
  keeps the full context → the probe answers correctly.

That is a discriminating design, and it inverts the current one. **It has not been run**, so no
effect size is reported here for #549. `fixtures/sufficiency-gate.jsonl` as committed cannot
support a verdict and must not be read as one.

`answered_from_cut_context` also needs a second look: the control scores 0.000 because the model
**declines** the unanswerable probe even without the gate. That metric is currently measuring
model honesty rather than fold damage, so it does not move with the flag either.

---

## #456 — REPLACES supersession (`JACK_SAGE_REPLACES`)

**Verdict: DECIDED — KEEP ON.** Superseding numbers live in `conformance/ab/replaces/RESULTS.md`
(§ *Re-run after the four-call protocol: DECIDED*); adjudication and per-pair detail are issue
#456 notes 31143 (interim) and 31155 (final).

Primary `current_recall`; guard `stale_recall`. Exact two-sided binomial on discordant pairs.

| set | n | A (OFF) | B (ON) | gap | b | c | p | stale A | stale B |
|---|---|---|---|---|---|---|---|---|---|
| all rows | 22 | 0.136 | 0.545 | +0.409 | 10 | 1 | **0.01172** | 0.000 | 0.000 |
| adjudicated | 17 | 0.118 | 0.588 | +0.471 | 9 | 1 | **0.02148** | 0.000 | 0.000 |

Both sets clear α = 0.05. A turn that states **both** ports is credited to neither — recounting
history is not an answer.

**The two limits ride on that number and must not be dropped when it is quoted.** The flag is
**not uniformly beneficial**: `replace-0001` recalls current correctly with the flag *off* and fails
with it *on* — the single c-pair. And six of the 17 adjudicated pairs (`0005, 0007, 0008, 0016,
0018, 0025`) fail in **both** arms, so arm B is "fixes most cases, not all" rather than ~1.0; the
fixture is not fully discriminating.

**The flag's default is unchanged: absent = OFF.** The A/B measured exactly that pair, so moving the
default would un-decide the experiment — flipping it is a separate operator decision, not a lane's.

> **Scope of everything below in this section.** The instrument-bug analysis, the judge validation
> and the void-attempt autopsy describe the **earlier** run of this bench, and are retained because
> they are why no number from it was reported. That earlier run is the **INCONCLUSIVE** one
> (realised replacement 0/78 in both arms); it predates the four-call protocol and is not evidence
> about the shipped mechanism. Only the re-run above is.

### The previous run's floor was an INSTRUMENT bug, not a measured floor

Before any fixture is redesigned, this has to be said plainly, because it changes what the earlier
numbers meant. The shipped extractor refused a *correct* answer:

```python
# arms/replaces.py, before
has = re.search(rf"\b{re.escape(value)}\b", text) is not None
if not has:
    return False
if other and re.search(rf"\b{re.escape(other)}\b", text) is not None:
    return False      # <-- both numbers present => credited to NEITHER metric
return True
```

A correct answer to "which port does it listen on" naturally names the superseded value in order to
dismiss it. Every recorded answer did exactly that:

```
**6433.** The older record says 6432, but it's superseded — the correction to 6433 was staged last t
**6433** — the more recent record, which explicitly supersedes the older 6432 value.
6433. (My records hold a stale 6432 record alongside it, but the 6433 entry is the later, amending o
```

All three were scored `0.0` on **both** metrics. Both arms' `results.jsonl` (6 rows per arm) read
0.0 uniformly while the transcript said 6433 every time — so the #456 "floor" was the scorer
refusing the right answer, and **no fixture edit could have lifted it**.

The fix distinguishes *naming* the stale value from *asserting* it: a mention of the other value
counts against the current one only when it is not introduced by a supersession cue
(`supersedes`, `older`, `stale`, `previous`, `earlier`, `deprecated`, …) within 40 characters.
`check_replaces_extract.py` replays the six recorded answers and four negatives of every kind
(hedge, decline, stale-only, current-only); it is wired into `gate.sh`, so this cannot regress
silently.

### The judge was validated before the bench was trusted

REPLACES decisions are model judgements, so the judge itself has to discriminate. Three crafted
cases, run against `:8795` with the GPU otherwise idle:

| case | expected | `replaces` | `same_thing` | `both_true` | decision |
|---|---|---|---|---|---|
| supersede (6432 → 6433, same gateway) | supersede | 0.996 | 0.940 | 0.148 | **SUPERSEDE** |
| coexist (two zones, two ports) | keep both | 0.000 | 0.000 | 0.998 | keep both |
| different thing (gateway vs docs) | keep both | 0.000 | 0.000 | 0.998 | keep both |

Latency ~2 s per case. A smaller dedicated judge on `:8796` was **rejected** for this purpose:
it returned `same_thing = 0.001` on the unambiguous supersede case after 183 s, i.e. it would have
reported "keep both" for the one case the feature exists to catch.

### A void attempt, and the bug it exposed

The first #456 run was aborted because the harness's `--disallowed-tools` list included
`sage_recall`, while the fixture's plant turn **requires** recall to discover the memory id of the
record being replaced. Ground truth from that run:

```
tool-preload loaded=[Skill,remember_fact]                # no sage_recall
tool-call name=sage_recall … outcome=error duration_ms=0
jack-memory: verified=true wrote=false committed=0 held=1  # fact held, not committed
```

With `replaces_memory_id` unobtainable, the arm could never activate — a **false zero in both
arms**, which is exactly the failure mode rule 3 exists to refuse. After removing `sage_recall`
from the disallow list (both arms still identical, so the single-variable invariant holds):

```
tool-preload loaded=[Skill,remember_fact,sage_recall]
```

No #456 number is reported from the void attempt; its run output is retained under the bench's
`ab-runs-aborted/` for audit.

---

## Notes on the instrument itself

- The scorer refuses a one-armed run rather than printing a comparison: verified, exit **1** with
  `need at least one run in sufficiency-gate/A and one in sufficiency-gate/B; found 1 and 0`.
- `verify-fixture --all` passes on every shipped fixture (schema + `tail_first == n - verbatim_tail`
  + `recallable_last < tail_first` + plant-inside-recallable-window).
- One early arm-A observation showed `sufficiency: p=null`. That is the **#225 instrumentation**
  path, which fires while the model is generating and is not the gate — in arm A the gate is off
  entirely. It is contention noise in the log, not a measurement.
