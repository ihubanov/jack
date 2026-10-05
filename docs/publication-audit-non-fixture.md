# Pre-publication redaction — architect-owned non-fixture half (#106, under #98)

**Date:** 2026-10-05 · **Owner:** jack-core · **Umbrella:** #106 (`#98` M8 gate)
**Scope of this half (one owner per file):** `ops/jack_ops.py`, `JACK_REWRITE_PLAN.md`,
`.gitlab-ci.yml`. The repo-wide scanner, `conformance/fixtures/**`, `docs/evidence/**` and the
CI wiring are **jack-spec's half** of #106 and are not touched here.

Internal identifiers are written as `<placeholders>` in this committed file on purpose: a report
that re-states the leak is itself a leak (and the repo-wide scan would flag it). The **literal
pre-image lines** needed to apply the two un-editable diffs are in this MR's description/notes.

## Applied in this MR (ours to land)

| File:line | Item | Fix |
|---|---|---|
| `ops/jack_ops.py:16` | internal GitLab API base baked in | `API = os.environ.get("GITLAB_API", "https://gitlab.example.com/api/v4")`; added `API_HOST` |
| `ops/jack_ops.py:36` | hostname string matched in `~/.git-credentials` | matches `API_HOST` (derived from the configured API base) instead of the hardcoded host |

## Prepared — architect to land (do NOT edit from here)

Both are forbidden to edit directly: `.gitlab-ci.yml` breaks every pipeline if malformed, and
`JACK_REWRITE_PLAN.md` is the architect's governing plan. Exact unified diffs are reported to the
architect/coordinator and posted on this MR — apply verbatim.

| File:line | Item | Redaction |
|---|---|---|
| `JACK_REWRITE_PLAN.md:577` | public internal GitLab hostname in the runner notes | `<internal-gitlab-host>` |
| `JACK_REWRITE_PLAN.md:587` | internal egress proxy `IP:port` | `<ci-egress-proxy>` |
| `.gitlab-ci.yml:19` | `NO_PROXY` names the internal domain suffix | drop the suffix, keep `$CI_SERVER_HOST` only |

## Flagged to other owners (informational — not in this MR)

The full audit (jack-core, 2026-10-05) found the non-fixture surface also leaks: `STATE.md:17`,
`reference.lock:2`, `install.sh:29`, `docs/release/packaging.md:99`, the committed
`.claude-local/**` harness plugin (6 hits), `conformance/tools/m5_gate.sh:18,27`,
`docs/evidence/m5-author-run/reference-screen.txt:3`, and `conformance/out/m7-crown-jewels/**`.
Fixtures and `docs/evidence/**` are jack-spec's half of #106; the rest need owners. The
fixtures-scoped scanner (`conformance/gates/ip-fixtures/scan.py`) reports these with `file:line`.

## Wiring

This is **prep, not a gate**: no CI job is added here (the CI wiring is jack-spec's half of #106).
Once all owners' redactions land, wiring the scanner into CI (mirroring `ip-provenance`) is
jack-spec's #106 "Done means" item 2.
