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

Provenance is split **per area** — one append-only file per `docs/spec/<area>/` cluster. Add
your row to the file for the area your change touches; areas touch disjoint files, so
concurrent spec MRs no longer collide on a single append-log.

| Area | File | Rows |
|---|---|---|
| `agents` | [`provenance/agents.md`](provenance/agents.md) | 6 |
| `beast` | [`provenance/beast.md`](provenance/beast.md) | 4 |
| `config` | [`provenance/config.md`](provenance/config.md) | 10 |
| `core` | [`provenance/core.md`](provenance/core.md) | 18 |
| `herdr` | [`provenance/herdr.md`](provenance/herdr.md) | 6 |
| `hooks` | [`provenance/hooks.md`](provenance/hooks.md) | 6 |
| `mcp` | [`provenance/mcp.md`](provenance/mcp.md) | 7 |
| `peer` | [`provenance/peer.md`](provenance/peer.md) | 4 |
| `perm` | [`provenance/perm.md`](provenance/perm.md) | 8 |
| `provider` | [`provenance/provider.md`](provenance/provider.md) | 7 |
| `session` | [`provenance/session.md`](provenance/session.md) | 9 |
| `tools` | [`provenance/tools.md`](provenance/tools.md) | 3 |
| `tui` | [`provenance/tui.md`](provenance/tui.md) | 4 |

**Convention & the merge driver:** the `docs/provenance.md` **index** keeps `merge=union`
(`.gitattributes`); the per-area files do not need it (disjoint writers). Design-seam rows
(Jack's own interfaces, no reference behavior) sit with the area of their governing spec page.

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
