#!/bin/bash
# #611/#612 split arms on binary 3f4ff8af (planner/stagnation telemetry, !1619).
#
# ## #609 made the pilot ONE switch — read before choosing an arm
#
# This script used to launch "planner-only" and "workers-only" arms, each turning ONE half of the
# graph pilot on. Those arms no longer exist. Since #609 the pilot (planner split + worker pool) is
# a single switch, `JACK_GRAPH`, ON by default, and the two old names are deprecated aliases: a
# falsy value on either turns the WHOLE pilot off, a truthy value does nothing. There is
# deliberately no reachable state with one half on and the other off.
#
# The only meaningful contrast left is pool WIDTH with the pilot on:
#   A: JACK_GRAPH=1, JACK_GRAPH_MAX_WORKERS=1   — pilot on, width capped at one (linear path)
#   B: JACK_GRAPH=1, JACK_GRAPH_MAX_WORKERS=2   — pilot on, width permitted two
# Arm B previously pinned JACK_GRAPH_PLANNER=0 to isolate the planner. That combination is now
# impossible: a falsy alias turns the pilot off, `pool_workers` then returns 1, and B collapses
# into the single-executor baseline. Do not reintroduce it.
#
# ## The cap is not a size (dynamic width, #609)
#
# `JACK_GRAPH_MAX_WORKERS` bounds the width; it does not set it. The width is COMPUTED each round as
# the number of ready subtasks that are mutually independent (disjoint declared `write_set`), capped.
# So arm B permits two executors but does not promise them: on a plan whose subtasks declare no
# write sets the computed width is 1 and B reads exactly like A. The trial's
# `graph_counts.max_width_used` is the field that says which happened — read it, and do not report a
# width that the measurement did not show.
#
# One arm at a time: the 15% memory guard is checked before EACH arm, and two in-flight all-on
# lanes already hold capacity, so A launches alone and B follows if the guard still allows it.
set -uo pipefail
export PATH=/usr/local/bin:/opt/homebrew/bin:$PATH
export PYTHONPATH=$HOME/Documents/jack592/tb
export JACK_API_KEY="${JACK_API_KEY:-no-key-needed}"
cd ~/Documents/jack592/tb || exit 9

LIST=/tmp/ab-holdout.txt
BIN=$HOME/Documents/jack592/binaries/jack-3f4ff8af
EXPECT_SHA=b2b202dbc06f0e0dfcf70511e25a5f30e14c69ad727f61f899c4b193fed7f66c
log() { echo "$(date -u +%H:%M:%SZ) $*"; }

[ -s "$LIST" ] || { log "ABORT: $LIST missing"; exit 1; }
n=$(wc -l < "$LIST" | tr -d ' ')
[ "$n" = "25" ] || { log "ABORT: list has $n lines, expected 25"; exit 1; }
[ -x "$BIN" ] || { log "ABORT: binary $BIN missing"; exit 1; }

bsha=$(shasum -a 256 "$BIN" | cut -d' ' -f1)
[ "$bsha" = "$EXPECT_SHA" ] || { log "ABORT: sha256 $bsha != pinned $EXPECT_SHA"; exit 1; }
log "binary sha256 OK: $bsha"

# The knobs must exist in the build under test, or the arm is inert (#604). `JACK_GRAPH` is the
# product switch; if it is absent the build predates #609 and neither arm means anything.
# `JACK_GRAPH_MAX_WORKERS` is the width CAP these arms vary; `JACK_GRAPH_WORKERS` is still checked
# because it remains the deprecated off-alias, so its absence (not its size) is worth knowing.
for f in JACK_GRAPH JACK_GRAPH_MAX_WORKERS; do
  c=$(strings "$BIN" 2>/dev/null | grep -c "$f")
  [ "$c" -gt 0 ] || { log "ABORT: $f absent from the binary"; exit 1; }
done
log "knobs present in binary: JACK_GRAPH JACK_GRAPH_MAX_WORKERS"

wait_for_capacity() {
  while true; do
    mem=$(memory_pressure 2>/dev/null | grep "free percentage" | awk '{print $NF}' | tr -d '%')
    ncpu=$(sysctl -n hw.ncpu 2>/dev/null || echo 4)
    load1=$(sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}')
    over=$(awk -v l="${load1:-0}" -v n="$ncpu" 'BEGIN{print (l > 0.85*n) ? 1 : 0}')
    cont=$(/usr/local/bin/docker ps -q 2>/dev/null | wc -l | tr -d ' ')
    log "gate: mem=${mem}% load1=${load1}/${ncpu} live_containers=$cont (informational)"
    if [ "${mem:-0}" -ge 15 ] && [ "$over" -eq 0 ]; then
      log "gate OPEN: mem=${mem}%"; return 0
    fi
    log "holding: need mem>=15% and load1<85% of ${ncpu} cores"
    sleep 60
  done
}

