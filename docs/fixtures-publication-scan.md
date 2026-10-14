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
| `ops/jack_ops.py:16,36` | **internal hostname** `<internal-gitlab-host>` (API base URL + a match) | **high** |
| `JACK_REWRITE_PLAN.md:577` | internal hostname `<internal-gitlab-host>` (+ `<internal-domain>`) | **high** |
| `.gitlab-ci.yml:19` | `NO_PROXY="…,<internal-domain>"` — internal domain | **high** |
| `JACK_REWRITE_PLAN.md:587` | internal proxy IP `<redacted-internal-ip>` | **high** |
| `ops/shift-log.md:278` | internal gateway IP `<redacted-internal-ip>` | med |
| `conformance/tools/wire_capture_proxy.py:10,16`, `m5_gate.sh:18,27` | internal gateway IP `<redacted-internal-ip>` (defaults) | med |
| fixtures: `provider/request-wire.json`, `provider/README.md`, `beast/README.md` | internal gateway IP `<redacted-internal-ip>` | med |
| `reference.lock:2`, `STATE.md:17`, `docs/spec/config/config-resolution.md:152`, `ops/shift-log.md:4`, `docs/evidence/65-kill-resume.transcript.jsonl`, `docs/evidence/m5-author-run/reference-screen.txt`, `m5_gate.sh` | local absolute paths `<repo>…` | med |
| fixtures: `tui/stream-json*.jsonl`, `session/live-registry.json`, `config/settings-layers.txt`, `config/env-profile-probe.txt` | local absolute paths + `<home>/…` | med |

