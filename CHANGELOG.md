# Changelog

Notable, **user-visible** changes to Jack. Newest first. Jack is `0.x`: the minor bump carries
user-visible change, the patch carries fixes, and a **tag** cuts the release
(`docs/release/versioning.md`).

This file starts at `0.2.0` rather than backfilling the ~947 commits behind it — a changelog
reconstructed after the fact is fiction; this one is written at the moment of change.

## [0.2.0] — 2026-10-12

**Release cut 2026-11-07: tag `v0.2.0`** — ships `save-consolidated-ca8c131..v0.2.0`, the range since the previous tag (`git tag --sort=-creatordate`).

The release line that carries the **interactive TUI** work, and the first with a single source of
truth for the version.

### Changed

- **The version is now one source of truth (#139).** All 15 crates inherit
  `[workspace.package].version` — ten of them previously hardcoded `0.1.0` — and `ops/release.sh`
  derives the artifact name from the workspace instead of the literal `v0.1.0-g<sha>`. A version
  bump now moves every crate *and* the shipped tarball name; enforced by `ops/version-gate.sh`.
- **The memory/learning layer is documented as CORE (#137).** It is presented in the README
  opening and the plan of record, and is explicitly exempt from the clean-room rule (it is
  original work, not derived) — not deferred.

### Known limitations

- The interactive TUI is **not yet usable**: #132 (no keystroke echo; the renderer never erases
  before writing) and #128 (a frame painted before the provider resolves) are open. `0.2.x` is the
  line that will carry their fixes; do not read this entry as "the TUI works".
- Tool-output parity is asserted with `contains`, never byte-equality (#135), and the CLI
  help/version text is intentionally not byte-identical (#134, class **c**).
