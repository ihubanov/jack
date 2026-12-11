#!/usr/bin/env bash
# Judge gate (#815): the judge must ANSWER from inside a container carrying the JOB's own mounts,
# before any harness arm of this queue is launched.
#
# WHY THIS EXISTS. On 2026-12-04 a Qwen4 Jack arm ran six trials with the judge dead inside the
# container. `ops/judge-alive-smoke.sh` was green for the same window, and it was green honestly:
# it dials the endpoint from the HOST, where the endpoint is reachable. The container is a
# different machine. `JACK_JUDGE_MODE=library` is FAIL-OPEN (crates/jack-dynmem/src/judge.rs), so a
# missing or unreadable `/opt/jack-judge/bin/jack-hunch`, a `/opt/jack-config` the agent's UID cannot
# write, a python the child cannot start — each of them degrades to "no judge" without failing the
# run. The trials then score the arm on its verifier alone and publish it as if every judge-gated
# behaviour (done-check, stop-check, verify gates) had been running. host-green / container-dead is
# the exact split that smoke cannot see and this gate exists to catch.
#
# WHAT IT DOES. Starts ONE throwaway container with THE MOUNTS THE JOB USES — the same five
# `render_jobs.py` emits (PREFIX_MOUNTS, JUDGE_MOUNT_TARGET, JUDGE_CONFIG_MOUNT_TARGET) — runs one
# tiny `jack --print` in it, and reads the debug sink the container wrote back out on the host.
#
# PASS requires BOTH, and the second is the one that costs a trial:
#   (a) `[hunch] startup smoke: judge AVAILABLE`     — the startup probe answered
#   (b) `[hunch] judge counters: calls=N verdicts=M` with M >= 1 — a REAL verdict was recorded
#
# (a) alone is NOT enough. The startup smoke runs on the INNER transport, BEFORE the counting
# wrapper is installed (crates/jack-dynmem/src/thread_judge.rs, `SessionJudge::resolve`: "count the
# session's real judge calls AFTER the smoke, so the reachability probe never inflates the #455
# baseline"). So the probe can answer while every counted call fails, and `verdicts=0` is the only
# line that says so. A gate that read (a) and stopped would pass the very trial that burned the six.
#
# `[hunch] STARTUP SMOKE FAILED` and `[hunch] STARTUP: judge UNAVAILABLE` are immediate failures and
# are printed verbatim with their reason; they are the loud lines #454/#681 added precisely so a
# dead judge is not silent.
#
# WHAT IT DOES NOT PROVE.
#   * It activates the judge; it is NOT an A/B result and does not say any switch helps.
#   * It does not prove the MODEL answers, or that a trial scores — only that the judge transport in
#     that container resolves, spawns and returns one calibrated verdict.
#   * It is not the run's judge for the whole block: a judge that dies after the first turn, or on
#     one task's transcript, passes here and still needs `bench/tbench2-adapter/judge_health.py` over
#     the finished trials (`analysis.py` marks those `judge_unavailable`).
#   * It does not use harbor. The mount SHAPE is copied from render_jobs.py and `gate.sh` asserts
#     the two agree, but harbor's own teardown/collection is not exercised.
#
# CHILD STDERR: #815 also adds stderr capture of the library child. **It is not on origin/main yet**
# — `judge_child.rs` still spawns with `.stderr(Stdio::null())` (grep `.stderr(Stdio::null())`), so
# the child's own death message never reaches a sink and there is no `[hunch] child stderr` marker to
# read. Rather than invent one, this gate prints the CONTAINER's stderr tail instead, which is the
# only stderr that survives today, and says so on failure. When the capture lands, the extra witness
# can be read from the same debug log with no change to the mount or spawn path here.
#
# USAGE (on the bench host, before spending a block):
#   bash judge-gate.sh --prefix ~/jack592/prefix-<sha256> \
#       --judge-tree ~/jack592/judge-prefix-661-35A \
#       --judge-config ~/jack592/judge-config-661-35A \
#       --base-url http://172.30.40.9:9510 --model nvidia/DeepSeek-V4.1-Flash-NVFP4
#
#   --platform defaults to linux/arm64 (the bench hardware). Override it with linux/amd64 on an x64
#   host; the container must be able to EXECUTE the mounted binaries or the gate fails for a reason
#   that is not the judge.
#
#   bash judge-gate.sh --self-test     # CI-safe: stub server, stub jack, stub child; no engine needed
#
# CI: `gate.sh` runs `bash judge-gate.sh --self-test` — it needs no container, no prefix, no model
# and no harbor, and it exercises BOTH the pass and the red direction.
#
# PORTABLE TIMER (#818): the bench host is a Mac, which ships no GNU coreutils, so a bare `timeout`
# here died 127 and the gate blamed the judge. The timer is therefore RESOLVED at startup — `timeout`,
# else `gtimeout`, else a portable bash watchdog with coreutils' own contract and exit 124 — and is
# invoked as `$TIMEOUT`. The self-test proves the fallback with coreutils hidden, and proves the
# timer load-bearing with a timerless control. See `resolve_timeout`.
#
# Exit: 0 the judge answered and was counted; 1 the judge verdict failed; 2 usage; 3 a named input
# preflight failed; 4 the container/engine could not run.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

#: The task the in-container run is given. One word in, one word out: this is a reachability probe,
#: and a longer task would make the gate's latency a property of the model rather than the judge.
TINY_TASK='Reply with the single word OK and nothing else.'

#: The container paths, exactly the ones render_jobs.py mounts and arms.BASE_ENV points at.
JACK_BIN_TARGET=/usr/local/bin/jack
SAGE_GUI_TARGET=/usr/local/bin/sage-gui
JACK_LIB_TARGET=/usr/local/lib/jack
JUDGE_TARGET=/opt/jack-judge
JUDGE_CONFIG_TARGET=/opt/jack-config
LESSONS_TARGET=/opt/jack-lessons
#: Where the debug sink lands inside the container. Host-side it is a temp dir this script owns, so
#: the log is readable AFTER the container is gone — the whole point of a separate bind.
OUT_TARGET=/gate-out
LOG_NAME=jack-debug.log

die() { printf '%s: %s\n' "${0##*/}" "$*" >&2; exit 2; }
say() { printf '%s\n' "$*"; }

pfail() { printf 'PREFLIGHT FAIL: %s\n' "$*" >&2; }

# --- the timeout implementation -----------------------------------------------------------------
# `timeout` is GNU coreutils and macOS ships no coreutils (#818). There the gate died with
# `judge-gate.sh: line 296: timeout: command not found`, the in-container run exited 127 and the gate
# printed a GATE FAIL that named nothing about the judge — a false red for a host that only spells it
# differently. The perl shim that got the run through by hand (calls=3 verdicts=2) is the proof the
# gate was fine and the CALL was the bug.
#
# So resolve ONE implementation at startup and invoke it through `$TIMEOUT` everywhere below. The bare
# word `timeout` is the first CANDIDATE, not the contract.
#
# The fallback is a script and not a shell function because the call site is
# `"$TIMEOUT" -k 10 SECS engine …` — one shape for all three, and a command word is what that shape
# can invoke. It honours coreutils' own contract: SIGTERM at the budget, SIGKILL `-k` seconds later,
# exit 124 when the timer fired, the child's own status otherwise. The 124 handling at the call site
# and in the self-test is therefore untouched by whichever implementation is chosen.
#
# The self-test drives the fallback the way the bench host hits it: by running the gate under a PATH
# that carries neither binary, so the fallback is reached because `timeout` is ABSENT rather than
# because a variable said so. JUDGE_GATE_NO_COREUTILS_TIMEOUT=1 does the same by name and is the
# belt-and-braces form, for a host whose PATH cannot be trimmed. JUDGE_GATE_TIMEOUT_BROKEN=1 installs
# a fallback with NO timer, so the timeout case must go red — a fallback only ever seen to pass is a
# claim, and this is what proves the 124 comes from the timer rather than from the engine.
TIMEOUT=""
TIMEOUT_DIR=""

