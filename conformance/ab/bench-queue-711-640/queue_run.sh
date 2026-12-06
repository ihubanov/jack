#!/usr/bin/env bash
# The bench queue launcher: run the queued sets, one at a time, from ONE bundle prefix.
#
# `queue_manifest.py` is the plan and every refusal; this script is the only thing that starts
# work. It is deliberately thin, because every rule worth enforcing lives in the manifest where it
# can be self-tested without a binary, a prefix or a model -- and because the dry run and the real
# run must reach the SAME verdict. This script therefore calls the manifest's checks rather than
# re-implementing them:
#
#   plan    (whole queue)  -> refuse before anything starts
#   verify  (one set)      -> refuse again immediately before that set starts
#   freeze  (one set)      -> the FREEZE record, written BEFORE the set starts
#
# What it adds, and only this:
#   * a LOCK, so two queues can never be in flight (they would contend for one model endpoint and
#     the latency each arm reads would become a function of the other queue);
#   * sequential arms, in `arms.py` order, one `harbor run` at a time;
#   * one log per set+arm under <state>/logs;
#   * --detach: re-exec under setsid/nohup so the queue survives the operator's shell.
#
# Usage (on the bench host; the supervisor is the only one who launches there):
#   queue_run.sh --state ~/bench-run/state --prefix ~/jack-prefix --main-sha <sha> \
#                --jobs-dir ~/bench-run/jobs --dry-run
#   queue_run.sh --state ... --prefix ... --main-sha ... --jobs-dir ... --detach
#
# Env: JACK_API_KEY (required for a real run), JUDGE_PREFIX / JUDGE_CONFIG / LESSONS (optional,
# passed through to render_jobs.py), PYTHONPATH is extended with --harbor-root.
# Exit: 0 every queued set ran; 3 refused before/at a set (nothing after it started); 2 usage.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROG=queue-run
say()  { printf '%s: %s\n' "$PROG" "$*"; }
die()  { printf '%s: %s\n' "$PROG" "$*" >&2; exit 2; }

STATE=""; PREFIX=""; MAIN_SHA=""; JOBS_DIR=""
SETS=""; DRY_RUN=0; DETACH=0
HARBOR="./harbor-venv/bin/harbor"; HARBOR_ROOT="."
RENDER=1

# Normalised copies of what was asked for, so a --detach child re-runs EXACTLY this run and not a
# reconstructable subset of it. Every option appends its canonical `--flag value` form here.
ARGS=()

usage() { sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }

while [ $# -gt 0 ]; do
    case "$1" in
        --state)         [ $# -ge 2 ] || die "--state needs a directory"; STATE=$2; shift 2 ;;
        --state=*)       STATE=${1#*=}; shift ;;
        --prefix)        [ $# -ge 2 ] || die "--prefix needs a directory"; PREFIX=$2; shift 2 ;;
        --prefix=*)      PREFIX=${1#*=}; shift ;;
        --main-sha)      [ $# -ge 2 ] || die "--main-sha needs a commit id"; MAIN_SHA=$2; shift 2 ;;
        --main-sha=*)    MAIN_SHA=${1#*=}; shift ;;
        --jobs-dir)      [ $# -ge 2 ] || die "--jobs-dir needs a directory"; JOBS_DIR=$2; shift 2 ;;
        --jobs-dir=*)    JOBS_DIR=${1#*=}; shift ;;
        --sets)          [ $# -ge 2 ] || die "--sets needs a list"; SETS=$2; shift 2 ;;
        --sets=*)        SETS=${1#*=}; shift ;;
        --harbor)        [ $# -ge 2 ] || die "--harbor needs a path"; HARBOR=$2; shift 2 ;;
        --harbor=*)      HARBOR=${1#*=}; shift ;;
        --harbor-root)   [ $# -ge 2 ] || die "--harbor-root needs a directory"; HARBOR_ROOT=$2; shift 2 ;;
        --harbor-root=*) HARBOR_ROOT=${1#*=}; shift ;;
        --no-render)     RENDER=0; ARGS+=(--no-render); shift ;;
        --dry-run)       DRY_RUN=1; ARGS+=(--dry-run); shift ;;
        --detach)        DETACH=1; shift ;;
        -h|--help)       usage ;;
        *)               die "unknown argument '$1'" ;;
    esac
done

# Replay list: the four required values plus the optional ones, all in canonical form. Built AFTER
# parsing so `--opt=value` and `--opt value` produce the same child, and so --detach is the only
# thing dropped.
[ -n "$SETS" ]   && ARGS+=(--sets "$SETS")
ARGS+=(--harbor "$HARBOR" --harbor-root "$HARBOR_ROOT")

