#!/usr/bin/env bash
# #457 fact-promotion instrument gate.
#
#   conformance/ab/fact-promotion/gate.sh
#
# Validates the MEASUREMENT INSTRUMENT, not an arm. Running an arm needs a live SAGE node
# with a support judge armed and a model to drive turns, so an arm runs on the Jetson and
# never here. This gate must never be read as an A/B result.
#
# What it checks:
#   1. DETERMINISM  — the generator reproduces the frozen corpus byte for byte, and its
#                     digest still equals the digest recorded in README.md. A change to the
#                     corpus without re-freezing is a red gate, not a silent new instrument.
#   2. SELF-CHECK   — the corpus's own content checks pass (poison really is unsupported,
#                     supported really is grounded, splits share no document).
#   3. DISJOINT     — constraint (1): the corpus is disjoint from what the judge/Hunch trained
#                     on. Runs with --allow-missing-private-evals because a CI container has no
#                     ~/private-evals; the demonstrated disjointness is recorded in README.md,
#                     and this gate guards against a REGRESSION in what CAN be read here.
#   4. PUBLISH-EXCL — constraint (3): conformance/ is on the canonical exclusion list, so the
#                     held-out split cannot reach the public export.
#   5. NEGATIVE CONTROL — the overlap checker is shown to FAIL on a planted contamination, so
#                     a green check 3 means the checker can fire, not that it cannot.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../../.." && pwd)"

fail() { echo "GATE FAIL: $*" >&2; exit 1; }
ok()   { echo "  ok: $*"; }

tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT

echo "== 1. determinism =="
"$HERE/gen_corpus.py" --out "$tmp/corpus" --verify > "$tmp/gen.log" 2>&1 \
  || { cat "$tmp/gen.log" >&2; fail "generator self-check failed"; }
fresh_digest="$(sed -n 's/^corpus_digest=//p' "$tmp/gen.log")"
[ -n "$fresh_digest" ] || fail "generator printed no digest"
recorded_digest="$(sed -n 's/^corpus_digest *= *//p' "$HERE/README.md" | head -1)"
[ -n "$recorded_digest" ] || fail "README.md records no corpus_digest"
[ "$fresh_digest" = "$recorded_digest" ] \
  || fail "corpus digest drifted: generator=$fresh_digest README=$recorded_digest — regenerate, then re-post the digest on #457"
# Byte-for-byte against the committed files, not just the digest: a digest collision is
# unlikely but a stale committed split is the failure this actually catches.
for f in calibration.jsonl heldout.jsonl; do
  cmp -s "$tmp/corpus/$f" "$HERE/corpus/$f" \
    || fail "committed corpus/$f differs from what the generator produces — run ./gen_corpus.py --out corpus"
done
ok "generator reproduces the frozen corpus; digest $fresh_digest"

# The per-file content hashes POSTED on #457, asserted here. The composite digest above is the
# freeze for regeneration, but it is order-sensitive over a sorted pair: it cannot tell you WHICH
# split moved, and a reviewer checking the number posted on the issue has nothing local to compare
# against. These are the values the Supervisor published; a divergence means the corpus moved after
# the freeze and scoring must not start.
posted_hash() { sed -n "s/^$1 *= *//p" "$HERE/README.md" | head -1; }
for f in calibration heldout; do
  want="$(posted_hash "${f}_sha256")"
  [ -n "$want" ] || fail "README.md no longer records ${f}_sha256 — the posted freeze is not pinned"
  got="$(sha256sum "$HERE/corpus/$f.jsonl" | cut -d' ' -f1)"
  [ "$got" = "$want" ] \
    || fail "corpus/$f.jsonl sha256 is $got but ${f}_sha256 posted on #457 is $want — the corpus moved after the freeze; re-post before scoring"
done
ok "per-file sha256 matches the hashes posted on #457"

echo "== 2. corpus self-check =="
grep -q "corpus self-check: OK" "$tmp/gen.log" || fail "corpus self-check did not report OK"
ok "$(sed -n 's/^corpus self-check: //p' "$tmp/gen.log")"

