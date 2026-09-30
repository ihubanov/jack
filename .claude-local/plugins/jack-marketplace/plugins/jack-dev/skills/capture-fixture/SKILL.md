---
name: capture-fixture
description: Record the reference CLI's wire/CLI/socket behavior into conformance/fixtures as a golden fixture the Rust build must satisfy. Use alongside /write-spec.
---
# /capture-fixture

1. Drive the reference binary against the local gateway and record the exact bytes:
   - HTTP: full request + the SSE response stream (frames included).
   - CLI: `--help`, flags, exit codes.
   - Sockets: peering frames, herdr (`herdr-agent-stream/1`) frames.
   - Tool: invocation + observable effect.
2. Store under `conformance/fixtures/<area>/<name>.<ext>` with a small `.meta.json`
   (what produced it, date, reference build/version).
3. These fixtures are the **conformance suite** the Rust build is graded against in CI.
4. Log the capture in `docs/provenance.md`.
