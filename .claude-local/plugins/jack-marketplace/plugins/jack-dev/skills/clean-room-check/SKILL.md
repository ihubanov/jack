---
name: clean-room-check
description: Audit a diff or PR for clean-room violations — any citation of, or dependence on, the reference source tree, or any missing provenance entry. Use before requesting review.
---
# /clean-room-check

1. Read the PR diff. Flag any code that looks translated from the reference rather than
   implemented from a spec.
2. Verify every behavior in the diff is backed by a `docs/spec/` page + fixture, and that a
   provenance row exists (`docs/provenance.md`).
3. Verify no file, comment, or commit references the reference source tree as a source.
4. Report violations on the PR and to `jack-architect`. A clean-room violation is a **blocking**
   review finding.
