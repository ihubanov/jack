#!/usr/bin/env bash
# Publish-surface gate (#112, plan 6.4.1): FAIL if an excluded path reaches the export tree.
#
#   ops/publish-gate.sh [tree]
#
# With no argument: build a fresh export (ops/publish-export.sh) into a temp dir and check it.
# With an argument:  check the given tree directly (used to prove the gate can go RED — plant
#                    an excluded path into a scratch tree, run the gate, watch it exit 1).
# With --self-test:  the demonstrated negative control (plan 6.4.1) — check a clean tree (GREEN),
#                    plant the first excluded path from the list, assert RED, and report. A gate
#                    only ever seen to pass is a claim; this makes the FAIL reproducible in CI.
#
# The exclusion list is the SAME ops/publish-exclude.txt the export prunes from and the
# ip-fixtures scanner derives its SKIP from — one list, no drift.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LIST="$HERE/publish-exclude.txt"

[ -f "$LIST" ] || { echo "missing exclusion list: $LIST" >&2; exit 1; }

case "${1:-}" in
  --self-test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    out="$tmp/export"; mkdir -p "$out"
    if ! "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: gate went RED on a clean (empty) tree."; exit 1
    fi
    # Plant the FIRST entry of the canonical list — no second hardcoded path to drift from it.
    # (sed -n ...q, not grep|head: under `set -o pipefail` the pipe can SIGPIPE the grep.)
    pat="$(sed -n '/^[[:space:]]*[^#[:space:]]/ {p;q;}' "$LIST")"
    [ -n "$pat" ] || { echo "SELF-TEST FAIL: exclusion list has no entries."; exit 1; }
    case "$pat" in
      */) mkdir -p "$out/$pat"; : > "$out/${pat}PLANTED" ;;
      *)  mkdir -p "$out/$(dirname "$pat")"; : > "$out/$pat" ;;
    esac
    if "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: gate stayed GREEN with a planted excluded path ($pat)."; exit 1
    fi
    rm -rf "$out"; mkdir -p "$out"
    if ! "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: gate RED again after the plant was removed."; exit 1
    fi
    # CONTENT-scan control (#201): an internal-CLASS value must go RED, and it must do so with HOME
    # pointed at an EMPTY dir (no credential file) — proving the scan RUNS without one instead of
    # SKIPPING to green. Uses a synthetic RFC1918 (documentation space), not a real value.
    empty_home="$(mktemp -d)"
    printf 'gateway 10.11.12.13:1234\n' > "$out/leak.txt"
    if HOME="$empty_home" "$HERE/publish-gate.sh" "$out" >/dev/null 2>&1; then
      echo "SELF-TEST FAIL: content scan stayed GREEN on an internal-class value with no credential."; rm -rf "$empty_home"; exit 1
    fi
    rm -f "$out/leak.txt"; rm -rf "$empty_home"
    echo "SELF-TEST PASS: clean tree GREEN; planted '$pat' RED; removed -> GREEN; internal-class value RED (no credential)."
    exit 0
    ;;
esac

TREE="${1:-}"
TMP=""
cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; }
trap cleanup EXIT

if [ -z "$TREE" ]; then
  TMP="$(mktemp -d)"
  "$HERE/publish-export.sh" "$TMP" >/dev/null
  TREE="$TMP"
fi
[ -d "$TREE" ] || { echo "not a directory: $TREE" >&2; exit 1; }

shopt -s globstar nullglob dotglob
found=0
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%$'\r'}"
  case "$line" in ''|\#*) continue ;; esac
  for m in "$TREE"/$line; do
    # A word with no glob metacharacter is NOT pathname-expanded, so nullglob never fires for a
    # literal like `ops/shift-log.md`: the loop would see the literal string and report a phantom
    # hit. Test existence to distinguish a real match from an unmatched literal; catch broken symlinks.
    [ -e "$m" ] || [ -L "$m" ] || continue
    echo "FAIL: excluded path present in publish tree: ${m#"$TREE"/}"
    found=1
  done
done < "$LIST"
shopt -u globstar nullglob dotglob

if [ "$found" -ne 0 ]; then
  echo "publish-gate RED: the publish tree contains excluded path(s) — do NOT publish."
  exit 1
fi
echo "publish-gate GREEN: no excluded path in the publish tree."

# ---------------------------------------------------------------------------
# CONTENT scan. The path check above enforces ops/publish-exclude.txt; it says nothing about
# what the surviving files CONTAIN. 2026-10-12: the export was path-clean and GREEN while
# docs/fixtures-publication-scan.md still named the internal GitLab host in its own text — the
# audit report leaking the thing it audits. #106 has two halves (exclude AND redact) and only
# the first was gated.
#
# #201: this scan used to READ the internal host from the operator's credential file and, when
# that file was absent (a CI runner, a contributor clone — every machine but the operator's),
# print "content scan SKIPPED (not passed)" and `return 0`, which the caller read as CLEAN. A
# check that cannot run must never be green. It also grepped only the one host string it had been
# taught. Both are fixed by scanning the CLASS with PATTERNS that need NO credential — the same
# regex family conformance/gates/ip-fixtures/scan.py matches. It therefore has no "cannot run"
# state: it always runs, and it catches values it was never told about.
content_scan() {
  local tree="$1" bad=0 hits
  #: RFC1918 literals (with an optional :port), the internal-domain family, local absolute paths.
  local CLASS='\b(10|172|192\.168)\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\b'
  local DOMAIN='([A-Za-z0-9.-]*infosec-consult\.com|gl-dcnf|dreamteam%2Fjack)'
  local PATHY='(/home/[A-Za-z0-9_.-]+/|/media/[A-Za-z0-9_./,-]*)'
  hits="$(grep -rlE "$CLASS|$DOMAIN|$PATHY" "$tree" 2>/dev/null || true)"
  if [ -n "$hits" ]; then
    echo "publish-gate RED: an internal-class value appears in the publish tree:" >&2
    printf '  %s\n' $hits >&2
    bad=1
  fi
  # BELT (not the gate): if the credential file IS readable, also grep the host it names. This is
  # redundant with DOMAIN above (the host's domain matches), which is the point — the gate does
  # not DEPEND on this file, so its absence can never make the scan pass silently.
  local host=""
  host="$(grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null | sed 's/^@//' \
          | grep -E 'gitlab|^gl-' | head -1)"
  if [ -n "$host" ]; then
    hits="$(grep -rl -- "$host" "$tree" 2>/dev/null || true)"
    if [ -n "$hits" ]; then
      echo "publish-gate RED: the internal host appears in the publish tree:" >&2
      printf '  %s\n' $hits >&2
      bad=1
    fi
  fi
  return $bad
}

if ! content_scan "${TREE:-${1:-}}"; then
  echo "publish-gate: FAILED on content (see above). Redact, then re-run." >&2
  exit 1
fi
echo "publish-gate: content scan clean (internal-class values: RFC1918 / internal domain / local paths)."
