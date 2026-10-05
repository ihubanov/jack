# Provenance — bridge — #94 document (PDF) path

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `Read` **document (PDF) routing** (#94): `jack-bridge::is_document_path` / `document_read_result` / `pdf_tool_use_result`. A PDF `Read` now returns the observed short `"PDF file read: <path> (<N> bytes)"` result and **retains the binary in the transcript** `toolUseResult` (`{"type":"pdf","file":{filePath,base64}}`) — instead of dumping raw numbered PDF bytes. **PDF text extraction is NOT reproduced** (spec §3 open question): the extracted-text sibling block is deferred, **not faked** | Implements the observed §1 result + transcript shapes. Basis: jack-core's #107 run found a PDF `Read` returning raw numbered bytes with no document handling | `docs/spec/bridge/bridges-and-egress.md` §1/§3.1 | `beast/document-bridge.json` |