# Per-trial telemetry: planner_inferences and worker_runs come off the terminal `result` frame
# in the preserved stream (agent/jack.txt), which the adapter tees unconditionally. Read there
# rather than from result.json so the count does not depend on the adapter forwarding metadata.
summary() {
  local name="$1"
  python3 - "$name" <<'PY'
import glob,json,os,sys
name=sys.argv[1]
base=os.path.expanduser(f"~/Documents/jack592/tb/jobs/{name}")
v=p=inv=0; pi=[]; wr=[]; missing=0
for d in sorted(glob.glob(os.path.join(base,"*__*"))):
    rj=os.path.join(d,"result.json")
    if not os.path.isfile(rj): continue
    try: j=json.load(open(rj))
    except Exception: continue
    if j.get("reward_valid") is not True:
        inv+=1; continue
    v+=1
    rw=(j.get("verifier_result") or {}).get("rewards",{}).get("reward")
    if rw is not None and rw>=1.0: p+=1
    # telemetry from the raw stream
    txt=os.path.join(d,"agent","jack.txt"); got=None
    if os.path.isfile(txt):
        for line in open(txt,errors="replace"):
            line=line.strip()
            if not line.startswith("{"): continue
            try: o=json.loads(line)
            except Exception: continue
            if o.get("type")=="result": got=o
    if got and isinstance(got.get("graph_counts"),dict):
        pi.append(got["graph_counts"].get("planner_inferences"))
        wr.append(got["graph_counts"].get("worker_runs"))
    else:
        missing+=1
print(f"RESULT {name}: valid={v} pass={p} invalid={inv}")
if pi:
    print(f"  planner_inferences per trial: {pi}  (sum={sum(x or 0 for x in pi)})")
    print(f"  worker_runs per trial:        {wr}  (sum={sum(x or 0 for x in wr)})")
print(f"  trials missing graph_counts: {missing}")
PY
}

run_arm() {
  local name="$1"; shift
  local yaml="job-${name}.yaml"
  {
    cat <<EOF
job_name: ${name}
jobs_dir: /Users/sniffski/Documents/jack592/tb/jobs
agents:
  - name: jack
    import_path: "jack_agent:JackAgent"
    model_name: "nvidia/DeepSeek-V4.1-Flash-NVFP4"
    base_url: "http://172.30.40.9:9510"
    model_api_format: openai_chat_completions
    model_api_key_name: JACK_API_KEY
EOF
    if [ "$#" -gt 0 ]; then
      echo "    env:"
      local kv
      for kv in "$@"; do echo "      ${kv%%=*}: \"${kv#*=}\""; done
    fi
    cat <<EOF
datasets:
  - path: tasks/terminal-bench-2
environment:
  type: docker
  mounts:
    - type: bind
      source: ${BIN}
      target: /usr/local/bin/jack
      read_only: true
n_attempts: 1
n_concurrent_trials: 2
EOF
  } > "$yaml"

  local args=() t
  while read -r t; do args+=(--include-task-name "$t"); done < "$LIST"
  wait_for_capacity
  log "=== ARM START $name  env=[$*] ==="
  ./harbor-venv/bin/harbor run --config "$yaml" --path tasks/terminal-bench-2 "${args[@]}" -y \
    > "ab-${name}.log" 2>&1
  local rc=$?
  log "=== ARM DONE $name exit=$rc ==="
  summary "$name"
}

# Parity with base-11d598d1 (job-base-11d598d1.yaml): the control carries
# JACK_VERIFY_DONE_CHECK=1 and JACK_SAGE_MEMORY_GATE=1, so every arm repeats BOTH and differs from
# the control only by the graph switches. Dropping SAGE_MEMORY_GATE here would make the pair differ
# by one more knob than the one under test.
COMMON="JACK_VERIFY_DONE_CHECK=1 JACK_SAGE_MEMORY_GATE=1"

case "${1:-}" in
  A) run_arm "ab611-width-one" $COMMON JACK_GRAPH=1 JACK_GRAPH_MAX_WORKERS=1 ;;
  B) run_arm "ab611-width-two" $COMMON JACK_GRAPH=1 JACK_GRAPH_MAX_WORKERS=2 ;;
  *) echo "usage: $0 A|B" >&2; exit 2 ;;
esac
