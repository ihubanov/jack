# Provenance — dynmem — the judge mode seam and the library child (#224)

**Ported from the operator's own code, not from the running reference.** The judge is the
operator-authored `judge/hunch.ts` / `hunchMcp.ts` in claude-local (operator-authored, not
vendor-forked), so Jack's clean-room discipline is not engaged; there is no reference observation to
pin. This fragment records the mode **seam** and the warm in-process child transport.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | **The judge has a mode, resolved from Jack's own name with the harness name as fallback.** `JudgeMode` is `Http` (one `POST <url>/v1/judge` to the per-machine service — the default) or `Library` (the warm in-process child over stdio, #224: no daemon, no port, dies with the session). It is resolved from `JACK_JUDGE_MODE`, falling back to the harness `HUNCH_MODE`; only an explicit `library` (case-insensitive, trimmed) selects the library mode — anything else, including a typo, is fail-safe to `Http`, so an unreadable mode never silently disables the judge. | Ported from the operator's `hunchMcp.ts` `HUNCH_MODE=library` flag (#224); graded by `judge::tests::mode_resolves_to_library_only_on_an_explicit_value`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **Selecting `Library` with no provisioned child is fail-open.** `live_thread_judge` dispatches on the mode; with no child provisioned the library branch is **absent**, and absence is the same fail-open floor as every other unreachable judge — `observe_turn` is a quiet no-op, never an error. | The #224 note + the client's fail-open contract; graded by `thread_judge::tests::library_mode_without_a_provisioned_child_is_fail_open` (the provision is supplied explicitly, so the assertion does not depend on the machine's env). | — | — (unit fixtures) |
| 2026-10-20 | **One warm child per transport, spoken to over newline-delimited JSON-RPC on stdin/stdout.** A `LibraryTransport` spawns its child lazily on the first judgement, reuses it for every later call, serializes calls behind a mutex (one request in flight), and kills the child in `Drop` — no daemon, no port, it dies with the session. Request `{"jsonrpc":"2.0","id":<n>,"method":"judge","params":{context,checks,effort}}`; success reads `result.results` with the existing `p_yes` parser. | Issue #224 contract ("one judge child per session over JSON-RPC on stdin/stdout, kept warm"); graded by `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge` (a fake child over a real pipe logs one spawn across two calls, then answers the tier's checks through `HttpThreadJudge`). | — (operator-authored port) | — (fake child fixture, offline) |
| 2026-10-20 | **The child is spawned with a managed config file, never env-only.** The launch is `<child> --config <managed-config>`; `JudgeConfig.model` is written into that file (and a stale `model` is removed when Jack has none — the child's own default then applies **procedurally**, but the documented source of that default is the *session's* model, which Jack does not yet pass: `crates/jack-dynmem/src/judge.rs:177 @ 97e0d1a0` fills `JudgeConfig.model` from `JACK_JUDGE_MODEL` only, `crates/jack-config/src/lib.rs:196-197` documents the session model as the expected default, and `crates/jack-core/src/agent.rs:763`/`:791 @ 97e0d1a0` pass no session model), while other fields provisioning wrote are preserved. Env carries **paths only**: `JACK_JUDGE_CHILD`, `JACK_JUDGE_MANAGED_CONFIG`, and `JACK_JUDGE_MANIFEST`. This is the trap #224 already paid for: an env-only spawn silently falls back to a low-accuracy single-token mode. | The #224 trap + the supervisor's authoritative decision (managed config file, no hardcoded model); graded by `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge` (the managed file carries the configured model and ref), `judge_child::tests::the_managed_config_never_hardcodes_a_model`, and `judge_child::tests::a_stale_managed_model_is_removed_when_jack_has_none`. **Acceptance:** the decision's *model from the session's own config* — the tests above prove the file write and the no-hardcode rule, not that the session model reaches the judge; that half was unmet at `97e0d1a0` and is met from `9f070d8f`, measured green on an installed bundle in CI at `f24d19d9` (2026-10-22 row below). | — | — (unit fixtures) |
| 2026-10-20 | **Release lock with an offline fallback ref — reader only.** The provision manifest records the exact child `ref` resolved at provision time and a `fallback_ref`; `resolve_child_ref` prefers the exact ref and uses the fallback only when the recorded ref is the `offline` sentinel (or blank). The resolved ref is written into the managed config as metadata. Jack performs **no** network resolution, no release lookup, and no provisioning side-door (#202). | The supervisor's authoritative decision ("locked to the latest release at provision time with an offline fallback ref", keep it minimal, no resolver); graded by `judge_child::tests::the_release_lock_prefers_the_exact_ref_and_falls_back_offline`. | — | — (unit fixtures) |
| 2026-10-20 | **Fail-open on every child failure.** No provisioned child, an unwritable managed config, a spawn error, a write/read error, a timeout, malformed JSON, an id mismatch, or a JSON-RPC `error` all return `None`. A timeout/IO error/desync also drops the child, so the next call respawns from a clean protocol state. | The tier/gate fail-open floor (#221/#223) and the #224 contract; graded by `judge_child::tests::a_timeout_is_fail_open_and_drops_the_child`, `judge_child::tests::malformed_and_error_replies_are_fail_open`, and `judge_child::tests::a_missing_provision_is_fail_open`. | — | — (fake child fixtures, offline) |
| 2026-10-22 | **The session's configured model is the managed file's model source when the judge override is unset, and the override still wins.** `LibraryTransport` carries `session_model` and writes `cfg.model.or(session_model)` as the managed file's `model` (`judge_child.rs:264`); a blank value counts as absent, `JACK_JUDGE_MODEL` still wins, and the value never reaches the HTTP `/v1/judge` body — the service's own default there is already the session model. The agent passes the session's model at both live-judge wiring sites (`agent.rs:767`/`:799`). | The #224 record (*"model from the session's own config"*), plus the controlled variation recorded in `9f070d8f`'s message: the same bundled turn with child + managed config and no model produced **0** `JUDGED` at the stub, and **3** once a model was present (~6 s). Graded by `judge_child::tests::the_session_model_is_written_when_the_judge_override_is_unset` and `judge_child::tests::the_judge_override_wins_over_the_session_model`; measured on the installed bundle by `ops/bundle-session-smoke.sh` arm 6 in CI job `72879` (pipeline `5759`, push) at `f24d19d9` — six `SMOKE ARM n PASS` tokens and `SMOKE PASS`, rc 0. | — | — (unit + CI arm) |

**Observed vs unobserved (#224).** *Observed*: the transport's JSON-RPC line protocol against a
**fake child over a real pipe**, the managed-config write (model/ref/stale-model removal), warm
reuse (one spawn across calls), every fail-open path (missing provision, malformed reply,
JSON-RPC error, timeout, spawn failure), and — on a **pushed tree, in CI** — the **installed**
product's own judge path: `bundle-session-smoke` job `72879` (pipeline `5759`, push, `f24d19d9`,
finished `08:43:18.902Z`) printed all six `SMOKE ARM n PASS` tokens and `SMOKE PASS` (rc 0; the
batch flushes at `08:42:46.249`, so read the lines as one ordered block, not as arm timings). Arm 6
ran with **no `JACK_JUDGE_*` env**: the installed managed config carried the backend endpoint, the
turn left `model='smoke-model'` in it, and a constrained Y/N call reached the backend stub —
witness *"defaults  the install's own defaults REACHED and ANSWERED at the judge backend (no
JACK_JUDGE_* env)"*. The red half came from one local run whose tree is `97e0d1a0` + the arm-4
rewrite later published as `7d67ff9c:544-578` (that block asserts the verbatim `write RPC`
refusal and a dispatched `sage_backlog` with no transport error, which is what makes arm 6
reachable): with the model absent, **no `JUDGED` line appeared at the judge backend stub** within
the arm's 60 s wait and the turn returned **rc 0** (silent fail-open). The die text was branch (B),
asserting both installed files present, so the run had passed the install-wiring gate and the
silence was jack's default resolution, not a missing managed config. The `no JUDGED line` text
spans four trees — `e4bf529d` (`f60df917`), `9f309c70` (`bcdb83d9`), `97e0d1a0` and `9f070d8f`
(both `f103e0f5`) — and is gone from `7d67ff9c` (`5f45ca54`), where arm 6 splits into a named file
half and stub half, and from `f24d19d9` (`e131ebae`). The 60 s is scoped: it is the post-turn poll,
reached only when the turn **succeeded** — at `97e0d1a0:553-557` a non-zero turn also falls into
the poll, and only `ac5eab46` added a fast `die` before it, so "the silence lasts 60 s" is a claim
about a succeed-then-say-nothing turn, not about the arm's red latency in general. *Unobserved*:
the **response side** — arm 6 asserts a constrained call arrived, not that a verdict was consumed
(`result.results` parsing stays behind the fail-open floor; the instrumented stub log with
`RECV`/`SENT` points is #109); a spawn against a **real** provisioned `hunch.pyz` under the
installed prefix driven outside CI; and the **offline fallback as a live network-removed
procedure** — the ref precedence is unit-tested as a pure reader; no network path was removed and
watched fall back.

**Supervisor decisions — needs-operator-ruling.**

- **`JACK_JUDGE_MANIFEST` is a third paths-only knob.** The decision named only
  `JACK_JUDGE_CHILD` / `JACK_JUDGE_MANAGED_CONFIG`; the manifest needs a location too, so it is
  exposed as another path-only env name (no behavioural value in env). If the operator prefers the
  manifest beside the managed config (or inside it), only `JudgeProvision::from_getter` changes.
- **The child CLI contract is assumed, not observed.** `--config <path>`, method `judge`, and the
  `result.results` response shape are from the supervisor's authoritative decision; they need a pin
  against the real child before the transport is declared interoperable.
- **The resolved ref is config metadata, not a binary selector.** Per the instruction to build no
  resolver/network check, the ref is written into the managed config and not used to choose an
  installed release; whether provisioning should instead lay out `<root>/<ref>/…` is open.
- **One child per transport, not per session-wide wiring.** The thread tier
  (`with_thread_tier_for_session`) and the report-back gate (`with_report_back_from_env`) each
  construct a live judge, so a session arming both currently owns two `LibraryTransport`s and thus
  two children. Sharing one child across the two arms is a wiring decision, deliberately not taken
  here (each transport still owns exactly one warm child and kills it on drop).

**Non-coverage (#224).** Jack does **not** port the reference's network provisioning (`git clone` +
`pip install` into `$HOME` — the #202 launch-safety note). The child executable, managed config path,
and manifest are supplied by provisioning; Jack only reads the paths and writes the model/ref into
the managed config. Nothing here resolves the latest release over the network or mutates `$HOME`.