resolve_timeout() {
  local cand
  if [ -z "${JUDGE_GATE_NO_COREUTILS_TIMEOUT:-}" ]; then
    for cand in timeout gtimeout; do
      if command -v "$cand" >/dev/null 2>&1; then
        TIMEOUT="$(command -v "$cand")"
        say "   timeout implementation: $cand ($TIMEOUT)"
        return 0
      fi
    done
  fi
  TIMEOUT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/judge-gate-timeout.XXXXXX")" || return 1
  TIMEOUT="$TIMEOUT_DIR/timeout"
  if [ -n "${JUDGE_GATE_TIMEOUT_BROKEN:-}" ]; then
    # The negative control: the right interface, no timer at all.
    printf '#!/usr/bin/env bash\n[ "${1:-}" = "-k" ] && shift 2\nshift\nexec "$@"\n' >"$TIMEOUT"
    chmod +x "$TIMEOUT"
    say "   timeout implementation: BROKEN fallback (no timer; JUDGE_GATE_TIMEOUT_BROKEN)"
    return 0
  fi
  cat >"$TIMEOUT" <<'SHTIMEOUT'
#!/usr/bin/env bash
# Portable stand-in for coreutils `timeout` on hosts without coreutils (macOS — #818).
# Usage: timeout [-k KILL_AFTER] SECS CMD [ARG...]. SIGTERM at SECS, SIGKILL KILL_AFTER seconds
# later, 124 if the timer fired, the child's own status otherwise. Deliberately bash-3.2-safe: the
# bench host's /bin/bash is 3.2, so no `wait -n`, no associative arrays, integer seconds only.
set -u
kill_after=0
if [ "${1:-}" = "-k" ]; then kill_after="${2:-0}"; shift 2 || exit 125; fi
secs="${1:-}"
[ -n "$secs" ] || { echo "judge-gate timeout: usage: timeout [-k N] SECS CMD..." >&2; exit 125; }
shift
[ $# -gt 0 ] || { echo "judge-gate timeout: no command given" >&2; exit 125; }

# A FLAG FILE and not $?, because a TERM'd child also exits 128+15 and a 143 read back as "it timed
# out" is a different code from the 124 the call site and the self-test handle. mktemp CREATES the
# file, so it is removed after: existence is the flag, and a leftover path would mark every run as a
# timeout.
fired="$(mktemp "${TMPDIR:-/tmp}/judge-gate-fired.XXXXXX")" || exit 125
rm -f "$fired"

"$@" &
pid=$!
(
  sleep "$secs"
  : >"$fired"
  kill -TERM "$pid" 2>/dev/null
  [ "$kill_after" -gt 0 ] && { sleep "$kill_after"; kill -KILL "$pid" 2>/dev/null; }
) &
watcher=$!

rc=0
wait "$pid" || rc=$?
kill "$watcher" 2>/dev/null
wait "$watcher" 2>/dev/null
timed_out=0
[ -e "$fired" ] && timed_out=1
rm -f "$fired"
[ "$timed_out" -eq 1 ] && exit 124
exit "$rc"
SHTIMEOUT
  chmod +x "$TIMEOUT" || return 1
  say "   timeout implementation: portable fallback (bash watchdog; no coreutils timeout found)"
  return 0
}

#: Cleanup targets. SCRIPT-level and pre-initialised, because an EXIT trap that reads a `main` local
#: reads it AFTER the function is gone (which under `set -u` is "unbound variable", not empty).
#: `WORK` is the scratch the run writes into, `CONTAINER` the container to remove.
WORK=""
CONTAINER=""
ENGINE=""
cleanup() {
  [ -n "$WORK" ] && rm -rf "$WORK"
  [ -n "$CONTAINER" ] && [ -n "$ENGINE" ] &&
    "$ENGINE" rm -f "$CONTAINER" >/dev/null 2>&1
  [ -n "$TIMEOUT_DIR" ] && rm -rf "$TIMEOUT_DIR"
  return 0
}

#: The self-test's own cleanup: the stub server first (it outlives the case loop otherwise, holding
#: the port), then its scratch.
STUB_PID=""
STUB_DIR=""
st_cleanup() {
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null
  [ -n "$STUB_DIR" ] && rm -rf "$STUB_DIR"
  return 0
}

# --- the verdict engine -------------------------------------------------------------------------
# Reads ONE debug log and decides. Kept separate from the container path so `--self-test` runs the
# same code the live run does — a gate whose assertion engine is only reachable with a container is
# a gate only ever seen to pass or only ever run by hand.
#
# Arguments: <log> <child-exit-code>
# Prints one `ok`/`FAIL` line per condition, then a verdict line; exits 1 on any failure.
verdict() {
  local log="$1" child_rc="$2"
  python3 - "$log" "$child_rc" <<'PYVERDICT'
import re
import sys
from pathlib import Path

log_path, child_rc = sys.argv[1], sys.argv[2]
# The markers, copied verbatim from crates/jack-dynmem/src/thread_judge.rs (the emit sites at
# `startup_smoke` and `judge_counters_line`, and the #681 resolve-site line). Substring matches, not
# whole lines: the numbers and the ms suffix are a property of the run, not of the mechanism.
ALIVE = "startup smoke: judge AVAILABLE"
FAILED = "STARTUP SMOKE FAILED"
UNAVAILABLE = "STARTUP: judge UNAVAILABLE"
COUNTERS = re.compile(r"\[hunch\] judge counters: calls=(\d+) verdicts=(\d+)")

try:
    text = Path(log_path).read_text(errors="replace")
except OSError as err:
    print(f"FAIL  the debug sink could not be read: {err}")
    print("VERDICT FAIL")
    raise SystemExit(1)

lines = text.splitlines()
bad = False

# An immediate failure is printed VERBATIM with its reason, before anything else is judged: it is
# the only place the child's own account of why survives (its stderr is nulled in the product).
for line in lines:
    if FAILED in line or UNAVAILABLE in line:
        print(f"FAIL  {line.strip()}")
        bad = True

if any(ALIVE in line for line in lines):
    print("ok    the startup smoke reported the judge AVAILABLE")
else:
    print(f"FAIL  no '{ALIVE}' line: the startup probe never answered")
    bad = True

# The counters are the authority, and the smoke's own answer does NOT satisfy this: the probe runs
# outside the counting wrapper, so `verdicts` counts real session calls only.
seen, calls, verdicts = 0, 0, 0
for line in lines:
    match = COUNTERS.search(line)
    if match:
        seen += 1
        calls += int(match.group(1))
        verdicts += int(match.group(2))
if not seen:
    print("FAIL  no '[hunch] judge counters:' line: the session never reached the judge")
    bad = True
elif verdicts < 1:
    print(f"FAIL  the judge was called {calls} time(s) and produced NO verdict "
          f"(calls={calls} verdicts=0)")
    bad = True
else:
    print(f"ok    a real verdict was recorded (calls={calls} verdicts={verdicts})")

if child_rc == "0":
    print("ok    the in-container run exited 0")
else:
    print(f"FAIL  the in-container run exited {child_rc}")
    bad = True

print("VERDICT FAIL" if bad else "VERDICT PASS")
raise SystemExit(1 if bad else 0)
PYVERDICT
}

# --- preflight ----------------------------------------------------------------------------------
# Every input is checked by name on the HOST, so an un-installed prefix or a typo'd path fails with
# a reason instead of a container error twenty seconds later (`docker: ... no such file or
# directory`, which reads as an engine bug).
preflight() {
  local prefix="$1" judge_tree="$2" judge_config="$3" lessons="$4" base_url="$5" model="$6"
  local bad=0
  [ -d "$prefix" ] || { pfail "--prefix: no directory at $prefix"; bad=1; }
  for rel in bin/jack bin/sage-gui lib/jack; do
    [ -e "$prefix/$rel" ] || {
      pfail "--prefix: $prefix has no $rel — not an installed bundle. Run install_bench_prefix.sh first"
      bad=1
    }
  done
  [ -x "$prefix/bin/jack" ] || { pfail "--prefix: $prefix/bin/jack is not executable"; bad=1; }
  [ -d "$judge_tree" ] || { pfail "--judge-tree: no directory at $judge_tree"; bad=1; }
  if [ -d "$judge_tree" ] && [ ! -e "$judge_tree/bin/jack-hunch" ]; then
    pfail "--judge-tree: $judge_tree has no bin/jack-hunch (the child the library mode spawns)"
    bad=1
  fi
  [ -d "$judge_config" ] || { pfail "--judge-config: no directory at $judge_config"; bad=1; }
  if [ -d "$judge_config" ] && [ ! -e "$judge_config/judge-managed.json" ]; then
    # Not fatal to the MOUNT, fatal to the claim: the #224 trap is that an env-only library
    # configuration degrades to a single-token mode silently.
    pfail "--judge-config: $judge_config has no judge-managed.json (the #224 trap)"
    bad=1
  fi
  if [ -n "$lessons" ] && [ ! -d "$lessons" ]; then
    pfail "--lessons: no directory at $lessons"; bad=1
  fi
  [ -n "$base_url" ] || { pfail "--base-url: empty"; bad=1; }
  [ -n "$model" ] || { pfail "--model: empty"; bad=1; }
  return "$bad"
}

# --- the container run --------------------------------------------------------------------------
# ONE container, `--rm`, and the mounts render_jobs.py renders. Read-only on everything the job
# mounts read-only; writable ONLY on the judge config (a state dir, as in the job) and on the scratch
# the run writes.
run_container() {
  local engine="$1" image="$2" platform="$3" network="$4" prefix="$5" judge_tree="$6"
  local judge_config="$7" lessons="$8" base_url="$9" model="${10}" out="${11}" timeout="${12}"
  local name="judge-gate-$$-$RANDOM"
  CONTAINER="$name"
  ENGINE="$engine"

  local -a argv=(
    run --rm --name "$name" --platform "$platform"
    -v "$prefix/bin/jack:$JACK_BIN_TARGET:ro"
    -v "$prefix/bin/sage-gui:$SAGE_GUI_TARGET:ro"
    -v "$prefix/lib/jack:$JACK_LIB_TARGET:ro"
    -v "$judge_tree:$JUDGE_TARGET:ro"
    -v "$judge_config:$JUDGE_CONFIG_TARGET"
    -v "$out:$OUT_TARGET"
    # The base env's three library-judge keys, plus the two the adapter supplies. `JACK_PROVIDER`
    # is not cosmetic: without it jack sends its default wire and an OpenAI-compatible endpoint
    # answers 401, which would fail the gate for the provider rather than the judge.
    -e JACK_JUDGE_MODE=library
    -e "JACK_JUDGE_CHILD=$JUDGE_TARGET/bin/jack-hunch"
    -e "JACK_JUDGE_MANAGED_CONFIG=$JUDGE_CONFIG_TARGET/judge-managed.json"
    -e "JACK_BASE_URL=$base_url"
    -e "JACK_MODEL=$model"
    -e JACK_PROVIDER=openai-compat
    # The child writes into HOME and needs a writable cwd; neither is a mount, both are scratch.
    -e HOME=/tmp -e TMPDIR=/tmp
    --workdir /tmp
  )
  # The lessons tree is optional here (the judge does not read it) but mounted when given, so the
  # container the gate builds is the container the job builds, not a subset a reader has to trust.
  if [ -n "$lessons" ]; then
    argv+=(-v "$lessons:$LESSONS_TARGET:ro")
  fi
  if [ -n "$network" ]; then
    argv+=(--network "$network")
  fi
  if [ -n "${JACK_API_KEY:-}" ]; then
    argv+=(-e "JACK_API_KEY=$JACK_API_KEY")
  fi

  # The run is a `sh -c` rather than a bare argv because `--trust-workspace` is TERMINAL: it records
  # the cwd and returns from main (crates/jack-cli/src/main.rs, the `cli.trust_workspace` branch,
  # `return ExitCode::SUCCESS`) BEFORE any provider is built or the debug sink is opened. As a flag
  # on this same command it trusts the scratch and runs no turn, so the gate would find no log and
  # blame the judge for a trust step that actually worked.
  #
  # So trust first, then run -- exactly as the job does it (bench/tbench2-adapter/jack_agent.py,
  # `build_run_command`). `|| true` because re-trusting an already-trusted directory must not abort
  # the run; `exec` so `timeout`'s TERM lands on jack rather than on the wrapper shell. The task is
  # passed as `$1` (with `gate` as `$0`) so it is never word-split.
  #
  # NO `--` between `gate` and the task: `sh -c` does not consume it, so it lands in `$1` and the
  # task shifts to `$2`. That shipped-once bug made jack run `--print -- --permission-mode …`, where
  # every flag after the terminator is a POSITIONAL and clap rejects the first one
  # (`error: unknown option 'bypassPermissions'`) — jack never even reached the judge.
  argv+=(
    "$image" sh -c "
      $JACK_BIN_TARGET --trust-workspace >/dev/null 2>&1 || true
      exec $JACK_BIN_TARGET --print \"\$1\" --permission-mode bypassPermissions --max-turns 1 \
        --debug-file $OUT_TARGET/$LOG_NAME
    " gate "$TINY_TASK"
  )

  # `cleanup` removes the container even on a kill; `--rm` only covers a normal exit.
  # stderr is the one child-side account that survives today (see the #815 header note): it is kept
  # in the host-side scratch and printed on failure, never silently dropped.
  "$TIMEOUT" -k 10 "$timeout" "$engine" "${argv[@]}" >"$out/stdout.txt" 2>"$out/stderr.txt"
  local rc=$?
  return "$rc"
}

usage() {
  sed -n '/^# USAGE/,/^# Exit:/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

main() {
  local prefix="" judge_tree="" judge_config="" lessons="" base_url="" model=""
  local platform="linux/arm64" image="debian:bookworm-slim" network="" engine=""
  local timeout=180 keep=0

  while [ $# -gt 0 ]; do
    case "$1" in
      --prefix)       prefix="${2:-}"; shift 2 || die "--prefix needs a directory" ;;
      --judge-tree)   judge_tree="${2:-}"; shift 2 || die "--judge-tree needs a directory" ;;
      --judge-config) judge_config="${2:-}"; shift 2 || die "--judge-config needs a directory" ;;
      --lessons)      lessons="${2:-}"; shift 2 || die "--lessons needs a directory" ;;
      --base-url)     base_url="${2:-}"; shift 2 || die "--base-url needs a URL" ;;
      --model)        model="${2:-}"; shift 2 || die "--model needs a model id" ;;
      --platform)     platform="${2:-}"; shift 2 || die "--platform needs a value" ;;
      --image)        image="${2:-}"; shift 2 || die "--image needs an image" ;;
      --network)      network="${2:-}"; shift 2 || die "--network needs a value" ;;
      --engine)       engine="${2:-}"; shift 2 || die "--engine needs a path" ;;
      --timeout)      timeout="${2:-}"; shift 2 || die "--timeout needs seconds" ;;
      --keep)         keep=1; shift ;;
      -h|--help)      usage; exit 0 ;;
      *)              die "unknown argument '$1' (try --help)" ;;
    esac
  done

  case "$platform" in
    */*) : ;;
    *) die "--platform must be os/arch, e.g. linux/arm64 (got '$platform')" ;;
  esac

  say "== preflight (host)"
  if ! preflight "$prefix" "$judge_tree" "$judge_config" "$lessons" "$base_url" "$model"; then
    echo
    echo "GATE FAIL: an input is missing (see above); no container was started."
    exit 3
  fi
  say "   all inputs present"

  if [ -z "$engine" ]; then
    engine="${CONTAINER_ENGINE:-${DOCKER:-docker}}"
  fi
  case "$engine" in
    */*) [ -x "$engine" ] || { echo "GATE FAIL: engine '$engine' is not executable" >&2; exit 3; } ;;
    *)   command -v "$engine" >/dev/null 2>&1 || {
           echo "GATE FAIL: no container engine '$engine' on PATH (set CONTAINER_ENGINE/DOCKER)" >&2
           exit 3
         } ;;
  esac

  WORK="$(mktemp -d "${TMPDIR:-/tmp}/judge-gate.XXXXXX")" || die "mktemp failed"
  local out="$WORK"
  # One EXIT trap for both the scratch and the container, on script-level state so it survives
  # `main` returning (see `cleanup`).
  trap cleanup EXIT

  # After the trap, so the fallback's own scratch is cleaned up with the rest.
  if ! resolve_timeout; then
    echo "GATE FAIL: no usable timeout implementation and the fallback could not be written" >&2
    exit 4
  fi

  say
  say "== one throwaway container ($engine, $platform, $image) with the job's mounts"
  say "   run: jack --print … --debug-file $OUT_TARGET/$LOG_NAME"
  local rc=0
  run_container "$engine" "$image" "$platform" "$network" "$prefix" "$judge_tree" \
    "$judge_config" "$lessons" "$base_url" "$model" "$out" "$timeout"
  rc=$?

  say "   in-container exit: $rc"

  local log="$out/$LOG_NAME"
  local stderr_tail="$out/stderr.txt"
  # The container's stderr is the only child-side account that survives today (see the header note
  # on #815's not-yet-landed stderr capture), so it is kept and shown on failure.
  if [ -s "$stderr_tail" ]; then
    say "   container stderr: $(wc -l <"$stderr_tail") line(s)"
  fi

  # Engine-side failures are NOT the judge's answer, and must not be reported as one: a verdict read
  # off a container that never started finds no log and reds the judge for an engine problem. `124`
  # is `timeout`'s own code, `125` is the engine failing to run the container at all (no such image,
  # daemon down, a bad mount source). Exit 4, as the contract above says.
  case "$rc" in
    124|125)
      say
      say "-- last stderr lines (the ENGINE's account) --"
      if [ -s "$stderr_tail" ]; then tail -n 30 "$stderr_tail"; else say "(nothing on stderr)"; fi
      say
      if [ "$rc" -eq 124 ]; then
        say "GATE FAIL: the container run timed out after ${timeout}s (exit 124)."
      else
        say "GATE FAIL: the engine could not run the container (exit 125)."
      fi
      say "This says nothing about the judge yet — it never ran. Fix the engine/image/inputs."
      exit 4
      ;;
  esac

  say
  say "== verdict (from $log)"
  local vrc=0
  verdict "$log" "$rc" || vrc=$?

  if [ "$vrc" -ne 0 ]; then
    say
    if [ -s "$stderr_tail" ]; then
      say "-- last stderr lines (the run's own account) --"
      tail -n 30 "$stderr_tail"
    else
      say "-- no stderr was captured (nothing on it) --"
    fi
    if [ -s "$log" ]; then
      say "-- last debug-sink lines --"
      tail -n 15 "$log"
    fi
    say
    say "GATE FAIL: the judge is not usable from inside a container with this job's mounts."
    say "This run would have scored the arm WITHOUT a judge. Fix this before spending a block."
    if [ "$keep" -eq 1 ]; then
      keepdir="$(mktemp -d "${TMPDIR:-/tmp}/judge-gate-keep.XXXXXX")"
      cp -a "$out/." "$keepdir/" 2>/dev/null || true
      say "kept: $keepdir"
    fi
    exit 1
  fi

  say
  say "GATE PASS: the judge answered inside the container AND a real verdict was counted."
  say "ACTIVATION ONLY — this is not an A/B result."
  exit 0
}

