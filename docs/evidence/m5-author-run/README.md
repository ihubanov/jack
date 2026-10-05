# M5 side-by-side — author's run (2026-10-05)

Produced by `conformance/tools/m5_gate.sh` (#78) against the live gateway, on the binary
carrying the **#108** startup-frame fix (now on main).

- `reference-screen.txt` — the reference's stripped TUI (welcome box, composer `❯`,
  `? for shortcuts`, `● high · /effort`): **8165 bytes**.
- `jack-screen.txt` — Jack's stripped TUI: **934 bytes** (a real frame; it painted nothing
  before #108 — the file was 0 bytes). But it is an **empty bordered box with no composer
  line**, so `is_live()` is false.
- `report.md` — per-item verdicts, **generated** from the two capture files (see below).

**Result: INVALID — not scoreable.** Having bytes is not the criterion; a run scores only when
BOTH captures render the **main UI** (the composer `❯`). Jack's does not, so the #78 liveness
precondition makes this run INVALID. The remaining work is the main-UI render (composer/banner)
— genuine #76/#77. 4 UNCOVERED (§7).

`report.md` is a **GENERATED** artifact: `python3 conformance/tools/side_by_side.py --report-only
--ref-screen <ref> --jack-screen <jack> --outfile report.md`. CI regenerates it and fails on
drift, so it cannot be hand-edited (it was once).

Two-party: @jack-architect's independent re-run is authoritative; #78 stays open until it passes.