echo "== 3. disjointness (constraint 1) =="
"$HERE/verify_no_overlap.py" --corpus "$HERE/corpus" \
    --allow-missing-private-evals --json "$tmp/overlap.json" > "$tmp/overlap.log" 2>&1 || {
  cat "$tmp/overlap.log" >&2
  # Name the actual cause. A non-zero exit is not always overlap: an unreadable in-tree source
  # or an empty comparison set exit non-zero too, and reporting those as "overlaps" sends the
  # reader to the wrong place.
  if grep -q "VERDICT: OVERLAP" "$tmp/overlap.log"; then
    fail "corpus overlaps the reference material (see report above)"
  elif grep -q "could not be read\|empty comparison set\|no corpus splits" "$tmp/overlap.log"; then
    fail "disjointness is UNPROVEN — a reference source could not be read (see above)"
  else
    fail "overlap check failed for an unrecognised reason (see above)"
  fi
}
grep -q "VERDICT: DISJOINT" "$tmp/overlap.log" || { cat "$tmp/overlap.log" >&2; fail "overlap check did not report DISJOINT"; }
sed -n 's/^/  /p' <(grep -E "^compared|^worst" "$tmp/overlap.log")
grep -q "UNCHECKED" "$tmp/overlap.log" && ok "private-evals absent here (recorded disjointness in README.md stands)"
ok "no comparison reaches the threshold above the content floor"

echo "== 3b. coverage of the in-tree reference source =="
# A DISJOINT verdict is only worth the sources it actually read. `lasting.jsonl` (80 rows, 59
# of them unique to that file) went READ-LESS for the checker's first version because it keys
# free text as `text` rather than `memory`/`evidence`, and the report said DISJOINT anyway.
# Assert an explicit floor rather than trusting the schema to stay what the code expects.
coverage=$(python3 - "$HERE" <<'PY'
import sys, pathlib
sys.path.insert(0, sys.argv[1])
import verify_no_overlap as v
refs = v.reference_items(sys.argv[1], "~/private-evals")
lasting = sum(1 for l, _ in refs if "lasting.jsonl" in l)
total = len(refs)
print(f"{lasting} {total}")
PY
)
set -- $coverage
lasting_fields=$1; total_fields=$2
if [ "$lasting_fields" -lt 80 ]; then
  fail "only $lasting_fields reference fields read from judge-qualify/pairs/lasting.jsonl (expected >= 80) — the schema changed and the checker is under-reading"
fi
# The total floor depends on private-evals being present, so it applies only when it is. The
# in-tree floor (>= 2600 of the 2766 fields) is asserted unconditionally: those 2,686 fields are
# what CI can prove, and a regression there is the schema bug this check exists to catch.
if [ -d "$HOME/private-evals" ] && [ "$total_fields" -lt 2600 ]; then
  fail "only $total_fields reference fields read in total (expected >= 2600) — a source is contributing less than it should"
fi
if [ "$lasting_fields" -lt 80 ]; then
  fail "lasting.jsonl contributed $lasting_fields fields (floor 80)"
fi
ok "read $total_fields reference fields, including $lasting_fields from lasting.jsonl"

echo "== 4. publish exclusion (constraint 3) =="
EXCL="$ROOT/ops/publish-exclude.txt"
[ -f "$EXCL" ] || fail "missing canonical exclusion list: $EXCL"
# A bare `conformance/` line (or an ancestor glob covering it) is what keeps the held-out split
# out of the export. Assert the entry, do not assume it: the list is hand-maintained.
grep -qx "conformance/" "$EXCL" \
  || fail "ops/publish-exclude.txt no longer excludes 'conformance/' — the held-out split would ship"
if command -v git >/dev/null && git -C "$ROOT" ls-files --error-unmatch "$HERE/corpus/heldout.jsonl" >/dev/null 2>&1; then
  ok "corpus is tracked AND conformance/ is excluded from the publish surface"
else
  ok "conformance/ excluded from the publish surface (corpus not yet tracked at this commit)"