[ -n "$STATE" ] || die "--state is required (the queue's state directory)"
[ -n "$PREFIX" ] || die "--prefix is required (the one installed bundle)"
[ -n "$MAIN_SHA" ] || die "--main-sha is required (the main commit the prefix was built from)"
[ -n "$JOBS_DIR" ] || die "--jobs-dir is required (where harbor writes the trials)"
mkdir -p "$STATE" || die "--state: cannot create $STATE"
STATE="$(cd "$STATE" && pwd)"
PREFIX="$(cd "$PREFIX" && pwd)" || die "--prefix: no directory at $PREFIX"
HARBOR_ROOT="$(cd "$HARBOR_ROOT" && pwd)" || die "--harbor-root: no directory at $HARBOR_ROOT"
mkdir -p "$STATE/logs" "$STATE/yamls" "$STATE/freeze"

# --- detach ---------------------------------------------------------------------------------
# Re-exec so the queue outlives the shell that started it. The child takes the lock, so a second
# --detach cannot start alongside it -- if it is still running, the lock refusal below is what the
# operator sees.
#
# `setsid` is a util-linux binary and macOS has NONE: the first bench-host run died right here with
# `setsid: command not found`, having started nothing. So the mechanism is chosen from what the host
# actually has, strongest first, and stdin is closed in every branch -- a detached child that
# inherits the operator's terminal will block on a read the moment anything prompts, and the queue
# would sit there looking like a hang.
if [ "$DETACH" -eq 1 ]; then
    log="$STATE/logs/queue.log"
    say "detaching; queue log: $log"
    cd "$STATE"
    child_argv=(bash "$HERE/$(basename "$0")" \
        --state "$STATE" --prefix "$PREFIX" --main-sha "$MAIN_SHA" --jobs-dir "$JOBS_DIR" \
        "${ARGS[@]}")
    if [ "${QUEUE_FORCE_NO_SETSID:-0}" -eq 0 ] && command -v setsid >/dev/null 2>&1; then
        setsid "${child_argv[@]}" >>"$log" 2>&1 </dev/null &
        how=setsid
    elif command -v nohup >/dev/null 2>&1; then
        # No setsid (macOS). nohup ignores SIGHUP, closed stdin keeps the child off the terminal,
        # and `disown` drops it from this shell's job table so a later SIGINT cannot reach it.
        nohup "${child_argv[@]}" >>"$log" 2>&1 </dev/null &
        how=nohup
    else
        die "neither setsid nor nohup is on PATH; refusing to detach a queue that would die with the shell"
    fi
    child=$!
    printf '%s\n' "$child" > "$STATE/queue.pid"
    disown "$child" 2>/dev/null || true
    say "detached via $how; started pid $child"
    say "follow with: tail -f $log"
    exit 0
fi

# --- the lock -------------------------------------------------------------------------------
# One queue at a time, enforced by the kernel rather than by convention. Two concurrent queues
# would share the model endpoint, and every latency an arm reads (the deadline rules in #606, the
# directive timeouts in #640) would become a function of the other queue instead of the task.
#
# `flock` is util-linux and macOS ships none of it -- on the bench host it came from Homebrew, and
# the bare "no 'flock' on PATH" told the operator nothing about how to get one.
if ! command -v flock >/dev/null 2>&1; then
    die "no 'flock' on PATH, so this launcher cannot exclude a second queue. Install it: 'brew install flock' (macOS) or 'apt install util-linux' (Debian/Ubuntu)"
fi
exec 9>"$STATE/queue.lock"
if ! flock -n 9; then
    holder="$(cat "$STATE/queue.pid" 2>/dev/null || echo unknown)"
    die "another queue run holds $STATE/queue.lock (pid $holder); refusing to run two sets at once"
fi

say "state       $STATE"
say "prefix      $PREFIX"
say "main sha    $MAIN_SHA"
say "jobs dir    $JOBS_DIR"
say "dry run     $DRY_RUN"

