# Provenance — sage — #48: the embed tier label must follow measured VRAM residency

## The observation

Three readings, in order.

**1. The served endpoint, exercised.** The remote embedder #48 names answers a real request:
`curl` to `http://172.30.40.9:9501/v1/embeddings` returned `HTTP=200` in **0.690974 s** with
`model=gte-Qwen2-1.5B-instruct` and a **1536**-element vector (`usage.prompt_tokens: 6`). That fixes
the contract every tier has to match — `EMBED_DIM` is 1536 — and it reproduces the ~0.7 s per-call
bar the issue records as the thing to beat.

**2. The local tier already fits the card.** `EMBED_VRAM_MIB` is **1948** and its own comment
records the measurement behind it: the 2026-10-28 hand run fit `gte-Qwen2-1.5B` **and its server**
in 1,948 MiB on the 2 GB MX130. So a quantized local embedder is not hypothetical — it is the shipped
fallback, and #505's placement arithmetic reserves the card at that measured size.

**3. The label can lie, and that is the defect.** `-ngl` is an argument, not an outcome. A
CPU-only engine print-warns and serves anyway, so the `gpu` profile answering the probe is not
evidence that anything is on the device: `pick tier` is decided by argv, while residency is decided
by the driver. The module docs admitted this gap in prose ("The probe cannot distinguish that") and
left the confirmation as a follow-up.

## Where the confirmation has to come from

`/props` is not enough on this build. The live judge's `/props` was fetched (`HTTP=200`) and its
top-level keys carry no offload field — `default_generation_settings.params` lists sampling
parameters only (`seed`, `temperature`, `top_k`, …, `backend_sampling`), and five key-substring
scans for `gpu`/`ngl`/`layer`/`offload`/`device` matched nothing. `strings` on the bundled
`llama-server` likewise produced no `offloaded` line.

The driver does answer. `nvidia-smi --query-compute-apps=pid --format=csv,noheader` listed the
resident judge as `2478791, 969 MiB`, and a targeted check confirmed that pid present. So residency
is queryable per process, which is exactly the granularity the check needs: the embedder is a child
with a pid.

## Behaviour pinned

`DeviceQuery` is the seam (`holds_vram(pid) -> Option<bool>`); `NvidiaSmi` is the real
implementation; `try_tier` rejects a **GPU** tier that the driver says holds no VRAM and returns a
reason, so the existing order falls through to the CPU tier and that tier labels itself honestly.
`None` — no driver, a non-Linux target, a failed run — **fails open** and keeps the tier, because an
unanswerable host must never cost a working embedder. `false` is only believed after
`RESIDENCY_ATTEMPTS` (3) samples `RESIDENCY_RETRY` (150 ms) apart, since the driver registers a
compute process after it starts and one early sample would demote a resident server.

**Every test that starts a GPU tier injects the query.** The fake server is a shell script that no
driver ever lists, so a test reaching the real `NvidiaSmi` is judged non-resident and its GPU tier
is demoted — correctly, but not for the reason the test is about. Two call sites (`start_within`
and `start_tiered_at`) both gained a `_with` sibling for exactly this, and `Resident` / `NotResident`
/ `Unanswerable` carry the three answers. The consequence is a real trap found by running: the
`an_unanswered_remote_falls_back_to_the_local_tier` test passed on the laptop, where no
`nvidia-smi` exists and the check therefore fails open, and failed on the Jetson, where it exists and
answers `false`. A test that only passes on a driverless host is worth naming as such.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A `gpu` embed tier the driver reports as holding no VRAM is rejected, and the order falls through to the CPU.** `embed_server::try_tier` asks `DeviceQuery::holds_vram(child.id())` on a GPU tier after its probe answers; `Some(false)` kills the child and returns "answered from the CPU: `-ngl 99` ignored, pid N holds no VRAM". `None` keeps the tier (fail open). | The three readings above: the 200/0.691 s/1536-dim remote probe, `EMBED_VRAM_MIB` 1948 with the 2026-10-28 fit behind it, `/props` lacking any offload field, and `nvidia-smi --query-compute-apps` reporting a real pid at 969 MiB | `docs/spec/sage/sage-memory-gate.md` | `embed_server::tests::{a_gpu_tier_that_holds_no_vram_is_rejected_for_the_cpu, an_unanswerable_host_keeps_the_gpu_tier, the_compute_process_listing_is_parsed_field_by_field}` (scripted queries, no driver) |

## Not claimed here

- **Not a re-embed.** This is shape 1 of the issue (offline resilience), not shape 2 (replacement).
  The model, the dimension and therefore the vector space are untouched: both tiers serve
  `gte-Qwen2-1.5B-instruct` at 1536 dims, which is why one canonical namespace stays sound.
- **No model-choice ruling is asked for.** The pinned model fits at the measured size; remote stays
  the primary candidate under #475 and the local tier stays its automatic fallback.
- **The `true` direction is unproven on this box.** Nothing here starts an embedder on the laptop
  (local compiles are denied), so the unit tests drive the query through scripted doubles. A run
  that shows a real embedder listed by `nvidia-smi` is the closing evidence.
