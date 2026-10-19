# Spec: tool-result truncation in the transcript

**Area:** `area::tui` · **Issue:** #199 · **Status:** M-observation (one axis observed, one Jack bug)
**Observed build:** the CLI @ `77c0428` (`dist/cli.mjs`, run directly)
**Oracle:** an observed `-p` turn driven through `conformance/tools/wire_capture_proxy.py` (8890 →
the local gateway); the model-facing `tool_result` is read from the NEXT request's `messages`.
Fixture: `conformance/fixtures/tui/199-tool-result-truncation.json`.

> Clean-room reference material. Every claim is an **observation** of the running binary; no
> reference source was read.

---

## 1. What the observed CLI does (observed)

A tool result is **never** handed on whole. The observed CLI caps it, and how it caps depends on the
tool. Two shapes were driven and captured:

### 1.1 A large **Bash** result → a persisted-output block
```
<persisted-output>
Output too large (223.5KB). Full output saved to: <config-home>/projects/<slug>/<session-id>/tool-results/<id>.txt

Preview (first 2KB):
1
2
3
… (first 2KB of output) …
</persisted-output>
```
The full output is written to a `tool-results/<id>.txt` file under the session's transcript dir; the
model gets a block that **names the size** (`223.5KB`), **names the saved path**, and carries a
**`Preview (first 2KB):`** slice. (`Bash` output of 40 000 lines / 223.5 KB produced this verbatim.)

### 1.2 A large **Read** → a refusal, not a truncation
```
File content (620KB) exceeds maximum allowed size (256KB). Use offset and limit parameters to read specific portions of the file, or search for specific content instead of reading the whole file.
```
A whole-file `Read` above the cap is **refused**, naming the size and the remedy (`offset`/`limit`).
A `Read` **within** the cap is returned in full (observed: 4 000 lines / 38 KB, untruncated).

**Observation:** fixture `tui/199-tool-result-truncation.json`.

> **Not observed:** the literal `… +N lines` suffix. The executions produced the wording above —
> the `<persisted-output>` block (Bash) and the `exceeds maximum allowed size` refusal (Read). Per the
> #199 gate the wording is what the execution produced, not a number or phrase we chose.

---

## 2. Jack design (NOT an observation — stated separately)

This is **Jack's** intent, derived from §1; it is not evidence about the observed CLI:

- Jack's transcript renderer must **cap** a rendered tool result and **name the remainder**, instead
  of pushing one transcript `Line` per output line with no bound (#199 §1, `tui.rs`).
- The **cap shape** to implement is the one in §1; the exact strings come from the fixture.
- The `strip_read_gutter` over-application (#199 §2) is **Jack's own bug**, not a parity question: the
  gutter is a property of the `Read` output format, so the strip belongs behind the tool name. That is
  jack-tui's to fix and is **out of scope** here.

---

## 3. Non-coverage

Observes the **model-facing** truncation (what the observed CLI sends the model). It does **not** observe
the observed CLI's TUI rendering of these strings (a pty capture), and it does **not** decide Jack's final
cap sizes — those follow the fixture. §2 is design, not evidence.
