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

The **clean-room guard's own refusal**, quoted verbatim in a spec page (`Clean-room guard: this
command reads the reference source tree, which is blocked…` / `Clean-room guard: reading …`), is
also **not** flagged: the guard naming itself is the attestation that the read was BLOCKED. The
negation is anchored on the refusal's own `: this command reads` / `: reading` shape, never the
bare phrase "clean-room guard" — a sentence that merely *mentions* the guard still FLAGs when it
also cites the source tree, and self-test arms 4–5 pin both directions on one sentence.

## Why `--self-test` matters

A green run is worthless if the scan matches nothing. `--self-test` copies the corpus to a scratch
tree and runs **the script itself**, asserting the **message** as well as the exit code — an exit
code alone is satisfied by a traceback (a) or by never opening the planted file (b):

1. a **clean** corpus → **exit 0**, and the OK line reports a parseable `scanned N provenance rows`;
2. a **planted** row whose basis is `claude-local/src/foo.ts` → **exit NON-ZERO** *and* the output
   names it (`FLAG …/999-selftest.md`, the planted basis text) — rc alone proves nothing;
3. a clean-room **negation** row → **exit 0** *and* the OK line's count is case (1)'s count **+ 1**,
   i.e. the planted row is inside the scan. The count is asserted relatively, so adding provenance
   rows upstream never rots the control;
4. a planted **spec page** citing the reference source tree → **exit NON-ZERO** *and* the page is
   named — the control that proves the spec scan reads the page;
5. that **same sentence** behind a `Clean-room guard:` marker → **exit 0**. (4) runs first, so (5)'s
   green cannot be a page the scan never opened.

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
