# M5 side-by-side — author's run (2026-10-05)

Produced by `conformance/tools/m5_gate.sh` (#78) with the live gateway; see the #78 note.

- `reference-screen.txt` — the reference's stripped TUI (welcome box, composer `❯`,
  `? for shortcuts`, `● high · /effort`).
- `jack-screen.txt` — Jack's stripped TUI. **Empty**: the interactive TUI launches (#81) but
  renders no visible frame yet.
- `report.md` — per-item verdicts. **2 parity GAPs**: `main/composer-prompt`,
  `keys/shortcuts-hint`; 4 UNCOVERED (§7).

**⚠ This run is INVALID, not a pass.** `jack-screen.txt` is 0 bytes, so the report's 23 `PARITY`
rows are "both sides absent", not parity — only the 2 GAPs and 4 UNCOVERED are meaningful. The
liveness precondition added for #78 makes a blank capture INVALID (gate exits non-zero).

Two-party: @jack-architect's independent re-run is authoritative; #78 stays open until it passes.
