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

### 3.1 The embedder keeps the card; the judge runs on the CPU (#452)

The embedder is the **frequent** consumer (every recall), the memory judge the **rare** one (once
per judged write). #448 had the split backwards: when the managed judge was installed it started
the embedder CPU-only, which put the every-recall embedder at 80-113% CPU and regressed recall to
p50 11.9 s / max 26 s. The split is flipped.

- **The embedder has one order again:** the shipped **GPU → CPU** fallback. There is no
  "judge owns the card" arm, so an installed judge never changes the embedder's tier.
- **The judge is pinned to the CPU by the node environment.** When the gate is enabled Jack passes
  `OLLAMA_LLM_LIBRARY=cpu` to `sage-gui` (`sage_node::apply_judge_env`,
  `judge_server::OLLAMA_LLM_LIBRARY_ENV`). SAGE's managed Ollama inherits it
  (`internal/ollamad.childEnv` preserves every `OLLAMA_*` except HOST/MODELS/NO_CLOUD), so its
  runner is chosen from the CPU library: measured `library=cpu`, `runner.vram="0 B"`, and
  `/api/ps` `size_vram: 0`. `ollama serve --help` in the bundled 0.34.4 documents
  `OLLAMA_LLM_LIBRARY` as "Set LLM library to bypass autodetection" — this is Ollama's own knob,
  not a SAGE patch.
- **Nothing else on the node is pinned.** `CUDA_VISIBLE_DEVICES` is deliberately *not* used: SAGE
  spawns its managed reranker (`llama-server`) with `os.Environ()`, so hiding the device would push
  the reranker to the CPU too. An `OLLAMA_*` name is read only by the Ollama runtime.
- **The gate off removes the pin**, so a launch environment cannot leave a CPU judge behind Jack's
  back.
- **Truthfulness:** when the gate is ON and the judge answered, startup prints the judge's placement
  (the backend the fit chose — a GPU runner, `cpu` when the judge does not fit, or the engine's own
  autodetect when the inventory is unprobeable), the embedder's tier is on the usual
  `embedding tier …` line, and the node sentinel's `judge` record carries the SAME effective
  placement (`device` + `placement` + the fit's `reason`, #526) — `device: "cpu"` only when the
  runner really is pinned to the CPU. The turn's held verdict still quotes the node's own `reason`
  (with its real `p=…`).
- **No GPU at all:** unchanged — the GPU tier fails and the CPU tier wins, as it always did.

Pinned by `embed_server::tests::the_embedder_still_tries_the_gpu_tier_first`,
`sage_node::tests::the_judge_is_pinned_to_the_cpu_and_the_embedder_keeps_the_gpu`, and the
binary arm `embed_tier_wiring::the_embedder_keeps_the_gpu_while_the_judge_is_pinned_to_the_cpu`
(its gate-off control asserts the pin is absent).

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