# `--sets` is a PLAN option only: verify/freeze take exactly one --set. Passing the list to them
# made every per-set call die on an unknown flag, which read as a refusal.
PLAN_ARGS=(--state "$STATE" --prefix "$PREFIX" --main-sha "$MAIN_SHA" --jobs-dir "$JOBS_DIR")
# `if`, not `[ -n ] && …`: a bare AND-list whose test fails returns 1, and under `set -e` that
# ABORTS the script. The failure mode is a launcher that silently does nothing when an optional
# flag is absent -- exactly the "armed but inert" shape this queue exists to catch.
if [ -n "$SETS" ]; then PLAN_ARGS+=(--sets "$SETS"); fi
# The ADAPTER check resolves `jack_agent` the way harbor's sys.path does, which takes the harbor
# root -- so both the plan and every per-set verify/freeze need it. Without this the manifest
# refuses every run (its check cannot resolve the adapter), which is the right default for a
# missing fact and the wrong thing to forget to pass.
PLAN_ARGS+=(--harbor-root "$HARBOR_ROOT")
SET_ARGS=(--state "$STATE" --prefix "$PREFIX" --main-sha "$MAIN_SHA" --jobs-dir "$JOBS_DIR")
SET_ARGS+=(--harbor-root "$HARBOR_ROOT")

