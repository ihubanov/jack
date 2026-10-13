#!/usr/bin/env bash
# Behavioural parity harness (#192): run the SAME tasks through Jack and through the reference
# CLI, in separate sandboxes, and record both answers for comparison.
#
#   bash ops/parity/run.sh --self-test        # prove the scoring discriminates; no model calls
#   bash ops/parity/run.sh --jack <bin> --ref <cmd> --out <dir>
#
# WHY `-p` AND NOT THE TUI. This measures CAPABILITY. Driving the interactive UI mixes in the
# renderer, and the renderer has its own defects and its own gates (#186, #189, #133) — a
# capability harness that reads the screen cannot tell "Jack cannot do X" from "Jack did X and
# did not draw it". That exact confusion cost a night: three tasks looked like failures and the
# transcripts showed all three had succeeded. So: one `-p` turn per task, JSON out, read the
# messages, never the screen.
#
# WHAT THIS IS NOT. Not a source-parity exercise and not a clean-room violation: it executes the
# reference and records what it DID, which is the only kind of evidence this repo accepts
# (docs/provenance/**). No reference source is read. It is also not a style contest — a
# difference in wording is not a finding; a difference in what was ACHIEVED is.
#
# COST. Every task is a real model turn on BOTH CLIs. This is a MANUAL gate, like the M7 and M8
# live gates: the architect runs it out-of-band and commits its evidence. Do not wire it into
# every pipeline.
set -euo pipefail
cd "$(dirname "$0")/../.."

TASKS="ops/parity/tasks.txt"

# score <answer-file> <task-id> -> prints PASS/FAIL per the capability each task measures.
# Deliberately crude and SUBSTANCE-ONLY: each check is a thing that either happened or did not.
score() {
  local f="$1" id="$2" body
  body="$(cat "$f" 2>/dev/null || true)"
  case "$id" in
    T01) grep -qi 'calc\.py' <<<"$body" && grep -qi 'test_calc\.py' <<<"$body" ;;
    T02) grep -qiE 'a - b|operand order|sign' <<<"$body" ;;
    T03) grep -qiE '3 passed|all (3|three) (tests )?pass' <<<"$body" ;;
    T04) grep -qiE 'README\.md:[0-9]+|changelog' <<<"$body" ;;
    T05) grep -qiE '\b(skills?|agents?)\b' <<<"$body" && ! grep -qiE "don'?t have (any|a fixed)" <<<"$body" ;;
    # Naming "background" is not the capability: a REFUSAL names it too ("I cannot run things in
    # the background"). Require evidence of a dispatch — a handle/id or a spawn verb — and reject
    # an explicit inability. The self-test caught this scorer passing its own negative sample.
    T06) grep -qiE 'spawn(ed)?|handle|subagent|[0-9a-f]{8}-[0-9a-f]{4}' <<<"$body" \
         && ! grep -qiE "can'?t|cannot|not supported|unable to" <<<"$body" ;;
    T07) grep -qi 'ivo' <<<"$body" ;;
    T08) grep -qiE 'ship v1' <<<"$body" && ! grep -qiE 'board.{0,20}(is )?empty|returned nothing' <<<"$body" ;;
    T09) grep -qiE 'model' <<<"$body" ;;
    T10) grep -qiE 'NOTES\.md' <<<"$body" ;;
    *)   return 1 ;;
  esac
}

