#!/usr/bin/env bash
# #330 — an integration test FILE gated out of every job is a whole file that silently runs nothing.
#
# WHY THIS EXISTS. A test target that opens with `#![cfg(feature = "x")]` compiles to ZERO tests
# when the feature is off, and `cargo test` exits 0 having run nothing. `feature-tui`'s non-vacuity
# guard catches that for `tui_pty.rs` alone (it counts that one target). For every OTHER gated file
# the question "does some job actually compile this with the feature ON?" was unasked, so a file
# whose feature no job enables is indistinguishable in CI from a passing suite.
#
# WHAT THIS DOES. For each `crates/*/tests/*.rs` carrying a file-level `#![cfg(...)]` gate, decide
# whether it runs in SOME job, and require the ones that do NOT to be listed below with a reason.
# A file-level `#[cfg(feature = ...)]` is the silent-zeroing shape; platform gates (`unix`,
# `target_os`) are not, because every job that could compile them already runs on that platform.
#
# THE DECISION IS READ FROM CI, NOT ASSUMED: this script greps `.gitlab-ci.yml` for the feature
# string and for the crate's name. A listed-exemption is a CONSTANT in this file (never derived from
# the tree), so a new gated-out file REDs; `--self-test` proves that RED is reachable, plus the
# platform tier and the "feature named but never enabled" form.
#
# Usage: gated-test-files.sh [ci-file] [crates-root]
#        gated-test-files.sh --self-test
set -u

MODE=""
CI=".gitlab-ci.yml"
ROOT="crates"
case "${1:-}" in
  --self-test) MODE="--self-test" ;;
  "") ;;
  *) CI="$1"; ROOT="${2:-crates}" ;;
esac

# Files that ARE gated out of a job we would otherwise expect, each naming why this is honest.
# `feature` is the cfg token; `reason` is printed so the exemption is auditable in the trace.
# A gated-out file NOT listed here is a RED. Format: <path>|<feature>|<reason>
EXEMPTIONS="
"

# Resolve a crate directory (crates/<name>) to its package name from its Cargo.toml. Used so the
# CI grep looks for what CI actually writes (`-p jack-cli`), not the directory spelling.
_pkg_name() { # $1 = crate dir
  sed -nE 's/^name[[:space:]]*=[[:space:]]*"([^"]+)"/\1/p' "$1/Cargo.toml" 2>/dev/null | head -1
}

# The reason string for a declared exemption of `path`, or empty. A path is matched exactly or as a
# `…/<path>` suffix, so the self-test's out-of-tree tree and the real repo spelling both resolve.
_exemption_for() { # $1 = path
  local key reason
  while IFS='|' read -r key _feat reason; do
    [ -n "$key" ] || continue
    case "$1" in
      "$key" | *"/$key") printf '%s' "$reason"; return 0 ;;
    esac
  done <<EOF
$EXEMPTIONS
EOF
  printf ''
}

# True when the file-level gate is feature-shaped (the silent-zeroing form) rather than a platform
# or target gate. Echoes the feature token(s); prints nothing for a platform-only gate.
_feature_gate() { # $1 = test file
  # Only the leading doc/attr block matters; scan the first 60 lines like a reader would.
  head -60 "$1" | grep -oE 'feature[[:space:]]*=[[:space:]]*"[a-z0-9-]+"' \
    | sed -nE 's/.*"([a-z0-9-]+)"/\1/p' | sort -u
}

_scan() {
  local fail=0 path crate pkg feat exhibited
  for path in "$ROOT"/*/tests/*.rs; do
    [ -f "$path" ] || continue
    # A file-level gate only. A per-test `#[cfg(...)]` leaves the file live and is out of scope.
    if ! head -60 "$path" | grep -qE '^#!\[cfg'; then
      continue
    fi
    local feats
    feats="$(_feature_gate "$path")"
    if [ -z "$feats" ]; then
      # A platform/target gate only (`unix`, `target_os`). Those jobs exist on those platforms;
      # they are not silently zeroed by a FEATURE decision, which is what this gate is about.
      echo "OK (platform gate): $path"
      continue
    fi
    # The crate dir is the component just before `tests/`; derive it from the path so a package name
    # that differs from its directory (and a self-test tree outside the repo) both resolve.
    crate="$(printf '%s' "$path" | sed -E 's#^(.*)/tests/[^/]+$#\1#')"
    crate="${crate##*/}"
    pkg="$(_pkg_name "$ROOT/$crate")"
    [ -n "$pkg" ] || pkg="$crate"
    exhibited=0
    for feat in $feats; do
      # ONE command line must BOTH name this package (or the crate dir, or `--workspace`) AND
      # enable the feature. Matching the two facts anywhere in the file would pair a package from
      # one job with a feature from another — the cross-product bug that made the first draft of
      # this guard pass everything. `jack-tui/tui` counts for `tui` because the token after `/`
      # is the feature on that package.
      if grep -vE '^[[:space:]]*#' "$CI" 2>/dev/null \
        | grep -E "(-p[[:space:]]+$pkg([[:space:]]|$)|$crate/|--workspace)" \
        | grep -qE "(--features[[:space:]]+[^[:space:]]*\\b$feat\\b|/[[:alnum:]_-]+/[[:space:]]*[^[:space:]]*\\b$feat\\b|(-p[[:space:]]+[^[:space:]]+[[:space:]]+--features[[:space:]]+$feat\\b))"; then
        exhibited=1
      fi
    done
    if [ "$exhibited" -eq 1 ]; then
      echo "OK: $path runs — a CI job names $pkg with $feats on"
    elif [ -n "$(_exemption_for "$path")" ]; then
      echo "OK (declared exemption): $path — $(_exemption_for "$path")"
    else
      echo "RED: $path is gated on feature { $feats } but NO CI job runs $pkg with that feature on."
      echo "     It compiles to zero tests there and every pipeline reports it as passing."
      echo "     Add a job that enables it, or list the file in EXEMPTIONS with a reason (#330)."
      fail=1
    fi
  done
  return "$fail"
}

