# Provenance — dynmem — a fresh install's judge child inherits Jack's own LLM endpoint (#511)

**Jack's own design, established by reading Jack's own tree and by the real v2.1.0 archive.** Nothing
here is ported or observed from the reference CLI. J1 reproduced the defect twice on v0.2.0: a fresh
install writes a managed config with no endpoint (`install.sh` writes `{}`), the spawn maps no
`JACK_*` gateway to the child, and the bundled child — which scrubs the agent's
`ANTHROPIC_*`/`OPENAI_*`/`LLM_*` discovery names (#455) — answers `no LLM endpoint`, so the turn is
blocked by `StopGatePrevented`. The child does read Hunch's own explicit `HUNCH_BACKEND_URL` /
`HUNCH_BACKEND_KEY`, so the spawn fills those from Jack's gateway only where the deployment left them
unset. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-06 | **PRIMARY: the judge child inherits Jack's endpoint and key as `HUNCH_BACKEND_*`, never overriding an explicit deployment value.** `LibraryTransport::spawn` applies `inherited_backend_env` to the child `Command`. Precedence, highest first: (1) the managed config file's `base_url`/`url`/`api_key`/`backend.*` — the zipapp passes those into Hunch explicitly; (2) an explicit `HUNCH_BACKEND_URL`/`HUNCH_BACKEND_KEY` already in the inherited environment — only a **missing** name is filled; (3) Jack's own `JACK_BASE_URL`/`JACK_API_KEY`, whose names come from `jack_config::BASE_URL_KEYS`/`API_KEY_KEYS`. | A/B on the real v2.1.0 archive (`/tmp/g457/hunch.pyz`, `hunch v2.1.0+ebf19740…`), minimal `env -i` child, in-process OpenAI-compatible stub answering a constrained Y at `logprob:0.0`: with `JACK_*` only the child answered `{"error":{"code":"invalid_request","message":"no LLM endpoint: set HUNCH_BACKEND_URL (or ANTHROPIC_BASE_URL / OPENAI_BASE_URL)"}}`; with `HUNCH_BACKEND_URL`/`_KEY` exported the same call returned `{"results":{"smoke":{"p_yes":1.0,…}}}`. Graded in-tree by `judge_child::tests::a_jack_only_environment_yields_a_smoke_verdict` (fake child fails the smoke exactly when `HUNCH_BACKEND_URL` is unset) and `…::an_explicit_hunch_backend_is_not_overwritten_by_jacks_own` (the child observes the deployment values), plus `…::jack_backend_fills_only_names_the_deployment_left_unset` for the three-level precedence. The real-archive seam is `crates/jack-dynmem/tests/hunch_e2e.rs::a_jack_only_environment_reaches_the_bundled_hunch`, run by the CI `hunch-zipapp` job. | — (defect fix, not a reference observation) | `crates/jack-dynmem/src/judge_child.rs`; `crates/jack-dynmem/tests/hunch_e2e.rs` |
