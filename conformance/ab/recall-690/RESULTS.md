# #690 — how many hybrid recalls one turn actually makes

Instrument probe: [`probe.py`](probe.py). It measures from **captured output only** — it
never calls the node, never starts Jack, and writes nothing unless asked.

> **HOST CAVEAT — READ FIRST.** Every number below was taken on host `AXXofTMiR`
> (Intel Core i7-8565U, x86_64 — **the operator's laptop**), from two capture sources that
> already existed there. No load was generated to produce them.
>
> **The Jetson measurement the issue asks for was NOT taken.** This run had no interactive
> supervisor to authorise a host; the tracked docs that mention the Jetson
> (`conformance/ab/*/RESULTS.md`, `docs/gates/m6-peer-gate.md`, the `work-issue` skill) name
> the machine but never an address; and `rustc` is denied on this laptop (#412), so a binary
> could not be built here to carry there either. `~/.ssh/config` was not read.
>
> What follows is therefore the **laptop's own historical traffic** — which is the machine
> #690 is about — not a Jetson result.

## Command

```
python3 conformance/ab/recall-690/probe.py measure \
  --debug-dir /home/sniffski/.jack/debug \
  --node-log  /home/sniffski/.jack/sage/sage-gui.log
```

Sources: 136 `--debug` logs (210 files present, 136 carrying `jack-turn: start`) written by
earlier Jack runs, and the managed node's own per-request ledger.

## BEFORE — calls per turn and per tool step

| metric | n | p50 | p90 | p99 | mean | max |
|---|---|---|---|---|---|---|
| recalls **per turn** | 9590 | **4** | **30** | **156** | **12.90** | 777 |
| recalls **per tool step** | 96740 | **1** | 1 | 2 | 0.66 | 72 |

370 turns made zero recalls. Lane mix: `hybrid` 124977, `keyword_only` 2922,
`semantic_only` 66 — **~97.7% of recalls take the reranker lane** whose cost the operator
feels.

## Which caller issues them — this is the finding that matters

`jack-sage-recall: … via <lane>` is emitted by `SageSurface::recall`. Attributing each line
by the `jack-sage-decisions: refresh` line that immediately follows it:

| attribution | count | share |
|---|---|---|
| decisions-tier **background refresh** | 125377 | **98.0%** |
| everything else (incl. model `sage_recall` tool calls) | 2592 | 2.0% |

So the recall volume is overwhelmingly the **decisions tier refreshing itself**, not the
model calling `sage_recall`. A dedupe lever scoped to model-issued tool calls would touch
~2% of this traffic.

## Measured per-call cost

Node side, `POST /v1/memory/hybrid` → `200` (n=237216):

| p50 | p90 | p99 | mean |
|---|---|---|---|
| **718 ms** | **2383 ms** | **6118 ms** | **1129 ms** |

The fall-open lane is far worse — `POST /v1/memory/query`: p50 **6524 ms**, p99 **19901 ms**.

Rate: hybrid POSTs per **active** hour p50 **630**, p90 **1180**, max **1776** (363 active
hours). The issue's "300–1,700 an hour" is confirmed against the node's own ledger.

## AFTER — the lever now exists; the number still does not

The sibling branch `jack-dev/690-recall-dedupe` now carries the lever (see its diff): a
turn-scoped memo behind `JACK_SAGE_RECALL_DEDUPE`, **default OFF**, so the same binary
measures both arms.

**There is still no AFTER number, and none is invented here.** The two prerequisites are
both blocked on this host: `rustc` is DENIED (#412), so the A/B binary cannot be built, and
the Jetson run has no authorised address. A figure produced on this laptop would be taken
on the very CPU the issue is trying to relieve, which is the one thing that makes it
worthless.

What the design does and does not claim, against the BEFORE table above:

- **It targets the right 98%.** The dominant caller is the decisions tier, and that path
  reaches the wire through `SageSurface::recall` (`crates/jack-cli/src/sage.rs:1333`) — the
  same method the memo fronts — so a repeat cue inside one turn is answered from the turn's
  memo instead of buying a second `embed` + `hybrid` round-trip. A lever scoped only to
  model-issued `sage_recall` calls would have touched ~2%, as the attribution table above
  already warned.
- **What reaches the model is unchanged.** A hit renders the identical `RecallOutcome`
  (the memo stores the outcome *after* the rerank witness is attached), so record order,
  text and the sentinel line are byte-identical to a fresh call.
- **It cannot over-merge.** The key is the whole request — lane tag plus query text for the
  mid-turn lane, the serialised request for the tool lane — so `top_k`, floor, domain, scope
  and federation all separate entries.
- **It cannot hide a recovery or a write.** A degraded answer is never memoised, and every
  successful write clears the memo, so a recall after `remember_fact` cannot serve a
  pre-write answer.
- **It does not remove the duplication the pin actually measured.** That figure — 443 repeat
  record injections, **0.23%** — is *record*-level and stays. The lever here is
  *query*-level, and whether the same cue is asked twice in a turn is precisely the number
  this branch still has to produce on a machine that can build it.

Measured headroom for a *record-level* dedupe, from the pin: within a turn, 190318 record
ids were injected and 189875 were distinct — **443 repeats = 0.23%**. That is small, and it
says plainly that turn-scoped dedupe of *identical record injections* can only remove about
a quarter of one percent of injections. Whether the real duplication sits at the **query**
level (the same cue asked twice) cannot be read from these logs — the debug line carries no
query text — so that is the number the sibling's own lever must produce.

## What reaches the model — the pinned expectation

`probe.py pin` reduces each turn to its first-appearance-unique id sequence and stores a
per-turn SHA-256. The invariant is deliberately **not** the injection count (a correct
dedupe must lower that); it is *which records a turn sees, and in what order*.

Latest pin over the 9590-turn corpus:

```
turns     9590      injections 81356      injected ids 190321
distinct  189878    repeats    443        repeat pct   0.23%
orphan ids with no turn boundary: 10328 (56 older captures)
corpus digest: 6edaa7615f8589d130365fa24acf9a1ca6f874ed5d4e0c4fb0b4370b63c02499
capture      : files=210 bytes=404642092 turns=9590
```

`unique ids/turn`: p50 10, p90 54, p99 156, max 276.

The debug dir is **live** — a running Jack appends to it — so two pins minutes apart cover
different corpora and their digests are not comparable. The pin records a `capture`
fingerprint for that reason; a diff is only meaningful across the same corpus.

```
probe.py pin  --debug-dir DIR --out baseline.json     # before
probe.py pin  --debug-dir DIR --out candidate.json    # after the lever
probe.py diff --baseline baseline.json --candidate candidate.json
# UNCHANGED -> exit 0 ; DRIFT -> exit 1
```

## How this instrument was verified

* `measure` was run; the numbers above are its printed output.
* `pin` → `diff` against its own output: `verdict: UNCHANGED`, **exit 0**.
* Negative control, a pin with one turn's digest altered: `verdict: DRIFT`,
  `record_set_drift: 1`, **exit 1** — the comparison can actually go red.
* Determinism: two consecutive `pin` runs over the same capture produced an identical
  corpus digest.
* **Three real bugs were caught by running it, not by reading it**, and one changed a
  headline number:
  1. `diff` first keyed entries on `(file, turn, kind)` and collapsed 222010 entries into
     18176 keys — the negative control passed as UNCHANGED and exposed it.
  2. `seen = []` followed by `seen.add(...)` — a `TypeError` on first pin.
  3. The repeat rate was first computed across two different snapshots of a live dir and
     across 56 boundary-less captures, yielding a plausible **5.37%**. Scoped to the turn
     it is **0.23%**. The wrong figure was written into this file; the corrected one
     replaces it.

## What I would run on the Jetson (needs an authorised host first)

Nothing here was run there. Given an authorised address, the recipe is:

```
# 1. build there (rustc is denied on the laptop, so the build MUST be remote)
git fetch origin && git switch <branch>        # this measurement branch
cargo build --release -p jack-cli --features live-transport

# 2. drive one turn per prompt against the real node, capturing the debug sink
target/release/jack -p "<prompt>" --debug-file ~/Documents/690/debug/jack-<pid>.txt

# 3. count, using nothing but this probe
python3 conformance/ab/recall-690/probe.py measure \
  --debug-dir ~/Documents/690/debug \
  --node-log  ~/.jack/sage/sage-gui.log
```

The build and the turns belong under `~/Documents` on that box, never here: this laptop is
the machine whose CPU the issue is trying to relieve, so a figure taken here cannot show
that it got quieter.

## Unverified / open

1. **No Jetson figure and no address.** Needs the supervisor to name an authorised host and
   what would be run there. This is the blocking ask.
2. **No build and no new run.** `rustc` is denied here (#412), so nothing was compiled. The
   Rust tree was not modified; `probe.py` is Python and was executed.
3. **No re-drivable prompt corpus.** The pin freezes real captured turns; re-driving a fixed
   prompt set needs a live node plus a model, i.e. the Jetson run.
4. **Query-level duplication is unmeasured** — these logs carry no query text.
5. Counts move by a few units between invocations because the capture is live.
