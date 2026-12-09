# #897 parked — state as of 2026-12-09

Branch `jack-dev/897-export-fixtures` @ `1b4ee9f76`. NOT pushed. No MR.

## Done
- `conformance/gates/export-fixture-pairing/` — derives both halves from `ops/publish-exclude.txt`
  and a `crates/**/*.rs` scan. `--self-test` proves RED on a bare read, RED on an embed, GREEN on a
  guarded read; live scan is clean. Wired into the `ip-publication` CI block, self-test first.
- All 15 stranded readers guarded with a named `SKIP (#897)` + `return`.
- Gate deliberately ignores `include_str!` in files the list prunes anyway (10 of the first 43
  hits) — they never ship, so their compile-time embed cannot break the export.

## Open
- `1b4ee9f76` fixed three `let raw = .. else` E0308s; the earlier export run therefore proved only
  that the export BUILDS.
- 11 test failures on the t3 export run are still unexplained: `takeover` (5), `gc` (3),
  `herdr_launch` (2), `trust` (1). None of them reads an excluded path, and none failed on the t1
  full run, so the strong hypothesis is Jetson-environment (git identity/temp/TMPDIR) rather than a
  regression — but that has NOT been confirmed, and must be before push.
- t2/t3 logs: `~/Documents/tmp/897-t2.log`, `~/Documents/tmp/897-t3.log`.
- A `cargo test -p jack-cli --bin jack` re-run on the Jetson was SIGKILLed at 25s, probably the
  lane memory cap; the bin suite needs a narrower target list.
