# Spec: the recall store — scan-versus-index, and FTS query escaping (#690)

**Area:** `area::sage` · **Issue:** #690 · **Status:** proposal. Nothing here is implemented, and
nothing here patches `sage-gui`.
**Nature:** a **store-side** proposal. It asks what the node does per recall, proposes an index as a
separate MR-sized change, and specifies where FTS query escaping belongs.
**Companions:** `sage-client.md` (the recall wire, §2.2/§7), `sage-rerank-tier.md` (§5b the hybrid
route, §5d the candidate pool), `sage-embed-tier.md` (the embedder Jack owns).

**Clean-room attestation.** `sage-gui`'s Go source is **not in this repository**:
`git ls-tree -r origin/main | grep '\.go$'` returns **0** files, and `find . -name '*.go'` outside
`.jack/` returns nothing. No reference source tree was read for this page. Every claim about the node
below names a `file:line` artifact **inside this repo**, or is labelled **ASSUMPTION**. Every line
number here was read from `origin/main`. Where the decisive evidence does not exist in-repo, §2 says
so and §3 gives the measurement that would settle it.

---

## 1. Evidence inventory

| Claim | Artifact (`origin/main`) | Status |
|---|---|---|
| A recall is `POST /v1/embed` then `POST /v1/memory/hybrid`, falling open to `/v1/memory/query` | `crates/jack-sage/src/wire.rs:62` (`EMBED_PATH`), `:64` (`QUERY_PATH`), `:69` (`HYBRID_PATH`), `:1973` (`recall_fetch`) | observed (wire capture + client code) |
| Hybrid **fuses an FTS5/BM25 lane and a vector lane** by reciprocal-rank fusion, and is **the only recall lane on which the node's cross-encoder reranker runs** | `crates/jack-sage/src/wire.rs:65-68` | observed |
| The node's **text** lane (`/v1/memory/search`) is "an FTS5 match over content rather than a cosine over vectors" | `crates/jack-sage/src/wire.rs:84-85`, `:86` (`SEARCH_PATH`), `:2305-2307` | observed |
| One captured recall returns `total_count: 5` with `hidden_by_confidence_floor: 1928` | `conformance/fixtures/beast/sage-recall-wire.log:231`, `:237`; same numbers in `docs/spec/sage/sage-client.md:304` | observed (capture) |
| The envelope's param table calls `hidden_by_confidence_floor` a "matched-but-withheld count" | `docs/spec/sage/sage-client.md:57` | observed (spec wording) |
| Jack reads that number as "**candidate(s) matched** this query but sit below the node's floor" | `crates/jack-sage/src/wire.rs:806-813` (`synthesise_filter_note`) | **client-side synthesis** — the wire comment at `:804-805` says the node does not send it and its wording is OPEN |
| Jack sends the query text to the vector, lexical and embed lanes | `crates/jack-sage/src/wire.rs:1890` (hybrid/vector `query`), `:2317` (text lane `query`), `:1770-1772` (`/v1/embed` `text`) | observed (in-tree code) |
| The `query` field is documented as **observability**, not as an FTS input | `crates/jack-sage/src/wire.rs:706` | in-tree doc comment |
| Jack asks `top_k = 5` by default, clamped at `MAX_RECALL_TOP_K = 20` | `crates/jack-sage/src/wire.rs:186`, `:199`; clamp at `:204` | in-tree |
| At SAGE's rerank oversample 2, `top_k = 5` sizes a **10-document** pool | `docs/spec/sage/sage-rerank-tier.md` §5d (at `:380`); cap knob `crates/jack-cli/src/sage_node.rs:4836`, `:4843` (CPU 10) / `:4849` (GPU 40), set once at `:7490-7492` | observed (recorded measurement + in-tree) |
| The reranker is an **out-of-process** HTTP sidecar the node calls | `crates/jack-cli/src/sage_node.rs:5477-5481` (on: `SAGE_RERANK_ENABLED`, `_KIND`, `_URL`, `_MODEL`); `:6235` (`read_rerank_settings`); `:4832` + `:6097` (the node's own fallback sentence Jack greps for) | observed |
| A 10-document rerank measured **p50 1443 ms / p95 1446 ms** for record-like (~110-token) documents on a Jetson AGX Orin CPU tier | `docs/provenance/sage/451-rerank-pool.md`, row `2026-11-03` (`:6`) | measured, **Jetson only** |
| No index / ANN / vector-backend knob anywhere in the tree | searches for `sqlite-vec`, `vec0`, `HNSW`, `ivf`, `faiss`, `vector index`, `embedding_index`, `index_type` over `crates/ docs/ conformance/` → no index-related hit; Jack's entire spawned-env surface (`crates/jack-cli/src/sage_node.rs:7461-7472`, `:5477-5486`, `:7490-7492`) carries no such variable | **absence** |
| The store is SQLite (hence stock FTS5) | inferred from `wire.rs:65` naming "FTS5/BM25" plus the issue's `SQL logic error` | **ASSUMPTION** |
| Embeddings live in a SQLite table and are read per query | no artifact names a schema or a store file | **ASSUMPTION** |
| The hybrid lane performs a full scan of stored vectors per query | not observable in-repo — see §2 | **ASSUMPTION / unsettled** |

**What the capture does not carry.** `sage-recall-wire.log` records request/response **bytes, ordering
and headers** — never a duration. There is **no latency measurement of a recall anywhere in this
repo**. The 1.2–2 s figure is #690's, not an artifact's.

---

## 2. Verdict: a full scan **cannot be settled in this repo** — and the arithmetic argues against it

The 1.2–2 s is consistent with a scan, but nothing here measures it, and at the store size the
capture records, a brute-force vector scan is **far too cheap** to account for the band.

**The store is small.** One recall reports `total_count: 5` with `hidden_by_confidence_floor: 1928`
(`sage-recall-wire.log:231`, `:237`) — ~1,933 rows the node's own counter accounts for. *ASSUMPTION:*
that those 1,928 were **scored** and then floor-filtered, rather than merely passing a domain/status
filter. The count alone cannot distinguish the two readings; if only the latter, the scan hypothesis
loses even this support.

**The scan arithmetic.** Exact top-k cosine over that set at the captured 1536 dimensions
(`wire.rs:181-182`):

- 1,933 × 1,536 = **2.97 M** multiply-adds,
- touching 1,933 × 1,536 × 4 B = **11.9 MB** of f32 vectors.

That is single-digit to low-tens of milliseconds — ~0.1 s with generous overheads, not 1.2 s. So *at
the captured store size*, "full scan" does not by itself explain the cost. Two variants would change
this: **(a)** embeddings stored as **text/JSON**, where 2.97 M float parses per query is plausibly
~1 s; or **(b)** a store much larger today than the October capture. Both are **ASSUMPTIONS**;
neither is visible in-repo.

**The reranker is a competing explanation, and it is the larger one.** The hybrid lane is the only
lane the reranker orders (`wire.rs:65-68`), and the reranker is a **separate CPU process** reached
over HTTP (`sage_node.rs:5478-5480`). Jack's ordinary recall asks `top_k = 5`, which sizes a
**10-document** pool (`sage-rerank-tier.md` §5d; CPU cap 10 at `sage_node.rs:4843`). The measured
cost of a 10-document rerank on record-like documents is **p50 1443 ms**
(`451-rerank-pool.md:6`) — inside the reported 1.2–2 s band on its own, before any store work.

**The core figure is consistent with the rerank, not the store.** *Illustrative arithmetic; the
hardware mismatch is stated below.*

- 1443 ms × 300 calls/h = 432.9 s/h = **0.12 core**
- 1443 ms × 1,700 calls/h = 2453.1 s/h = **0.68 core**

The upper end matches the reported ~0.7 core almost exactly. **Caveat:** the 1443 ms was measured on
a Jetson AGX Orin; the 0.7-core observation is the operator's machine, whose device this page does
not know. The arithmetic is a coincidence to be tested, not a finding — but it puts the reranker, not
the vector scan, in the frame.

**Therefore the issue's own framing may point at the wrong lever.** An ANN index is the right answer
to a store-side scan; if the 1.2–2 s is largely the rerank pool, indexing the vectors will move the
number very little, and the operator would pay a ranking risk for no speed. The sibling work on call
count and client-side dedupe attacks the same term more cheaply.

### 3. The measurement that would settle it

Run in this order; step 1 alone may close the question. **None of these was run for this page.**

1. **Split rerank from store.** Same store and query, two runs: reranker off (`SAGE_RERANK_ENABLED=0`,
   the exact arm at `sage_node.rs:5482-5486`) versus on (`:5477-5481`). The delta is the rerank. *If
   the off-run is already ≪ 1.2 s, the store is not the problem and §4 should not be built.*
2. **Is the vector lane an index or a scan?** Read the store's own schema rather than any source:
   `sqlite3 <SAGE_HOME>/<db> "select type,name,tbl_name from sqlite_master where type in ('index','table')"`
   (the data root carries a `data/` dir — `conformance/fixtures/sage/sage-data-root.txt:18`). FTS5's
   presence shows up as its shadow tables (`*_data`, `*_idx`, `*_content`, `*_docsize`, `*_config`).
   If the only index over the embedding table is the primary key, the vector lane cannot be an ANN
   lookup. This is an **artifact** read, not a source read.
3. **Does cost grow with N?** Two `SAGE_HOME`s (or one store with a block of rows deleted), same
   query. Flat in N ⇒ indexed; rising ~linearly in N ⇒ scan.
4. **Does cost depend on the query?** 100 fixed-query recalls versus 100 random short queries. A
   constant per-call baseline independent of query text is the scan signature.
5. **Attribute the CPU directly.** `perf record -p <sage-gui pid>` across a burst of recalls, then
   read the stack census: sqlite3 `step`/VDBE sampling means the store; socket/HTTP or llama.cpp
   frames mean the rerank sidecar. This is the only measurement that assigns the 0.7 core without
   inference.

---

## 4. Index proposal — a separate MR-sized change, gated on §3

Do not build this until §3 steps 1 and 2 are in hand. If built, it is its own MR against the node,
never bundled with the escaping work of §5.

### 4a. The vector lane

**What.** An approximate-nearest-neighbour index over the stored embeddings (1536 dims,
`wire.rs:181-182`), retaining the exact computation as a fallback path — e.g. a SQLite `vec0` virtual
table, or a side index file that is a **rebuildable derived artifact** from the vectors, so a corrupt
or stale index is never data loss.

**Mechanism, and only the mechanism.** An exact top-k must touch every eligible row's vector; an ANN
probe visits a bounded number of partitions/candidates, so the store-side term decouples from N
instead of tracking it. At the capture's ~1,933 rows that term is already on the order of tens of
milliseconds (§2), so **the expected effect on the 1.2–2 s figure is small** unless the JSON-text or
larger-store variant is what is actually running. No latency number is promised.

**Ranking/recall risk — the operator's stated concern.** The operator does not want Jack to lose
speed or retrieval quality, and this is the change that can lose the second one. The hybrid lane
fuses FTS5 and vector results by reciprocal-rank fusion, then hands a pool to the reranker
(`wire.rs:65-68`; `sage-rerank-tier.md` §5d). ANN changes the **vector lane's candidate set at the
margin**, which changes which documents enter that fusion and therefore which ~10 reach the
reranker. The visible ranking can move even when the reranker is untouched. Approximate top-k is also
not monotone: a row just below the exact cut can drop out entirely rather than rank lower.

**Gate before merge.** Freeze one store snapshot, compute the exact path's top-k for a fixed query
set, and require the indexed path to match at recall@10 = 1.00 on that set — or, where it does not,
ship it off by default behind a node setting and report the measured delta. A "faster but
differently-ordered" recall is precisely the outcome the operator has ruled out; a measured
identical-candidate-set result is the only version safe to default on.

### 4b. The lexical lane

**What.** Bound and quote the FTS5 expression the node builds from `query` (§5). The captured cue is
at most **800 characters** of *machine text* — the tail of the last tool results
(`crates/jack-core/src/agent.rs:11021` `MID_TURN_CUE_CHARS = 800`; `:11166` `mid_turn_cue`; the
minimum gate `MID_TURN_MIN_CUE_CHARS = 8` at `:11020`), not a hand-written search phrase. An
800-character cue tokenised into one FTS expression is unbounded work per call, and is the input
shape that produces `SQL logic error: unterminated` (§5).

**Expected effect.** The lexical term stops scaling with cue length and stops aborting on unbalanced
syntax. Mechanism only; no latency claim.

**Ranking risk.** Lower than 4a — a truncated or phrase-quoted lexical query can *drop* a lexical
match, but the vector lane and the fusion still carry recall, and the failure being replaced is a
hard error, not a ranking shift.

---

## 5. FTS query escaping: where it belongs, and what Jack can ship

### 5a. Where the unescaped text comes from

The node log shows `SQL logic error: unterminated` — unescaped query text reaching an FTS expression.
Jack sends that same text in three places, all from one `RecallRequest.query`:

- `crates/jack-sage/src/wire.rs:1890` — the hybrid/vector body's `query` field;
- `crates/jack-sage/src/wire.rs:2317` — the text lane's `query` field;
- `crates/jack-sage/src/wire.rs:1770-1772` — the **same text** to `POST /v1/embed`.

Jack applies **no** escaping or length bound to any of them; `wire.rs:706` describes the field as "the
original query text (observability)", so Jack's code does not model it as a query language at all.
That comment is the defect in Jack's *model* of the wire — the node evidently treats `query` as more
than observability — but it is not itself the defect in the node.

The text itself is assembled in `crates/jack-cli/src/sage.rs`: `recall_tool` reads the model's `query`
argument (`:1291`) and `SageSurface::recall` passes it straight to `mid_turn_recall` (`:1249`). There
is no sanitiser between the free-form string in the tool schema (`:429`) and the wire.

### 5b. It most properly belongs on the node side

The node owns the FTS5 expression: it knows whether the lane is a plain `MATCH`, whether a phrase or
an OR-query is built, and which column filters are prepended. Escaping belongs there, applied at the
single point where the expression is assembled, the ordinary FTS5 way — a string literal is
double-quoted with internal `"` doubled (`""`), or the input is bound as a parameter rather than
interpolated. Quoting every user term as a literal phrase removes the whole operator surface
(`NEAR`, `AND`, `OR`, `NOT`, `^`, `-`, `*`, `:`) in one move.

**Characters that must be handled**, grounded in the FTS5 grammar (**ASSUMPTION:** that the node's
dialect is stock FTS5 — supported by `wire.rs:65` naming FTS5 and by the error text being SQLite's,
but not observed):

| input | why it breaks or changes meaning |
|---|---|
| `"` (odd count) | opens a string literal that never closes → `unterminated` |
| `(` `)` unbalanced | grouping expression never closes |
| `AND` `OR` `NOT` `NEAR` | bare boolean/positional operators; `NEAR` with no operand is a syntax error |
| `-` leading a term | negation |
| `^` | column-start anchor; invalid on a non-first token |
| `*` | prefix query |
| `:` | `column:` filter, or `table:column` |
| `'` | safe **outside** a literal; requires doubling **inside** one |

### 5c. The client-side mitigation this repo can ship — specified, not patched

**No patch is included, deliberately, and here is the reason.** The change that looks obvious — escape
or strip metacharacters in `request.query` — is **not clearly correct**, because `wire.rs:1770-1772`
feeds that same string to `/v1/embed`. Mutating it changes the query vector, hence the semantic
ranking: exactly the retrieval-quality loss the operator forbids, and a silent one, since the recall
would still return results. Escaping cannot be applied to one of the three send sites without either
forking the text or changing the embedded query. A patch that quietly altered what the embedder sees
would be worse than the bug.

That is the finding: **the correct client-side fix is to stop sending unfettered machine text, not to
escape the semantic query.** Two bounded options, each cheap, neither touching the embed input:

1. **Bound the lexical text at the call site.** The mid-turn cue is already capped at 800 characters
   (`agent.rs:11021`) but that cap is raw tool-result text. A lexical-lane-only bound (first *n*
   tokens, phrase-quoted) would sit next to `search_text` (`wire.rs:2303`), where the embed is not
   involved. *Blocker:* `MemoryQueryRequest` carries a single `query` field, so a lexical-only variant
   needs a wire key the node may not accept — that makes it a node change after all.
2. **Close the one path with no fallback.** The hybrid lane **already** falls open on any non-`Config`
   error (`wire.rs:2050-2061`), so an FTS `SQL logic error` on `/v1/memory/hybrid` costs one wasted
   round-trip and the recall still answers. The gap is `search_text` (`wire.rs:2303`), the text lane
   on a `hash`-space node, which returns `SageError::Rejected` on a non-200 with **no** second
   attempt (`:2334-2339`) — there the FTS error is the whole recall. That asymmetry is a client-side
   defect worth its own issue.

### 5d. Test cases for whichever side fixes it

Empty string; lone `"`; `""`; `(`; `)`; `(((`; `a NEAR`; `NEAR`; `a AND`; `OR`; `-`; `--`; `-x`;
`^x`; `x*`; `col:x`; `jack's`; a cue with an **odd** number of `"`; an 800-character tool-result cue
containing code fences and parentheses; embedded newlines and tabs; trailing backslash; non-ASCII
(CJK, emoji). Each must return results or an empty answer, never a `SQL logic error`. Add a regression
case replaying the exact cue that produced `unterminated`, taken from the node log, so the fix is
proven against the incident rather than a synthetic guess.

---

## 6. How this page was verified, and what it does not license

**How every claim here was checked.** Each `file:line` in §1 and §5 was read from `origin/main` and
re-read once the page was drafted; where a citation first taken from a working branch disagreed with
`origin/main`, the `origin/main` number is what is printed above. The absence claims were re-run
explicitly — `git ls-tree -r origin/main | grep -c '\.go$'` → `0`, and a grep for `SQL logic error`
over `crates/ docs/` → no hit outside this page. The IP-provenance gate
(`conformance/gates/ip-provenance/run.sh`) passes on the branch.

**What it does not license.**

- **No recall latency was measured for this page.**
- **The full-scan question is open** (§2). Do not read §4 as a recommendation to build an ANN index;
  read it as the shape that index would take *if* §3 step 1 shows the store term is material.
- **The JSON-text / larger-store variants** that would let a scan dominate are assumptions, not
  observations.
- **The Jetson/host mismatch** in the core arithmetic is real and stated: the measured rerank p50 and
  the observed 0.7 core are not from the same machine.
- **The FTS5 dialect assumption** (§5b) rests on `wire.rs:65` plus the error text. If the node has
  already begun quoting and `unterminated` comes from a different seam, §5d's cases still apply but
  the diagnosis needs re-testing against §3 step 3.
- **The node's internal behaviour is not claimed anywhere.** No row here asserts what `sage-gui` does
  inside its hybrid search; every such question is deferred to §3.