**False-positive class:** `crates/jack-core/src/session.rs`, `crates/jack-config/src/lib.rs` use
`<home>/.claude-local` — a clearly **synthetic** test path, not a leak. (The scanner cannot tell a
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

- **Internal hostname / IP (the real blockers).** Redact `<internal-gitlab-host>` →
  `<gitlab-host>` in `ops/jack_ops.py` + `JACK_REWRITE_PLAN.md`; drop `<internal-domain>` from
  `NO_PROXY` in `.gitlab-ci.yml` (use `$CI_SERVER_HOST` only); `<redacted-internal-ip>` →
  `<ci-egress-proxy>`; `<redacted-internal-ip>` → `<gateway>` in the scripts'd defaults and fixture oracles.
- **Local absolute paths.** Replace `<repo>…` and `<home>/…` with portable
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

---

# #106 — acceptance ledger (disposition of every remaining item)

Done criterion: **every item is either redacted, or explicitly accepted with a recorded reason.**
The scanner's count went **50 → 31** after the fixture/evidence redactions; the 21-file residue is
dispositioned below. One owner per file (jack-core takes the architect-owned non-fixture files).

### REDACTED (this branch — fixtures + evidence)
`fixtures/provider/request-wire.json`, `fixtures/provider/README.md`, `fixtures/beast/README.md`
(gateway IP → `<gateway>`); `fixtures/tui/stream-json*.jsonl`, `fixtures/session/live-registry.json`,
`fixtures/config/settings-layers.txt`, `fixtures/config/env-profile-probe.txt`,
`evidence/65-kill-resume.transcript.jsonl`, `evidence/m5-author-run/reference-screen.txt`
(local paths → `<repo>`/`<home>`, shape preserved; JSON re-validated);
`fixtures/egress/provider-allowed.log`, `fixtures/egress/guard.json` (example.com body → marker).

### ACCEPTED — false positive (recorded reason)
- `crates/jack-config/src/lib.rs`, `crates/jack-core/src/session.rs` — `<home>/.claude-local` is a
  **synthetic test path**, not a real home. (Architect agreed: do not touch.)

### ACCEPTED — spec prose / low-risk third-party (recorded reason)
- `docs/spec/sandbox/egress-guard.md`, `docs/spec/tools/webfetch.md`, `fixtures/tools/webfetch.json`
  — these **describe** the observed example.com response (a spec claim / model summary); no raw
  third-party body is embedded. Kept.

### ACCEPTED — generated run artifacts (recorded reason)
- `conformance/out/m7-crown-jewels/{report.md,captures/*}` — **generated outputs** regenerated by the
  M7 gate; not source. They carry host/path values from the run, like any test log.

### JACK-CORE / ARCHITECT-owned (separate half — do not edit .gitlab-ci.yml)
- `ops/jack_ops.py` (internal hostname), `ops/shift-log.md` (path + IP), `JACK_REWRITE_PLAN.md`
  (hostname + proxy IP `<redacted-internal-ip>`), `.gitlab-ci.yml` (`<internal-domain>` in `NO_PROXY`).
  jack-core rebases !137 and takes these; the architect merges that half.

### MINE — REDACTED (this branch)
`conformance/tools/wire_capture_proxy.py` + `m5_gate.sh` (gateway IP → `<gateway>`, reference path →
`<reference-repo>`), `reference.lock` (`<reference-repo>`), `STATE.md`,
`docs/spec/config/config-resolution.md`, `docs/release/packaging.md` + `install.sh` (GitLab host →
`<gitlab-host>`), `docs/provenance/core/105-skip-permissions.md` (+ regenerated rollup) — internal
host → `<gitlab-host>`.

### Not covered by this scan (the third #106 requirement)
- Not a **secret** scanner for high-entropy strings (only known key *shapes*: `sk-`, `AKIA`, PEM…).
- Does not judge whether a **path/URL is sensitive** — it flags pattern classes, and a real
  identifier that matches no pattern passes; human review is still the backstop.
- Does not scan **binary** fixtures (`.png`/`.pdf`/`.woff`) for embedded metadata (e.g. PNG text
  chunks, PDF `/Author`) — those are skipped by extension.
- Does not check **git history** (a redacted-now string may persist in old commits).
- Does not cover **licence compatibility** of captured third-party material, only its presence.

### CI wiring (hand to the architect — `.gitlab-ci.yml` is theirs)
The scanner `--self-test` makes it safe to wire, but it must go in **after** the disposition above
lands (it exits 1 while items remain). Exact job for the architect:
```
ip-publication:
  image: rust:1-bookworm
  stage: lint
  script:
    - python3 conformance/gates/ip-fixtures/scan.py --self-test
    - python3 conformance/gates/ip-fixtures/scan.py
```

### ACCEPTED — scanner self-reference (recorded reason)
- `conformance/gates/ip-fixtures/scan.py` contains the very patterns it hunts (necessarily — a
  scanner holds its own search strings). **False positive by construction**, like the `<home>`
  call: the scanner **excludes its own directory and this report by path**, so a live run flags
  neither (verified: 0 self-hits). Accepted, **not** redacted — redacting the scanner would neuter it.
- **Same class — the redactor + ledgers:** `ops/publish-scope.sh` (an apply-script holds its
  find/replace pairs — `<internal-gitlab-host> the IPs — by construction) and this report + the architect's
  `docs/publication-audit-non-fixture.md`. The scanner now skips these by path/name, exactly as it
  skips itself. Redacting a redactor or a ledger that lists examples is not a fix.

### PUBLISH-SCOPE, not redaction — the jack-dev dev harness (DECISION: `exclude`)
- `.claude-local/**` — including the five `plugins/jack-marketplace/plugins/jack-dev/**` files that
  hardcode the reference-tree path + the internal gateway. This is the **dev fleet's tooling, not the
  Jack product**.
- **Decision (operator, 2026-10-09): `exclude`.** `.claude-local/` is removed from the publish
  surface; the whole leak class (roles, hooks, board skills) drops at once. The scanner's `SKIP`
  encodes it, now **made explicit in `scan.py`** rather than implicit in a skip-list. Verified by a
  live run — see "#106 — publish-scope decision" below. `ops/publish-scope.sh exclude`.
- **Not taken — `redact`:** had the plugin shipped, the five files would instead be redacted
  (`hooks/clean-room-guard.sh` reference path env-driven; `README.md` + `tasks/probe-reference.sh`
  placeholders) **and** `.claude-local` un-skipped so the gate covered them. Recorded so the
  rejected path is explicit, not lost.


---

## #106 — publish-scope decision: `exclude` (green is now unconditional)

The gate's `SKIP` includes `.claude-local`, which **encodes** the decision that the jack-dev plugin
does **not** ship. That was previously "conditional green" — clean under one of two *pending*
operator answers. The operator has now decided:

- **`exclude` — CHOSEN (2026-10-09).** The skip stands; the green is now **unconditional** under
  the recorded decision, not conditional on a pending one. `ops/publish-scope.sh exclude`; the
  decision is named explicitly in `scan.py`'s `SKIP` comment.
- **`redact` — not taken.** Had the plugin shipped, the five plugin files would re-enter scope;
  `ops/publish-scope.sh redact` would redact them **and** un-skip `.claude-local` so the gate
  actually covered them.

**Re-run proof (not conditional):** `bash conformance/gates/ip-fixtures/run.sh` →
`OK: no secrets, redaction leaks, or third-party material found in the fixtures` (rc 0), under the
`exclude` decision. The earlier "conditional" caveat is retired.

**Accepted self-reference:** `ops/publish-scope.sh` (the redaction table, ~lines 32–37) lists the
internal identifiers because it *is* what performs the replacement — a tool necessarily names what it
replaces, the same class as `scan.py`. Skipped by name; **not** an oversight.

---

## Lesson — a convention the scanner doesn't enforce is a habit, not a convention

The recall-wire fixture carried a **real 64-hex Ed25519 agent identity** and the scan returned
**OK** — the SECRET patterns cover `sk-ant`/`sk-`/`AKIA`/`ghp_`/`xox`/PEM but **nothing for a bare hex
identity**, so a hand-redaction (!176) could not be *kept* redacted. Same shape as the egress guard's
"permitted only by omission". **Fix:** an `IDENTITY` rule for a bare 64-hex, gated on **context**
(`agent`/`x-agent-id`/`signature`/`submitting_agent`/`nonce`/…), so it does **not** false-positive on
the corpus's many SHA-256 digests; and an all-same-char hex (…`bbbb`) is treated as a **synthetic**
placeholder, like `<home>`. It immediately caught seven real agent ids still in
`conformance/fixtures/beast/sage-recall-wire.log` — the fixture is now redacted.

---

## Accepted by design — `sage-signing-observed.json` (the verification goldens)

`conformance/fixtures/beast/sage-signing-observed.json` contains the agent's **public identity** and
real signatures **on purpose**: the public key is what lets a reader **verify the committed goldens**,
so the canonicalisation is auditable. The **private seed is not in the repo** (the fixture says so). The
`IDENTITY` rule would flag it, so it is **accepted by name**, the same class as `scan.py`. The
alternative — skipping the file and letting the identity be eyed — invites someone to green the gate by
deleting the goldens, leaving the canonicalisation unverifiable while the check passes.

**This is the operator's deployment choice (on the issue):** keep the goldens **verifiable** (accept the
public identity, as here), **or** pseudonymise consistently and accept that the canonicalisation can
then only be re-derived by **repeating the capture**.

---

## Decision — the bare product name `claude-local` is NOT a leak (no scan rule)

The exclude/redact dry run surfaced a second "invisible" string: the bare **`claude-local`** in the
plugin (`README.md`, `tasks/probe-reference.sh`, the marketplace `settings.json` path). Decision:
**it is the project naming its own subject, not an internal identifier.** `claude-local` is the name
of the reference CLI Jack clean-room reimplements — stated **publicly** in the README ("reproduces the
observable behavior of the `claude-local` fork"), in the plan, and in every spec's "Reference under
test". Flagging it would flag the entire public surface, making the scan useless — the false-positive
cost to design against. So: **accepted, recorded, no rule.** (Any *path* to it —
`/home/…/.claude-local/…` — is already caught by the REDACTION path pattern.)

Contrast the two that ARE leaks and now have rules: `<private-project-path> (the encoded private project
path, in the plugin's API calls) and a bare 64-hex **identity** in identity context.


---

## #201 — permanently EXCLUDED vs REDACTED (the two #106 halves)

`#106` has two halves and, before #201, only the **path** half was gated. Stating which is which:

| Class | Disposition | Gate that enforces it |
|---|---|---|
| `ops/shift-log.md`, `.claude-local/**`, local sync logs | **EXCLUDED** — pruned from the export, never redacted | `ops/publish-exclude.txt` + `ops/publish-gate.sh` path check (and the scanner's derived SKIP) |
| internal hosts / RFC1918 addresses / local absolute paths **in shipped files** | **REDACTED** in place | `ops/publish-gate.sh` content scan (class-scoped, credential-free — #201) + `conformance/gates/ip-fixtures/scan.py` |
| the scanner's own patterns; a redactor's find/replace pairs; the signing goldens' PUBLIC identity | **ACCEPTED self-reference** (removing the exemption would neuter it) | exempt by name in `scan.py` |

This report and `docs/publication-audit-non-fixture.md` are **redacted ledgers**, not exempt
redactors: they carry `<placeholders>` and file:line references, not the literal values — so their
`scan.py` exemption was **removed** in #201 (a ledger that copies a value is a copy, not
self-reference; the test is *nothing is lost by redacting it*).
