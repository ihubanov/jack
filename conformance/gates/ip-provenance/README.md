# IP / clean-room provenance gate (#98)

One command that decides whether the clean-room claim holds: **no provenance row (or spec
line) may rest on the reference *source* tree** — every row's basis must be an observation of the
**running** reference (or Jack's own design/tests, or the separate `herdr-web` consumer spec). A row
that transcribes reference source is a licence/IP defect; finding it at publication is too late.

**Owner:** jack-spec · **Runner:** jack-architect (owner ≠ runner — re-run it independently).

## Usage

```bash
conformance/gates/ip-provenance/run.sh              # scan the repo; exit 1 on any flag
conformance/gates/ip-provenance/run.sh --self-test   # prove the scan catches a planted row
```

Exit: `0` clean · `1` a row cites the reference source (or a self-test failure). Stdlib-only
`python3`; no Cargo, no network, no gateway.

## What it scans

- every data row (`| 20…`) of every `docs/provenance/<area>/<issue>-<slug>.md` fragment — the
  **"Established by"** column;
- every `docs/spec/**/*.md` line.

A row **FLAGS** when its basis cites the reference source tree — a `claude-local/(src|tools|crates|
dist|Cargo.toml|package.json)` path, "read the (reference) source", "reference source tree",
"from the source", or `src/ink/`. Clean-room **negations** ("no reference source read", "never from
the reference source", "not the `claude-local` reference tree") are explicitly **not** flagged —
they are the attestation, not a citation.

## Why `--self-test` matters

A green run is worthless if the scan matches nothing. `--self-test` copies the corpus to a scratch
tree and runs **the script itself**, asserting its **exit code** — so it proves the gate CAN FAIL, not
just that the pattern compiles:

1. a **clean** corpus → **exit 0** (the scan is not over-broad);
2. a **planted** row whose basis is `claude-local/src/foo.ts` → **exit NON-ZERO** (the gate fails on a
   real defect — without this, 0-of-169 is indistinguishable from a scan that matches nothing);
3. a clean-room **negation** row → **exit 0** (attestations are not citations).

CI runs `--self-test` before the live scan, so the gate can never pass vacuously.

## What it does NOT cover (a green result must not be read as covering these)

- **Recon-inventory containment** — the M0 recon inventories were built by *reading* the reference
  and must never appear in `docs/spec/`; that is a separate check.
- **Secrets / redaction in fixtures** — captures must carry no credentials, keys, or hostnames.
- **Third-party material in fixtures** — captured content (e.g. page bodies) must embed no
  third-party copyrighted material.
- **The licence decision** for the corpus itself (M8 / #101).

These are the residual actions in `docs/provenance-corpus-audit.md`. This gate owns the one check
that actually gates open-sourcing — the source-basis check — and says plainly where its authority ends.
