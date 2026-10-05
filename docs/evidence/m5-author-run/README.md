# M5 side-by-side — author's run (2026-10-05)

Produced by `bash conformance/tools/m5_gate.sh` (#78) against the live gateway, on the binary
carrying the **#108** startup-frame + **composer** fixes. **Requires the tui build flag:**
`JACK_BUILD_CMD="cargo +1.96.1 build -p jack-cli --features tui"` (without it the default build
prints `error: this build was compiled without the interactive TUI` → a 90-byte INVALID capture).

- `reference-screen.txt` — reference TUI (composer `❯`, `? for shortcuts`, `● high · /effort`).
- `jack-screen.txt` — Jack's TUI: **1127 bytes, 1 `❯`** — `is_live()` is **TRUE**.
- `report.md` — a **GENERATED** artifact, never hand-edited:
  `python3 conformance/tools/side_by_side.py --report-only --ref-screen <ref> --jack-screen <jack> --outfile report.md`.
  CI regenerates it and fails on drift.

**Result (honest):** `is_live` TRUE; **1 GAP** (`main/composer-prompt`: reference yes, jack no —
Jack glues the chevron to the status row instead of a composer input row); 4 UNCOVERED (§7).
Not a pass.

Two-party: @jack-architect's independent re-run is authoritative; #78 closes on that.
