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
    echo "SELF-TEST PASS: clean tree GREEN; planted '$pat' RED; removed -> GREEN."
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
