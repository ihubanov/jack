# Provenance — tui — #529 the plain `-p` stream-json path emits the documented frame group

`--output-format stream-json` is supposed to stream frames. On the plain `-p` path (no
`--input-format`) it emitted ONE line — the `result` record — identical to `--output-format json`.
The same build with `--input-format stream-json` (the held session) emitted all three frames, so the
difference was the path, not the encoder. Because a lone `result` is still valid JSONL, a consumer
reading `tools`/`model`/`slash_commands` from `system`/`init`, or awaiting the `assistant` frame,
never saw the truncation.

Reported against build `9b83505e` while dogfooding for #231. Distinct from #528 (that one is the
*content* of `slash_commands`; here the init event was absent entirely).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-10 | **A plain `-p --output-format stream-json` run emits the documented 3-frame group, in order: `system`/`init` → `assistant` → `result`/`success` (#529).** The `-p` branch calls the SAME `emit_turn` the held session uses (one emitter for the vocabulary, no second record builder): init from the session's own `SessionInit` (cwd/model/session id/tool list), one `assistant` frame buffered from the turn's final text, then the terminal `result`. The terminal `subtype` still follows `TurnVerdict` (#193) — `"error"` for a turn that is not an answer — via `ResultEvent::with_subtype`; the held-session call site keeps `"success"`. `--output-format json` and `text` are untouched (the `json`/`text` emitter no longer accepts `stream-json`). | The defect was measured on the shipped binary: `jack -p --output-format stream-json --verbose "say OK"` → `rc=0 stdout_lines=1` (the `result` only), against `stdout_lines=3` for the same prompt on the held path. The fix is graded in CI by `crates/jack-cli/tests/print_stream_json_529.rs::plain_print_stream_json_emits_the_documented_frame_group`, which drives the shipped binary against a loopback scripted gateway and asserts the line COUNT (3, the discriminator: 1 before the fix), the type ORDER, and the three frames' agreement on `session_id`. **Non-coverage:** `total_cost_usd` remains `null` and `modelUsage` omitted (no pricing table, §6 M1 gap); hook prelude frames and tool-lifecycle frames are not emitted here, matching §5/§6. | `docs/spec/tui/stream-json.md` §2, §3, §6 | `conformance/fixtures/tui/stream-json.jsonl` (grading target, read-only) |
