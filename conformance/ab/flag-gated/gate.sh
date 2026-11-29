#!/usr/bin/env bash
# CI gate for the flag-gated A/B harness.
#
# This gate validates the INSTRUMENT. It does NOT run an arm and it does NOT produce a result:
# an arm needs a built binary, a live SAGE node, a model endpoint and an embedder, none of which
# exist in CI. A green run here means "the harness still measures what it claims to measure" —
# never "the flag helps". That distinction is in the closing line on purpose.
#
# Modelled on conformance/ab/fact-promotion/gate.sh. Pure python3 + bash, sub-second, no build.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$here"

rc=0
ok()   { printf 'ok    %s\n' "$*"; }
fail() { printf 'FAIL  %s\n' "$*"; rc=1; }

echo "== harness self-test (no node, no build, no network)"
if python3 run_ab.py self-test; then
  ok "self-test"
else
  fail "self-test"
fi

echo
echo "== freeze: the instrument must still be the one that was pre-registered"
# Without this the corpus, the switches, the extractor, the thresholds and the protocol could all
# be edited between a pre-registration and the run that is read against it, and every result
# would be a rationalisation rather than a prediction. `pin.sh check` names the file that moved,
# so a drift is a diagnosis and not just a red line.
if ./pin.sh check; then
  ok "instrument matches PIN.md"
else
  fail "the instrument drifted from PIN.md - re-freeze with ./pin.sh write if that was intended"
fi

echo
echo "== fixture integrity"
if python3 run_ab.py verify-fixture --all; then
  ok "fixtures validate"
else
  fail "fixtures validate"
fi

echo
echo "== #456 extractor: a correct answer must be credited, a hedge must not"
if python3 check_replaces_extract.py; then
  ok "replaces extractor replays the recorded answers correctly"
else
  fail "replaces extractor mis-scores a recorded answer (see the failing case above)"
fi

echo
echo "== #711 extractor: a counter is credited, an absent block is not a zero"
if python3 check_companion_extract.py; then
  ok "companion extractor credits counts and refuses absences"
else
  fail "companion extractor mis-reads a frame (see the failing case above)"
fi

echo
echo "== determinism: the same seed produces the same plan"
tmp1="$(mktemp -d)"; tmp2="$(mktemp -d)"
trap 'rm -rf "$tmp1" "$tmp2"' EXIT
# A dry run proves the plan (env invariant, fixture validity, run-dir layout) without a binary.
# `--jack` is /bin/true so the binary-existence check is satisfied without a built jack.
for d in "$tmp1" "$tmp2"; do
  if ! python3 run_ab.py run --arm B --flag JACK_DYN_MEM_SUFFICIENCY_GATE \
        --fixture example --jack /bin/true --out "$d" --run-tag planned --seed 7 --dry-run \
        >/dev/null 2>&1; then
    fail "dry run failed (run-dir layout or the arm invariant)"
  fi
done
if [ -f "$tmp1/example/B/planned/plan.json" ] && [ -f "$tmp2/example/B/planned/plan.json" ]; then
  if cmp -s "$tmp1/example/B/planned/plan.json" "$tmp2/example/B/planned/plan.json"; then
    ok "plan is deterministic across two independent dry runs"
  else
    fail "the runner is not deterministic; no measurement from it can be trusted"
  fi
else
  fail "dry run produced no plan.json"
fi

echo
echo "== #711 group invariant end to end: one treatment, moved whole, absent in the control"
# self-test proves the checker; this proves the RUN path builds the pair through it, which is the
# half a self-test cannot reach. The dry run writes env-diff.json, so the assertion is read off
# disk exactly as `score` re-reads it before reporting anything.
gi="$(mktemp -d)"
trap 'rm -rf "$tmp1" "$tmp2" "$gi"' EXIT
if python3 run_ab.py run --arm B --flag "JACK_COMPANION,JACK_COMPANION_MEMORY,JACK_COMPANION_STEER,JACK_COMPANION_INTERRUPT" \
      --fixture companion --jack /bin/true --out "$gi" --run-tag planned --seed 7 --dry-run >/dev/null; then
  if python3 - "$gi/companion/B/planned/env-diff.json" <<'PYDIFF'
import json, sys
diff = json.load(open(sys.argv[1]))["diff"]
want = ["JACK_COMPANION", "JACK_COMPANION_MEMORY", "JACK_COMPANION_STEER",
        "JACK_COMPANION_INTERRUPT"]
sys.exit(0 if sorted(diff) == sorted(want) else 1)
PYDIFF
  then
    ok "the dry run's env diff is exactly the four-switch group"
  else
    fail "the dry run's env diff is not the group (a partial group measures something else)"
  fi
else
  fail "the #711 dry run failed (group invariant or fixture)"
fi

echo
echo "== negative control: the checker must be able to fire"
neg="$(mktemp -d)"
trap 'rm -rf "$tmp1" "$tmp2" "$neg" "$gi"' EXIT
python3 - "$neg/broken.jsonl" <<'PY'
import json, sys
rec = {
    "schema": "jack.ab.flag-gated/1",
    "session": "broken",
    "split": "calibration",
    "metrics": [{"name": "m", "type": "rate"}],
    "turns": [{"i": 0, "kind": "filler", "text": "x"}],
    # head/tail both claim the only turn: the boundary cannot be satisfied
    "context_boundary": {"verbatim_tail": 1, "recallable_first": 0,
                         "recallable_last": 0, "tail_first": 0},
    "truth": [],
}
open(sys.argv[1], "w").write(json.dumps(rec) + "\n")
PY
if python3 run_ab.py --fixtures "$neg" verify-fixture broken >/dev/null 2>&1; then
  fail "verify-fixture ACCEPTED a structurally broken fixture (the checker cannot fire)"
else
  ok "verify-fixture rejects a structurally broken fixture"
fi

echo
echo "== publish exclusion: a fixture corpus must never reach the public export"
if grep -qx 'conformance/' ../publish-exclude.txt 2>/dev/null \
   || grep -qx 'conformance/' ../../../ops/publish-exclude.txt 2>/dev/null; then
  ok "conformance/ is excluded from the public export"
else
  fail "conformance/ is NOT excluded in ops/publish-exclude.txt; a corpus could be published"
fi

echo
if [ "$rc" -eq 0 ]; then
  echo "GATE PASS: flag-gated harness valid."
  echo "NO ARM WAS RUN — this is not an A/B result."
else
  echo "GATE FAIL."
fi
exit "$rc"
