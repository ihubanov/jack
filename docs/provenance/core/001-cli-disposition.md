# Provenance — core — #1 CLI surface: per-flag disposition column (H-05S)

The **disposition** column added to `docs/spec/core/cli-surface.md` §3 (Options) and §4 (Commands),
for the harness register row H-05S (C4). The **enumeration** is unchanged and was already complete:
it is the captured `--help` of the pinned reference bundle
(`conformance/fixtures/core/cli-help.txt`, `reference.lock` = `77c0428`) — **52 long flags** (aliases
counted separately) and **8 subcommands**. This change adds only each item's disposition; every
disposition is grounded in Jack's own parser, the declared-gap ledger, or a cited ruling. **No
reference source tree was read** — the reference-side claims are the fixture capture, and the
dispositions are Jack-side facts.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | The reference surface is **52 long flags** (each documented `--long` token, aliases counted separately) and **8 subcommands**; the §3/§4 table rows expand to exactly that set. | reference `--help` capture, `conformance/fixtures/core/cli-help.txt` (Options + Commands sections) | §3, §4 | `core/cli-help.txt` |
| 2026-10-18 | **42 of the 49 §3 rows are `implemented`** — the flag is parsed by Jack; each row cites the defining `#[arg(...)]` at `crates/jack-cli/src/main.rs:NNN`. (Ten of those are accept-and-ignore no-ops: `--chrome`/`--no-chrome`, `--ide`, `--tmux`, `--from-pr`, `--max-budget-usd`, `--betas`, `--file`, `--bare`, `--mcp-debug`.) | source of truth for the disposition is Jack's own clap parser (`crates/jack-cli/src/main.rs`); the accept-and-ignore classification is #155 bucket A (`docs/surface-plan.md`, `docs/surface-scope.md`) | §3 | — |
| 2026-10-18 | **7 of the 49 §3 rows are `gap`** — `--agent`, `--agents`, `--disable-slash-commands`, `--fallback-model`, `--plugin-dir`, `--tools`, `--worktree`: no parser field exists anywhere under `crates/`, and each is declared item-by-item `core-planned` in the declared-gap ledger. | `conformance/surface-gaps.txt` (`flag|--tools|core-planned|#155` …), consumed by `ops/surface-coverage-gate.sh` | §3 | — |
| 2026-10-18 | **5 §4 commands are `dropped-with-ruling`** — `install`, `update`/`upgrade`, `doctor`, `setup-token` (#155 bucket D) and `auth` (operator ruling 2026-10-14). Each has a `RefusedCommand` variant that refuses **by name** (non-zero exit + a reason naming what Jack does instead). | `docs/surface-scope.md` (bucket D), `docs/surface-plan.md` §RULING; refusals at `crates/jack-cli/src/main.rs:601,603,605,607,614` | §4 | — |
| 2026-10-18 | **3 §4 commands are `gap`** — `agents`, `mcp`, `plugin`/`plugins`: no `Subcommand` variant; declared `core-planned`. | `conformance/surface-gaps.txt` (`command|mcp|core-planned|#155` …) | §4 | — |
| 2026-10-18 | **Golden assertion.** `crates/jack-cli/tests/cli_disposition.rs` parses both the fixture and the §3/§4 tables (embedded with `include_str!`): it asserts the table's flag set **equals** the fixture's (52, alias-expanded) and the command set equals the fixture's (8), that every row carries a Disposition in `{implemented, gap, dropped-with-ruling}` **and** a non-empty grounding, and has a negative control proving the validator rejects a missing/ungrounded row. | this test; runs in the ordinary `cargo test` job | §3, §4 | `core/cli-help.txt` |
| 2026-10-18 | No `dropped-with-ruling` **flag** row exists on this page: the reference's `--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions` were **replaced** (not aliased) by `--no-guardrails` / `--allow-no-guardrails` in the captured surface. | `docs/operator-decisions.md` 2026-10-12 (the #143 substitution); the fixture lines were edited to Jack's surface in `8e925e8` | §3 note | `core/cli-help.txt` |
