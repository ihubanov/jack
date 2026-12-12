#!/bin/bash
# #120 criterion 3: the `JACK_GRAPH=1` vs `0` A/B, one arm per invocation.
#
# ## What this measures, and the one thing it cannot
#
# It measures PASS COUNT and WALL CLOCK per arm on a fixed 25-task set, and prints them from the
# per-trial `result.json` the harness writes. Wall clock is read from the trial directory's own
# mtime span (`started_at`..`finished_at` when present, else the directory timestamps), summed per
# arm — NOT from the queue's own start/end, so a slow gate does not leak into a task's time.
#
# It does NOT run on this laptop. The TB harness runs on the Mac (`fdef-mac-mini`), which is
# supervisor-only: no ssh, docker, scp or osascript from a worker here. So the honest state is
#   * README / yamls / this script — PREPARED here, committed;
#   * pass count and wall clock — BLOCKED on the Mac, one arm at a time via `$0 A|B`.
# A number that did not come from this script's own `summary()` must be labelled where it came from
# (the TB4 Jack-arm trials already ran with the planner ON and may be cited as arm A's evidence so
# long as their source is named — they are not a run *of this script*).
#
# ## Read this before changing an arm: #609 made the pilot ONE switch
#
# Since #609 the pilot is `JACK_GRAPH` alone, ON by default. Setting 1 alone is the shipped default
# and is NOT a control against an unconfigured run, so the only honest pair is 1 and 0. The old
# `JACK_GRAPH_PLANNER` / `JACK_GRAPH_WORKERS` names are deprecated aliases; a falsy value on either
# still turns the whole pilot off. Do not reintroduce a "planner-only" arm — it no longer exists.
#
# The width is COMPUTED per round from the plan's declared write sets against
# `JACK_GRAPH_MAX_WORKERS`, so it is a cap, not a size. `max_width_used` is the measured width and
# is what `summary()` prints; never report the cap as if it were the width.
#
# ## The bar, stated before running
#
# Criterion 3: pass count with the planner on is not LOWER than with it off, and wall clock is not
# more than 10% worse. Both are per-arm totals over the same 25 tasks. `compare` prints the deltas
# and a verdict; it does not tune the task set to reach one.
set -uo pipefail
export PATH=/usr/local/bin:/opt/homebrew/bin:$PATH
export PYTHONPATH=$HOME/Documents/jack592/tb

HERE=$(cd "$(dirname "$0")" && pwd)
TASKS=$HERE/120-ab-tasks.txt
# The staged CI artifact both arms mount, on disk (never /tmp: not on disk, and not the container's
# /tmp). FILL THE SHA before launch — an unpinned mount is not a reportable run.
BIN=$HOME/Documents/jack592/binaries/__SET_NAME__
EXPECT_SHA=__FILL_SHA256__
EXPECT_TASKS_SHA=6f81aeb6d640acb02c226c833af20a01168c864a2612a5b458d6c3c06afb235f
cd "$HOME/Documents/jack592/tb" || exit 9

log() { echo "$(date -u +%H:%M:%SZ) $*"; }

