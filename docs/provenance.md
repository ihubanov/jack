# Provenance log

Jack is a **clean-room** reimplementation. This file is the evidence trail proving that
nothing in `jack/` was copied from the `claude-local` source tree.

## Rule

For every behavior Jack implements, record **what observation established it** — a captured
fixture, a CLI help-text capture, a socket trace, or a written spec — and **never** cite a
file from the reference source tree as the basis for implementation.

Implementers must not read the reference source while writing Rust. If a behavior is
unclear, probe the *running* reference binary and write the observation down here (or in
`docs/spec/`), then implement from that.

## Index

Provenance is split **per area** and, within an area, **per issue**. Rows live ONLY in
**`docs/provenance/<area>/<issue>-<slug>.md`** — one file per issue, so no two branches ever
edit the same file (the old per-area append-log still conflicted at EOF whenever two
branches touched the same area — issue #79). `docs/provenance/<area>.md` is the **generated**
rollup for that area: a deterministic concatenation of its fragments, built by
`ops/provenance-build.sh`. The rollups are **not committed** (#123) — `.gitignore` covers them,
CI regenerates them and gates the FRAGMENTS, and `ops/publish-export.sh` regenerates them into a
release export. So edit your fragment and stop there; running the script locally is only to read
the result, and a `git add` that stages a rollup means it should be `git rm --cached` again. This
file is the hand-written index over those rollups.

| Area | Rollup |
|---|---|
| `agents` | [`provenance/agents.md`](provenance/agents.md) |
| `beast` | [`provenance/beast.md`](provenance/beast.md) |
| `bridge` | [`provenance/bridge.md`](provenance/bridge.md) |
| `ci` | [`provenance/ci.md`](provenance/ci.md) |
| `config` | [`provenance/config.md`](provenance/config.md) |
| `core` | [`provenance/core.md`](provenance/core.md) |
| `herdr` | [`provenance/herdr.md`](provenance/herdr.md) |
| `hooks` | [`provenance/hooks.md`](provenance/hooks.md) |
| `mcp` | [`provenance/mcp.md`](provenance/mcp.md) |
| `peer` | [`provenance/peer.md`](provenance/peer.md) |
| `perm` | [`provenance/perm.md`](provenance/perm.md) |
| `plugins` | [`provenance/plugins.md`](provenance/plugins.md) |
| `provider` | [`provenance/provider.md`](provenance/provider.md) |
| `sage` | [`provenance/sage.md`](provenance/sage.md) |
| `sandbox` | [`provenance/sandbox.md`](provenance/sandbox.md) |
| `session` | [`provenance/session.md`](provenance/session.md) |
| `tools` | [`provenance/tools.md`](provenance/tools.md) |
| `tui` | [`provenance/tui.md`](provenance/tui.md) |

**Convention & the merge driver:** rows are per-issue fragments; the rollups are generated
(see above). `.gitattributes` declares **no merge driver** — the old `merge=union` on this
index was removed because it re-appended stale rows instead of conflicting (it sha'd 75
duplicate rows into the index once). A branch that still holds the pre-split log must rebase
and let the generator rebuild, not union. Design-seam rows (Jack's own interfaces, no
reference behavior) sit with the area of their governing spec page.

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
