# Spec: the local embedder record and embedding-tier visibility (#386)

**Area:** `area::sage` (with `area::config`) · **Issue:** #386 · **Status:** spec — a contract for
the installer record, the runtime sentinel copy, and the interactive notice.
**Nature:** behavior observed on the running product. On 2026-10-30 a reinstall over an existing
prefix (`JACK_EMBED_LOCAL=fetch`) printed that the local embedder was "already present — skipping"
and left a record written by an older installer in place. Its paths began `../../lib/…`; the
current runtime resolves record paths relative to the prefix, so both local tiers failed and Jack
fell to the remote embedder. Nothing in the interactive TUI said so — only the sentinel showed
`tier: remote`. Deleting the record and reinstalling was the workaround (tier `gpu` returned).
**Companion pages:** `sage-setup.md` §2.2 (the `embed-managed.json` base-URL record — a different
file), `sage-ownership.md` (the sentinel this page's runtime record lives in).

> Every behavior below is established by the observation cited in
> `docs/provenance/sage/386-embed-reinstall.md`. No reference source was read to write this page.

---

## 1. The two records

| file | written by | role |
|---|---|---|
| `<prefix>/etc/jack/embed-engine.json` | `install.sh` | the **installed** pinned local embedder: GGUF model + every engine binary path |
| `<config home>/sage/jack-node.json` → `embed` | the runtime | the **running** tier: chosen tier, URL, model, report, child pid/starttime |

This issue covers **both**: the first must be rewritten on reinstall, the second must carry enough
to explain a skip, and the session must show the skip.

### 1.1 `embed-engine.json` shape

```json
{"schema":1,"pin":"<llama pin>","dim":1536,
 "model":{"path":"lib/jack/models/<name>.gguf","sha256":"…","bytes":N},
 "engines":[{"backend":"gpu","path":"lib/jack/llama/<pin>/gpu/llama-server"}, …]}
```

Both `model.path` and every `engines[].path` are **prefix-relative**: the runtime resolves them
from `<jack-exe>/..`. A record whose paths resolve *outside* the prefix (the observed
`../../lib/…` shape) cannot serve, so it is stale regardless of its `schema`/`pin` values.

---

## 2. Contract — the installer

### 2.1 A reinstall ALWAYS writes the record, or refuses to claim it did (#386)

The defect was a `[ -e "$EMBED_ENGINE_FILE" ]` branch that kept an existing record untouched. The
contract now is:

1. **Always write.** After building the fresh record from this install's pin/model/engines, write
   it atomically (same-directory temp file, then `mv` over the target). A reinstall never inherits
   the record an older installer wrote.
2. **Validate only to SAY WHY it is being replaced.** If a record already exists, it is inspected
   with `embed_record_paths_ok`: every `"path"` value must be relative, stay inside the prefix, and
   exist there. A valid old record prints "rewriting … (its paths resolve)"; an invalid one prints
   "replacing a STALE … — its paths do not resolve under <prefix>". Both paths write.
3. **A failed write is loud, never silent.** If the temp write or rename fails, the installer says
   the record was not written; it does not print the success line.
4. **An unwritable `etc/jack` is reported.** If `mkdir -p` fails, the installer says the record was
   not written — there is no fallback that pretends it landed.

### 2.2 The validity check, stated as a predicate

`embed_record_paths_ok <prefix> <record-file>` is true **iff**:

- the file exists and names at least one `"path"` value, AND
- every `"path"` value is relative (`/…`, `..`, `../…`, `…/../…`, `…/..` are rejected), AND
- every such path exists under `<prefix>`.

It is deliberately a string scan of `"path":"…"`, not a JSON parser: the record shape is Jack's
own and both keys it must cover use the same spelling.

### 2.3 Observable: the self-test mode

`install.sh --self-test-embed-record` exercises the predicate and the always-write with only temp
files, no bundle, no network, and no node. It prints one `install-self-test:` line per arm and
exits **0** only when all pass. Captured on this branch (2026-10-30):

```
install-self-test: ok   a record whose paths resolve (ok)
install-self-test: ok   the observed ../../ stale record (bad)
install-self-test: ok   an absolute path (bad)
install-self-test: ok   a path that does not exist (bad)
install-self-test: ok   an empty record (bad)
install-self-test: ok   reinstall replaced the stale record
install-self-test: OK
EXIT=0
```

The Rust test `install_rewrites_a_stale_embed_record` runs this mode and asserts each line, so the
fix is graded in CI.

---

## 3. Contract — the runtime sentinel record

The `embed` object in `<config home>/sage/jack-node.json` carries, at minimum:

| key | value |
|---|---|
| `tier` | `gpu` / `cpu` / `remote` (or `none` when no tier answered) |
| `url` | the OpenAI `/v1/embeddings` URL exported as `JACK_EMBED_URL` |
| `model` | the model name sent with each request |
| `report` | **#386**: the chosen tier followed by why every losing candidate lost |
| `pid`, `starttime` | the local child, when there is one; absent for `remote` |

`report` is the fix's runtime half: a bare `tier: remote` cannot say the local tiers were skipped,
so a later attacher (and any diagnosis) had nothing to repeat. Pinned by
`sage_node::tests::embed_record_carries_the_tier_report`.

The no-tier case writes `{"tier":"none","reason":<start_tiered's reason>}`.

### 3.1 The managed judge owns the card, when it is actually there (#448)

When SAGE's managed memory judge is **configured and installed** — `JACK_SAGE_MEMORY_GATE` unset
or on (the default) **and** this device's SAGE home carries the managed runtime's engine binary
plus the pinned judge model's manifest (`<SAGE_HOME>/ollama/bin/ollama` and
`<SAGE_HOME>/ollama-models/manifests/…/sage-memory-judge/v16`) — the embedder starts **CPU only**:
the GPU tier is not a candidate, and the report names the yield (`gpu: yielded to the managed
memory judge`). The card then belongs to the judge.