# --- self-test ----------------------------------------------------------------------------------
# CI-safe: no container engine, no prefix on disk, no model, no network beyond loopback.
#
# It builds stub inputs shaped like a real install, a fake `$engine` that maps the container paths
# back onto the host, a stub `jack` that spawns a stub judge child, and a stub HTTP endpoint that
# answers one valid judge-shaped verdict. Then it runs the REAL script body against them — the same
# preflight, the same mounts, the same verdict engine — and requires a green case AND red controls.
#
# The cases are driven by a file the stub child reads:
#   smoke=ok|fail   what the stub jack writes for the startup smoke
#   verdicts=N      what it counts as verdicts
#   stderr=...      what it writes to stderr (as the dead child of the report did)
#   rc=N            what the in-container run exits with
self_test() {
  local tmp; tmp="$(mktemp -d "${TMPDIR:-/tmp}/judge-gate-selftest.XXXXXX")" || die "mktemp failed"
  local fails=0 spid=""
  # Also on a script-level for the same reason as `cleanup`: the stub server must die even if the
  # case loop exits early.
  STUB_PID=""
  STUB_DIR="$tmp"
  trap st_cleanup EXIT
  local fails=0
  ok()   { printf 'ok    %s\n' "$*"; }
  bad()  { printf 'FAIL  %s\n' "$*"; fails=$((fails + 1)); }

  # --- the stub endpoint. The body is the JUDGE's shape, not a generic completion: a one-token
  # `structured_outputs` choice over a short text, exactly as ops/judge-alive-smoke.sh sends it and
  # as the `one_token` mode does. A "say a word" endpoint would answer where a real verdict cannot.
  cat >"$tmp/stub_server.py" <<'PYSERVER'
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        return

    def _send(self, payload: dict) -> None:
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):  # noqa: N802
        self._send({"object": "list", "data": [{"id": "stub-judge"}]})

    def do_POST(self):  # noqa: N802
        length = int(self.headers.get("Content-Length", 0) or 0)
        body = json.loads(self.rfile.read(length)) if length else {}
        # ONE server runs for every case, so a case signals through the MODEL it asks for rather
        # than through the server's environment: a name containing "nologprob" is a backend that
        # drops logprobs, which is the failure the child has to catch.
        nolog = "nologprob" in str(body.get("model", ""))
        # The judge's own shape, and the LOGPROBS are the load-bearing half: Hunch parses
        # `choices[0].logprobs.content` and raises `backend returned no logprobs` without it
        # (hunch/engine.py, `_parse`). A reply that carries only `message.content` reads as correct
        # and is not -- which is how this stub stood green over a wire the real child rejects.
        # `one_token` takes the FIRST token, so the answer is first and is the allowed label "Y".
        # `finish_reason=length` because a one-token cap truncates.
        choice = {
            "index": 0,
            "message": {"role": "assistant", "content": "Y"},
            "finish_reason": "length",
        }
        if not nolog:
            choice["logprobs"] = {"content": [{
                "token": "Y",
                "logprob": -0.02,
                "top_logprobs": [
                    {"token": "Y", "logprob": -0.02},
                    {"token": "N", "logprob": -4.02},
                ],
            }]}
        self._send({
            "id": "chatcmpl-stub",
            "object": "chat.completion",
            "model": body.get("model", "stub-judge"),
            "choices": [choice],
            "usage": {"prompt_tokens": 40, "completion_tokens": 1, "total_tokens": 41},
        })


server = ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler)
server.daemon_threads = True
server.serve_forever()
PYSERVER

  local port
  port="$(python3 -c 'import socket
s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
  python3 "$tmp/stub_server.py" "$port" &
  STUB_PID=$!
  # Poll rather than sleep: the port has to be LISTENING before the stub child dials it.
  local i=0
  until curl -sf "http://127.0.0.1:$port/v1/models" >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -gt 100 ] && { bad "the stub endpoint never came up"; exit 1; }
    sleep 0.05
  done
  ok "stub endpoint listening on 127.0.0.1:$port"

  # --- stub inputs, shaped like a real installed prefix and judge tree (gate.sh's stub is the
  # same shape; a prefix without bin/jack is a different, refused thing).
  local prefix="$tmp/prefix" judge="$tmp/judge" jcfg="$tmp/judge-config"
  mkdir -p "$prefix/bin" "$prefix/lib/jack" "$judge/bin" "$jcfg"
  : >"$prefix/lib/jack/hunch.pyz"; : >"$judge/bin/jack-hunch"
  printf '{"model":"stub-judge"}\n' >"$jcfg/judge-managed.json"
  printf '#!/bin/sh\nexit 0\n' >"$prefix/bin/sage-gui"; chmod +x "$prefix/bin/sage-gui"

  # --- the stub child. It REALLY dials the stub endpoint, so the gate's pass case depends on a
  # round-trip and not on a string the stub printed.
  cat >"$tmp/stub_child.py" <<'PYCHILD'
