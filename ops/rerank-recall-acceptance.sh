#!/usr/bin/env bash
# #436 acceptance: did a REAL recall get reranked, or did the node fall back to RRF order?
#
# Drives one real hybrid recall through Jack's own wire (the hidden `--sage-recall` surface, which
# uses the SAME `SageSurface::recall` the decisions tier and mid-turn recall use) with `--debug`
# on, then grades the `jack-rerank-evidence:` line Jack wrote. The evidence comes from the
# reranker's own log, so no second rerank call is made and nothing here can contend with the
# recall it is measuring.
#
# Exit status:
#   0  the node's own rerank call FINISHED  — the recall really was reranked
#   1  the node CANCELLED its call          — it fell back to RRF order at the deadline
#   2  INCONCLUSIVE (exit 2)                — no evidence line, an unreadable witness, an empty
#                                             store, or the bounded wait expired. Never a pass.
#
# Preconditions: a Jack install whose SAGE brain is reachable (Jack starts its own node if none is
# live), and a NON-EMPTY store — an empty recall never reaches the reranker and is inconclusive by
# design. `JACK_CONFIG_DIR` selects the config home (default: Jack's normal one).
#
# Usage: ops/rerank-recall-acceptance.sh [query]
#        JACK=/path/to/jack JACK_CONFIG_DIR=/tmp/scratch ops/rerank-recall-acceptance.sh "my query"
#
# The whole run is bounded: the recall may block for the rerank deadline (30 s) plus node start
# (model load), so 300 s is generous but FINITE — a hung node is an inconclusive result, not a
# hang.
set -u

JACK="${JACK:-jack}"
QUERY="${1:-living memory probe for the rerank acceptance check}"
BOUND="${RERANK_ACCEPTANCE_BOUND:-300}"
work="$(mktemp -d "${TMPDIR:-/tmp}/jack-rerank-acceptance.XXXXXX")" || exit 2
log="$work/debug.log"
out="$work/out.txt"

echo "jack-rerank-acceptance: $JACK (config home: ${JACK_CONFIG_DIR:-<default>})"
echo "jack-rerank-acceptance: bounded by ${BOUND}s"

timeout "$BOUND" "$JACK" --debug --debug-file "$log" --sage-recall "$QUERY" >"$out" 2>&1
rc=$?
if [ "$rc" -eq 124 ]; then
  echo "jack-rerank-acceptance: INCONCLUSIVE — the check itself hit its ${BOUND}s bound"
  echo "  (recall output: $out; debug: $log)"
  exit 2
fi
if [ "$rc" -ne 0 ]; then
  echo "jack-rerank-acceptance: INCONCLUSIVE — the recall did not complete (exit $rc)"
  sed -n '1,5p' "$out" | sed 's/^/  /'
  echo "  (debug: $log)"
  exit 2
fi

# Only the LAST evidence line describes this run (a session may refresh more than once).
line="$(grep 'jack-rerank-evidence:' "$log" 2>/dev/null | tail -1)"
if [ -z "$line" ]; then
  echo "jack-rerank-acceptance: INCONCLUSIVE — no jack-rerank-evidence line (empty store, or no"
  echo "  local reranker recorded for this node)"
  echo "  (debug: $log)"
  exit 2
fi
echo "  $line"

case "$line" in
  *"WAS reranked"*)
    echo "jack-rerank-acceptance: RERANKED (exit 0)"
    exit 0
    ;;
  *"FALLBACK"*)
    echo "jack-rerank-acceptance: FELL BACK to RRF order (exit 1)"
    exit 1
    ;;
  *)
    echo "jack-rerank-acceptance: INCONCLUSIVE — the check could not decide (exit 2)"
    exit 2
    ;;
esac
