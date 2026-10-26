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

**Fragility of a line pin (measured).** Because the excuse is a line number, any insert *above* an
allowlisted hit invalidates it without adding a single forbidden word. Observed on p6688 (!766,
#313): 27 test lines added to `crates/jack-provider/src/wire.rs` below line 579 shifted every
`wire.rs` pin by exactly +27, and the job REDed with 11 "unlisted vendor/wording hit(s)" — each one
a pre-existing pin, none new wording. The fix is positional, not allowlist churn: keep new items at
the end of the module so no allowlisted line moves. Absorbing a shift by editing the allowlist
would launder a real gate signal into a number.

**Out of scope.** `conformance/fixtures/beast/**` is a path-name hit and is excluded from the export
by `conformance/` in `ops/publish-exclude.txt` (a path is never allowlistable). The integration test
`crates/jack-sage/tests/wire.rs` `include_str!`s that fixture and is likewise excluded from the
export, so the exported tree carries nothing that cannot compile.
