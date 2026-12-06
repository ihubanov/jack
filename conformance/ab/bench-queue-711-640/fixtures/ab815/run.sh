#!/usr/bin/env bash
# Run analysis.py's AB report over the ab815 fixtures and diff it against what EXPECTED.md records.
#
# The expectations are parsed OUT of EXPECTED.md rather than copied beside it, so a number moved in
# the doc and a number moved in the code are the same file and cannot drift apart. Every check
# prints the real value it compared and the value the doc expects; any mismatch exits non-zero, so
# a changed mean, a changed exclusion or a mis-sorted reason all go red.
#
# Pure bash + awk + python3 at the analysis layer. No harbor, no binary, no network.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
analysis="$here/../../analysis.py"
# EXPECTED may be overridden to a temporary copy so the gate's negative control can corrupt one
# value and watch this runner go red without editing the fixture.
expected="${EXPECTED:-$here/EXPECTED.md}"
report="$(mktemp)"
exp_rows="$(mktemp)"
trap 'rm -f "$report" "$exp_rows"' EXIT

rc=0
bad()  { printf 'FAIL  %s\n' "$*"; rc=1; }
same() { # label got want
  if [ "$2" = "$3" ]; then
    printf 'ok    %s: %s\n' "$1" "$2"
  else
    bad "$1: got '$2', EXPECTED.md says '$3'"
  fi
}
[ -f "$analysis" ] || { echo "no analysis.py at $analysis" >&2; exit 2; }
[ -f "$expected" ] || { echo "no EXPECTED.md at $expected" >&2; exit 2; }

# --- 1. the report, at the seed and resample count EXPECTED.md states -------------------------
python3 "$analysis" \
  --arm-r "$here/armR" --arm-j "$here/armJ" \
  --invalid-r "$here/armR/INVALID-R.txt" --invalid-j "$here/armJ/INVALID-J.txt" \
  --load-windows "$here/LOAD-WINDOWS.txt" \
  --seed 815 --bootstrap 2000 >"$report" 2>&1 || { cat "$report"; exit 1; }

