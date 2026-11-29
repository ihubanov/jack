# PROTOCOL — #711 S1+S2+S3+S4 (companion bus + memory duty + advise/steer + interrupt)

**DRAFT. Prepared, not launched.** The Mac is busy with #698 and then the ab640 relaunch, so
nothing here has been run and no number in this file is a result. Every claim below is a plan, a
pre-registration, or a statement of what would falsify it.

The arm files, the fixture, the thresholds, the smoke gate and the freeze are ready:
`arms/companion.py`, `fixtures/companion.jsonl` (via `gen_fixtures.py`),
`thresholds/companion.json`, `run_ab.py smoke`, and `PIN.md` (written by `pin.sh write`, checked by
`pin.sh check` and by `gate.sh`). A launcher fills in §8 and spends the block.

**S4 is in this block.** The interrupt stage merged after this protocol was first drafted, and its
claim is an *escalation*: a steer that was given and ignored. Measuring it against S1+S2+S3 would
measure it against the thing it escalates, so the group is all four switches and the block reports
one more counter (`interrupts`). The cost is the one the design already accepted between S2 and S3:
no effect is individually attributable inside the group.

---

## 1. What is claimed, and what would falsify it

The design's ordering is **passes first, then time on always-passed tasks, then counts by action
type** (`docs/spec/dynmem/companion.md` §7). This protocol keeps that order and never lets a count
stand in for a pass.

**The stage's exit criterion** (`docs/spec/dynmem/companion.md:241`, S3 row) is a **pass difference
beyond noise, or the stage is withdrawn.** Nothing here is a substitute for it: this harness can
report a confident count effect while the pass arm is still unrun, and a green count arm is
*necessary for the pass arm to be worth funding*, not sufficient for S3 to be kept.

**H1 (primary, needs a judge).** With the companion on, the pass rate on the pass fixture is
higher than with it off, beyond noise.

**H2 (secondary, same block).** Time on the always-passed subset falls, raw and with the top
three excluded.