#!/usr/bin/env python3
import json
import os
import sys
import urllib.request

case = {}
path = os.environ["STUB_CASE"]
for line in open(path).read().splitlines():
    if "=" in line:
        key, _, value = line.partition("=")
        case[key] = value

# The child's contract: one JSON request on stdin, a verdict on stdout. Exit without answering is
# how a dead child looks (the transport's read sees EOF), and what `smoke=fail` reproduces.
sys.stdin.read()
if case.get("child_dead") == "1":
    sys.stderr.write("hunch: could not open the managed config\n")
    raise SystemExit(1)

body = {
    # The case's model, so a case can select a different stub backend. The server keys its
    # behaviour off this name; the real child takes it from JACK_JUDGE_MODEL.
    "model": case.get("model", "stub-judge"),
    "messages": [{"role": "user", "content": "answerable? Y or N"}],
    "max_tokens": 1,
    "temperature": 0,
    "structured_outputs": {"choice": ["Y", "N"]},
    # Both are on the real request whenever the backend is treated as constrained
    # (hunch/engine.py, `_request`), and the answer is parsed off `top_logprobs`.
    "logprobs": True,
    "top_logprobs": 2,
    "chat_template_kwargs": {"enable_thinking": False},
}
req = urllib.request.Request(
    os.environ["JACK_BASE_URL"].rstrip("/") + "/chat/completions",
    data=json.dumps(body).encode(),
    headers={"Content-Type": "application/json"},
)
with urllib.request.urlopen(req, timeout=10) as resp:
    reply = json.loads(resp.read())

# Read the verdict the way Hunch does (`_parse`, one_token mode): the FIRST token's label, off the
# logprobs. Reading `message.content` instead is what a stub normally does, and it hides the case
# where the endpoint sends no logprobs at all -- so this raises exactly as the real engine does.
toks = reply["choices"][0].get("logprobs", {}).get("content") or []
if not toks:
    sys.stderr.write("hunch: backend returned no logprobs\n")
    raise SystemExit(1)
answer = str(toks[0]["token"]).strip()
print(json.dumps({"smoke": {"answer": answer}}))
PYCHILD
  # The child the mount exposes. It has to be THIS file: the tree was created empty above, and an
  # empty `bin/jack-hunch` would exec-fail in the stub exactly as a missing one does for real.
  cp "$tmp/stub_child.py" "$judge/bin/jack-hunch"
  chmod +x "$judge/bin/jack-hunch"

  # --- the stub jack. It does the TWO things the gate reads: writes the startup smoke's verdict to
  # the sink, then the counters line — in the product's own order, so the counters can be zeroed
  # while the smoke still passes (the exact hole the real gate must not fall into).
  cat >"$prefix/bin/jack" <<'PYJACK'
#!/usr/bin/env python3
import json
import os
import subprocess
import sys

case = dict(
    line.partition("=")[::2] for line in open(os.environ["STUB_CASE"]).read().splitlines() if "=" in line
)
sink = None
argv = sys.argv[1:]
for i, arg in enumerate(argv):
    if arg == "--debug-file":
        sink = argv[i + 1]

def emit(text):
    with open(sink, "a") as fh:
        fh.write(text + "\n")

# The real binary's TRUST branch, which `--trust-workspace` makes TERMINAL: it records the cwd and
# returns from main before any provider is built (crates/jack-cli/src/main.rs, `cli.trust_workspace`
# -> `return ExitCode::SUCCESS`). Modelled here because a stub that ignored the flag passes whether
# the gate trusts in a separate command or bolts the flag onto the run -- and bolting it on runs no
# turn at all. The record is the cwd itself, so it is per-run, like a fresh container.
record = os.environ["JACK_TRUST_RECORD"]

