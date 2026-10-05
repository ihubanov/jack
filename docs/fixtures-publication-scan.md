# Fixture publication scan — secrets / redaction / third-party

**Date:** 2026-10-05 · **Owner:** jack-spec · **Part of:** #98 (the audit's residual list)
**Scanner:** `conformance/gates/ip-fixtures/scan.py` (`--self-test` proves it catches a planted
secret + redaction + third-party item; a clean fixture is not flagged).

The ip-provenance gate (#98) proves no provenance row rests on the reference **source**. This is the
companion check it does **not** cover — what a *capture* can leak. Scope: all **130** fixture files
(756 KB) under `conformance/fixtures/`.

## Result: 0 secrets · 11 redaction leaks · 3 third-party

`SECRET` (API keys / private keys / bearer tokens): **none.**

### REDACTION — 11 items in 6 files (environment-specific identifiers)

| File | Item |
|---|---|
| `provider/request-wire.json:4` | `ANTHROPIC_BASE_URL=http://127.0.0.1:8789 -> 172.30.40.9:9510` — **internal gateway IP** |
| `provider/README.md:23` | `… 8789 172.30.40.9 9510 /tmp/wire` — internal gateway IP |
| `beast/README.md:25` | `… 8792 172.30.40.9 9510 /tmp/wire` — internal gateway IP |
| `tui/stream-json.jsonl:1` | `"cwd":"/media/data/fun-noSync/tools/jack-wt/jack-tui"` — local absolute path |
| `tui/stream-json-session-hooks.jsonl:7` | local absolute paths (`/media/data/fun-noSync/…`, `/home/sniffski/.claude-local/…`) |
| `session/live-registry.json:9` | `"cwd": "/media/data/fun-noSync/tools/jack-wt/jack-tui"` |
| `config/settings-layers.txt:7,13,17,19` | `/media/data/fun-noSync/tools/jack-wt/jack-spec/.claude-local/…` |
| `config/env-profile-probe.txt:4` | `/media/data/fun-noSync/tools/claude-local/.env.testprof` |

No internal hostnames (`infosec-consult.com`, `gl-dcnf`) appear in fixtures — those live only in
`~/.git-credentials`.

### THIRD-PARTY — 3 items (captured page bodies)

| File | Item |
|---|---|
| `egress/provider-allowed.log:6` | the full **example.com** HTML response (`<!doctype html>…<h1>Example Domain</h1>`) |
| `egress/guard.json:28` | a prose quoteline of the same example.com HTML |
| `tools/webfetch.json:29` | the *model summary* of the page (not the raw body — lowest risk) |

`example.com` is IANA's public test page (low copyright risk), but it is still captured third-party
content shipped in the repo.

## Remediation (before publication)

- **Redaction.** Replace the internal gateway IP with a placeholder (`<gateway>:9510`) in the two
  READMEs + `request-wire.json`; redact local absolute paths to a portable form (`<repo>/…` /
  `<home>/…`). Where a fixture's *meaning* depends on the path shape (the `config/` layer tests), keep
  the structure and redact only the environment segment — or generate the path at test time.
- **Third-party.** Truncate the example.com body in `egress/` to a marker
  (`<example.com HTML, N bytes>`) or substitute a synthetic HTML body; the model-summary line in
  `tools/webfetch.json` is fine.

## Wiring

The scanner **exits 1 while any item is present** so the blockers are visible, but it is **not yet in
CI** — it would fail every pipeline until the remediation above lands. Recommend: remediate, then add
an `ip-fixtures` lint job (mirroring `ip-provenance`), running `--self-test` then the live scan.

## Still not covered by any scan

- **Recon-inventory containment** — that the source-derived M0 recon inventories never appear in
  `docs/spec/` (spot-check clean; a full pass is still owed).
