#!/usr/bin/env bash
# Regenerate the per-area provenance rollups from their per-issue fragments.
#
# Rows live ONLY in docs/provenance/<area>/<issue>-<slug>.md — one file per issue, so no two
# branches ever touch the same file. A single append-log (or even a per-area file) with more
# than one writer conflicts at EOF every time main moves; per-area was not fine-grained enough
# (issue #79 — it blocked three MRs in one night). This generator builds docs/provenance/<area>.md
# as the deterministic concatenation of that area's fragments; docs/provenance.md stays a
# hand-written index. CI runs this and fails if the committed rollups drift.
set -euo pipefail
cd "$(dirname "$0")/.."

for d in docs/provenance/*/; do
  a="$(basename "$d")"
  out="docs/provenance/${a}.md"
  {
    for f in $(LC_ALL=C ls "${d}"*.md | LC_ALL=C sort); do
      cat "$f"
      printf '\n'
    done
  } > "$out"
done
echo "provenance: regenerated $(ls -d docs/provenance/*/ | wc -l) area rollup(s)"
