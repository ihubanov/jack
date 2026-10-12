#!/usr/bin/env bash
# DENY heavy local builds and test runs. The operator's laptop is deliberately power-capped and is
# the machine they are working on; a release build pins it and degrades their session.
#
# 2026-10-12: `ops/release.sh --out dist` was run from a worktree while working #139. It ran
# `cargo build --release --workspace --all-features`, spawned nine rustc processes and took the
# load average to 23. The operator noticed before any of us did.
#
# Push to a branch and let the runner build. The artifact is downloadable from the job.
set -uo pipefail

deny() { printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":%s}}\n' "$1"; exit 0; }

check() {
  local cmd="$1"
  # release.sh does a full --release --workspace --all-features build
  if printf '%s' "$cmd" | grep -qE '(^|[ /;&|])ops/release\.sh|(^|[ /;&|])release\.sh\b'; then
    deny '"ops/release.sh runs a full release build and must NOT run on this machine - it is power-capped and the operator is working on it. Push the branch and let CI build; download the artifact from the build job. If you need to verify release.sh LOGIC, test the version-derivation function in isolation, not by running the build."'
  fi
  # cargo build/test/bench/clippy across the workspace or in release
  if printf '%s' "$cmd" | grep -qE 'cargo +(build|test|bench|clippy|install)\b'; then
    if printf '%s' "$cmd" | grep -qE '\-\-release|\-\-workspace|\-\-all\-features|\-\-all\-targets'; then
      deny '"A workspace/release cargo build is denied on this machine - it is power-capped and the operator is working on it (load hit 23 from one such build today). Push the branch; CI builds it. A single-crate `cargo check -p <crate>` is fine."'
    fi
  fi
  printf '{}\n'
}

if [ "${1:-}" = "--self-test" ]; then
  fails=0
  t() { local out got; out="$(check "$3")"
    if printf '%s' "$out" | grep -q '"permissionDecision": *"deny"'; then got=deny; else got=allow; fi
    if [ "$got" = "$2" ]; then echo "  ok   $1 ($got)"; else echo "  FAIL $1: expected $2, got $got"; fails=1; fi; }
  t "ops/release.sh"                 deny  "bash ops/release.sh --out dist"
  t "release.sh via path"            deny  "cd /tmp && ./ops/release.sh"
  t "cargo build --release"          deny  "cargo build --release"
  t "cargo build --workspace"        deny  "cargo build --workspace --all-features"
  t "cargo test --workspace"         deny  "cargo test --workspace"
  t "cargo check -p one-crate"       allow "cargo check -p jack-config"
  t "cargo test -p one-crate"        allow "cargo test -p jack-config --lib"
  t "cargo fmt"                      allow "cargo fmt --check"
  t "an ordinary command"            allow "git status"
  t "the word release in a message"  allow "git commit -m 'prep release notes'"
  [ "$fails" = 0 ] && echo "no-local-build: self-test OK (denies AND allows)" || { echo "no-local-build: SELF-TEST FAILED" >&2; exit 1; }
  exit 0
fi

payload="$(cat)"
cmd="$(printf '%s' "$payload" | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("tool_input",{}).get("command",""))
except Exception: print("")' 2>/dev/null)"
check "$cmd"