if "--trust-workspace" in argv:
    open(record, "w").write(os.getcwd() + "\n")
    print("jack: trusted " + os.getcwd())
    raise SystemExit(0)

if not os.path.exists(record):
    # The refusal the untrusted `-p` run really gives, verbatim in shape.
    sys.stderr.write("jack: this directory is not recorded as trusted: " + os.getcwd() + "\n"
                     "jack: refusing to start a session here\n")
    raise SystemExit(1)

# The ARGV SHAPE, modelled because the task travels through `sh -c` and a stray `--` is easy to
# leave in. clap treats everything after `--` as POSITIONAL, so `--print -- --permission-mode …`
# hands jack the literal string "--permission-mode" as the prompt and then rejects the next flag
# ("error: unknown option"). The stub has to reproduce that or the shape is untested.
if "--" in argv:
    for arg in argv[argv.index("--") + 1:]:
        if arg.startswith("-"):
            sys.stderr.write(f"error: unknown option '{arg.lstrip('-')}'\n")
            raise SystemExit(2)

# `--print` must carry a prompt, and every option the gate passes must reach us intact.
if "--print" in argv:
    prompt = argv[argv.index("--print") + 1:]
    prompt = [tok for tok in prompt if not tok.startswith("-") and tok != ""]
    if not prompt:
        sys.stderr.write("error: --print needs a prompt\n")
        raise SystemExit(2)
for required in ("--permission-mode", "--max-turns", "--debug-file"):
    if required not in argv:
        sys.stderr.write(f"error: the gate did not pass {required}\n")
        raise SystemExit(2)
if sink is None:
    sys.stderr.write("error: no --debug-file value\n")
    raise SystemExit(2)


rc = 0
alive = case.get("smoke", "ok") == "ok"
if alive:
    proc = subprocess.run([os.environ["JACK_JUDGE_CHILD"]], text=True,
                          capture_output=True, check=False)
    if proc.returncode != 0 or not proc.stdout.strip():
        sys.stderr.write(proc.stderr or "the child answered nothing\n")
        alive = False

if alive:
    emit("[hunch] startup smoke: judge AVAILABLE (one round-trip, 412 ms)")
else:
    emit("[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE — the startup smoke asked one known "
         "yes/no and got no calibrated verdict within 8000 ms")

verdicts = int(case.get("verdicts", "1"))
emit(f"[hunch] judge counters: calls={max(verdicts, 1)} verdicts={verdicts}")

if case.get("stderr"):
    sys.stderr.write(case["stderr"].replace("\\n", "\n") + "\n")
sys.exit(int(case.get("rc", "0")))
PYJACK
  chmod +x "$prefix/bin/jack"

  # --- the fake engine: honours `-v host:container[:ro]` and `-e K=V`, rewrites the container
  # paths in the argv and in the env back to their host paths, and runs the command there. This is
  # what lets the REAL mount/env construction be exercised without a daemon — and a mount the script
  # gets wrong shows up as "no such file" here rather than as a mystery on the bench host.
  cat >"$tmp/fake-engine" <<'PYENGINE'
#!/usr/bin/env python3
import os
import subprocess
import sys

argv = sys.argv[1:]
# `rm -f <name>` is what the EXIT trap calls; there is no daemon here, so it is a no-op that must
# still exit 0 or the trap would look like a failure.
if argv and argv[0] == "rm":
    raise SystemExit(0)
assert argv[0] == "run", f"expected 'run', got {argv[0]!r}"
rest = argv[1:]

# A forced engine exit, so the gate's 124/125 handling is drivable without a real daemon. Read from
# the CASE (the engine inherits the gate's environment), not from a flag: the engine has no flags of
# its own. 124 is the timeout expiring, so that case SLEEPS and lets `timeout` kill it.
case = dict(
    line.partition("=")[::2]
    for line in open(os.environ["STUB_CASE"]).read().splitlines() if "=" in line
)
forced = case.get("engine_rc")
if forced:
    if forced == "124":
        import time
        time.sleep(60)
    raise SystemExit(int(forced))
# A HANG that finally exits 99, so "was there a timer AT ALL?" is answerable. `engine_rc=124` cannot
# answer it: that engine exits 124 by itself, so a timerless implementation looks identical after the
# full sleep. Here a timer kills the run at the budget (124); without one the sleep finishes and the
# run exits 99, which the gate scores as a verdict failure.
if case.get("engine_hang"):
    import time
    time.sleep(10)
    raise SystemExit(99)
mounts, env = [], dict(os.environ)
i, cmd = 0, None
takes_value = {"--name", "--platform", "--workdir", "--network", "--image"}
flags = {"--rm"}
while i < len(rest):
    arg = rest[i]
    if arg in ("-v", "--volume"):
        host, _, spec = rest[i + 1].partition(":")
        container = spec.split(":")[0]
        mounts.append((container, host))
        i += 2
    elif arg in ("-e", "--env"):
        key, _, value = rest[i + 1].partition("=")
        env[key] = value
        i += 2
    elif arg in takes_value:
        i += 2
    elif arg in flags:
        i += 1
    else:
        # The first bare token is the IMAGE; everything after it is the command.
        cmd = rest[i + 1:]
        break

# Longest container prefix first, so /opt/jack-judge beats /opt.
mounts.sort(key=lambda pair: -len(pair[0]))

def rewrite(value):
    # SUBSTRING replacement, not a whole-token match: the real command is now a `sh -c` script that
    # carries mount paths INSIDE one token. Longest container prefix already comes first, so
    # /opt/jack-judge is rewritten before the /opt that also prefixes it.
    for container, host in mounts:
        base = container.rstrip("/")
        value = value.replace(base + "/", host + "/").replace(container, host)
    return value

if cmd is not None:
    cmd = [rewrite(token) for token in cmd]
