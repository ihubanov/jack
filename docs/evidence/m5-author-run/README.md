# M5 side-by-side — author's run (2026-10-05)

Produced by `conformance/tools/m5_gate.sh` (#78) against the live gateway, on the binary
carrying the **#108** startup-frame fix (now on main).

- `reference-screen.txt` — the reference's stripped TUI (welcome box, composer `❯`,
  `? for shortcuts`, `● high · /effort`): **8165 bytes**.
- `jack-screen.txt` — Jack's stripped TUI: **934 bytes** (real frame; it painted nothing
  before #108 — the file was 0 bytes).
- `report.md` — per-item verdicts.

**Result (honest):** Jack's screen now has real bytes, so the record is scoreable. Remaining
**GAP**: `keys/shortcuts-hint` (reference yes, jack no) — a genuine #76/#77 item.
4 UNCOVERED (§7). Not a pass.

Two-party: @jack-architect's independent re-run is authoritative; #78 stays open until it passes.