# --- 2. the expectation rows, read out of the doc ---------------------------------------------
# Normalise a row to: arm<TAB>task<TAB>pass<TAB>ctrf<TAB>reason<TAB>flag(0|1).
awk -F'|' '
  /^### armR/ { arm="R"; next }
  /^### armJ/ { arm="J"; next }
  /^\| [a-z0-9_]+_a / {
    task=$2; gsub(/ /,"",task)
    pass=$3; gsub(/^ +| +$/,"",pass)
    ctrf=$4; gsub(/^ +| +$/,"",ctrf); sub(/ .*/,"",ctrf)
    reason=$5; gsub(/^ +| +$/,"",reason); gsub(/`/,"",reason)
    flag=$6; gsub(/^ +| +$/,"",flag); gsub(/\*/,"",flag)
    flag=(flag=="yes")?1:0
    print arm "\t" task "\t" pass "\t" ctrf "\t" reason "\t" flag
  }
' "$expected" >"$exp_rows"
[ -s "$exp_rows" ] || { echo "parsed no expectation rows out of EXPECTED.md" >&2; exit 2; }

# --- 3. per-task values, one at a time ---------------------------------------------------------
# A report row: $1=task $2=trials $3=valid $4=invalid $5=pass $6=ctrf $7=judge $8=flag.
block() { # R|J -> the arm's per-task lines
  awk -v arm="$1" '
    $0 ~ "^== " arm " (reference|treatment) \\(per task\\)" { on=1; next }
    on && /^  SUMMARY/ { on=0 }
    on && $1 ~ /_a$/ { print }
  ' "$report"
}
while IFS="$(printf '\t')" read -r arm task pass ctrf reason flag; do
  line="$(block "$arm" | awk -v t="$task" '$1==t')"
  if [ -z "$line" ]; then bad "$arm $task: no row in the report"; continue; fi
  same "$arm $task pass"    "$(awk '{print $5}' <<<"$line")" "$pass"
  same "$arm $task ctrf"    "$(awk '{print $6}' <<<"$line")" "$ctrf"
  # $NF, not $8: the judge column is the two-word "no sink" for a trial with no debug log, which
  # would shift a fixed index onto "sink".
  same "$arm $task flag"    "$(awk '{print $NF}' <<<"$line")" "$flag"
done <"$exp_rows"

# --- 4. the reason breakdown, tallied from the doc against the arm's summary -------------------
for arm in R J; do
  label=$([ "$arm" = R ] && echo "R reference" || echo "J treatment")
  want="$(awk -F'\t' -v a="$arm" '$1==a && $5!="-" {n[$5]++} END {
            for (k in n) printf "%s=%d\n", k, n[k] }' "$exp_rows" | sort | paste -sd, -)"
  got="$(awk -v l="  SUMMARY $label:" '
            index($0, l)==1 { getline; getline
            sub(/^ +invalid trials [0-9]+ \(/,""); sub(/\)[ \t]*$/,""); gsub(/ /,""); print }' "$report")"
  same "$arm invalid reason breakdown" "$got" "$want"
done

# --- 5. the arm means, hand-derived in EXPECTED.md ---------------------------------------------
sgrab() { # arm-with-space label, then the field pattern on the summary line
  grep -F "  SUMMARY $1:" "$report" | sed -E "$2"
}
flagline() { # the flagged/unflaggable line under the arm's summary
  awk -v l="  SUMMARY $1:" 'index($0,l)==1 { getline; getline; getline; getline; getline; print }' "$report"
}
# The summary table row for an arm, as: pass<TAB>scored<TAB>ctrf_tasks<TAB>tests<TAB>flagged.
sum_row() {
  awk -F'|' -v a="$1" '$0 ~ "^\\| "a" \\|" {
    for (i=3;i<=7;i++) { v=$i; gsub(/^ +| +$/,"",v); printf "%s%s", v, (i<7?"\t":"\n") }
  }' "$expected"
}
for arm in R J; do
  label=$([ "$arm" = R ] && echo "R reference" || echo "J treatment")
  IFS="$(printf '\t')" read -r wpass wscored wctrf wtests wflag <<<"$(sum_row "$arm")"
  same "$arm pass rate"     "$(sgrab "$label" 's/.*pass rate ([^ ]+) .*/\1/')" "$wpass"
  same "$arm scored tasks"  "$(sgrab "$label" 's/.*over ([0-9]+) scored.*/\1/')" "$wscored"
  tf="$(awk -v l="  SUMMARY $label:" 'index($0,l)==1 { getline; print }' "$report")"
  same "$arm test fraction" "$(sed -E 's/.*fraction ([^ ]+) .*/\1/' <<<"$tf")" "$wtests"
  same "$arm ctrf_tasks"    "$(sed -E 's/.*mean over ([0-9]+) of.*/\1/' <<<"$tf")" "$wctrf"
  # Flagged trials stay IN the numbers.
  same "$arm flagged (still counted)" \
    "$(flagline "$label" | sed -E 's/.*numbers\): ([0-9]+);.*/\1/')" "$wflag"
done

# --- 6. the paired deltas and their drops ------------------------------------------------------
pair_line() { grep -F "== paired J - R, $1" -A 2 "$report" | sed -n '2p'; }
pair_mean() { grep -F "== paired J - R, $1" -A 3 "$report" | sed -n '3p'; }
# The interval row for a metric from the doc, as: mean<TAB>lo<TAB>hi.
int_row() {
  awk -F'|' -v m="$1" '$0 ~ "^\\| "m" \\|" {
    for (i=3;i<=5;i++) { v=$i; gsub(/^ +| +$/,"",v); printf "%s%s", v, (i<5?"\t":"\n") }
  }' "$expected"
}
pair_drops() { # metric title, want-invalid, want-unreported
  same "$1 pair drops" \
    "$(pair_line "$2" | sed -E 's/.*dropped ([0-9]+) invalid on a side, ([0-9]+) unreported.*/\1,\2/')" \
    "$3,$4"
}
pair_drops pass PRIMARY 5 0
pair_drops test SECONDARY 5 3
for metric in pass test; do
  title=$([ "$metric" = pass ] && echo PRIMARY || echo SECONDARY)
  IFS="$(printf '\t')" read -r wmean wlo whi <<<"$(int_row "$metric")"
  same "$metric pair mean and CI" \
    "$(pair_mean "$title" | grep -oE 'mean diff [-+][0-9.]+  95% CI \[[-+0-9., ]+\]')" \
    "mean diff $wmean  95% CI [$wlo, $whi]"
done

# --- 7. the one flag section must name the windowed trial and nothing else ---------------------
same "flagged trials named" \
  "$(grep -cE '^   arm[RJ]/windowed_a__1:' "$report")" "2"
same "unflaggable trials" "$(grep -cE '^   ' <(sed -n '/load-window flags/,$p' "$report"))" "2"

echo
if [ "$rc" -eq 0 ]; then echo "AB815 FIXTURES OK: the report matches EXPECTED.md."; else echo "AB815 FIXTURES FAILED."; fi
exit "$rc"