_self_test() {
  local tmp fail=0 out
  tmp="$(mktemp -d)"
  out="$(mktemp)"
  mkdir -p "$tmp/ci" "$tmp/crates/alpha/tests" "$tmp/crates/beta/tests"
  printf '[package]\nname = "alpha"\n' >"$tmp/crates/alpha/Cargo.toml"
  printf '[package]\nname = "beta"\n' >"$tmp/crates/beta/Cargo.toml"
  printf '#![cfg(all(unix, feature = "sparkle"))]\n#[test]\nfn t() {}\n' >"$tmp/crates/alpha/tests/live.rs"
  printf '#![cfg(feature = "ghost")]\n#[test]\nfn t() {}\n' >"$tmp/crates/beta/tests/ghosted.rs"
  printf '#![cfg(unix)]\n#[test]\nfn t() {}\n' >"$tmp/crates/alpha/tests/platform.rs"

  # (a) a job names alpha with sparkle on, but nothing enables beta/ghost: one OK, one RED.
  printf 'job:\n  script:\n    - cargo test -p alpha --features sparkle\n' >"$tmp/ci/partial.yml"
  if _scan_with "$tmp/ci/partial.yml" "$tmp/crates" "alpha|sparkle" >"$out" 2>&1; then
    echo "SELFTEST FAILED: a file gated on a feature no job enables was accepted"
    fail=1
  fi
  grep -q 'OK: .*alpha/tests/live.rs' "$out" || { echo "SELFTEST FAILED: the exhibited file was not recognised"; fail=1; }
  grep -q 'RED: .*beta/tests/ghosted.rs' "$out" || { echo "SELFTEST FAILED: the ghosted file was not RED"; fail=1; }
  grep -q 'OK (platform gate): .*platform.rs' "$out" || { echo "SELFTEST FAILED: a platform gate was treated as a feature gate"; fail=1; }

  # (b) the same tree with the ghosted file DECLARED as an exemption must pass.
  if ! _scan_with "$tmp/ci/partial.yml" "$tmp/crates" "beta/tests/ghosted.rs|ghost|tracker #1" >"$out" 2>&1; then
    echo "SELFTEST FAILED: a declared exemption was rejected: $(cat "$out")"
    fail=1
  fi
  grep -q 'OK (declared exemption): .*ghosted.rs' "$out" || { echo "SELFTEST FAILED: the exemption was not reported as such"; fail=1; }

  # (c) a job that enables the feature for a DIFFERENT package must not satisfy this file.
  printf 'job:\n  script:\n    - cargo test -p alpha --features ghost\n' >"$tmp/ci/wrongpkg.yml"
  if _scan_with "$tmp/ci/wrongpkg.yml" "$tmp/crates" "" >"$out" 2>&1; then
    echo "SELFTEST FAILED: a feature enabled for another package satisfied the gated file"
    fail=1
  fi

  rm -rf "$tmp" "$out"
  if [ "$fail" -ne 0 ]; then
    echo "SELFTEST FAILED"
    return 1
  fi
  echo "SELFTEST PASS: an unenabled feature gate REDs, a declared exemption passes, and a feature enabled for another package does not count."
  return 0
}

# `_scan` reads the globals; the self-test drives it against a throwaway tree by overriding them.
_scan_with() { # $1 ci  $2 root  $3 extra exemptions ("path|feat|reason")
  CI="$1"
  ROOT="$2"
  EXEMPTIONS="$3"
  _scan
}

case "$MODE" in
  --self-test)
    _self_test
    exit $?
    ;;
esac

if [ ! -r "$CI" ]; then
  echo "RED: CI file '$CI' is missing — cannot judge whether a gated test file runs anywhere." >&2
  exit 1
fi
_scan
