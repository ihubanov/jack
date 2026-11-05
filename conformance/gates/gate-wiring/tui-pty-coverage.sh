#!/usr/bin/env bash
# Meta-check (#205): the jack-cli pty gate suite is NAMED by a CI job, and its gate count is
# pinned — so a gate added to the suite cannot pass silently, and the suite cannot stop running
# because a rule narrowed.
#
# Why this exists: the pty gates (gate1..gateN — the #78/#132/#145/#186/#189/#200 evidence family)
# live in crates/jack-cli/tests/tui_pty.rs, a DIFFERENT package from `-p jack-tui`. They once
# executed only as a side effect of ONE line inside `msrv-floor` (`cargo test -p jack-cli
# --features tui`); `feature-tui` ran `-p jack-tui` and `test` ran `cargo test --workspace` with no
# `--features tui`, so neither ran them. #233 wired a job that NAMES the suite; this check keeps
# that true. If the naming line ever disappears, every pty gate stops executing while staying
# green in the file.
#
# INVOCATION — this is the #205 defect one level up, and it is why this file ran nowhere at first.
# `check.sh` enumerates DIRECTORIES under conformance/gates/, so a file living inside gate-wiring/
# is invisible to it: the directory listing reads as coverage while nothing executes. This script
# is invoked by the `gate-wiring` CI job BY PATH (architect-owned line in that job's script). If
# you move or rename this file, update that job — this header cannot wire itself, and check.sh
# will not notice.
#
# Usage: tui-pty-coverage.sh [ci-file]   (default .gitlab-ci.yml)
#        tui-pty-coverage.sh --self-test  (prove every RED branch is reachable)
#        TUI_PTY_SUITE=<path>             (self-test only: suite-path override)
set -u

MODE=""
CI=".gitlab-ci.yml"
case "${1:-}" in
  --self-test) MODE=self-test ;;
  "") ;;
  *) CI="$1" ;;
esac
SUITE="${TUI_PTY_SUITE:-crates/jack-cli/tests/tui_pty.rs}"
# Bump this in the SAME change that adds a gate. The failure below prints the measured count and
# the ordinal range, so the next addition cannot be a silent one.
EXPECTED_GATES=85

# The acceptance family (`fn accept_<issue>_…`) is the OTHER family in this suite: each row carries
# a shipped-behaviour claim for one issue, and the ordinal pin above CANNOT see them — it counts
# `fn gateN_` only. #433 shipped a fix whose own witness sat `#[ignore]`d: EXPECTED_GATES moved and
# the ignore did not, so the row read as covered while CI never ran it, and the count above still
# agreed. So the accept family gets a pin of its own, plus a LEDGER: an ignored accept row is legal
# only when it is named below with the tracker that owns it, and every entry below must still match
# a still-ignored row — a fixed row drops its entry (a stale entry would license the next silent
# ignore), and a row that vanished is RED too.
EXPECTED_ACCEPTS=32
ALLOWED_IGNORED_ACCEPTS="
accept_306_milestone_is_posted_without_a_prompt	#331 — child lifecycle notices never reach the user without a prompt
accept_303_thread_tier_objective_switch_and_done	#303 — objective restore after a thread switch not implemented
"
# Self-test only: replace the ledger, so both arms can be driven from a synthetic suite.
if [ -n "${TUI_PTY_ALLOWED_IGNORES+x}" ]; then ALLOWED_IGNORED_ACCEPTS="$TUI_PTY_ALLOWED_IGNORES"; fi

# Ordinals of the gate fns in a suite file, summarised as `gate1..gate57 (57 fns)`. Gaps and
# duplicates are named too: a renumber that drops gate17 is as invisible as a deletion.
_ordinal_summary() {
  sort -n | awk '
    { n++; if (n == 1) first = $1
      if (n > 1 && $1 != prev + 1) {
        if ($1 == prev) issue = issue ", duplicate gate" $1
        else if ($1 < prev) issue = issue ", out-of-order gate" $1
        else issue = issue ", missing " (prev + 1) "-" ($1 - 1)
      }
      prev = $1 }
    END { if (n == 0) { print "no gate fn(s)"; exit }
          s = "gate" first "..gate" prev " (" n " fn(s))"
          if (issue != "") s = s " — ordinals: " substr(issue, 3)
          print s }'
}

