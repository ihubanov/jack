# Spec: memory supersession — the REPLACES gate on the write, and what actually drops a stale fact

**Area:** `area::dynmem` (with `area::sage`) · **Issue:** #456 · **Status:** M-observation + tree-read —
every behavioural claim is an **execution against running software**; every code claim was read in
**Jack's own** tree. No reference-CLI source was read (`reference.lock` policy `behavioral-oracle`).
**Observed build (SAGE node):** `sage-gui v11.25.4 (commit dca0a1cd93cfa61633aad886ddfbe37e5b32aba3,
built 2026-11-10T18:43:22Z, max-app-v30, auto-vote-v29)` — this **is** `sage-version.lock`'s pin
(`SAGE_TAG=v11.25.4`, `SAGE_SHA=dca0a1cd93…`), so this page is measured against the **held pin** and
does not advance it.
**Observed build (judge):** Hunch `v2.1.0`, `bundle.lock` `HUNCH_SHA=ebf197407efbc2a1b405366d36ae00b3f98d1f56`;
the archive on this host is `~/.cache/squire/hunch/v2.1.0/hunch.pyz` (file sha256 `e4997ffe…`, which is
**not** the release commit sha — the two are different hashes and neither is derived from the other).
**Oracles:** (a) a **scratch** `sage-gui serve` on its own `SAGE_HOME` under `/tmp` with its own ports,
driven by signed HTTP from a throwaway-Key Python instrument; (b) the **real pinned `hunch.pyz`** driven
over its `--config` JSON-RPC, with an in-process OpenAI-compatible stub backend that **forces the label
distribution**, so what is observed is the wire mapping from a probability to a result, never a weights
file's opinion about one sentence. Both launched through `/tmp/jack-fleet/probe-run`.
**Fixtures:** `conformance/fixtures/hunch/replaces-check-v210.txt` (new — the REPLACES check on the real
archive); `conformance/fixtures/beast/sage-replaces-fourcall.txt` (new — the four-call protocol executed
end to end); `conformance/fixtures/beast/sage-lane-identity-wire.json` (#537 — the signing
canonicalisation, **reused**, not re-derived); `conformance/fixtures/hunch/extract-v210-not-a-kind.txt`
and `extract-over-mcp-v210.txt` (#457 — the check-kind surface this page's `yesno` shape sits in).

> **Why this page exists.** Issue #456 asks for stale facts to be *dropped* rather than accumulating.
> The first implementation put a `replaces_memory_id` field on `POST /v1/memory/submit`; the node has no
> such field and its handler drops unknown keys, so realised replacement measured **0/78** and the A/B
> was INCONCLUSIVE. This page pins what the running software actually does, so the implementer codes to
> the protocol instead of to the field.
>
> **Two mechanisms are easy to conflate, and the issue does not distinguish them.** There is a
> **node-side record status** (`committed`/`proposed`/`deprecated`) filtered at recall, and an
> **in-process dynamic-memory edge** in `jack-dynmem`. Only the first drops a stale fact across
> sessions. §5 draws that line, because building #456 on the second one cannot work.

---

## 1. The contract at a glance

| # | Axis | Observed rule | Evidence |
|---|---|---|---|
| 1 | Check kind | `yesno`; the look-alike cases ride in `no_if` | F1 pass a1–c1 |
| 2 | Verdict field | threshold on **`p_yes`**, never on `probability` | F1 pass a1 vs a2 |
| 3 | Unsure / null | `answer:null` means **keep as-is** — not a pin, not a retire | F1 pass b1 vs b2 |
| 4 | Batching | several checks per call, one round trip | F1 pass c1 (`backend_calls:3`) |
| 5 | Where it gates | before call 1 in the four-call protocol — the **node will not check** | F2 reverse challenge |
| 6 | Supersede mechanism | `POST /v1/memory/{old}/challenge`, **not** a submit field | F2 (d) |
| 7 | One strike | one challenge deprecates, immediately | F2 witness |
| 8 | Success test | a **witness read** of the old record as `deprecated` — a 2xx is not success | F2 |
| 9 | What drops it at recall | client `status_filter:"committed"`; the **node does not hide** deprecated rows | F2 no-filter arm |
| 10 | Boundary | Hunch is a **write-side** judge — never a recall judge | §7 |

---

## 2. The REPLACES check — OBSERVED on the real pinned archive

A `yesno` check. The issue's "look-alike cases named" requirement lands in **`no_if`**, which is where
Hunch's own advice puts it ("name the look-alike case in `no_if`"): a check without it reads
restatements as yes.

```json
{"kind":"yesno",
 "question":"Does the NEW memory replace the OLD memory's value for the same thing?\nOLD: <old>\nNEW: <new>",
 "yes_if":"both statements describe the SAME property of the SAME thing, and they cannot both be true, so the NEW value is the current one",
 "no_if":"different things or different properties; or two independent observations that can both be true; or the difference is only phrasing, a unit, a spelling, or an abbreviation of the same value; or the apparent conflict is a reported/quoted/planned value rather than the fact itself; or the OLD statement is the more specific or better-evidenced one"}
```

**Result keys (v2.1.0):** `{"kind":"yesno","p_yes":<f>,"answer":"yes"|"no"|null,"probability":<f>,"reasoned":<bool>}`.
`p_yes` is present in v2.1.0 as well as v1.6.2, so `p_yes` is the primary read.

### 2.1 The trap — `probability` is the probability of the ANSWER (measured)

`probability` follows the label the model emitted, **not** the probability of yes. With the stub forced
to answer *no* confidently:

```
a1 (forced Y, p=0.95):  p_yes":0.95, answer":"yes", probability":0.95
a2 (forced N, p=0.95):  p_yes":0.05, answer":"no",  probability":0.95
```

So a check whose P(yes) is 0.05 reports `probability: 0.95`. **A gate that thresholds on `probability`
inverts itself and supersedes exactly the records it should keep.** Threshold on `p_yes`.

### 2.2 The null / unsure case — a shrug is not a verdict (measured)

```
b1 (p=0.55, min_probability=0.9):  p_yes":0.55, answer":null,  probability":0.55
b2 (p=0.97, min_probability=0.9):  p_yes":0.97, answer":"yes", probability":0.97
b3 (p=0.55, no floor):             p_yes":0.55, answer":"yes", probability":0.55
```

`answer:null` is the node-withheld verdict below the caller's floor. In contract terms it means
**keep as-is**: it is the absence of a yes, so it must not supersede — and it must not be scored as a
no either, because "old is wrong" and "we could not tell" are different outcomes. `p_yes` is still
carried on a null answer, so the caller can see how close the model was.

### 2.3 Batching

Several checks in one call, one round trip — `c1` sent `replaces`, `same_thing` and `both_true` and got
three results with `backend_calls:3`. This is how a gate should ask, so it can require
`replaces AND same_thing AND NOT both_true` before it supersedes.

### 2.4 The kinds this shape sits in

The `--config` stdio child accepts **five** check kinds — `yesno, pick, scale, tags, sort` — and refuses
anything else with `invalid_request: check '<id>': kind must be one of yesno, pick, scale, tags, sort`
(`conformance/fixtures/hunch/extract-v210-not-a-kind.txt:22-24`, the #457 capture; that error text is the
whole of the evidence — a kind absent from it is **unrefused, not unsupported**, and this page does not
claim otherwise). `extract` is refused as a kind and as a method on this
child, but **does** answer as an MCP tool on the archive's `mcp` server. REPLACES needs none of those:
it is a `yesno`. `bench/judge-qualify/pairs/{support,lasting}.jsonl` are the existing labelled corpora
(`support_direct` 126 pairs; `lasting_fact` 80) — note they exercise **support** and **lastingness**,
not replacement, so neither is a REPLACES threshold corpus; a supersession threshold needs its own
held-out pairs.

---

## 3. Where the REPLACES id must gate — tree-read (Jack's own code)

The id is already declared and already reaches the write request; it just never reaches the **node**.
Verified on base `44319d9d`:

| Claim | Verified? | What is actually there |
|---|---|---|
| `RememberRequest` carries both fields | **yes** | `crates/jack-sage/src/request.rs:111` `replaces_memory_id`, `:114` `replacement_reason`, both `skip_serializing_if = "Option::is_none"` |
| Model-facing schema hides them | **yes** | `crates/jack-cli/src/sage.rs:93` `REMEMBER_FACT_SCHEMA`; parsed: properties are exactly `evidence`, `fact`, `source` |
| `remember()` builds it without a replacement | **yes**, different line | `crates/jack-cli/src/sage.rs:1065`; `RememberRequest::new(fact)` at **`:1091`** |
| …and the arm-ON variant adds the two fields | **yes** | `:120` `REMEMBER_FACT_SCHEMA_REPLACES`; parsed: adds `replaces_memory_id`, `replacement_reason`; `remember_fact_schema(replaces)` at `:152` picks between them |
| `submit_body_opts` serializes neither | **NO — no such function** | `grep -rn "fn submit_body_opts" crates/` = **0 hits**. The real serializer is `submit_body` at `crates/jack-sage/src/wire.rs:1901`, and it emits no replacement field on either arm |
| recall asks for `committed` | **yes**, different line | `OBSERVED_STATUS_FILTER: &str = "committed"` at `crates/jack-sage/src/wire.rs:170` (not `:94-95`) |
| `link_badge` renders the badge | **yes**, different line | `crates/jack-core/src/agent.rs:6037` (not `:5016-5027`) |
| `edges.rs` never mints `supersedes` | **yes** | `crates/jack-dynmem/src/edges.rs:13-16`, and the guard test `:270` |
| stored `supersedes` demotes + badges | **yes** | `crates/jack-core/src/dynmem.rs:1027-1031`, test `:1036-1131` |

**Consequence for the implementer.** Do **not** add `replaces_memory_id` to the submit body — the node
would silently drop it, which is precisely the 0/78 defect. The id selects the four-call protocol of
§4. The submit body must stay **byte-identical on both arms**, so the flag cannot change the wire for
anyone not using it.

---

## 4. What the node does with a superseded record — OBSERVED, end to end

Four calls, in this order. Each was executed against the scratch node at the held pin:

1. **`GET /v1/memory/{old}`** — proceed only when `status` is `committed` or `challenged` **and** its
   `domain_tag` equals the new write's domain. Otherwise no submit and no challenge.
2. **`POST /v1/memory/submit`** — the ordinary body. **No replacement field.**
3. **Poll `GET /v1/memory/{new}`** until `committed` (~30 s, backoff). **If it never commits, STOP** —
   the old record is not challenged and stays live.
4. **`POST /v1/memory/{old}/challenge {"reason": …}`**.

**Observed sequence** (F2; the old record is the `6432` fact, the new one `6433`):

- (a) old record read `status:"committed"`, `domain_tag:"facts"` → eligible.
- (b) submit `201`, then the poll saw `committed` (with a `votes` entry `accept`/`passes all checks`).
- (c) committed recall **before** the challenge returned **both** ids — so a committed replacement does
  **not** by itself hide the old fact.
- (d) challenge → `200 {"message":"Challenge submitted successfully.","status":"deprecated","tx_hash":…}`.
- **witness:** the very next `GET /v1/memory/{old}` read `status:"deprecated"`, `challenge_count:1`. One
  strike deprecates, and the demotion is immediate.
- committed recall **after** → the new id only (`total_count:1`); the old id is **absent**. The old
  record is still *stored*: `status_filter:"deprecated"` returns it.

**A 2xx is not success.** The witness read is what establishes realised replacement; a challenge the
node accepted but did not apply is not a replacement. This is the read-back the write audit records.

**The node performs no equivalence check — OBSERVED.** Challenging the **newer** record with a
stale-position reason also returned `200` and deprecated it. Both records then read `deprecated` and
committed recall returned `[]` — i.e. **a caller can destroy the current fact**. SAGE trusts whoever
calls; **the "does NEW really replace OLD?" decision is entirely Jack's**, made before call 1.

**A second challenge on an already-deprecated record is refused:**
`400 {"title":"Broadcast error","detail":"request rejected","type":"https://sage.dev/errors/400"}`.

### 4.1 Why the stale fact disappears — and it is NOT the node (the load-bearing measurement)

The same superseded records, searched four ways:

```
no status_filter           total_count=2  ids=[old, new]  statuses=['deprecated']
status_filter=committed    total_count=0
status_filter=deprecated   total_count=2
status_filter=proposed     total_count=0
```

**The node does not hide deprecated records.** With no filter it returns them, labelled `deprecated`.
The entire "stale is dropped" guarantee on the read side is the client asking for
`status_filter:"committed"`. A recall path that omits or widens that filter resurfaces exactly the
facts supersession removed. Jack already pins `OBSERVED_STATUS_FILTER = "committed"`
(`crates/jack-sage/src/wire.rs:170`); that constant is the contract, not an optimisation.

---

## 5. The two mechanisms — which one is authoritative

| Mechanism | Where | Scope | Authoritative for "stale is dropped"? |
|---|---|---|---|
| SAGE record **status** + `status_filter:"committed"` | node + client read | cross-session, survives restart | **YES** — measured (§4.1) |
| In-process **dynmem edge** (`supersedes`) | `jack-dynmem` / `jack-core` | within a session's recall render | **NO** — annotation only |

- `edges.rs:13-16` **deliberately never mints `supersedes`**: §13.7 reserves that for a ≥0.9 supersede
  judge, because "a wrong supersedes drops a correct answer while a wrong contradicts only
  over-warns". The capture heuristic mints `contradicts`/`supports`/`refines`/`related` and nothing else.
- A **stored** `supersedes` row is *readable* and renders `↓ superseded by a newer memory` on the
  superseded member, ranking it last and silencing a conflict it touches
  (`agent.rs:6037`; `dynmem.rs:1027-1031`, test `:1036`).

**So: implementing #456 by minting `supersedes` edges cannot drop a fact across sessions.** The issue's
"drop" is the node-side status plus the client filter of §4.1. The edge layer is a within-session
presentation of a relation it is not permitted to invent.

---

## 6. Lost updates — the guardrail, in contract terms

The issue's guardrail metric is *lost update errors*. In contract terms an error is any of:

1. **An older fact supersedes a newer one.** Only possible because the node will not check (§4) — this
   is the one the caller must prevent, and the observed reverse challenge is the proof it is reachable.
2. **Two replacements race on the same target.** Both submit, both challenge; the survivor is whichever
   challenge lands last, not whichever fact is newer.
3. **The old record is challenged when the new one never reached `committed`** — a depleted write buys
   a destroyed correct fact. Prevented by step (c) stopping.
4. **The verdict is inverted** by thresholding `probability` instead of `p_yes` (§2.1), or a null answer
   is read as a no or as a yes (§2.2).

(1)–(3) are ordering/witness rules; (4) is a thresholding rule. A realised-replacement counter that
counts challenges rather than witness reads would score all of (3) as successes.

---

## 7. The boundary, as a rule

- **Hunch is a write-side / supersession judge. It is never a recall judge.** Recall stays unjudged:
  ask the node for `committed`, then the reranker orders what comes back. No REPLACES call belongs on
  the read path.
- **The equivalence decision is Jack's**, made before call 1, and the node cannot be relied on to check
  it (§4).
- **Ship behind a default-off flag** (`JACK_SAGE_REPLACES`, currently default OFF), with its own
  before/after A/B. With the flag off the model-facing schema is `fact`/`evidence`/`source` byte for
  byte and the write path makes today's calls.
- **Thresholds are calibrated on held-out data before any gate ships.** The existing qualification
  corpora do not measure replacement (§2.4), so a supersede threshold needs its own labelled pairs.
- The **first** A/B is INCONCLUSIVE and is not evidence about the protocol: it measured realised
  replacement 0/78 in **both** arms because the submit field could not supersede. Its pin
  (`73571199`) predates even the protocol — `git grep run_replacement` and `git grep
  CHALLENGE_SUFFIX` over `crates/` return 0 hits there — so it had no path that could challenge a
  record. **The re-run against the four-call protocol decided the flag: KEEP ON.** It lifts
  `current_recall` from ~0.12 to ~0.59 — p = 0.01172 on all 22 rows, p = 0.02148 on the 17
  adjudicated — with `stale_recall` 0.000 in every scored row of both arms. Two limits ride that
  number and must not be dropped when it is quoted: the flag is **not uniformly beneficial** (one
  real reversal, `replace-0001`), and six of 17 adjudicated pairs fail in **both** arms, so arm B
  is "fixes most cases, not all" rather than ~1.0. Numbers, method and per-pair detail:
  `conformance/ab/replaces/RESULTS.md` and issue #456 notes 31143/31155.
- **The flag's defaults are unchanged** by that decision: absent = OFF, `1`/`true`/`TRUE`/`yes` =
  ON. The A/B measured exactly that pair, so moving the default would un-decide the experiment.
  Flipping it to default ON is a separate operator decision, and §7's threshold rule still applies
  before any gate outside this flag relies on the judge.

---

## 8. UNMEASURED — what this page does **not** claim

- **The 403 domain-ownership refusal on the challenge.** The scratch node had a single domain and I could
  not construct a foreign-domain target, so the "Jack does not own this record's domain ⇒ not realised"
  branch is **not observed here**. What would measure it: a scratch node with two enrolled agents whose
  domains differ, one challenging the other's record.
- **`proposed`→`committed` timing under load.** One record was polled to `committed` (~1 s); the ~30 s
  budget's behaviour under contention, and the rate at which it is exhausted, are not measured. What
  would measure it: many concurrent submits on one scratch node, recording the poll iteration at which
  each commits.
- **Whether a `challenged`-status record appears in any filter.** `challenged` is a documented
  precondition status, but every search above returned only `committed`/`deprecated`; I did not observe
  a record sitting in `challenged`. What would measure it: a challenge deeper in the mempool/consensus
  path than a single-node personal chain exposes.
- **Recall *rendering* of a superseded item.** §4.1 measures the node's search filters and the record
  status. It does **not** observe a superseded item inside an assembled prompt (whether a badge, a drop,
  or a demotion appears). What would measure it: a live session whose recall returns a `supersedes`
  edge, captured as a turn prompt.
- **Multi-agent replacement.** All four calls were made by one throwaway key. Whether a *different*
  agent may challenge another's record within the same domain is untested.
- **Hunch accuracy on the REPLACES question.** The stub **forces** the label distribution on purpose:
  this page pins the **wire mapping**, never the model's judgement quality on real sentence pairs. No
  claim is made here that Hunch v2.1.0 distinguishes a true replacement from a look-alike at any
  accuracy.

---

## 9. What an implementation must match

1. Threshold on **`p_yes`**; never on `probability`. Treat `answer:null` as keep-as-is — neither
   supersede nor a no.
2. Put the look-alike discrimination in `no_if`, and ask for the replacement decision **and** the
   discriminators in **one batched call**.
3. Make the replacement decision **before** touching the node; the node will not check it.
4. Run the four calls in order, keep the submit body **byte-identical** on both arms, and stop before
   the challenge if the new record does not reach `committed`.
5. Set realised replacement **only** from the witness read (`old` observed `deprecated`). Never from a
   challenge 2xx and never from a submit 2xx.
6. Read recall with `status_filter:"committed"`. That constant, not the node, is what drops the stale
   fact — so no recall path may widen it.
7. Do not mint `supersedes` edges to implement this. If an edge is used at all, it is presentation of a
   relation established elsewhere.
8. Gate the whole thing behind `JACK_SAGE_REPLACES` (default OFF), with the schema off-arm unchanged
   byte for byte, and calibrate any threshold on held-out replacement pairs.

---

## 10. Evidence index

| Marker | What | Where |
|---|---|---|
| `F1` | REPLACES check on the real `hunch.pyz` v2.1.0 — a1/a2 (the inversion), a3, b1/b2/b3 (floor + null), c1 (batching) | `conformance/fixtures/hunch/replaces-check-v210.txt` |
| `F2` | Four-call protocol on a scratch node at the held pin — (a)–(d), the witness read, second-challenge `400`, the reverse challenge, and the four search filters | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| — | signing canonicalisation (**reused**, not re-derived) | `conformance/fixtures/beast/sage-signing-observed.json` (#108) |
| — | the five accepted check kinds / `extract` refusal | `conformance/fixtures/hunch/extract-v210-not-a-kind.txt` (#457) |
| — | qualification corpora (support, lastingness — **not** replacement) | `bench/judge-qualify/pairs/{support,lasting}.jsonl` |

---

## 11. Revision

- **2026-11-11** — first version. Measured on `sage-gui v11.25.4` (the held pin) and `hunch.pyz`
  v2.1.0. Records the four-call protocol end to end, the `probability`-vs-`p_yes` inversion, the
  null/unsure rule, the reverse-challenge lost update, and the finding that the **client filter**, not
  the node, is what drops a superseded row. Cites the tree at base `44319d9d`, including four
  corrections to line numbers carried in the issue's own notes (`submit_body_opts` does not exist).
