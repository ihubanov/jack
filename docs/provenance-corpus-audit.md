# Provenance corpus — license & IP dry-run audit (M8)

**Date:** 2026-10-05 · **Owner:** jack-spec · **Status:** dry run (pre-M8-seed)
**Scope:** every per-issue fragment under `docs/provenance/<area>/` — **24 files, 169 rows, 14 areas**
— plus the spec pages under `docs/spec/`.

**Why this check:** open-sourcing the clean-room rewrite is gated on one thing above all — **no
provenance row may rest on the reference *source* tree**; every row must cite an **observation of the
running reference** (or Jack's own design/tests, or the separate `herdr-web` consumer spec). A row
that transcribes reference source is a license/IP defect, and finding it at publication is too late
to fix cheaply. This is the dry run that walks the corpus and flags any such row.

## Method

For each row, parsed the **"Established by" (basis) column** and classified it as one of:

- **running-reference observation** — `--debug` runs, real-gateway runs, forward-proxy captures, PTY
  cell frames, `--version`/help captures, socket probes, `read-only inspection of reference artifacts`;
- **Jack design/test** — "Jack's own design", in-crate tests (`crates/…/tests/…`);
- **consumer spec** — the separate `herdr-web`/`herdr-web-jack` project (the *interoperating* client);
- **reference-source (FLAG)** — a claim grounded in the `claude-local` source tree.

## Result — **0 rows cite the reference source tree.**

Two automated passes over all 169 rows:

1. **Source-pattern scan** (`claude-local/src`, `*.rs`, `src/`, `Cargo.toml`, "read the source",
   "source tree") matched **4 rows — all false positives**, each citing *Jack's own* code/tests or
   the consumer: `core/000-legacy` (`crates/jack-cli/tests/m1_gate.rs`), `mcp/000-legacy`
   (`dump.rs` — jack-cli's own hidden surface), `provider/000-legacy`
   (`crates/jack-core/tests/anthropic_wire_turn.rs`), `herdr/84`
   (`herdr-web-jack src/server/agent-stream.ts` — explicitly "not the `claude-local` reference tree").
2. **High-risk token scan** (`claude-local`, "reference source/tree", "recon/inventory") matched
   **8 rows — all clean**: explicit negations ("no reference source read" — the clean-room
   attestation), "Jack's own design", live-session observations, or the consumer.

The remaining rows cite runtime observations (e.g. "`--debug` runs E1/E2", "real-gateway runs, read
transcript", "reference under a PTY, cell-exact frames", "read-only inspection of an established
config home"). **`docs/spec/` itself carries no reference-source citation** (scan: 0 matches).

## Conclusion

The corpus passes the source-basis check: **no row transcribes reference source.** The evidence trail
is observation-based end to end.

## Residual actions for M8 (not part of this dry run)

- **License decision** (plan §9.2) for the corpus + the fixture suite as published artifacts.
- **Recon-inventory containment:** the M0 recon inventories were built by *reading* the reference
  source and must **not** appear in `docs/spec/`. Spot-check: `docs/spec/` cites only fixtures and
  observations (0 source matches) — a full pass belongs in M8.
- **Secret/redaction scan** of the fixtures — adjacent to the IP review (fixtures are captures and
  must carry no credentials, hostnames, or keys).
- **Third-party material in fixtures:** confirm nothing captured embeds a third-party project's
  copyrighted content (e.g. page bodies in `webfetch` captures).
