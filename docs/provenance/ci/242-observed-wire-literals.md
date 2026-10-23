# 242 — which vendor tokens the export excuses, and why

**Observation.** The publish VOICE gate denylists `beast` case-insensitively. The jack-sage client
carries three such strings that are **values observed on the peer's captured wire**, not Jack's
product naming:

- `crates/jack-sage/src/wire.rs:66` — `OBSERVED_PROVIDER = "beast-sage"`, the `provider` field sent
  on recall/submit.
- `crates/jack-sage/src/wire.rs:69` — `OBSERVED_AGENT_DOMAIN = "beast-sage.v2.agents"`, the domain
  the captured agent's own writes carried.
- `crates/jack-sage/src/wire.rs:585-586` — the default on-disk key locator
  `$HOME/.sage-beast/beast-agent.key`, which `ops/sage-url-ownership-gate.sh` also plants.

Renaming the first two changes what Jack **accepts** from the peer; renaming the third silently
breaks an existing deployment. So they are excused by exact `path:line` in
`ops/publish-voice-allow.txt` — never by the word — and the key-path **error message** no longer
repeats the literal: it formats the resolved default (`default_agent_key_path`), leaving one written
occurrence of the path.

**Non-vacuity.** `ops/publish-voice-gate.sh --self-test` carries a control asserting that ordinary
prose `beast` at an unlisted path:line is still RED, so the exemption is proven narrow.

**Out of scope.** `conformance/fixtures/beast/**` is a path-name hit and is excluded from the export
by `conformance/` in `ops/publish-exclude.txt` (a path is never allowlistable). The integration test
`crates/jack-sage/tests/wire.rs` `include_str!`s that fixture and is likewise excluded from the
export, so the exported tree carries nothing that cannot compile.
