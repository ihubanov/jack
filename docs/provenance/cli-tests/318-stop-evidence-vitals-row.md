# Provenance — cli-tests — the `stop-evidence-armed` vitals row (#318)

#318's rule is only worth anything if the stop-evidence store is actually armed at runtime: a rule
that reads back zeroes refuses nothing and reports everything as fine. The row exists to name that
half-wired state, and it is one of the four arms that fire on a **clippy-unreachable** copy-paste —
the first `Self::StopEvidenceArmed` arm matched every later one, so three description strings and two
fix strings were dead code, and `clippy -D warnings` reds on it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The pinned skip count in `an_unconfigured_install_reports_skip_not_pass` moves 19 → 20, with the reason recorded beside it: on an install with `JACK_REASONING_STOPS` unset the row SKIPs, and a PASS would claim a wiring that install never armed. The registry count elsewhere moves 24 → 25 to match the added slot. | Running `--test vitals` with `--features live-transport` on the Jetson left exactly this one failure — `panicked at crates/jack-cli/tests/vitals.rs:881` on `assert_eq!(report["skipped"], json!(19))` — after 29 passed, so the count is the only pinned number the row moved. | — | — |
