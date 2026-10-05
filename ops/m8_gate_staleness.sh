#!/usr/bin/env bash
# Fail when the #97 clean-container gate's PASS evidence is STALE (#121).
#
# The gate proves M8 §7 ("a clean machine installs and runs Jack from one artifact") against a
# RELEASE ARTIFACT, and a PASS is scoped to the sha that artifact was built from. That is correct —
# and it is also why a PASS stops being evidence the moment the release surface moves: the artifact
# no longer matches what would ship. This was found by hand TWICE (#97 note 3452 predated the #106
# redaction of install.sh; #121 the four-file drift from e10e8d9). This check ends the hand search.
#
# Cheap: an ANCESTRY test, no container, no gateway. It fails iff the newest change to the release
# surface — the files the artifact is built from and executes — is NOT an ancestor of the sha the
# gate last passed against. The evidence sha lives in docs/gates/m8-clean-container-gate.evidence,
# updated whenever the gate is re-run.
#
#   bash ops/m8_gate_staleness.sh             # the check (exit 1 = STALE); run from the repo root
#   bash ops/m8_gate_staleness.sh --self-test # prove BOTH branches on throwaway repos
set -euo pipefail

# The release surface: what the artifact is built from (ops/release.sh, Cargo.toml) and what it
# ships/executes (install.sh, bootstrap.sh) plus the licence files apply.sh writes into it.
SURFACE=(install.sh bootstrap.sh ops/release.sh Cargo.toml licensing)
EVIDENCE=docs/gates/m8-clean-container-gate.evidence

# Operates on $PWD (a git repo). No `cd` here so the self-test can run it in a throwaway repo.
_check() {
  local surface_sha evidence_sha
  surface_sha="$(git log -1 --format=%H -- "${SURFACE[@]}")"
  evidence_sha="$(sed -n 's/^gate_sha:[[:space:]]*//p' "$EVIDENCE" 2>/dev/null | head -1)"
  [ -n "$evidence_sha" ] || { echo "STALE: no 'gate_sha:' line in $EVIDENCE"; return 1; }
  [ -n "$surface_sha" ]  || { echo "STALE: no release-surface commit found"; return 1; }
  if git merge-base --is-ancestor "$surface_sha" "$evidence_sha"; then
    echo "m8-gate-staleness: OK — newest release-surface change ${surface_sha:0:10} is covered by gate evidence ${evidence_sha:0:10}"
    return 0
  fi
  echo "m8-gate-staleness: STALE — the release surface changed AFTER the gate last passed:"
  echo "  newest surface change: ${surface_sha:0:10}  ($(git log -1 --format='%ci %s' "$surface_sha"))"
  echo "  gate evidence sha:     ${evidence_sha:0:10}"
  echo "  fix: re-run 'bash ops/m8-clean-container-gate.sh --artifact <fresh tarball>', then set gate_sha: in $EVIDENCE"
  return 1
}

_self_test() {
  # Prove BOTH branches on a throwaway repo, so the check cannot pass vacuously. Runs _check (a
  # function of THIS shell) inside a subshell cd'd into the temp repo — no `git -C`, so the same
  # code path the CI job takes is the one exercised here.
  local tmp out
  tmp="$(mktemp -d)"
  out="$( cd "$tmp" \
    && git init -q && git config user.email t@t && git config user.name t \
    && mkdir -p docs/gates \
    && printf 'install v1\n' > install.sh && git add -A && git commit -qm 'surface v1' \
    && ev1="$(git rev-parse HEAD)" \
    && printf 'gate_sha: %s\n' "$ev1" > docs/gates/m8-clean-container-gate.evidence \
    && git add -A && git commit -qm 'evidence = v1' \
    && { _check >/dev/null 2>&1 && printf '1 ' || printf '0 '; } \
    && printf 'install v2\n' > install.sh && git add -A && git commit -qm 'surface v2 (after evidence)' \
    && { _check >/dev/null 2>&1 && printf '0' || printf '1'; } )"
  rm -rf "$tmp"
  if [ "$out" = "1 1" ]; then
    echo "m8-gate-staleness --self-test: PASS (covered -> OK; surface moved after evidence -> STALE)"
    return 0
  fi
  echo "m8-gate-staleness --self-test: FAIL (got '$out', want '1 1' — '1 1' means: ok-branch passed AND stale-branch failed)"
  return 1
}

case "${1:-}" in
  --self-test) _self_test ;;
  "") cd "$(dirname "$0")/.."; _check ;;
  *) echo "usage: ops/m8_gate_staleness.sh [--self-test]" >&2; exit 2 ;;
esac
