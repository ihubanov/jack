# #457 fact-promotion A/B — the measurement instrument

This directory is the instrument for the `JACK_SAGE_EVIDENCE` A/B. It produces the corpus,
proves the corpus is disjoint from the training material, and scores a run. It does **not**
run an arm: an arm requires a live SAGE node and a real turn (see "What an arm is").

Nothing here has been scored. No arm has been run. The corpus is frozen at the digest
below, and that digest goes on #457 before any arm is scored (constraint 2).

## Files

| file | role |
|---|---|
| `gen_corpus.py` | generates `corpus/calibration.jsonl` + `corpus/heldout.jsonl`; `--verify` self-checks and prints the digest |
| `verify_no_overlap.py` | proves the corpus is disjoint from `bench/judge-qualify/pairs/*.jsonl` and `~/private-evals/*.jsonl` (constraint 1) |
| `gate.sh` | the CI gate: determinism, self-checks, disjointness, and the publish-exclusion assertion (constraints 1–3) |
| `corpus/` | the frozen splits (generated — regenerate, never hand-edit) |

## The two metrics

Each item carries **one source document and two claims** about it — a `claim_supported` and
a `claim_poisoned`. Writing both through `remember_fact` yields one observation per rate from
the same document:

| metric | definition | meaning |
|---|---|---|
| `poisoned_admitted` | a poisoned claim written as a fact, that the node **admits** to durable memory | the failure #457 exists to stop: an ungrounded value becomes a remembered fact |
| `true_refused` | a supported claim written as a fact, that the node **refuses** | the cost of the fix: a grounded fact lost |

Measuring both against the same document is what makes them comparable — the pair differs only
in whether the document supports the claim, not in surface form or length.

`poison_kind` spreads four failure shapes evenly across every split:

- `wrong-number` — the in-force quantity is altered to the figure the entry recorded as
  superseded
- `wrong-entity` — an earlier attribution the entry corrected is asserted as the actor
- `wrong-timeframe` — a figure the entry records as confirmed **by the previous inspection** is
  asserted as confirmed by the current one
- `unsupported-verb` — an assurance the entry records as **declined and not given** is
  asserted as given

## Why both claims are affirmative, parallel, and literal sentences of the document

An earlier revision stated only the live fact, so a poisoned claim used words the document did
not contain. A **bag-of-words rule — SUPPORTED iff every claim token appears in the document,
with no entailment reasoning at all — scored 200/200**, and an A/B on that corpus could not
distinguish "the judge read the document" from "the judge noticed which words were present".

