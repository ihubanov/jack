#!/usr/bin/env bash
# #794 routing A/B — run ONE arm over the task file.
#
# An arm is one `JACK_ROUTE_ENFORCE` value over the identical task list, one fresh scratch home and
# one fresh session id per task, so no task can be routed because the previous one left a route
# behind. Everything else that would move the bytes is pinned and the operator's own wiring is
# `env_remove`d, the same list the end-to-end tests clear.
#
# usage: run.sh <arm> [--direct] [--bin PATH]
#   arm       control (JACK_ROUTE_ENFORCE=0) | treatment (JACK_ROUTE_ENFORCE=1)
#   --direct  hand every task straight to the model and CLEAR the switch, so a task that succeeds
#             here but fails in an arm bases the fault on routing rather than on the task
#   --bin     the jack binary (default: the debug build under this repo's target dir)
#
# Writes arms/<arm>/{run,result}.jsonl. `run.jsonl` is one harness row per task; `result.jsonl` is
# one best-effort model closing summary per task, which is what a tool-free success oracle needs.
#
# EVERYTHING here is best effort: a hung turn is killed at the time box and recorded as a timeout
# rather than aborting the arm, so the scorer sees a full row count from every arm.
set -u

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
arm="${1:?arm: control|treatment}"
shift
direct=0
bin=""
while [ $# -gt 0 ]; do
  case "$1" in
  --direct) direct=1 ;;
  --bin)
    bin="${2:?--bin needs a path}"
    shift
    ;;
  *)
    echo "unknown arg: $1" >&2
    exit 2
    ;;
  esac
  shift
done

case "$arm" in
control) enforce=0 ;;
treatment) enforce=1 ;;
*)
  echo "arm must be control or treatment" >&2
  exit 2
  ;;
esac
[ "$direct" -eq 1 ] && arm="$arm-direct" && enforce=""

[ -n "$bin" ] || bin="$repo/target/debug/jack"
[ -x "$bin" ] || {
  echo "no jack binary at $bin (cargo build -p jack-cli --features live-transport on the Jetson)" >&2
  exit 2
}

tasks="$here/arms/$arm/task.jsonl"
[ -f "$tasks" ] || {
  echo "no task file at $tasks — run tasks.py --write $here first" >&2
  exit 2
}

# Pin the arms against drift: keep the scratch homes beside the arm so the debug sink is findable.
out="$here/arms/$arm"
mkdir -p "$out"
: >"$out/run.jsonl"
: >"$out/result.jsonl"

ASK_TIMEOUT="${ASK_TIMEOUT:-180}"
SUMMARY_TIMEOUT="${SUMMARY_TIMEOUT:-120}"

while IFS= read -r row; do
  id="$(printf '%s' "$row" | python3 -c 'import json,sys;print(json.load(sys.stdin)["id"])')"
  ask="$(printf '%s' "$row" | python3 -c 'import json,sys;print(json.load(sys.stdin)["ask"])')"
  cover="$(printf '%s' "$row" | python3 -c 'import json,sys;print(json.load(sys.stdin)["cover"] or "")')"
  kind="$(printf '%s' "$row" | python3 -c 'import json,sys;print(json.load(sys.stdin)["kind"])')"
  corpus="$(printf '%s' "$row" | python3 -c 'import json,sys;print(json.load(sys.stdin)["corpus"])')"

  home="$out/home-$id"
  rm -rf "$home" && mkdir -p "$home"
  # trust the scratch root once, exactly as the e2e tests do, or every tool call asks
  "$bin" --trust-workspace >/dev/null 2>&1 <<<"" || true

  session="79400000-0000-4000-8000-$(printf '%012d' "${id//[!0-9]/}" | tail -c 13)"

  common=(
    --print "$ask"
    --output-format stream-json
    --session-id "$session"
    --permission-mode bypassPermissions
    --max-turns 6
    --debug
  )

  start=$(date +%s%N)
  (
    cd "$home" || exit 2
    env \
      JACK_CONFIG_DIR="$home" HOME="$home" \
      JACK_VERIFY_GATE=0 \
      ${enforce:+JACK_ROUTE_ENFORCE=$enforce} \
      -u JACK_TOKEN_LEDGER -u JACK_SAGE_URL -u JACK_JUDGE_MODE \
      -u JACK_EMBED_URL -u JACK_EMBED_MODEL -u JACK_JUDGE_URL -u JACK_BASE_URL \
      timeout -k 5 "$ASK_TIMEOUT" "$bin" "${common[@]}" \
      >"$out/stdout-$id.log" 2>"$out/stderr-$id.log"
  )
  rc=$?
  ms=$((( $(date +%s%N) - start) / 1000000 ))

  # A tool-free closing summary. The browser runs with no tool roster, so it cannot be rescued by
  # the model deciding to go and look: it has to report from what the turn already produced.
  summary=""
  if [ -s "$out/stdout-$id.log" ]; then
    sum_session="${session:0:35}0"
    summary="$(cd "$home" && env \
      JACK_CONFIG_DIR="$home" HOME="$home" JACK_VERIFY_GATE=0 \
      ${enforce:+JACK_ROUTE_ENFORCE=$enforce} \
      -u JACK_TOKEN_LEDGER -u JACK_SAGE_URL -u JACK_JUDGE_MODE -u JACK_EMBED_URL \
      -u JACK_EMBED_MODEL -u JACK_JUDGE_URL -u JACK_BASE_URL \
      timeout -k 5 "$SUMMARY_TIMEOUT" "$bin" --print \
      "Reply in 120 words or fewer, no tools. Name any skill or agent that was loaded for you this session, then state in one sentence what was actually done." \
      --output-format text --session-id "$sum_session" --permission-mode bypassPermissions \
      --max-turns 2 2>>"$out/stderr-$id.log")"
  fi

  # Record the route the router actually took, from the line it wrote, and the bytes the provider
  # was handed, from the stream the run produced.
  route_line=""
  [ -f "$home"/.jack/*/debug.log ] 2>/dev/null && route_line="$(grep -h 'jack-route:' "$home"/.jack/*/debug.log 2>/dev/null | tail -1)"
  python3 - "$id" "$corpus" "$kind" "$cover" "$rc" "$ms" "$route_line" "$home" \
    "$out/stdout-$id.log" "$summary" >>"$out/run.jsonl" <<'PY'
import json, os, re, sys
tid, corpus, kind, cover, rc, ms, line, home, stdout, summary = sys.argv[1:11]

took = False
route, score, verdict = None, None, None
m = re.search(r"jack-route:\s*(\S*?)=(\S*)\s+score=(\S+)\s+verdict=(\S+)", line or "")
if m:
    route = m.group(1) or None
    score = None if m.group(3) == "-" else float(m.group(3))
    verdict = m.group(4)
    took = bool(route) and route != "none" and verdict not in ("low", "no-embedder", "no-judge")

# did the body actually land in the request the provider was handed?
injected = False
try:
    with open(stdout) as fh:
        injected = "# Routed skill:" in fh.read() or "# Routed agent:" in fh.read()
except OSError:
    pass

print(json.dumps({
    "id": tid, "corpus": corpus, "kind": kind, "cover": cover or None,
    "rc": int(rc), "timed_out": int(rc) == 124, "ms": int(ms),
    "route": route, "score": score, "verdict": verdict,
    "took": took, "injected": injected,
    "summary": summary.strip(),
    "hit": (route == cover) if cover else (not took),
}))
PY

  printf '%s %-26s %-8s %-4s %s\n' "$(printf '%-9s' "$arm")" "$id" \
    "${route:-none}" "$rc" "${ms}ms"
done <"$tasks"