env = {key: rewrite(value) for key, value in env.items()}
sys.exit(subprocess.run(cmd, env=env, cwd=os.environ.get("TMPDIR", "/tmp")).returncode)
PYENGINE
  chmod +x "$tmp/fake-engine"

  # The `rm -f` the trap calls: the fake engine has no daemon, so it is a no-op that must still
  # exit 0 or the trap would look like a failure.
  printf '#!/bin/sh\nexit 0\n' >"$tmp/fake-rm"; chmod +x "$tmp/fake-rm"

  # --- a PATH carrying NEITHER `timeout` nor `gtimeout`: the arm64 bench host's reality, and what
  # the #818 cases below run under. A bin dir of symlinks to just the tools a run needs, so the
  # fallback is reached because the binary is ABSENT and not because a variable said so. `bash` and
  # `python3` must be here: the gate is spawned as `bash …` and every stub is `#!/usr/bin/env python3`,
  # both of which resolve through PATH. `mktemp` and `sleep` are what the fallback itself needs.
  local nobin="$tmp/nobin"
  mkdir -p "$nobin"
  local tool toolpath
  for tool in bash sh env dirname basename python3 mktemp sleep rm cat cp mv tail head wc grep \
              sed ln mkdir chmod touch true false; do
    toolpath="$(command -v "$tool" 2>/dev/null)" || continue
    ln -sf "$toolpath" "$nobin/$tool"
  done
  if [ ! -e "$nobin/timeout" ] && [ ! -e "$nobin/gtimeout" ] && [ -x "$nobin/bash" ]; then
    ok "the fallback PATH carries neither timeout nor gtimeout"
  else
    bad "the fallback PATH still carries a coreutils timeout, or has no bash"
  fi

  local casefile="$tmp/case"
  # Where the stub jack records trust. Absent at the start of every case: the container is fresh, so
  # a run must trust its own scratch before jack will start — that is the control for the bug where
  # `--trust-workspace` was bolted onto the run and exited without ever running a turn.
  export JACK_TRUST_RECORD="$tmp/trust-record"
  # run_case <label> <want-rc> <case-lines...> — on this host's PATH.
  run_case() { _run_case "$PATH" "$@"; }
  # run_case_nobin <label> <want-rc> <case-lines...> — on a PATH with no timeout/gtimeout, i.e. the
  # bench host. This is what proves the fallback: with no binary to find, resolving one is the only
  # way the case can reach 124 at all.
  run_case_nobin() { _run_case "$nobin" "$@"; }
  _run_case() {
    local rpath="$1"; shift
    local label="$1" want="$2"; shift 2
    printf '%s\n' "$@" >"$casefile"
    local got=0
    # A case line `model=<id>` picks the stub backend; `timeout=<s>` shortens the run so the 124
    # (timeout) path is reachable without waiting the default; `tmo_impl=broken` installs the
    # fallback with its timer removed, the negative control. It reaches the child only, so the
    # self-test's own environment is untouched. The fallback itself needs no switch: the #818 cases
    # run under a PATH that simply has no `timeout`/`gtimeout` (run_case_nobin).
    local model="stub-judge" tmo=180 tmoimpl=""
    local line
    while read -r line; do
      case "$line" in
        model=*)           model="${line#model=}" ;;
        timeout=*)         tmo="${line#timeout=}" ;;
        tmo_impl=broken)   tmoimpl="JUDGE_GATE_TIMEOUT_BROKEN=1" ;;
      esac
    done <"$casefile"
    rm -f "$JACK_TRUST_RECORD"
    # shellcheck disable=SC2086  # tmoimpl is deliberately a LIST of assignments, unquoted
    env PATH="$rpath" $tmoimpl STUB_CASE="$casefile" JACK_API_KEY=[REDACTED] \
      bash "$here/judge-gate.sh" \
        --engine "$tmp/fake-engine" --image stub \
        --prefix "$prefix" --judge-tree "$judge" --judge-config "$jcfg" \
        --base-url "http://127.0.0.1:$port/v1" --model "$model" --platform linux/amd64 \
        --timeout "$tmo" \
      >"$tmp/$label.out" 2>&1 || got=$?
    printf '%s: exit %s (want %s)\n' "$label" "$got" "$want"
    if [ "$got" = "$want" ]; then ok "$label"; else bad "$label: exit $got, want $want"; sed -n '1,40p' "$tmp/$label.out"; fi
  }

  # 1. GREEN. Smoke line AND a real verdict. If this cannot pass the gate is decoration.
  run_case green 0 "smoke=ok" "verdicts=1"
  grep -q 'a real verdict was recorded' "$tmp/green.out" \
    && ok "green case printed the verdict witness" \
    || bad "green case did not print the verdict witness"
  # The implementation is REPORTED, not just used: which one ran is a property of the host and a
  # silent swap is exactly how the bug stayed invisible. On a host with coreutils it must be the real
  # one; where neither exists the fallback is correct, so this half is conditional.
  if command -v timeout >/dev/null 2>&1; then
    grep -q 'timeout implementation: timeout (' "$tmp/green.out" \
      && ok "coreutils timeout is preferred when the host has it" \
      || bad "the host has timeout but the gate did not use it"
  else
    ok "no coreutils timeout on this host, so the fallback is the expected choice"
  fi

  # 2. RED — the #815 hole itself: the smoke passes (it runs on the inner transport, outside the
  # counting wrapper) and the session then produces NO verdict. A gate that read only the smoke
  # line passes this case; this gate must not.
  run_case smoke-only-ok-verdicts-0 1 "smoke=ok" "verdicts=0"
  grep -q 'produced NO verdict' "$tmp/smoke-only-ok-verdicts-0.out" \
    && ok "the smoke-only pass is rejected, by name" \
    || bad "the smoke-only pass was not rejected for the right reason"

  # 3. RED — a failed smoke, and its reason printed verbatim.
  run_case smoke-failed 1 "smoke=fail" "verdicts=0"
  grep -q 'STARTUP SMOKE FAILED: judge UNAVAILABLE' "$tmp/smoke-failed.out" \
    && ok "the STARTUP SMOKE FAILED line is printed verbatim" \
    || bad "the failed smoke line is not printed verbatim"

  # 4. RED — a live judge but the run itself crashed; the exit code and the stderr tail are
  # printed. This is the child-stderr the product nulls, which the gate recovers host-side.
  run_case child-crash-rc 1 "smoke=ok" "verdicts=1" "rc=7" "stderr=hunch: boom"
  grep -q 'in-container exit: 7' "$tmp/child-crash-rc.out" \
    && ok "the child's exit code is printed" \
    || bad "the child's exit code is not printed"
  grep -q 'hunch: boom' "$tmp/child-crash-rc.out" \
    && ok "the last stderr lines are printed" \
    || bad "the stderr tail is not printed"

  # 4b. RED — the backend answers, but with NO logprobs. This is the fidelity trap: Hunch reads the
  # verdict off `choices[0].logprobs.content` and raises `backend returned no logprobs` without it, so
  # a stub that replied with `message.content` alone would look correct and be exercising a wire the
  # real child rejects. The model name selects the logprob-dropping backend.
  run_case no-logprobs 1 "smoke=ok" "verdicts=1" "model=stub-nologprob"
  grep -q 'backend returned no logprobs' "$tmp/no-logprobs.out" \
    && ok "a reply with no logprobs is refused, and named" \
    || bad "the no-logprobs reply was not refused by name"

  # 4c/4d. RED — the ENGINE failed, so the judge never ran and must not be blamed. 125 is the engine
  # unable to run the container at all; 124 is the run exceeding its timeout. Both exit 4, not 1, and
  # say so; a verdict read off a container that never started would red the judge for an engine fault.
  run_case engine-cannot-run 4 "smoke=ok" "verdicts=1" "engine_rc=125"
  grep -q 'the engine could not run the container' "$tmp/engine-cannot-run.out" \
    && ok "an engine failure (125) is named as an engine failure" \
    || bad "the engine failure was not named"
  grep -q 'never ran' "$tmp/engine-cannot-run.out" \
    && ok "it says the judge never ran, rather than blaming it" \
    || bad "it does not say the judge never ran"

  run_case engine-timeout 4 "smoke=ok" "verdicts=1" "engine_rc=124" "timeout=2"
  grep -q 'timed out after 2s' "$tmp/engine-timeout.out" \
    && ok "a timeout (124) is named, with the budget" \
    || bad "the timeout was not named with its budget"

  # 4e/4f. #818 — the SAME timeout behaviour through the portable fallback, on a PATH with no
  # `timeout` and no `gtimeout`: the macOS bench host's, and the case that would have caught this bug.
  # They hang and finally exit 99 rather than using `engine_rc=124`, because an engine that exits 124
  # by itself looks identical with or without a timer and so cannot prove a timer exists. Here only a
  # live timer yields 124 -> exit 4; a timerless fallback sleeps the full 10s, exits 99, and the gate
  # scores that as a verdict failure (exit 1).
  run_case_nobin fallback-timeout 4 "smoke=ok" "verdicts=1" "engine_hang=1" "timeout=2"
  grep -q 'portable fallback' "$tmp/fallback-timeout.out" \
    && ok "with no timeout/gtimeout on PATH the portable fallback is chosen, and says so" \
    || bad "the fallback was not chosen on a PATH without coreutils"
  grep -q 'timed out after 2s' "$tmp/fallback-timeout.out" \
    && ok "the FALLBACK fired the timer and named the budget (124 through it)" \
    || bad "the fallback did not time the run out"

  # A quiet run through the fallback still passes: one that 124'd everything would satisfy the case
  # above and be useless.
  run_case_nobin fallback-green 0 "smoke=ok" "verdicts=1"
  grep -q 'a real verdict was recorded' "$tmp/fallback-green.out" \
    && ok "a run through the fallback passes unchanged" \
    || bad "the fallback broke a run that should pass"

  # The NEGATIVE CONTROL for the pair above: same hang, same 2s budget, a fallback with NO timer. If
  # they passed for any reason other than the timer, this would pass too — it must not.
  run_case_nobin broken-fallback-timeout 1 "smoke=ok" "verdicts=1" "engine_hang=1" "timeout=2" \
    "tmo_impl=broken"
  grep -q 'timed out after' "$tmp/broken-fallback-timeout.out" \
    && bad "the timerless fallback was named as a timeout, and it must not be" \
    || ok "with no timer the same hang is NOT a timeout, so the timer is load-bearing"
  # 5. RED — preflight, and it must NOT start a container: a prefix without bin/jack is the
  # brainless mount, refused by name (exit 3).
  local bare="$tmp/bare"; mkdir -p "$bare/bin" "$bare/lib/jack"
  local got=0
  bash "$here/judge-gate.sh" --engine "$tmp/fake-engine" --image stub \
    --prefix "$bare" --judge-tree "$judge" --judge-config "$jcfg" \
    --base-url "http://127.0.0.1:$port/v1" --model stub-judge --platform linux/amd64 \
    >"$tmp/preflight.out" 2>&1 || got=$?
  if [ "$got" = 3 ]; then ok "preflight refuses a prefix without bin/jack (exit 3)"
  else bad "preflight: exit $got, want 3"; sed -n '1,20p' "$tmp/preflight.out"; fi
  grep -q 'no bin/jack' "$tmp/preflight.out" \
    && ok "the preflight failure is named" \
    || bad "the preflight failure is not named"

  # 6. RED — an un-installed judge tree (no bin/jack-hunch) is refused by name too.
  local barejudge="$tmp/barejudge"; mkdir -p "$barejudge"
  got=0
  bash "$here/judge-gate.sh" --engine "$tmp/fake-engine" --image stub \
    --prefix "$prefix" --judge-tree "$barejudge" --judge-config "$jcfg" \
    --base-url "http://127.0.0.1:$port/v1" --model stub-judge --platform linux/amd64 \
    >"$tmp/preflight-judge.out" 2>&1 || got=$?
  if [ "$got" = 3 ]; then ok "preflight refuses a judge tree without the child (exit 3)"
  else bad "preflight judge tree: exit $got, want 3"; fi

  # 7. RED — the mount list is the JOB's, target AND read-only flag. A mount dropped from
  # render_jobs.py and not from here would make the gate pass against a container the run never has,
  # so the two are asserted equal. The FLAG is compared too: `read_only` is the half a bare
  # "is the string present" check cannot see, and the prefix and the judge tree are mounted `:ro`
  # precisely so a gate run cannot mutate the artifact the block is about to spend. A flipped flag
  # leaves every target present and the gate mounted a different container.
  if python3 - "$here" <<'PYMOUNTS'