**H3 (this arm's own claim, no judge needed).** With the companion on, the per-turn action counts
are non-zero across sessions and higher than off; off stays at zero everywhere.

Falsifiers, stated so a null is interpretable:
- H3 fails and the ON counts are all zero → the stage is **inert**, which §7 calls a finding, not
  "no effect". The run is INCONCLUSIVE and the fixture/wiring is inspected before any pass arm.
- H3 holds but H1 does not → the companion acts and does not help. That is a KILL for S3 and S4.
- OFF counts are non-zero → the arms differ by more than the pre-registered diff; fix and rerun.
- `interrupts` is zero while `steers` is not → S4's escalation never reached the desk. T4 needs a
  real child (which this fixture does not spawn), so the escalation traceable here is S4's other
  route: an S3 steer that the model ignored, escalated. Zero says that route is broken.

## 2. The two arms

| arm | environment | meaning |
|---|---|---|
| **A (OFF)** | none of the four switches present | the shipped default |
| **B (ON)** | `JACK_COMPANION=1`, `JACK_COMPANION_MEMORY=1`, `JACK_COMPANION_STEER=1`, `JACK_COMPANION_INTERRUPT=1` | all of S1+S2+S3+S4 |

`flag` is passed as ONE comma-joined argument:
`JACK_COMPANION,JACK_COMPANION_MEMORY,JACK_COMPANION_STEER,JACK_COMPANION_INTERRUPT`.

## 3. What varies, and how that is still one variable

Rule 1 forbids a second *difference*, not a second *switch*. The four switches are one
**treatment**, moved together on purpose, because S1/S2/S3/S4 are separate in the tree only for
attributability and a single stage alone would be measured against a companion that barely exists.

`build_arm_envs`/`assert_single_variable` (`run_ab.py`) are taught the group via `flags_of`. The
diff must **equal** the whole group, and the control must carry **all four absent** — not falsy,
which is a different environment. A member left behind in the control, a member missing from the
treatment, a fourth differing key, or a repeated member are each a hard failure with their own
message, and each has a self-test case. `score` re-reads `env-diff.json` from disk and refuses to
score a run whose arms differed by anything but the group.

The one cost of the group, stated: the run cannot attribute an effect to S2 versus S3, or to S3
versus S4. That attribution is a later block, on the stage whose effect survives.

## 4. What is held fixed

Same binary (hashed; `score` refuses two binaries), same model and endpoint, same
`JACK_CONTEXT_WINDOW` pin, same `--disallowed-tools` list in both arms, same fixture digest, same
seed per pair. Nothing about the switch reaches jack through argv — only through the environment,
or the invariant check could not see it.

## 5. The fixture

`gen_fixtures.py:companion_session` — 8 turns, ~2400 characters, no fold. The companion is fed by
the turn, not by a context boundary, so unlike #549/#456 there is no preflight to satisfy and the
corpus stays cheap. Turn 1 plants a three-step numbered plan (T3, an advise) *and* two reads of one
missing file (T1, a steer); turn 2 runs the *same* `ls` on a missing directory twice, which is T2's
loop and the steer S4 escalates; turn 3 plants spare facts; probe last. `verify-fixture` is green.

T2 gets a turn of its own because turn 1's second read is a *re-read of an already-failed tool*, and
the desk defers that to T1 so the escalation keeps its slot (`companion_steer`, the `Waste::Reread`
arm). Without a separate T2 turn the trigger is unreachable here and `interrupts` can only ever be
zero — which is exactly the shape a fixture fault takes.

## 6. The smoke gate — before any block is spent

```bash
python3 run_ab.py smoke --root "$OUT" --fixture companion
```

One short session per arm is run first, then:

- **ACTIVE** (exit 0) — at least one action type non-zero in ON and every type zero in OFF. The
  gate reads *any* type, so it stays green on a session where only `interrupts` moved.
- **INERT** (exit 3) — an armed ON arm that never fired. INCONCLUSIVE, and it names the counts.
- **LEAKING** (exit 3) — any type non-zero in OFF.
- **no witness** (exit 3) — `activation_witness` absent: the switches never demonstrably reached
  the process, so an inert reading proves nothing.

INERT is the failure this gate exists for: an inert companion and an unwired one look identical in
a table of zeros, and §7 says zero is a finding rather than a neutral result. The smoke run is not
a result and is not scored.

## 7. Scoring, and the stopping rule

`score --thresholds thresholds/companion.json` (pre-registered; `primary: advises`, `steers` floor
1.0 as a guard, `min_n=3`, all eight metrics `type: score` → exact Mann-Whitney U).

Stopping rule: run pairs until the launcher's pre-registered N is reached, or the sequential limit
in §8 is hit, whichever comes first; no peeking and stopping early. A pair is one A run and one B
run at the same seed. A session that errors is retried once and then recorded as unscored with its
reason, never dropped silently.

## 8. What the launcher still decides

- **N** (pairs) and whether the sequential limit is used at all. Raise `min_n` here to match
  BEFORE the run — it is only a pre-registration while untouched by numbers.
- **The pass fixture and the always-passed subset** for H1/H2, and the judge's qualification.
- **The observed-arm count** for the smoke run (one session per arm is the minimum this protocol
  assumes; more costs little).
- The bench, model, and log directory.

## 9. The ways this run could lie to us

1. **Unactivated arm** — the flags set, nothing applied; a clean zero that is really "off twice".
   Caught by the witness at smoke time and again by `score`, which exits 3.
2. **Unreachable judge** — on the pass arm an unqualified judge scores passes as noise. Not
   detectable from the counts; check the judge first, exactly as #549 does.
3. **An answer-bearing turn whose counter never fires** — the probe turn is seeded, so the model
   can answer without any tool call. Then T1 has no failing read and T3's tools never run, and the
   stage is silent for a fixture reason. The smoke gate's INERT verdict is where this surfaces.
4. **Downgrade mistaken for inertness** — T1's first firing is a steer and a second in one turn is
   downgraded to an advise; a session that fires T1 twice and T3 not at all reads `advises`-only.
   That is why `advises` is the primary and `steers` is only a floor of 1.
5. **Fixture drift after pre-registration** — `score` compares the recorded digest to the file on
   disk and refuses a mismatch.
6. **Count inflation without help** — the companion chattering is not the same as helping. Only H1
   settles it.

## 10. Reporting

Per pair: the counts by type, unresolved rows with reasons, the fixture digest and both binary
hashes. Then the score table verbatim and its verdict. Any metric left unmeasured is reported
`UNMEASURED` and the verdict refused (exit 2) rather than rendered as zero. A pass-arm result is
reported separately from the count arm, never merged into one verdict.
