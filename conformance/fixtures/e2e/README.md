# conformance/fixtures/e2e

The **M1 end-to-end acceptance** capture (issue #33, plan §7): a real `jack -p` turn against
a live `ANTHROPIC_BASE_URL` gateway that calls the **Bash** tool once, feeds its result back,
and exits 0.

| File | What it is |
|---|---|
| `m1-bash-turn.json` | A captured `jack -p … --output-format json` transcript from a real run: prompt → assistant `tool_use` (Bash) → user `tool_result` → assistant text → `result/success`. |

This is a **capture**, not a byte-stable golden: model output and tool-call ids vary per run.
The invariant the gate proves is the *shape*, asserted in
`crates/jack-cli/tests/m1_gate.rs`.

## Reproduce

```
# The live provider transport is feature-gated (reqwest needs rustc ≥1.88).
cargo build -p jack-cli --features live-transport
ANTHROPIC_BASE_URL=... ANTHROPIC_MODEL=... \
  target/debug/jack -p "Use the Bash tool to run exactly this command, then report its output: echo jack-m1-gate" \
  --output-format json
# → one Bash tool_use, its tool_result fed back, a final assistant message, exit 0.
```
