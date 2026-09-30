---
name: write-spec
description: Produce a docs/spec page for a behavior by OBSERVING the running reference CLI — never its source. Use when a behavior must be pinned down before it can be implemented (the M0 work).
---
# /write-spec — behavioral spec from observation

1. Identify the behavior (a command/flag, a tool, a config resolution, a socket frame…).
2. **Probe the RUNNING reference binary.** Capture: exact stdout/stderr, exit codes, `--help`
   text, config files it writes, and HTTP/socket traffic.
3. Write `docs/spec/<area>/<name>.md`: what it does, inputs, outputs, edge cases, and the
   **observation** that established each claim.
4. Save any capture as a fixture under `conformance/fixtures/`.
5. Append a row to `docs/provenance.md`: behavior → how it was observed → spec page → fixture.
6. **Never** open the reference source tree. If a behavior cannot be established by
   observation, write "not reproduced (undetermined by observation)" — do not infer it.
