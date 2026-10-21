# Provenance — tui — T-24 streamed thinking

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | The provider surfaces streamed model thinking as `Event::ThinkingDelta { text }` — one event per recorded `thinking_delta` frame, in arrival order — and jack-core forwards it to `TurnObserver::thinking_delta`, closing the run with `thinking_done` **before the first non-thinking event**. Display-only: thinking is not a `ContentBlock`, is not assembled into the turn, and is never echoed back to the model. | The recorded tool-turn SSE capture carries `content_block_start` with `type: "thinking"` followed by `thinking_delta` frames; the new provider test replays that capture and asserts the frames surface as events, in order, while the assembled turn still holds only the tool call. The observer callbacks are defaulted no-ops (existing observers compile unchanged) and the close is the **transition**, not a provider content-block stop. | `docs/TUI_ARCHITECTURE_SPEC.md` §4.1, §5 | `conformance/fixtures/provider/sse-tool-turn.sse` |

## Non-coverage (state honestly)

- **`signature_delta` is not modeled.** Nothing in this cut echoes thinking back to the model, so
  the signature frames are ignored.
- **No `ContentBlock::Thinking` variant.** Thinking never enters the committed transcript; a
  transcript that must be replayed to the model does not carry it.
- **No content-block-stop modeling.** The provider emits no `content_block_stop` event; the
  thinking run is closed by the turn engine on the transition to the first non-thinking event.
- **The renderer is not in this cut.** Dimming and collapsing are T-24's tui half.