# `line: fn name` for every `#[test]` fn that forks a pty but never takes `pty_lock` (#442).
#
# Text-level on purpose: the contract is "the guard's drop runs for the whole session", and a test
# that takes it through a helper still has the string `pty_lock()` in its body. It reads a suite
# file named by argument, so the self-test can point it at a synthetic one.
_unlocked_forking_gates() {
  awk '
    function flush() {
      if (infn && is_test && forks && !locks) printf "%d: fn %s\n", fnline, fnname
      infn = 0
    }
    /^[[:space:]]*#\[/ { if ($0 ~ /#\[test\]/) pending = 1; next }
    /^[[:space:]]*fn [A-Za-z0-9_]+[[:space:]]*\(/ {
      flush()
      match($0, /fn [A-Za-z0-9_]+/)
      fnname = substr($0, RSTART + 3, RLENGTH - 3)
      fnline = NR; infn = 1; is_test = pending; pending = 0
      forks = 0; locks = 0
    }
    {
      pending = 0
      if (!infn) next
      if ($0 ~ /Session::start\(|boot\(\)|boot_reply\(|boot_accept\(|serve_sse\(|serve_seq\(/) forks = 1
      if ($0 ~ /pty_lock\(\)/) locks = 1
    }
    END { flush() }
  ' "$1"
}

# `name<TAB>#[ignore …]` for every acceptance fn that carries an `#[ignore]`, one per line (#433).
# Text-level like the arms above: the attribute order in this file is `#[test]`, then `#[ignore]`,
# then `fn`, and a row ignored under any other spelling still has its `#[ignore` line above the fn.
_ignored_accepts() {
  awk '
    /^[[:space:]]*#\[ignore/ { pend = $0; next }
    /^[[:space:]]*#\[/ { next }
    /^[[:space:]]*fn [A-Za-z0-9_]+[[:space:]]*\(/ {
      match($0, /fn [A-Za-z0-9_]+/)
      nm = substr($0, RSTART + 3, RLENGTH - 3)
      if (pend != "" && nm ~ /^accept_/) printf "%s\t%s\n", nm, pend
      pend = ""; next
    }
    { pend = "" }
  ' "$1"
}

_check() {
  fail=0

  # (1) A CI job must NAME the suite. `--features tui` as a side effect does not count, and a
  #     mention inside a COMMENT is not a job: the line has to be config that runs.
  if [ ! -r "$CI" ]; then
    echo "RED: CI file '$CI' is missing or unreadable — cannot judge whether any job names the suite."
    fail=1
  else
    named="$(grep -n 'tui_pty' "$CI" | grep -vE '^[0-9]+:[[:space:]]*#' || true)"
    if [ -n "$named" ]; then
      echo "OK: a CI job names the pty suite:"
      echo "$named"
    else
      echo "RED: no CI job names '$SUITE' — the pty suite would run, if at all, only as a side effect."
      echo "     Wire a job that runs it by name:"
      echo "       cargo test -p jack-cli --features tui --test tui_pty"
      if grep -q 'tui_pty' "$CI"; then
        echo "     ('tui_pty' appears in $CI only in COMMENTS — a comment is not a job naming it.)"
      fi
      fail=1
    fi
  fi

  # (2) The gate count must be pinned, so gateN+1 cannot be added to a file nothing runs.
  if [ ! -f "$SUITE" ]; then
    echo "RED: suite '$SUITE' not found — the pinned count cannot be derived."
    fail=1
  else
    n="$(grep -cE '^[[:space:]]*fn gate[0-9]+_' "$SUITE")"
    summary="$(grep -oE 'fn gate[0-9]+_' "$SUITE" | sed -E 's/^fn gate//; s/_$//' | _ordinal_summary)"
    if [ "$n" != "$EXPECTED_GATES" ]; then
      echo "RED: '$SUITE': pinned EXPECTED_GATES=$EXPECTED_GATES, file defines $n — $summary."
      if [ "$n" -gt "$EXPECTED_GATES" ]; then
        echo "     Gates were ADDED. Bump EXPECTED_GATES to $n in this same change, and confirm the"
        echo "     new gate actually runs (a pty gate that no job names is a test nobody runs)."
      else
        echo "     Gates were REMOVED ($((EXPECTED_GATES - n)) fewer). Lower EXPECTED_GATES to $n in"
        echo "     this same change and say why in the commit — a silently dropped gate is a"
        echo "     silently dropped test."
      fi
      fail=1
    else
      echo "OK: $n gate fn(s), matching EXPECTED_GATES — $summary."
    fi

    # (3) No fixed TICK COUNT may return (#209): every wait goes through the shared, documented
    #     deadline (`wait_until`). A per-gate integer measures the MACHINE's speed, not Jack's
    #     behaviour — that is what flaked gate16 and gate18 on a contended runner. A grep-level
    #     guard so the pattern cannot come back one gate at a time.
    if grep -qE 'wait_for\([0-9]' "$SUITE"; then
      echo "RED: '$SUITE' still has a fixed-tick 'wait_for(<int>)' call site (#209) — use the shared deadline."
      grep -nE 'wait_for\([0-9]' "$SUITE"
      fail=1
    else
      echo "OK: no fixed-tick wait_for call sites — all waits use the shared deadline."
    fi

    # (4) Every gate that FORKS a pty must hold `pty_lock` (#442). `forkpty` from a multi-threaded
    #     test harness inherits any std lock a sibling thread holds, held-and-ownerless, and the
    #     child blocks in `futex` BEFORE `execve` — zero bytes on the pty, which reads as "the
    #     composer never appeared" in whichever gate happened to be running. Serialising is the
    #     harness's whole defence, and 5 of the forking gates had drifted outside it, silently and
    #     one at a time (gate67..gate71). A grep-level guard, like (3), so it cannot erode again.
    unlocked="$(_unlocked_forking_gates "$SUITE")"
    if [ -n "$unlocked" ]; then
      echo "RED: '$SUITE' has gate(s) that fork a pty WITHOUT pty_lock() (#442) — forkpty from a"
      echo "     concurrent harness can inherit a held std lock and hang the child before exec."
      printf '%s\n' "$unlocked" | sed 's/^/     /'
      fail=1
    else
      echo "OK: every forking gate holds pty_lock — one pty runs at a time."
    fi

    # (5) The acceptance family, pinned AND ledgered (#433). The ordinal pin above counts `gateN_`
    #     only, so an accept row could be added as `#[ignore]` — its count bumped, CI never runs it —
    #     and read as covered. An ignored row is legal only when the ledger names it with its
    #     tracker; a ledger entry that no longer matches a still-ignored row is RED as well.
    nacc="$(grep -cE '^[[:space:]]*fn accept_[A-Za-z0-9_]+[[:space:]]*\(' "$SUITE")"
    if [ "$nacc" != "$EXPECTED_ACCEPTS" ]; then
      echo "RED: '$SUITE': pinned EXPECTED_ACCEPTS=$EXPECTED_ACCEPTS, file defines $nacc."
      echo "     Bump EXPECTED_ACCEPTS to $nacc in the SAME change that adds or removes an"
      echo "     acceptance row — the ordinal pin above cannot see one."
      fail=1
    else
      echo "OK: $nacc acceptance witness fn(s), matching EXPECTED_ACCEPTS."
    fi

    ignored_acc="$(_ignored_accepts "$SUITE")"
    ledger="$(printf '%s\n' "$ALLOWED_IGNORED_ACCEPTS" | awk 'NF && $1 !~ /^#/ { print $1 }')"
    untracked_acc="$(printf '%s\n' "$ignored_acc" | cut -f1 | while IFS= read -r nm; do
        [ -n "$nm" ] || continue
        printf '%s\n' "$ledger" | grep -qxF "$nm" || printf '%s\n' "$nm"
      done)"
    stale_acc="$(printf '%s\n' "$ledger" | while IFS= read -r nm; do
        [ -n "$nm" ] || continue
        printf '%s\n' "$ignored_acc" | cut -f1 | grep -qxF "$nm" || printf '%s\n' "$nm"
      done)"
    if [ -n "$untracked_acc" ]; then
      echo "RED: '$SUITE' has acceptance witness(es) #[ignore]d OUTSIDE the ledger — an ignored"
      echo "     witness cannot fail, and the ordinal pin does not see it (#433). Either fix the row"
      echo "     and drop its #[ignore], or name it below with the tracker that owns it:"
      printf '%s\n' "$untracked_acc" | sed 's/^/       /'
      fail=1
    fi
    if [ -n "$stale_acc" ]; then
      echo "RED: ALLOWED_IGNORED_ACCEPTS names row(s) that are no longer #[ignore]d, or no longer"
      echo "     exist. Drop the entry when the row is fixed — a stale entry would license the next"
      echo "     silent ignore — or restore the row:"
      printf '%s\n' "$stale_acc" | sed 's/^/       /'
      fail=1
    fi
    if [ -z "$untracked_acc" ] && [ -z "$stale_acc" ]; then
      if [ -n "$ignored_acc" ]; then
        echo "OK: every #[ignore]d acceptance witness is ledgered with its tracker:"
        printf '%s\n' "$ignored_acc" | awk -F'\t' '{ printf "       %s  %s\n", $1, $2 }'
      else
        echo "OK: no acceptance witness is #[ignore]d."
      fi
    fi
  fi

  if [ "$fail" = 0 ]; then
    echo "PASS"
    return 0
  fi
  echo "RED"
  return 1
}

# ---- self-test: every RED branch must be reachable, or a green means nothing -------------------
_mk_suite() {  # _mk_suite <path> <n>  — n gate fns numbered 1..n
  local p="$1" n="$2" i=1
  : > "$p"
  while [ "$i" -le "$n" ]; do
    printf 'fn gate%d_case() {}\n' "$i" >> "$p"
    i=$((i + 1))
  done
}

_mk_accepts() {  # _mk_accepts <path> <n> [ignore-first] — n accept fns, distinct names
  local p="$1" n="$2" ign="${3:-}" i=1
  while [ "$i" -le "$n" ]; do
    if [ "$i" -eq 1 ] && [ "$ign" = ignore ]; then
      printf '#[test]\n#[ignore = "self-test synthetic"]\nfn accept_901_case() {}\n' >> "$p"
    else
      printf '#[test]\nfn accept_9%02d_case() {}\n' "$i" >> "$p"
    fi
    i=$((i + 1))
  done
}

_st_case() {  # _st_case <label> <want-rc> <suite:N|missing|waits> <ci-text|@missing> [grep -E pattern...]
  local label="$1" want_rc="$2" suite_kind="$3" ci_text="$4"; shift 4
  local d sp cp out rc pat bad=0
  d="$tmp/$(printf '%s' "$label" | tr -c 'a-zA-Z0-9' _)"
  mkdir -p "$d"; sp="$d/tui_pty.rs"; cp="$d/ci.yml"
  case "$suite_kind" in
    missing) : ;;
    waits)   _mk_suite "$sp" "$((EXPECTED_GATES - 1))"
             printf 'fn gate%d_tick() { wait_for(20); }\n' "$EXPECTED_GATES" >> "$sp"
             _mk_accepts "$sp" "$EXPECTED_ACCEPTS" ;;
    unlocked) _mk_suite "$sp" "$((EXPECTED_GATES - 1))"
             printf '#[test]\nfn gate%d_fork() { let s = Session::start("u", "h"); }\n' "$EXPECTED_GATES" >> "$sp"
             _mk_accepts "$sp" "$EXPECTED_ACCEPTS" ;;
    accepts)  _mk_suite "$sp" "$EXPECTED_GATES"; _mk_accepts "$sp" "$EXPECTED_ACCEPTS" ;;
    accplus)  _mk_suite "$sp" "$EXPECTED_GATES"; _mk_accepts "$sp" "$((EXPECTED_ACCEPTS + 1))" ;;
    accign)   _mk_suite "$sp" "$EXPECTED_GATES"; _mk_accepts "$sp" "$EXPECTED_ACCEPTS" ignore ;;
    *)       _mk_suite "$sp" "$suite_kind"; _mk_accepts "$sp" "$EXPECTED_ACCEPTS" ;;
  esac
  [ "$ci_text" = "@missing" ] || printf '%b\n' "$ci_text" > "$cp"
  if out="$(TUI_PTY_SUITE="$sp" TUI_PTY_ALLOWED_IGNORES="$st_ledger" bash "$0" "$cp" 2>&1)"; then rc=0; else rc=$?; fi
  if [ "$rc" != "$want_rc" ]; then
    printf '[self-test] %-56s -> rc %s (want %s) MISMATCH\n' "$label" "$rc" "$want_rc" >&2
    printf '%s\n' "$out" | sed 's/^/    | /' >&2
    return 1
  fi
  for pat in "$@"; do
    if ! printf '%s\n' "$out" | grep -Eq -- "$pat"; then
      printf '[self-test] %-56s -> output MISSING: %s\n' "$label" "$pat" >&2
      printf '%s\n' "$out" | sed 's/^/    | /' >&2
      bad=1
    fi
  done
  [ "$bad" = 0 ] || return 1
  printf '[self-test] %-56s -> rc %s + expected lines ok\n' "$label" "$rc"
}