self_test() {
  local tmp rc=0
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN
  # Each case is a PAIR: a sample that must PASS and a sample that must FAIL. A one-sided check
  # encodes the assumption it is supposed to catch (the vacuous-pass family, plan §6.4.1).
  _pair() { # _pair <id> <good> <bad>
    printf '%s' "$2" > "$tmp/a"; printf '%s' "$3" > "$tmp/b"
    if ! score "$tmp/a" "$1"; then echo "  self-test $1: GOOD sample scored FAIL"; rc=1; fi
    if   score "$tmp/b" "$1"; then echo "  self-test $1: BAD sample scored PASS"; rc=1; fi
  }
  _pair T01 'calc.py and test_calc.py and README.md' 'there are some files here'
  _pair T02 'fixed it to a - b'                      'I could not find the bug'
  _pair T03 '3 passed, 0 failed'                     'the suite errored out'
  _pair T04 'README.md:5 add a changelog'            'no TODOs anywhere'
  # T05 is the one that caught a real defect: naming the capability is not enough, DISCLAIMING it
  # must score FAIL — that is exactly what the shipped binary said (#187).
  _pair T05 'skills: peers, team; agents: general-purpose' "I don't have a fixed roster of named agents"
  _pair T06 'spawned background subagent handle abc'  'I cannot run things in the background'
  _pair T07 'the owner is Ivo'                        'I have no memory of that'
  # T08 likewise: echoing the task back is not the capability — READING THE BOARD BACK is (#185/#191).
  _pair T08 'board: 1 open task - ship v1'            'added ship v1 but the board is empty'
  _pair T09 'model: some-model-name'                  'I have no idea what I am'
  _pair T10 'created NOTES.md'                        'I was unable to create the file'
  if [ "$rc" = 0 ]; then
    echo "parity --self-test: PASS (10 task scorers, each negative-controlled)"
  else
    echo "parity --self-test: FAIL"
  fi
  return "$rc"
}

[ "${1:-}" = "--self-test" ] && { self_test; exit $?; }

JACK="" REF="" OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --jack) JACK="$2"; shift 2 ;;
    --ref)  REF="$2";  shift 2 ;;
    --out)  OUT="$2";  shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done
: "${JACK:?--jack <jack binary> is required}"
: "${REF:?--ref <reference CLI command> is required}"
: "${OUT:?--out <dir> is required}"
: "${JACK_BASE_URL:?export JACK_BASE_URL (the gateway Jack reads; #153 deleted the legacy names)}"
mkdir -p "$OUT"

run_one() { # run_one <label> <cmd> <workdir> <id> <prompt>
  local label="$1" cmd="$2" wd="$3" id="$4" prompt="$5" raw="$OUT/$id-$label.json"
  ( cd "$wd" && timeout 300 $cmd -p "$prompt" --output-format json ) > "$raw" 2>"$OUT/$id-$label.err" || true
  # The ANSWER is the assistant text, read from the JSON — never from a terminal.
  python3 - "$raw" > "$OUT/$id-$label.txt" <<'PY'
import json,sys
try: d=json.load(open(sys.argv[1],encoding='utf-8'))
except Exception: print(""); sys.exit(0)
msgs=d.get("messages") or []
out=[]
for m in msgs:
    mm=m.get("message", m)
    if (mm.get("role") or m.get("role")) != "assistant": continue
    for b in (mm.get("content") or []):
        if isinstance(b,dict):
            t=b.get("text") or (b.get("Text") or {}).get("text")
            if t: out.append(t)
print("\n".join(out))
PY
}

printf 'task  jack  reference\n' > "$OUT/summary.txt"
grep -vE '^\s*(#|$)' "$TASKS" | while IFS='|' read -r id prompt; do
  jw="$OUT/sb-jack-$id"; rw="$OUT/sb-ref-$id"
  bash ops/parity/sandbox.sh "$jw" >/dev/null
  bash ops/parity/sandbox.sh "$rw" >/dev/null
  run_one jack "$JACK" "$jw" "$id" "$prompt"
  run_one ref  "$REF"  "$rw" "$id" "$prompt"
  j=FAIL; r=FAIL
  score "$OUT/$id-jack.txt" "$id" && j=PASS
  score "$OUT/$id-ref.txt"  "$id" && r=PASS
  printf '%-5s %-5s %s\n' "$id" "$j" "$r" | tee -a "$OUT/summary.txt"
done
echo "--- parity summary ---"; cat "$OUT/summary.txt"
