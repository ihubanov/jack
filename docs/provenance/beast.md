# Provenance — beast

Observation-backed provenance for the **beast** area (spec: `docs/spec/beast/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | beast-sage layer = a config-gated feature bundle printed as a `[beast-sage]`/`[peering]` startup banner (adaptive mid-turn recall, telemetry+ratchet, board curator, verification agents, parallel workers, thinking, vision bridge) with disable flags; SAGE memory wired to a local HTTP service + `/ui/` dashboard | reference launcher stderr banner | `docs/spec/beast/beast-sage-bridges.md` §1 | `beast/startup-banner.txt`, `beast/beast-sage-flags.json` |
| 2026-10-04 | `remember_fact` is turn-scoped + verification-gated: stages a fact, commits at turn end only if the turn verifies; reports `grounding` (`none` = stored without corroboration, lower-ranked) | ran a turn calling `remember_fact`, read tool_result + toolUseResult | §2 | `beast/remember-fact.json` |
| 2026-10-04 | Document bridge IS active: reading a PDF injects the extracted text at the send site as `[Attached PDF — extracted text (the local model cannot read PDF binaries directly):]` + text; tool_result `"PDF file read: <path> (<N> bytes)"`; transcript toolUseResult `{type:"pdf",file:{filePath,base64}}` | real-gateway run, forward-proxy captured the post-Read request | §3 | `beast/document-bridge.json` |
| 2026-10-04 | Vision bridge gated by `BEAST_SAGE_VISION_OFF=1` (default OFF): images sent AS-IS as a base64 `image` block; unsetting it engages `hunch` provisioning (`$HOME/.cache/hunch/provision.log`); the caption strip itself not observed | two runs (default vs `env -u BEAST_SAGE_VISION_OFF`), forward-proxy + hunch provision.log | §4 | `beast/vision-bridge.json` |

