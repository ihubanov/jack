# Provenance — herdr — #87 seq/replay core

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `jack-herdr::hub` — the **seq/replay** core (§6): `seq` monotonic+gapless; the **high-water mark** is `max(seq)` of buffered seq'd frames and is **not** a cursor; `replay_from(N)` returns buffered seq'd frames with `seq > N`; only seq'd frames (`frame`, permission/question request/resolved) are buffered — `ready`/`participants`/`error`/`bye` are not; the buffer is bounded (oldest evicted) | Implements the observed replay windows: `from_seq=0` → seq 1..8, `from_seq=6` → seq 7,8 (`herdr/agent-stream-hitl.log`); reference-client conformance marks `ready.seq` a high-water mark | `docs/spec/herdr/pane-protocol.md` §6 | `herdr/agent-stream-hitl.log` |
