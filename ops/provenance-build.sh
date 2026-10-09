#!/usr/bin/env bash
# Regenerate the per-area provenance rollups from their per-issue fragments.
#
# Rows live ONLY in docs/provenance/<area>/<issue>-<slug>.md — one file per issue, so no two
# branches ever touch the same file. A single append-log (or even a per-area file) with more
# than one writer conflicts at EOF every time main moves; per-area was not fine-grained enough
# (issue #79 — it blocked three MRs in one night). This generator builds docs/provenance/<area>.md
# as the deterministic concatenation of that area's fragments; docs/provenance.md stays a
# hand-written index. CI runs this and fails if the committed rollups drift.
#
#   ops/provenance-build.sh              # regenerate the committed rollups in place (the CI job)
#   ops/provenance-build.sh --self-test  # prove the drift-check is LOAD-BEARING (#118): regenerate
#                                        #   a clean tree (GREEN), drift one committed rollup (RED).
#                                        #   Same discipline as ops/publish-gate.sh --self-test.
#
# Why --self-test exists (#118): the `provenance` job had executed 5 times and PASSED every time, so
# "keep the rollup committed because the drift-check protects us" was a claim, not a gate (plan
# §6.4.1: a check only ever seen to pass is not a gate). This makes the FAIL reproducible on demand.
# It fires exactly when a committed rollup disagrees with what the fragments generate — the drift the
# CI job catches. NB the perturbation must be of the COMMITTED rollup: perturbing the working tree is
# a no-op, because the build overwrites it before the diff runs.
set -euo pipefail
cd "$(dirname "$0")/.."

# regen <provenance-dir>: rewrite <dir>/<area>.md as the sorted concatenation of <dir>/<area>/*.md.
# Shared by the real build and --self-test, so the self-test exercises the real mechanism.
regen() {
  local pv="$1" d a
  for d in "$pv"/*/; do
    [ -d "$d" ] || continue
    a="$(basename "$d")"
    {
      for f in $(LC_ALL=C ls "${d}"*.md | LC_ALL=C sort); do
        cat "$f"
        printf '\n'
      done
    } > "$pv/${a}.md"
  done
}

case "${1:-}" in
  --self-test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    # Faithful model of the CI job: HEAD holds the committed rollups; the working tree is REGENERATED
    # from the fragments; CI diffs the regenerated working rollups against HEAD's.
    # GREEN: on a clean tree, regeneration reproduces HEAD's rollups exactly.
    cp -a docs/provenance "$tmp/head"
    cp -a docs/provenance "$tmp/wt"
    regen "$tmp/wt"
    n=0
    for r in "$tmp/head"/*.md; do
      [ -e "$r" ] || continue
      a="$(basename "$r")"
      if ! diff -q "$r" "$tmp/wt/$a" >/dev/null; then
        echo "SELF-TEST FAIL: clean tree regenerated to a DIFFERENT $a (GREEN expected)."; exit 1
      fi
      n=$((n + 1))
    done
    [ "$n" -gt 0 ] || { echo "SELF-TEST FAIL: no rollups found to test."; exit 1; }
    echo "  ok   GREEN: regenerated rollups == committed rollups ($n area(s))"
    # RED: HEAD's rollup was hand-edited (drifted). The working tree carries that same drift, then
    # regeneration must OVERWRITE it from the fragments and thus DIFFER from HEAD — that difference
    # IS the CI failure. Because the drift is regenerated away (not merely compared), an INERT regen
    # makes the working rollup stay drifted == HEAD, so the diff is empty and this check FAILS —
    # i.e. this negative control catches a regen that does nothing.
    rm -rf "$tmp/wt"; cp -a docs/provenance "$tmp/wt"
    r="$(LC_ALL=C ls "$tmp/wt"/*.md | head -1)"; a="$(basename "$r")"
    printf '\n| 9999-99-99 | SELF-TEST DRIFT ROW (#118) | n/a | — | — |\n' >> "$r"
    cp "$r" "$tmp/head_drifted"          # HEAD's drifted rollup
    regen "$tmp/wt"                      # CI step 1: regenerate the working tree in place
    if diff -q "$tmp/head_drifted" "$tmp/wt/$a" >/dev/null; then
      echo "SELF-TEST FAIL: a drifted $a was NOT detected — the drift-check is INERT."; exit 1
    fi
    echo "  ok   RED: a drifted $a is detected as staleness"
    echo "SELF-TEST PASS: the drift-check is load-bearing (GREEN clean, RED on a perturbation)."
    ;;
  *)
    regen docs/provenance
    echo "provenance: regenerated $(ls -d docs/provenance/*/ | wc -l) area rollup(s)"
    ;;
esac