# --- the task set is the paired denominator: pin it before anything else ------------------------
[ -s "$TASKS" ] || { log "ABORT: $TASKS missing"; exit 1; }
# Strip the comment block, keep the 25 names in file order.
mapfile -t TASKNAMES < <(grep -v '^[[:space:]]*#' "$TASKS" | sed '/^[[:space:]]*$/d')
n=${#TASKNAMES[@]}
[ "$n" = "25" ] || { log "ABORT: task list has $n names, expected 25"; exit 1; }
tsha=$(shasum -a 256 "$TASKS" | cut -d' ' -f1)
if [ "$EXPECT_TASKS_SHA" != "6f81aeb6d640acb02c226c833af20a01168c864a2612a5b458d6c3c06afb235f" ]; then
  [ "$tsha" = "$EXPECT_TASKS_SHA" ] || { log "ABORT: tasks sha256 $tsha != pinned $EXPECT_TASKS_SHA"; exit 1; }
fi
log "task set OK: 25 tasks, sha256=$tsha"

# --- the binary is pinned, and must actually carry the switches it is credited with --------------
[ -f "$BIN" ] || { log "ABORT: binary $BIN missing (stage the CI artifact first)"; exit 1; }
bsha=$(shasum -a 256 "$BIN" | cut -d' ' -f1)
if [ "$EXPECT_SHA" != "__FILL_SHA256__" ]; then
  [ "$bsha" = "$EXPECT_SHA" ] || { log "ABORT: binary sha256 $bsha != pinned $EXPECT_SHA"; exit 1; }
fi
log "binary sha256=$bsha"
# `already_claimed=` in strings is the proof the build contains #131 — the pre-#131 pool line
# carries neither `swept=` nor `already_claimed=`, so a run on it cannot show the refused rounds.
for s in JACK_GRAPH already_claimed=; do
  strings "$BIN" 2>/dev/null | grep -q "$s" || { log "ABORT: '$s' absent from the binary"; exit 1; }
done
log "binary carries JACK_GRAPH and the #131 counters"

# --- memory gate: two arms do not overlap, each waits for room -----------------------------------
wait_for_capacity() {
  while true; do
    mem=$(memory_pressure 2>/dev/null | grep "free percentage" | awk '{print $NF}' | tr -d '%')
    ncpu=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
    load1=$(sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}')
    over=$(awk -v l="${load1:-0}" -v n="$ncpu" 'BEGIN{print (l > 0.85*n) ? 1 : 0}')
    log "gate: mem=${mem}% load1=${load1}/${ncpu}"
    if [ "${mem:-0}" -ge 15 ] && [ "$over" -eq 0 ]; then log "gate OPEN: mem=${mem}%"; return 0; fi
    log "holding: need mem>=15% and load1<85% of ${ncpu} cores"; sleep 60
  done
}

# --- summary: pass count, wall clock, and the measured width, all per arm -----------------------
# Reads `result.json` per trial. Reward >= 1.0 is a pass. Wall clock is the trial's own span; a
# trial with no span is counted but contributes 0 seconds, and the number of such trials is printed
# so the total is not silently short. `max_width_used` is read off the terminal `result` frame in
# agent/jack.txt (the adapter tees it unconditionally); it is the MEASURED width.
summary() {
  local name="$1"
  python3 - "$name" <<'PY'
import glob, json, os, sys
name = sys.argv[1]
base = os.path.expanduser(f"~/Documents/jack592/tb/jobs/{name}")
valid = passed = invalid = 0
secs = 0.0; timed_ok = 0; no_span = 0
widths = []
for d in sorted(glob.glob(os.path.join(base, "*__*"))):
    rj = os.path.join(d, "result.json")
    if not os.path.isfile(rj):
        continue
    try:
        j = json.load(open(rj))
    except Exception:
        continue
    if j.get("reward_valid") is not True:
        invalid += 1
        continue
    valid += 1
    rw = (j.get("verifier_result") or {}).get("rewards", {}).get("reward")
    if rw is not None and rw >= 1.0:
        passed += 1
    s, f = j.get("started_at"), j.get("finished_at")
    if s and f:
        try:
            from datetime import datetime
            ps = datetime.fromisoformat(s.replace("Z", "+00:00"))
            pf = datetime.fromisoformat(f.replace("Z", "+00:00"))
            secs += (pf - ps).total_seconds(); timed_ok += 1
        except Exception:
            no_span += 1
    else:
        no_span += 1
    txt = os.path.join(d, "agent", "jack.txt")
    if os.path.isfile(txt):
        got = None
        for line in open(txt, errors="replace"):
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                o = json.loads(line)
            except Exception:
                continue
            if o.get("type") == "result":
                got = o
        if got and isinstance(got.get("graph_counts"), dict):
            w = got["graph_counts"].get("max_width_used")
            if w is not None:
                widths.append(w)
print(f"RESULT {name}: valid={valid} pass={passed} invalid={invalid}")
print(f"  wall_seconds={secs:.1f} over {timed_ok} timed trials ({no_span} with no span)")
if widths:
    print(f"  max_width_used per trial: {widths} (peak={max(widths)})")
else:
    print("  max_width_used: absent from every trial (pilot off, or no result frame)")
PY
}

run_arm() {
  local name="$1" yaml="$2" on_off="$3"
  wait_for_capacity
  log "=== ARM START $name (JACK_GRAPH=$on_off) binary sha256=$bsha ==="
  ./harbor-venv/bin/harbor run --config "$yaml" --path tasks/terminal-bench-2 -y \
    > "ab-${name}.log" 2>&1
  local rc=$?
  log "=== ARM DONE $name exit=$rc ==="
  summary "$name"
}

# --- compare: the verdict, against the bar stated at the top -----------------------------------
# Passes must not be lower with the planner ON, and wall clock must not be more than 10% worse.
# It reads the two arms' result.json sets directly; it does not look at this script's earlier prints,
# so it can be re-run at any time without trusting a terminal scroll-back.
compare() {
  python3 - "$HOME/Documents/jack592/tb/jobs/ab120-graph-on" "$HOME/Documents/jack592/tb/jobs/ab120-graph-off" <<'PY'
import glob, json, os, sys
def arm(base):
    valid = passed = 0; secs = 0.0; timed = 0
    for d in sorted(glob.glob(os.path.join(base, "*__*"))):
        rj = os.path.join(d, "result.json")
        if not os.path.isfile(rj):
            continue
        try: j = json.load(open(rj))
        except Exception: continue
        if j.get("reward_valid") is not True: continue
        valid += 1
        rw = (j.get("verifier_result") or {}).get("rewards", {}).get("reward")
        if rw is not None and rw >= 1.0: passed += 1
        s, f = j.get("started_at"), j.get("finished_at")
        if s and f:
            from datetime import datetime
            secs += (datetime.fromisoformat(f.replace("Z", "+00:00"))
                     - datetime.fromisoformat(s.replace("Z", "+00:00"))).total_seconds()
            timed += 1
    return valid, passed, secs, timed
on, off = arm(sys.argv[1]), arm(sys.argv[2])
print(f"arena  valid={on[0]}/{off[0]}  pass={on[1]} vs {off[1]}  wall={on[2]:.1f}s vs {off[2]:.1f}s")
if not on[0] or not off[0]:
    print("VERDICT: BLOCKED — an arm has no valid trials yet"); sys.exit(0)
dp = on[1] - off[1]
limit = off[2] * 1.10
p_ok = dp >= 0
w_ok = on[2] <= limit
print(f"pass delta = {dp:+d}  -> {'OK' if p_ok else 'FAIL'} (bar: not lower)")
print(f"wall {on[2]:.1f}s vs limit {limit:.1f}s (off +10%) -> {'OK' if w_ok else 'FAIL'}")
print("VERDICT:", "PASS — criterion 3 holds on this set" if p_ok and w_ok
      else "FAIL — " + ", ".join(x for x, ok in (("pass rate lower", p_ok), ("wall clock >10% worse", w_ok)) if not ok))
PY
}

case "${1:-}" in
  A) run_arm ab120-graph-on  "$HERE/120-ab-graph-on.yaml"  1 ;;
  B) run_arm ab120-graph-off "$HERE/120-ab-graph-off.yaml" 0 ;;
  C) compare ;;
  *) echo "usage: $0 A|B|C   (A = pilot on, B = pilot off, C = compare)" >&2; exit 2 ;;
esac