- **The switch is not evidence.** The gate defaults ON everywhere, including the darwin bundle,
  which ships no judge and has no managed Ollama. On that shape the switch alone claimed the
  yield, found no CPU tier either, and the turn hung to its 300 s kill (job 155484). Installation
  is read from the home (`judge_server::managed_judge_installed`), not inferred.
- **Why the home record, not a probe of 11434?** The embedder is chosen *before* Jack starts the
  node, and SAGE starts its managed Ollama after that. A loopback probe therefore answered "no
  judge" on every fresh start even with the judge installed, so the embedder kept the card (the
  operator's 2026-11-03 laptop retest of `c7ac5723`: `embedding tier gpu`, 1934 MiB, no yield
  line). The on-disk record is true before the node starts; it is also per device, so a test's
  scratch home isolates it instead of inheriting the CI host's loopback state.
- **Why not leave partial headroom?** llama.cpp has no VRAM-cap flag — `-ngl` selects layers, not
  bytes — so a cap would be a guessed layer count on a device the runtime cannot measure. Pure CPU
  is deterministic and leaves the whole card.
- **No judge configured** (`JACK_SAGE_MEMORY_GATE` falsy) or **no judge installed** (no such
  record under the home): the shipped GPU → CPU order is unchanged, so the embedder keeps the card.
- **A runtime installed during this run** is a first-run ordering caveat: the embedder was already
  chosen, so that run keeps the GPU; the next start reads the record and yields.
- **No GPU at all:** unchanged — the GPU tier fails and the CPU tier wins, as it always did.
- **Cost:** the embedder is the hot path; on a large GPU this trades embedding speed for guaranteed
  adjudication. An operator who prefers the GPU embedder can disable the gate per device.

Pinned by `embed_server::tests::cpu_only_yields_the_gpu_tier_and_names_why`,
`sage_node::tests::the_embedder_yields_the_card_only_when_the_judge_is_configured_and_present`,
`judge_server::tests::the_managed_judge_is_installed_only_when_the_engine_and_its_model_are_under_the_home`
and the two binary arms `embed_tier_wiring::the_embedder_yields_the_card_when_the_managed_judge_is_installed`
and `embed_tier_wiring::the_embedder_keeps_the_card_when_no_managed_judge_is_installed`.

### 3.2 A keyword-only install provisions only what was asked for (#448)

The `"none"` record is not only a recall verdict; it also governs node-start provisioning. The
judge is SAGE's and is **independent** of Jack's embedding tier — a keyword-only install may still
want writes judged — but preparing it is not free: `install-ollama` streams the managed runtime
download (`JUDGE_INSTALL_TIMEOUT`, 900 s) and the reranker's routes stream a 15-minute engine /
one-hour model download, all *before* the turn begins. On the darwin bundle that download turned a
one-second turn into a 300 s kill (job 155484).

So, when the embed record says no tier answered (`tier: "none"`):

| route family | a *default-on* gate | an explicit `JACK_SAGE_MEMORY_GATE=on/1` |
|---|---|---|
| judge (`embeddings/status`, `install-ollama`, `start-ollama`) | **not called** | **called** — the operator asked for a judge |
| reranker `status` / `start` / health read-back | **called** | **called** — reading what the node serves, adopting a live sidecar and reporting it are not recall work and do not depend on the tier |
| reranker first-time downloads (`install-engine`, `download`) | **not called** | **not called** — semantic recall has nothing to rerank |