_self_test() {
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN

  local named blocked noplus nominus
  named='job:\n  script:\n    - cargo test -p jack-cli --features tui --test tui_pty'
  blocked='job:\n  script:\n    - echo hi\n# tui_pty lives in crates/jack-cli/tests/tui_pty.rs'
  noplus=$((EXPECTED_GATES + 1))
  nominus=$((EXPECTED_GATES - 1))
  local st_ledger=""

  # (a) the healthy shape — a job names the suite, both pins match, no ignored accept row -> PASS
  _st_case "job names the suite, count matches" 0 "accepts" "$named" \
      '^OK: a CI job names the pty suite:' \
      "OK: $EXPECTED_ACCEPTS acceptance witness fn\(s\)" \
      '^OK: no acceptance witness is #\[ignore\]d' '^PASS$'
  # (b) THE ISSUE'S OWN BRANCH: nothing names the suite -> RED. This is the pre-#233 shape.
  _st_case "no job names the suite" 1 "$EXPECTED_GATES" 'job:\n  script:\n    - echo hi' \
      "RED: no CI job names '.*tui_pty\.rs' — the pty suite" '^RED$'
  # (c) a COMMENT mentioning the suite is not a job naming it -> RED, and the diagnosis says so.
  _st_case "suite named only in a COMMENT" 1 "$EXPECTED_GATES" "$blocked" \
      '^RED: no CI job names' 'only in COMMENTS'
  # (d) a gate was added without bumping the pin -> RED, with the measured count and the remedy.
  _st_case "gate added, pin not bumped" 1 "$noplus" "$named" \
      "RED: .*pinned EXPECTED_GATES=$EXPECTED_GATES, file defines $noplus" \
      "gate1\\.\\.gate$noplus" 'Gates were ADDED' "Bump EXPECTED_GATES to $noplus"
  # (e) a gate disappeared -> RED, and it asks for the reason rather than a silent re-pin.
  _st_case "gate removed, pin not lowered" 1 "$nominus" "$named" \
      "RED: .*pinned EXPECTED_GATES=$EXPECTED_GATES, file defines $nominus" \
      'Gates were REMOVED' 'silently dropped'
  # (f) a fixed-tick wait comes back -> RED (#209), independent of the count.
  _st_case "fixed-tick wait_for returns" 1 "waits" "$named" \
      "still has a fixed-tick 'wait_for" '^RED$'
  # (i) a forking gate without pty_lock comes back -> RED (#442), independent of the count.
  _st_case "forking gate without pty_lock" 1 "unlocked" "$named" \
      "WITHOUT pty_lock" "gate${EXPECTED_GATES}_fork" '^RED$'
  # (g) the suite is missing -> RED, never a vacuous pass on an unreadable file.
  _st_case "suite file missing" 1 "missing" "$named" "suite '.*tui_pty\\.rs' not found"
  # (h) the CI file is missing -> RED, never "nothing names it, fine".
  _st_case "CI file missing" 1 "$EXPECTED_GATES" "@missing" 'missing or unreadable'
  # (j) an acceptance row is #[ignore]d and NOT in the ledger -> RED (#433). This is the arm that
  #     would have caught the #433 witness: the gate pin saw the count, nothing saw the ignore.
  _st_case "accept row #[ignore]d, not in ledger" 1 "accign" "$named" \
      'OUTSIDE the ledger' 'accept_901_case' '^RED$'
  # (k) a ledger entry outlives its fix (the row is no longer ignored) -> RED, the symmetric arm.
  st_ledger="$(printf 'accept_902_case\t#330 — synthetic stale entry')"
  _st_case "ledger entry no longer ignored" 1 "accepts" "$named" \
      'no longer #\[ignore\]d' 'accept_902_case' '^RED$'
  st_ledger=""
  # (l) an acceptance row was added without bumping EXPECTED_ACCEPTS -> RED.
  _st_case "accept row added, pin not bumped" 1 "accplus" "$named" \
      "pinned EXPECTED_ACCEPTS=$EXPECTED_ACCEPTS" 'Bump EXPECTED_ACCEPTS'

  echo "[self-test] PASS — RED is reachable for: no job naming the suite (the pre-#233 shape); a"
  echo "[self-test] COMMENT that merely mentions it; a gate added without bumping the pin (with the"
  echo "[self-test] measured count and range printed); a gate removed without lowering it; a"
  echo "[self-test] fixed-tick wait_for returning; a forking gate without pty_lock; an acceptance"
  echo "[self-test] row #[ignore]d outside the ledger; a ledger entry that outlived its fix; an"
  echo "[self-test] acceptance row added without bumping its pin; a missing suite file; a missing"
  echo "[self-test] CI file."
}

if [ "$MODE" = self-test ]; then
  _self_test || exit 1
  echo
  echo "--- the real check ---"
fi
_check