# --- render (once, from the one prefix) -----------------------------------------------------
# Every set's yamls come from ONE prefix, so all sets describe the same system. Rendering before
# the plan means the freeze records real yaml shas; rendering per set would let a mid-queue
# re-render change what the later sets ran.
if [ "$RENDER" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
    say "rendering every set's yamls from $PREFIX"
    render_args=(--prefix "$PREFIX" --jobs-dir "$JOBS_DIR" --out "$STATE/yamls")
    # `if`, not AND-lists: see the PLAN_ARGS note above -- an absent optional flag must not abort.
    if [ -n "${JUDGE_PREFIX:-}" ]; then render_args+=(--judge-prefix "$JUDGE_PREFIX"); fi
    if [ -n "${JUDGE_CONFIG:-}" ]; then render_args+=(--judge-config "$JUDGE_CONFIG"); fi
    if [ -n "${LESSONS:-}" ]; then render_args+=(--lessons "$LESSONS"); fi
    python3 "$HERE/render_jobs.py" "${render_args[@]}" \
        || die "render_jobs.py failed; nothing was launched"
fi

# --- the plan: the whole queue, before anything starts --------------------------------------
set +e
python3 "$HERE/queue_manifest.py" plan "${PLAN_ARGS[@]}"
plan_rc=$?
set -e
if [ "$plan_rc" -ne 0 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
        say "dry run: the queue would be REFUSED (see above); nothing was started"
    else
        say "REFUSED before starting anything (see above)"
    fi
    exit "$plan_rc"
fi
if [ "$DRY_RUN" -eq 1 ]; then
    say "dry run: the queue would run; nothing was started"
    exit 0
fi

# --- the queue ------------------------------------------------------------------------------
[ -n "${JACK_API_KEY:-}" ] || die "JACK_API_KEY is unset; every trial would 401 (harbor forwards it from its own env, per harbor_smoke.launch_env)"
export PYTHONPATH="$HARBOR_ROOT${PYTHONPATH:+:$PYTHONPATH}"

# The set order is the manifest's. `--sets` narrows it but never reorders it, so a subset cannot
# put a set before the one the manifest says it depends on. That is a real rule and not an
# accident, so it is PRINTED: `--sets 606,680,640` runs 640 first, and an operator who sees only
# their own argument order will believe the queue ignored them.
ORDER="$(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import queue_manifest as q
want = [s for s in (sys.argv[2].split(",") if sys.argv[2] else []) if s]
print(" ".join(s for s in q.QUEUE if not want or s in want))
' "$HERE" "$SETS")"
[ -n "$ORDER" ] || die "the queue resolved to no sets"
say "asked for   ${SETS:-<the whole queue>}"
say "running     $ORDER"
if [ -n "$SETS" ] && [ "${SETS//,/ }" != "$ORDER" ]; then
    say "note: --sets SELECTS, it does not reorder; the order above is by cost, as committed"
fi

started=()

# --- the judge gate (#815), ONCE, before any set spends a block -------------------------------
#
# These directories never launch by themselves; but judge-gate.sh was only ever a README step, so
# nothing ENFORCED it -- and an arm launched with the judge dead is an arm scored on its verifier
# alone while the run still reports success (2026-12-04: 112 trials, no verdict). The queue knows
# the prefix, the judge tree and the judge config, which is every mount the gate needs, so the rule
# can live here instead of in an operator's memory.
#
# It runs with the JOB's own mounts (judge tree alone under /opt/jack-judge, `lib/jack` still in
# the prefix) and passes only on a real counted verdict -- the layout that killed the field run,
# which the old `/usr/local/bin/jack-hunch` preflight could not see. A refusal here starts nothing.
if [ -n "${JUDGE_PREFIX:-}" ] && [ -n "${JUDGE_CONFIG:-}" ]; then
    say "judge gate: proving the judge answers IN A CONTAINER before the first set"
    # The endpoint and model come from render_jobs.py, NOT a literal here: those are what the yamls
    # embed, so a second copy could quietly gate a different endpoint than the trials dial. The
    # gate imports the module and prints both, so the pair it proves is the pair that will run.
    endpoint="$(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import render_jobs as r
print(r.MODEL_BASE_URL, r.MODEL_NAME)
' "$HERE")" || die "could not read MODEL_BASE_URL/MODEL_NAME from render_jobs.py"
    gate_args=(--prefix "$PREFIX" --judge-tree "$JUDGE_PREFIX" --judge-config "$JUDGE_CONFIG"
               --base-url "${endpoint% *}" --model "${endpoint#* }")
    # `if`, not an AND-list: an absent optional flag must not abort (see the PLAN_ARGS note).
    if [ -n "${LESSONS:-}" ]; then gate_args+=(--lessons "$LESSONS"); fi
    bash "$HERE/judge-gate.sh" "${gate_args[@]}" \
        || die "judge-gate REFUSED: the judge does not answer with these mounts -- an arm launched now would be JUDGE-LESS on every trial (#815)"
    say "judge gate PASS: the judge answers from a container with the job's mounts"
else
    say "judge gate SKIPPED: no JUDGE_PREFIX/JUDGE_CONFIG -- the library judge will be inert"
fi

for set_name in $ORDER; do
    remaining="${ORDER#*"$set_name"}"

    # Re-checked IMMEDIATELY before the set starts, not only at the top. A plan is a snapshot; the
    # arms sha or the prefix record can change while an earlier set spends an hour.
    if ! python3 "$HERE/queue_manifest.py" verify "${SET_ARGS[@]}" --set "$set_name"; then
        say "REFUSED set $set_name; the queue stops here."
        if [ -n "$remaining" ]; then say "not started: $remaining"; fi
        exit 3
    fi

    # FREEZE BEFORE the set starts. A record written afterwards describes what was left, not what
    # was launched -- and the whole point is to date the run, not to tidy up after it.
    bundle_sha="$(python3 -c '
import json, sys
try:
    print(json.load(open(sys.argv[1])).get("bundle_sha256") or "")
except Exception:
    print("")
' "$STATE/prefix.json")"
    python3 "$HERE/queue_manifest.py" freeze "${SET_ARGS[@]}" \
        --set "$set_name" --bundle-sha256 "${bundle_sha:-}" \
        || die "could not write the FREEZE record for $set_name; not starting it"

    started+=("$set_name")
    say "=== set $set_name: starting"

    arms_for_set="$(python3 -c '
import sys
sys.path.insert(0, sys.argv[1])
import arms
print(" ".join(arms.ARMS[sys.argv[2]]))
' "$HERE" "$set_name")"

    set_rc=0
    for arm in $arms_for_set; do
        yaml="$STATE/yamls/job-$set_name-$arm.yaml"
        log="$STATE/logs/$set_name-$arm.log"
        [ -f "$yaml" ] || die "no rendered yaml at $yaml; refusing to launch an unrendered arm"
        say "--- $set_name/$arm -> $log"
        # One harbor run at a time, in `arms.py` order (control first). `-y` because the config is
        # the whole answer; `--path` is the hold-out dataset, unchanged across arms so the pair
        # differs by its env alone.
        #
        # The subshell is the condition of an `if` on purpose: under `set -e` a bare failing
        # command exits the script before its status can be recorded, which would turn a failed
        # arm into an unrecorded one.
        if ( cd "$HARBOR_ROOT" && "$HARBOR" run --config "$yaml" --path tasks/terminal-bench-2 -y ) \
                >"$log" 2>&1; then
            rc=0
        else
            rc=$?
        fi
        printf '%s\n' "$rc" > "$STATE/logs/$set_name-$arm.rc"
        if [ "$rc" -ne 0 ]; then
            say "FAIL $set_name/$arm exited $rc (see $log); the queue stops here"
            set_rc=$rc
            break
        fi
    done

    printf '%s\n' "$set_rc" > "$STATE/logs/$set_name.done"
    say "=== set $set_name: finished rc=$set_rc"
    [ "$set_rc" -eq 0 ] || { say "the queue stops at $set_name"; exit "$set_rc"; }
done

say "queue complete: ${started[*]}"
say "freezes: $STATE/freeze"
exit 0
