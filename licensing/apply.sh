#!/usr/bin/env bash
# Apply the chosen license variant to the repository root (#101).
#
#   licensing/apply.sh dual     # MIT OR Apache-2.0  -> LICENSE, LICENSE-MIT, LICENSE-APACHE, NOTICE, CONTRIBUTING.md
#   licensing/apply.sh apache   # Apache-2.0 only    -> LICENSE, NOTICE, CONTRIBUTING.md
#
# Copies files to the repo root; does NOT commit. Review with `git status`, then commit.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
choice="${1:-}"

case "$choice" in
  dual)
    cp "$HERE/dual-mit-apache-2.0/LICENSE-MIT"    "$ROOT/LICENSE-MIT"
    cp "$HERE/dual-mit-apache-2.0/LICENSE-APACHE" "$ROOT/LICENSE-APACHE"
    cp "$HERE/dual-mit-apache-2.0/NOTICE"         "$ROOT/NOTICE"
    cp "$HERE/dual-mit-apache-2.0/CONTRIBUTING.md" "$ROOT/CONTRIBUTING.md"
    printf 'Jack is licensed under either of\n\n  * MIT (see LICENSE-MIT)\n  * Apache License, Version 2.0 (see LICENSE-APACHE)\n\nat your option.\n' > "$ROOT/LICENSE"
    echo "applied: dual (MIT OR Apache-2.0) -> LICENSE, LICENSE-MIT, LICENSE-APACHE, NOTICE, CONTRIBUTING.md"
    ;;
  apache)
    cp "$HERE/apache-2.0/LICENSE"          "$ROOT/LICENSE"
    cp "$HERE/apache-2.0/NOTICE"           "$ROOT/NOTICE"
    cp "$HERE/apache-2.0/CONTRIBUTING.md"  "$ROOT/CONTRIBUTING.md"
    rm -f "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-APACHE"
    echo "applied: apache (Apache-2.0) -> LICENSE, NOTICE, CONTRIBUTING.md"
    ;;
  *)
    echo "usage: licensing/apply.sh {dual|apache}" >&2
    exit 2
    ;;
esac
echo "Review with 'git status' and commit. (No files were committed.)"
