# Publication scan — secrets / redaction / third-party (repo-wide)

**Date:** 2026-10-05 · **Owner:** jack-spec · **Part of:** #98 (the audit's residual list)
**Scanner:** `conformance/gates/ip-fixtures/scan.py` (`--self-test` proves it catches a planted
secret + redaction + third-party item; a clean fixture is not flagged).

The ip-provenance gate (#98) proves no provenance row rests on the reference **source**. This is the
companion check it does **not** cover — what the material we would *publish* can leak. Scope is the
whole publish surface (not just fixtures): runs over the repo, skipping `target/` `.git/`
`node_modules/` and the scanner's own report.

## Result: 0 secrets · 37 redaction · 5 third-party — 42 items in 26 files

`SECRET` (real keys/tokens): **none** (the one earlier hit was the scanner's own planted self-test
string, excluded).

### REDACTION — the serious class is **beyond the fixtures**

| File | Item | Severity |
|---|---|---|
| `ops/jack_ops.py:16,36` | **internal hostname** `gl-dcnf-rwn.infosec-consult.com` (API base URL + a match) | **high** |
| `JACK_REWRITE_PLAN.md:577` | internal hostname `gl-dcnf-rwn.infosec-consult.com` (+ `.infosec-consult.com`) | **high** |
| `.gitlab-ci.yml:19` | `NO_PROXY="…,.infosec-consult.com"` — internal domain | **high** |
| `JACK_REWRITE_PLAN.md:587` | internal proxy IP `172.30.40.254:3128` | **high** |
| `ops/shift-log.md:278` | internal gateway IP `172.30.40.9:9510` | med |
| `conformance/tools/wire_capture_proxy.py:10,16`, `m5_gate.sh:18,27` | internal gateway IP `172.30.40.9` (defaults) | med |
| fixtures: `provider/request-wire.json`, `provider/README.md`, `beast/README.md` | internal gateway IP `172.30.40.9` | med |
| `reference.lock:2`, `STATE.md:17`, `docs/spec/config/config-resolution.md:152`, `ops/shift-log.md:4`, `docs/evidence/65-kill-resume.transcript.jsonl`, `docs/evidence/m5-author-run/reference-screen.txt`, `m5_gate.sh` | local absolute paths `/media/data/fun-noSync/…` | med |
| fixtures: `tui/stream-json*.jsonl`, `session/live-registry.json`, `config/settings-layers.txt`, `config/env-profile-probe.txt` | local absolute paths + `/home/sniffski/…` | med |

**False-positive class:** `crates/jack-core/src/session.rs`, `crates/jack-config/src/lib.rs` use
`/home/u/.claude-local` — a clearly **synthetic** test path, not a leak. (The scanner cannot tell a
placeholder from a real home; noted, not actionable.)

### THIRD-PARTY — 5 items

| File | Item |
|---|---|
| `conformance/fixtures/egress/provider-allowed.log:6` | the full **example.com** HTML response body |
| `conformance/fixtures/egress/guard.json:28` | prose quoting the same example.com HTML |
| `conformance/fixtures/tools/webfetch.json:29` | the model summary of that page (lowest risk) |
| `docs/spec/sandbox/egress-guard.md:38`, `docs/spec/tools/webfetch.md:45` | prose *describing* the observed example.com response (a spec claim, low risk) |

`example.com` is IANA's public test page (low copyright risk), but it is captured third-party content
shipped in the repo.

## Remediation (before publication)

- **Internal hostname / IP (the real blockers).** Redact `gl-dcnf-rwn.infosec-consult.com` →
  `<gitlab-host>` in `ops/jack_ops.py` + `JACK_REWRITE_PLAN.md`; drop `.infosec-consult.com` from
  `NO_PROXY` in `.gitlab-ci.yml` (use `$CI_SERVER_HOST` only); `172.30.40.254:3128` →
  `<ci-egress-proxy>`; `172.30.40.9` → `<gateway>` in the scripts'd defaults and fixture oracles.
- **Local absolute paths.** Replace `/media/data/fun-noSync/…` and `/home/sniffski/…` with portable
  forms (`<repo>/…`, `<home>/…`). Where a fixture's meaning is the path *shape* (the `config/` layer
  tests), keep the structure and redact only the environment segment, or generate at test time.
- **Third-party.** Truncate the example.com body in `egress/` to a marker or substitute a synthetic
  body; the spec prose that merely *describes* the observed response can stay.

## Wiring

The scanner exits 1 while any item is present, but is **not yet in CI** — it would fail every
pipeline until remediated. Recommend: remediate, then add an `ip-publication` lint job (mirroring
`ip-provenance`: `--self-test` then the live scan). The `--self-test` is already in place so the gate
can be shown to fail.

## Still not covered

- Nothing from this scan's category is un-scanned now; the source-basis check + recon containment are
  enforced in `conformance/gates/ip-provenance/`.
