#!/usr/bin/env bash
# Build a FRESH curated publish snapshot (#112).
#
#   ops/publish-export.sh <outdir>
#
# This is NOT a mirror of git history. It extracts HEAD's TRACKED files via `git archive`
# (a tree, no history/blobs-of-the-past), then prunes every path in the canonical
# exclusion list ops/publish-exclude.txt. The output tree IS the publish surface.
#
# Why not a mirror: a mirror/push of this history would ship the excluded paths that
# earlier commits still carry, and `git rm` later does not un-ship them. A fresh archive
# of one commit plus an explicit prune is the only thing that makes "exclude" mean
# "will not be in the public repo" rather than "the scanner did not look at it".
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LIST="$HERE/publish-exclude.txt"

OUT="${1:-}"
[ -n "$OUT" ] || { echo "usage: ops/publish-export.sh <outdir>" >&2; exit 2; }

[ -f "$LIST" ] || { echo "missing exclusion list: $LIST" >&2; exit 1; }

# The snapshot is built fresh: refuse to scribble over an existing non-empty tree.
if [ -d "$OUT" ] && [ -n "$(ls -A "$OUT" 2>/dev/null)" ]; then
  echo "refusing: output dir '$OUT' exists and is not empty" >&2
  exit 1
fi
mkdir -p "$OUT"

# 1. HEAD's tracked files, no history.
git -C "$ROOT" archive HEAD | tar -x -C "$OUT"

# 2. Prune the canonical exclude list. Patterns are globs relative to the export root;
#    a trailing `/` is a directory subtree. dotglob lets `.claude-local` match.
shopt -s globstar nullglob dotglob
pruned=0
while IFS= read -r line || [ -n "$line" ]; do
  line="${line%$'\r'}"
  case "$line" in ''|\#*) continue ;; esac
  for m in "$OUT"/$line; do
    # A word with no glob metacharacter is NOT pathname-expanded, so nullglob never fires for a
    # literal like `ops/shift-log.md`: the loop sees the literal string. Test existence to tell a
    # real match from an unmatched literal; also catch broken symlinks.
    [ -e "$m" ] || [ -L "$m" ] || continue
    rm -rf -- "$m"
    echo "pruned: ${m#"$OUT"/}"
    pruned=$((pruned + 1))
  done
done < "$LIST"
shopt -u globstar nullglob dotglob

echo "publish-export: wrote fresh snapshot to $OUT (pruned $pruned excluded path(s))."