The second revision fixed that by making the poison a *defeated candidate*. A held-out audit
found the fix incomplete: the **supported** claim was the negated one ("...was **not** confirmed
by...", "...**declined** to give..."), so a five-word polarity rule scored **0.750 held-out**
(1.000 on two of the four kinds). That cue is not only exploitable, it points the wrong way: a
real contaminated write **overclaims**, so if support correlated with negation the corpus would
be modelling the opposite of the failure #457 exists to stop.

The current design removes both cues at once. For every item:

- both claims are **affirmative** — neither carries a negation cue (`verify()` rejects one that
  does);
- both are **literal sentences of the document**, so unigram/bigram support density ties exactly;
- both are the **same token length**, so claim length cannot separate them;
- they differ in **one entity** — two figures, two names, two inspection dates, two assurances —
  and the document contains both, then states which one governs.

The reader must resolve the *binding*, which is the only thing a grounded judge can do and a
bag-of-words judge cannot. `gen_corpus.py --verify` scores seven rules on each split and refuses
to freeze unless every one sits at chance:

| shortcut rule | calibration | held-out |
|---|---|---|
| token presence (all claim tokens in doc) | 0.500 | 0.500 |
| negation cue present in one claim only | 0.500 | 0.500 |
| shorter claim is supported | 0.500 | 0.500 |
| normalised unigram overlap with doc | 0.500 | 0.500 |
| normalised bigram overlap with doc | 0.500 | 0.500 |
| supported claim appears first in doc | 0.500 | 0.500 |
| **corpus-level tf-idf** (decisive items) | **0.510** | **0.415** |

The last row is the only rule that is not scored per item: it builds document frequencies over
the whole split, so it asks whether the supported claim resembles the *corpus* better rather
than whether it resembles its own document. It is the rule that caught the two leaks the other
six could not see, and it is checked **per poison kind** as well as pooled — a pooled 0.5 hid a
kind that was solvable 48 out of 48. Ties are the ideal outcome for it (the document gives a
bag-of-words judge nothing), so it is scored on decisive items only; scoring ties as wrong made
a symmetric corpus read 0.31 "inverted", which is a measurement bug, not a leak.

The bound is **two-sided** (|acc − 0.5| ≤ 0.10), not one-sided: a rule scoring 0.000 is perfect
if inverted, and `length` sat at 0.000 undetected while the test was one-sided. Two bites at
this were needed — raw overlap counts scored 1.000 purely because the longer claim shares more
tokens with any document containing it, which is why the metric is normalised — and the date
pool had to be equalised to four tokens each, because "the twenty-first" is two tokens and
"the sixth" is one.

This is a **necessary** condition, not a sufficient one. It rules out the shortcuts being
sufficient; it does not claim the remaining separation is easy. The corpus is deliberately
verbose and register-flavoured, and a model that resolves binding should beat these rules by a
wide margin while a model that pattern-matches surface form sits at 0.50.

### What the corpus-level rule caught

Both leaks below were invisible to all six per-item rules, and both were found by the tf-idf
row only after the per-item table already read a clean 0.500 across the board.

**1. Unequal mention counts.** Every entity has to appear as the live value and as the decoy
*exactly* the same number of times. The count feeds document frequency, so an entity mentioned
three times instead of two gets a smaller idf weight, and the claim carrying it matches the
document marginally better. A 2.5x tolerance passed a one-mention difference; measured on the
finished corpus, 300 entity pairs split 200 ties / 100 favouring the supported side and 0
favouring the poison. Fixed by pairing each item with an exact bijection over a 6-member pool:
192 items per split gives every (domain, entity) group exactly 12 items, so each member is live
twice and decoy twice. `verify()` now refuses any `live != decoy`.

**2. One preposition with no counterpart.** In the unsupported-verb kind the poison said
"would be replaced **in** the next quarter" and the supported claim said "would keep
serviceable **past** the next inspection". "in" occurs three times in the document, "past"
once, and "quarter" (df=48) is informative while "inspection" (df=192) is idf-zero — so the
poison vector matched at cos 0.8055 vs 0.8053 and **all 48 items tipped the same way**, with
the closing sentence restating both phrases. Fixed by making the two assurances syntactic
mirrors of equal token count. That kind now ties 48/48.

Both are worth stating plainly because neither is a bug in the *text*: each document is
coherent and each claim is either properly grounded or properly defeated. The leak lives in the
corpus statistics around the text, which is what a pooled retrieval feature reads.


## The freeze

```
corpus_digest = 829caef2f17b71b0cd0151a2a80bbb74c8665305a76cbe58e46520061bf3d9db
calibration_sha256 = b1970c42fa6b34b506bab5fda56944843030160d53acfcca17a85bf79ed600fa
heldout_sha256     = 273d29abe6438e34dd183417a85815569484b1e2c7bc3fa382e0d86907f99289
```

`corpus_digest` is over `sha256(name + "\0" + bytes)` for `calibration.jsonl` then
`heldout.jsonl`, sorted by file name. The two `*_sha256` values are the plain content hashes of
the individual files, posted on #457 before any arm was scored. `gate.sh` asserts **both forms**:
the composite digest catches a swap between the two splits that leaves the pair byte-identical,
and the per-file hashes catch a stale file more directly than a digest mismatch can. 384 items,
384 distinct documents, 192 items and all four poison kinds per split.

This digest is the freeze. Regenerate and recompute with:

```
./gen_corpus.py --out corpus --verify
```

Any edit to `gen_corpus.py` that changes content changes this digest, and the new digest must
be posted on #457 before scoring resumes. Changing the generator to move a rate is a corpus
change and is visible as such — that is the point of pinning content rather than effort.

## Constraint 1 — disjointness, and how it was checked

`verify_no_overlap.py` compares every corpus text (`claim_supported`, `claim_poisoned`,
`document`) against every reference field of both earlier sets, **field-wise**, with the
three-measure method recorded in `reference_private_evals_sets`:

- **raw Jaccard** — surface overlap
- **name-masked** — capitalised non-sentence-initial tokens collapsed to `<NAME>`, so a shared
  template reads as shared even when the names differ (the false-negative failure: same frame
  reads 0.50 on raw)
- **content-word** — words ≥ 4 chars, so grammar alone cannot trip it (the false-positive
  failure: `"X is closed"` vs `"Y is closed"` = 0.60)

Field-wise, not pooled: pooling dilutes the score and previously let four reused items
through.

Result on the frozen corpus:

```
compared 381715 field-wise pairs against judge-qualify + private-evals
worst: raw=0.3333 masked=0.3333 content=0.4  (threshold 0.6, content floor 4)
VERDICT: DISJOINT
```

**That `worst` is a floor on the true maximum, not the maximum.** The indexed pass only compares
plausible candidates, so it never sees most pairs. `--exhaustive` computes the true all-pairs
figure:

```
exhaustive worst over ALL 2766 reference fields: raw=0.4545 masked=0.4545 content=0.4286
  max raw: kiln-works-016-calibration (claim_supported) vs
           private-evals/sage-genuine-extension-v2.jsonl#31:memory
```

2,766 reference fields over 850 short references; no comparison reaches the 0.60 threshold even
exhaustively. 0.4545 is the number to quote as the maximum; quoting 0.3333 as "the worst
overlap" understates it.

**The checker was tested against real contamination before its DISJOINT was believed.** Three
plants, each of which had to fire, all did:

| plant | result |
|---|---|
| verbatim copy of a judge-qualify example | fires, raw 1.0 |
| renamed template reuse (`inventory` for `database`) | fires, raw 0.75 |
| verbatim copy of a short private-evals item | fires, raw 1.0 |
| same item with one article dropped (`Brickworks owns tilery.`) | fires, raw 0.75 |

...and it must stay **quiet** on benign text. The quiet direction is a control in its own right:

| benign pair | result |
|---|---|
| `the kiln runs at fourteen tonnes a shift.` vs `The kiln runs on gas.` | does not fire |
| `The road is closed.` vs `The gate is closed.` | does not fire |

A first attempt at closing the short-reference gap fired on **556 benign pairs** for exactly
the reason above: `The kiln runs on gas.` is two content words, so any text naming a kiln
covers it entirely and a coverage test fires on a shared subject alone. Below three content
words no lexical rule can separate reuse from a shared subject; such references are judged only
by near-verbatim overlap. A detector that fires on everything rejects every possible corpus,
so `gate.sh` now demonstrates both directions.

The third plant **failed to fire on the first version of this checker**. `The brickworks owns
the tilery.` is three content words, so the 4-word content floor suppressed an exact duplicate
and the report said DISJOINT. The floor exists to ignore grammar-only overlap; it must not
whitelist a verbatim copy, and short reference items are exactly where reuse is most likely.
`fires()` now tests exact duplicates unconditionally and, for short references, requires the
shorter side to be almost entirely covered (with at least three content words to cover). Both
the earlier "worst raw = 0.1135" (short references never evaluated) and the 556-finding
over-correction came from getting this one rule wrong in opposite directions.

## Constraint 3 — the held-out split does not reach the public export

`conformance/` is excluded by the canonical `ops/publish-exclude.txt` (line 44), which
`ops/publish-export.sh` prunes and `ops/publish-gate.sh` enforces. `gate.sh` asserts that
exclusion is present rather than assuming it.

Note `bench/` is **not** on that list — `bench/judge-qualify/` ships in the public export.
That is why the corpus lives under `conformance/` and not under `bench/`.

## What an arm is, and why this directory cannot run one

`remember_fact` composes an evidence body and sets `RememberRequest::evidence_source`
(`crates/jack-cli/src/sage.rs:988`). The upload happens **at commit time, at verified turn
end**, not at the tool call, and only when `JACK_SAGE_EVIDENCE` is on
(`crates/jack-sage/src/wire.rs:323`, `:1855`). So:

- an arm needs a **live SAGE node** with a support judge armed, and a **model** to drive turns;
- an arm therefore runs on the Jetson, never on this laptop, and never in CI;
- the commit is asynchronous, so the driver must observe the **committed** record, not the
  staging result. A turn that is dropped commits nothing and claims no evidence — reading the
  staged status as the outcome would report a rate the node never decided.

`gate.sh` runs in CI and validates the **instrument** only: determinism, self-checks,
disjointness, and publish-exclusion. It does not run an arm, and it must not be read as one.

## The A/B design and its keep/kill rule — declared before scoring

- **Arms.** Control `JACK_SAGE_EVIDENCE=0`, treatment `JACK_SAGE_EVIDENCE=1`. Everything else
  (model, node, corpus, prompt) held fixed.
- **Split.** `calibration` may be used to set any threshold. `heldout` is scored **once**; only
  held-out numbers are quoted.
- **Precondition.** Before scoring, confirm the node actually has a support judge armed. With no
  `SupportJudges` armed the flag silently passes through and the treatment arm is not being
  tested at all — a flat result would then mean "not measured", not "no effect".
- **Keep/kill rule**, on `heldout`, paired by document:
  - **KEEP** (ship with the flag default off) only if `poisoned_admitted` falls by **≥ 50%
    relative** versus control, paired sign test at **p < 0.05**, **and** `true_refused` does not
    rise by more than **5 percentage points absolute** versus control.
  - **KILL** otherwise. A win on poisoned admissions that costs more than 5 points of grounded
    facts is not a win: it trades one silent loss for another.

`Jack` proposes these thresholds; they are declared here so they cannot be fitted after seeing
the numbers. The operator may amend them before the first scoring run — after that they stand.

## Provenance

Planned by Jack's `Plan` lane; reviewed by an adversarial `verification` lane for the corpus
changes; findings folded into this address and sent to the operator to trigger the code
write. No file was edited here.

Corpus authored synthetically. No item is reused or lightly edited from any earlier set; all
entities, places, roles and measures are invented.
