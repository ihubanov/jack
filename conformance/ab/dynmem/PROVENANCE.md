# Adopted A/B harness — provenance and pin

**What this directory is.** The operator's own dynamic-memory A/B harness, adopted **verbatim** into Jack so the parity test (register items H-54a / H-54b) runs *his* test rather than a reimplementation of it. A parity claim measured by a different test is worth nothing, so nothing here is edited.

**Authorisation.** The operator, 2026-10-14: *"since it's our build, we can get the code from there"*, *"try to replicate as much as possible code from that session, because much if not all of it is written by me"*, and *"You need to get exact A/B test from claude-local-dev and adopt it for jack"*.

**Provenance of the code itself.** Operator-authored research scaffolding. Confirmed by claude-local-dev: stdlib imports only, **no upstream-fork/vendor code in any of it**, so Jack's clean-room discipline is not engaged by adopting it. This is the operator's work being reused in his own project.

**Source.** `<claude-local checkout>/scratchpad/dynmem-harness/` — and note what that implies: `run_session_virtual.py` was a **dirty, uncommitted working-tree copy** there, and the rest was untracked scratchpad. That is precisely why this adoption **pins by content hash**, not by "the repo". The hashes below are the pin; a file whose hash differs is a different test.

## The pin (sha256, abbreviated to 16 hex — full hashes via `sha256sum`)

| file | sha256 (first 16) | role |
|---|---|---|
| `run_session_virtual.py` | `a31c0209da7bfdd8` | **entry point** — session-level needle-in-growing-haystack |
| `run_ab.py` | `2752e4ce8a3f2734` | embed / cosine / chat transport |
| `run_loop_verified.py` | `79d9c900ca1e0c52` | verified compounding loop — **this is the memory hazard** |
| `hybrid_recall.py` | `c2cbbbe0b8bff2aa` | recall policy — **a legitimate seam** |
| `hunch_select.py` | `f7030a81c5eb5a79` | the selector ("SHARPSHOOTER" recall) — **a legitimate seam** |
| `tasks_exec.py` | `9e8477a6c5f0c2f0` | the task SPEC and executor — **DO NOT EDIT** |
| `ret_eval.py` | `0c4190c2aa87c0ed` | sibling retrieval evaluator |
| `phase3/sandbox.py` | `2bd1d75d61ce8061` | bwrap + prlimit, network-off, fails closed to red |
| `SESSION_VIRTUAL_FINDINGS.md` | `ca2ace407ad4ad38` | **the baseline of record** |
| `CTX_VS_MEMORY_FINDINGS.md` | `a206a5dd8fab1090` | context-vs-memory findings |
| `baseline-2026-10-14/` | see table above | console log + driver from the day's run |

## The baseline Jack must be measured against

From `SESSION_VIRTUAL_FINDINGS.md`, Phase-1, seeds 1/2/3, tail=6 cand_n=20 k=5:

| session (fillers) | baseline | full | virtual | full tok | virtual tok | needle recalled |
|---|---|---|---|---|---|---|
| 20 | 0.00 | 1.00 | 1.00 | 568 | 218 | 100% |
| 100 | 0.00 | 1.00 | 0.92 | 2,617 | 218 | 92% |
| 400 | 0.00 | 1.00 | 0.75 | 10,374 | 204 | 75% |

Phase-1b salience at session_len 400: full 1.00 / virtual 0.75 (75% needle) / **salient 0.92 (100% needle) at ~228 tok**.

## What the harness does and does NOT establish — read before quoting it

The document's own verdict: **"the cheap, flat, never-compact request is real; quality is recall-limited and falls off at long sessions"**, and **"Phase-2 live wiring is GATED on virtual ≈ full at scale — not met yet. Do NOT touch query.ts until recall holds the needle."** Phase-1b then shows the fix is *salience* (decisions as a first-class tier), reaching 0.92 against full's 1.00, with the residual single cell attributed to model-execution noise rather than recall.

So: the **cost** property is established (~45× cheaper, flat, never compacts). **Quality parity at scale is not yet established** — 0.92, not 1.00. Anyone citing this harness as proof that compaction is unnecessary is citing the cost half and skipping the verdict.

**It is also not a harness-versus-harness test.** It never invokes claude-local — no binary call, no TypeScript call. It is a policy simulation against the model and embedding endpoints plus the Hunch service. Adopting it unchanged therefore measures *the same policy simulation*, not Jack. To make it mean something for Jack, repoint the **three policy seams** (`hybrid_recall.py`, `hunch_select.py`, and the tier-combine in `run_session_virtual.py:run_cell`) at Jack's own recall, while `tasks_exec.py`, the arms and the green metric stay untouched.

**Determinism.** `--seeds` fixes the *fixtures*. The **model calls are not deterministic** even at temperature 0, and per-cell green can flip run to run. The original "sound" verdict rests on **one run of three seeds**, not a multi-run average — so H-54b re-runs the same seeds several times and claims parity over the distribution, and the original verdict carries the same caveat.

## Hazards

- **Memory.** `run_loop_verified.py` executes candidate code in a bwrap sandbox **per cell** (×5 arms × up to 36 cells) alongside pooled embeddings. On 2026-10-14 overlapping runs on the operator's memory-tight laptop pushed ~12 GiB into swap and **took the machine out**. No trustworthy peak-RSS figure exists — the run was killed first. **The danger is the sandboxed code execution, not the model calls.**
- **Therefore: runner only. Never the operator's laptop.** Jack's fleet probe interlock does **not** make this safe — it bounds concurrency and load, not memory.
- **Sizing method** (from claude-local-dev): run one instance under `/usr/bin/time -v`, or inside a cgroup memory cap, one seed and one session-length at a time, and read the real peak before scaling.
- `phase3/sandbox.py` needs `bwrap` and `prlimit`; it **fails closed to red**, never to a false green.

## Publication

`run_ab.py` carries internal endpoint addresses as its env defaults (`DYNMEM_CHAT_URL`, `DYNMEM_EMB_URL`). They are **left exactly as the operator wrote them** — editing the adopted code would break the pin and the comparability it exists to protect. Instead this directory is excluded from publication (`ops/publish-exclude.txt`), and the addresses must never be echoed into an issue, an MR description, or a log.

## Repro (as the operator ran it)

```
python3 run_session_virtual.py --seeds 1,2,3 --session-len 20,100,400 --tail 6 --cand-n 20 --k 5
```
Endpoints come from `DYNMEM_CHAT_URL` / `DYNMEM_CHAT_MODEL` / `DYNMEM_EMB_URL` / `DYNMEM_EMB_MODEL`; the selector needs `HUNCH_REPO`.
