# Provenance — core — #167 S5: `--fallback-model` / `--worktree`

Observation-backed provenance for the remaining S5 flags (Surface parity S5, #155; bucket B of
`docs/surface-plan.md`). `--effort`, the third S5 flag, landed earlier (`167-effort-flag.md`). The
behaviour below is the non-interactive sweep of the pinned bundle
(`reference.lock` = `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`), re-stated from
`docs/spec/core/observation-sweep-noninteractive.md` §#167 — no reference source was read. Jack's
column is the implementation in this MR.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | The **help surface** for the two flags: `-w, --worktree [name]  Create a new git worktree for this session (optionally specify a name)` and `--fallback-model <model>  Enable automatic fallback to specified model when default model is overloaded (only works with --print)`. | pinned `--help` capture `conformance/fixtures/core/cli-help.txt` (lines 55, 26) | `docs/spec/core/cli-surface.md` §3 | `core/cli-help.txt` |
| 2026-10-14 | `--fallback-model nosuchmodel -p hi` exits **0**: the flag is **accepted and the model name is NOT validated** — a turn runs. | pinned entrypoint; non-interactive sweep §#167 | `docs/spec/core/observation-sweep-noninteractive.md` §#167 | — |
| 2026-10-14 | `--worktree -p hi` exits **0**: the flag is **accepted under `--print` and NO worktree is created in this mode**. | pinned entrypoint; non-interactive sweep §#167 | `docs/spec/core/observation-sweep-noninteractive.md` §#167 | — |
| 2026-10-14 | **jack-cli implements the S5 surface (#167):** `--fallback-model <model>` and `-w, --worktree [name]` both parse and appear in `--help`. `--fallback-model` is carried to `AgentConfig::fallback_model`; an **overloaded** primary model call — the wire reports a non-2xx as `ProviderError::Transport("HTTP <status>: …")`, and Jack classifies `529`/`503` as the overload family — is retried **once** against the fallback model for that turn. The model name is **NOT validated** (the observed contract). `--worktree` is **accepted**; under `--print` Jack creates **no** worktree, matching the observation; worktree **creation** is **declared non-coverage** because its location and branch are unobserved and Jack has no existing worktree convention to reuse — Jack will not fabricate a git layout. Both rows are **removed** from `conformance/surface-gaps.txt` (a declaration that outlives its landing is a stale row the surface-coverage gate REDs). | Realization of the sweep above; graded by `crates/jack-core` unit tests (`fallback_model_recovers_an_overloaded_call`, `fallback_model_is_not_used_without_an_overload`) and `--help` presence via the surface-coverage gate | `docs/spec/core/cli-surface.md` §3, `docs/spec/core/observation-sweep-noninteractive.md` §#167 | `crates/jack-core/src/agent.rs` |
