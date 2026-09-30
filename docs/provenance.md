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

## Log

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| — | _(nothing yet — M0 begins the log)_ | | | |

## Attribution

Jack contains no Anthropic source code. It reimplements observed behavior of a CLI that is
itself derived from Anthropic's proprietary product. Upstream LICENSE/NOTICE text is retained
for transparency where required. See `JACK_REWRITE_PLAN.md` §2.
