# Provenance — herdr — #88 pane bridge

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `jack-tui::herdr::HerdrPublisher` — the herdr pane **bridge** (#88): turns a session's `UiEvent`s into `frame`s and publishes them over the #87 producer server, so herdr-web can render a Jack pane. Buffers `AssistantTextDelta` → one `assistant` message on `AssistantTextDone`; `RunResult` → a `result` message. **`frame.msg` is the #32 stream-json message verbatim** (the bridge REUSES `stream_json`, no reshaping). Feature-gated (`herdr`, off by default) | Implements the pinned consumer contract (`docs/spec/herdr/pane-protocol.md` §5, §10–§12) by reusing `stream_json`. Verified by an in-crate test over a real unix socket: a scripted turn streams `assistant` + `result` frames to a `hello`'d subscriber. The reference **producer** is not reproduced (§9) | `docs/spec/herdr/pane-protocol.md` §5, §10–§12 | `herdr/renderer-contract.json` |