A *default* is policy, not an ask: the switch defaults on everywhere, so only an explicit, non-empty
truthy value (`judge_server::gate_requested`) licenses the judge's download on a tierless install.
With a semantic tier (`tier` is `gpu`/`cpu`/`remote`) the shipped first-run provisioning is
unchanged (#436). The embedder record is the measurement — no second probe, and an **absent** record
(an older sentinel) is *unknown*, never "down", so an attacher keeps the shipped behaviour.

Every skip is named: on the judge line (`jack: no semantic embedding tier and no explicit gate
opt-in — SAGE's judge provisioning is skipped this run; …`) and, for the reranker's downloads, on
the reranker line (`… there is no semantic embedding tier to rerank — the first-time install is
skipped this run`), never silent. Pinned by
`judge_server::tests::only_an_explicit_switch_counts_as_asking_for_the_gate`,
`sage_node::tests::a_keyword_only_install_provisions_the_judge_only_when_the_gate_was_asked_for`,
`sage_node::tests::the_embed_record_says_whether_a_tier_answered`,
`embed_tier_wiring::a_keyword_only_install_skips_memory_stack_provisioning`,
`embed_tier_wiring::an_explicit_gate_opt_in_asks_for_the_judge_with_no_embedding_tier`, and
`embed_tier_wiring::a_keyword_only_install_never_starts_the_reranker_downloads`; the tier-less
`rerank_wiring` fixtures pin the other half (status read, adoption, loud report).

### 3.3 The embedding budget (#448)

The local `llama-server` is launched with `-c 512 -b 512 -ub 512` on **every** tier
(`embed_server::CONTEXT_SIZE` / `BATCH_SIZE` / `UBATCH_SIZE`). The window is a memory bound,
not a capability: an input longer than 512 tokens is **truncated** to that many by
`llama-server` (it logs `truncated = N`) — never widened to a different embedding width. The
pinned `-b`/`-ub` replaces the server's silent `n_batch = n_ubatch` clamp, so the launch states
the budget it actually runs.

The 1536-dim width is unchanged by this budget (`EMBED_DIM`), and a candidate that answers any
other width is still rejected. **What the budget does not do:** it does not take the ~2 GB floor
below ~2 GB — that floor is the pinned `gte-Qwen2-1.5B-instruct-Q8_0` weights. Measured on the
Jetson (2026-11-03), `-c 2048` → `-c 512` reclaimed ~47 MB on a build without the ARM weight
repack; with `--repack` on, that copy dominates. A real cut needs `--no-repack` (measured
3.34→2.06 GB, but +60% embedding latency) or a smaller quantization (a different embedding
space — a separate decision, not this contract).

Pinned by `embed_server::tests::the_tier_is_a_1536_dim_space_with_a_pinned_budget` and the
recorded argv in `embed_tier_wiring::the_binary_starts_the_local_server_and_stops_it_with_the_node`.

---

## 4. Contract — the TUI visibility

When a local tier was **skipped** (the chosen tier is `remote`) or **no tier answered**, the
session prints one line on the ordinary screen **before** the TUI takes it over (stderr after the
screen grab would corrupt the composer):

```
Jack: embedding tier remote at <url> — a local embedder was skipped (<report>)
Jack: no embedding tier answered — recall has no semantic tier (<reason>)
```

Rules:

- **Silent when a local tier answered.** A healthy `gpu`/`cpu` session gains no line.
- **The reason travels in the line**, copied from the sentinel `report` — never reconstructed.
- **The `-p` (turn) path prints it too**, for the same silent-fallback reason.
- An attacher reads the owner's `report` from the sentinel and prints the same line; an older
  record with no `report` cannot explain a skip, so the attacher stays silent rather than guess.

Pinned by `sage_node::tests::a_skipped_local_tier_is_named_on_the_pre_screen_notice`.

---

## 5. Not covered / not claimed

- **The bundle itself is not exercised here.** The self-test proves the predicate and the write; a
  full `install.sh` over a real bundle with `JACK_EMBED_LOCAL=fetch` is the dogfood repro. This page
  claims the record logic and the runtime/notice contract, not a fresh bundle install.
- **`install.ps1` (Windows)** writes its own record; this issue & the fix were observed on Linux.
  The Windows installer's reinstall branch is a separate item unless it shares the defect.
- **A remote tier answering is not verified as healthy** — the notice says the local tier was
  skipped; reachability of the configured remote is the runtime's probe result, not this page.