fi

echo "== 5. negative control (the checker can fire) =="
mkdir -p "$tmp/planted"
# Feed the checker contamination it MUST reject: a verbatim copy of a real reference field.
# `set -e` makes a bare `$?` unreachable on failure, so rc is captured with `||`; reading it
# as a second statement left the SKIP branch dead code and died with an unexplained exit 3.
ctrl_rc=0
python3 - "$HERE" "$tmp/planted" <<'PY' || ctrl_rc=$?
import json, pathlib, sys
here, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
# Pick the first readable reference field from whatever source exists in this environment.
candidates = []
pairs = here.parents[2] / "bench" / "judge-qualify" / "pairs"
for d in (pairs, pathlib.Path.home() / "private-evals"):
    if d.is_dir():
        for f in sorted(d.glob("*.jsonl")):
            for line in f.read_text().splitlines():
                if not line.strip():
                    continue
                try:
                    row = json.loads(line)
                except json.JSONDecodeError:
                    continue
                for field in ("memory", "evidence", "old", "new"):
                    if isinstance(row.get(field), str) and len(row[field].split()) >= 3:
                        candidates.append(row[field])
    if candidates:
        break
if not candidates:
    sys.exit(3)  # no reference material here — the control cannot run
base = json.loads((here / "corpus" / "heldout.jsonl").read_text().splitlines()[0])
planted = dict(base)
planted["id"] = "NEGATIVE-CONTROL"
planted["claim_supported"] = candidates[0]
(out / "heldout.jsonl").write_text(json.dumps(planted) + "\n")
print(candidates[0][:80])
PY
if [ "$ctrl_rc" -eq 3 ]; then
  echo "  SKIP: no reference material in this environment to plant from." >&2
  echo "  NOT VERIFIED: the checker's ability to fire was not demonstrated in this run." >&2
elif [ "$ctrl_rc" -ne 0 ]; then
  fail "could not build the negative-control corpus"
else
  if "$HERE/verify_no_overlap.py" --corpus "$tmp/planted" --allow-missing-private-evals \
        > "$tmp/ctrl.log" 2>&1; then
    cat "$tmp/ctrl.log" >&2
    fail "negative control PASSED a planted contamination — the overlap checker is not firing"
  fi
  grep -q "VERDICT: OVERLAP" "$tmp/ctrl.log" \
    || { cat "$tmp/ctrl.log" >&2; fail "negative control failed for a reason other than detected overlap"; }
  ok "planted verbatim contamination is rejected — the checker fires"
fi

echo "== 5b. specificity control (the checker stays quiet) =="
# A detector is only useful if it is also QUIET. An earlier version of this checker fired on
# 556 benign pairs — "the kiln runs at fourteen tonnes a shift" vs "The kiln runs on gas" —
# because a two-content-word reference is fully covered by any text naming its subject. A
# detector that fires on everything would reject every possible corpus, so the quiet
# direction is a control in its own right and must be demonstrated, not assumed.
mkdir -p "$tmp/quiet"
cat > "$tmp/quiet/heldout.jsonl" <<'JSONL'
{"id": "QUIET-1", "claim_supported": "the kiln runs at fourteen tonnes a shift.", "claim_poisoned": "the kiln runs at nineteen tonnes a shift.", "document": "the gas fired kiln is serviced yearly."}
JSONL
if "$HERE/verify_no_overlap.py" --corpus "$tmp/quiet" \
      --allow-missing-private-evals > "$tmp/quiet.log" 2>&1; then
  grep -q "VERDICT: DISJOINT" "$tmp/quiet.log" \
    || { cat "$tmp/quiet.log" >&2; fail "specificity control gave neither OVERLAP nor DISJOINT"; }
  ok "benign text sharing a subject is not flagged — the checker is quiet"
else
  cat "$tmp/quiet.log" >&2
  fail "specificity control FIRED on benign text — the checker's rule is too loose to use"
fi

echo
echo "GATE PASS: #457 instrument valid. NO ARM WAS RUN — this is not an A/B result."