import re
import sys
from pathlib import Path

sys.path.insert(0, sys.argv[1])
import render_jobs  # noqa: E402

# target -> is it read-only, exactly as render_jobs.py renders it.
want = {target: True for _, target in render_jobs.PREFIX_MOUNTS}
want[render_jobs.JUDGE_MOUNT_TARGET] = True
want[render_jobs.JUDGE_CONFIG_MOUNT_TARGET] = False  # a state dir the child rewrites
want[render_jobs.LESSONS_MOUNT_TARGET] = True

script = (Path(sys.argv[1]) / "judge-gate.sh").read_text()

# The mount targets are shell constants in the script, not literals on the `-v` lines, so resolve
# a `$NAME` back to its assigned value before comparing. A constant that is MISSING from the script
# stays unresolved and so cannot match a target -- an absence still reds.
consts = dict(re.findall(r"^([A-Z_]+)=(/\S*)\s*$", script, re.M))


def resolve(token: str) -> str:
    return consts.get(token[1:], token) if token.startswith("$") else token


# `-v "<src>:<target>[:ro]"`, parsed from the RIGHT: the source may itself contain a colon.
# The gate's own scratch mount (/gate-out) is extra and is skipped.
got, sourced = {}, {}
for match in re.finditer(r'-v "([^"]*)"', script):
    spec = match.group(1)
    ro = spec.endswith(":ro")
    if ro:
        spec = spec[: -len(":ro")]
    src, _, target = spec.rpartition(":")
    target = resolve(target)
    got[target] = ro
    sourced[target] = src

bad = []
for target, ro in want.items():
    if target not in got:
        bad.append(f"{target}: NOT MOUNTED")
    elif got[target] is not ro:
        bad.append(f"{target}: {'read-only' if got[target] else 'writable'}, want "
                   f"{'read-only' if ro else 'writable'}")
# The SOURCE side: every read-only job mount must come from the documented input, not some other
# path -- `/opt` from `$judge_tree`, the prefix from `$prefix`. A test that only compared targets
# would accept a mount of the right NAME carrying the wrong tree.
for target, want_src, label in (
    *[(t, f"$prefix/{rel}", "--prefix") for rel, t in render_jobs.PREFIX_MOUNTS],
    (render_jobs.JUDGE_MOUNT_TARGET, "$judge_tree", "--judge-tree"),
    (render_jobs.JUDGE_CONFIG_MOUNT_TARGET, "$judge_config", "--judge-config"),
):
    if sourced.get(target) != want_src:
        bad.append(f"{target}: sourced from {sourced.get(target)!r}, want {want_src!r} ({label})")
if bad:
    for line in bad:
        print(f"  mount mismatch: {line}")
    sys.exit(1)
print(f"  all {len(want)} job mounts present, each with the job's own read-only flag")
PYMOUNTS
  then ok "the mounts (target, flag and source) match render_jobs.py"
  else bad "the mounts drift from render_jobs.py"; fi

  echo
  if [ "$fails" -eq 0 ]; then
    echo "SELF-TEST PASS: green passes, and every red control goes red for its own named reason."
    return 0
  fi
  echo "SELF-TEST FAIL: $fails case(s) wrong."
  return 1
}

case "${1:-}" in
  --self-test) self_test ;;
  -h|--help|"") [ -n "${1:-}" ] && { usage; exit 0; } || { usage >&2; exit 2; } ;;
  *) main "$@" ;;
esac
