#!/usr/bin/env bash
# Apply the chosen license variant to the repository root (#101, #114).
#
#   licensing/apply.sh dual     # MIT OR Apache-2.0  -> LICENSE, LICENSE-MIT, LICENSE-APACHE, NOTICE, CONTRIBUTING.md
#   licensing/apply.sh apache   # Apache-2.0 only    -> LICENSE, NOTICE, CONTRIBUTING.md
#
# Copies files to the repo root AND sets Cargo.toml [workspace.package].license to the chosen
# expression. Every member crate inherits that field (license.workspace = true), so the pick
# propagates from this ONE place — no per-manifest edits, no 10-way sed. Does NOT commit.
# Review with `git status`, then commit.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
choice="${1:-}"

# Set [workspace.package].license = "<expr>" in the root manifest. Scoped to that section so a
# future dependency named `license` cannot be caught; fails loudly if the field is missing.
set_workspace_license() {
  local expr="$1" tmp
  tmp="$(mktemp)"
  awk -v expr="$expr" '
    /^\[workspace\.package\][[:space:]]*$/ { insec = 1 }
    insec && /^\[/ && !/^\[workspace\.package\][[:space:]]*$/ { insec = 0 }
    insec && /^license[[:space:]]*=/ { print "license = \"" expr "\""; found = 1; next }
    { print }
    END { if (!found) exit 3 }
  ' "$ROOT/Cargo.toml" > "$tmp" || { rm -f "$tmp"; echo "apply.sh: no license field in [workspace.package] of Cargo.toml" >&2; exit 1; }
  mv "$tmp" "$ROOT/Cargo.toml"
}

case "$choice" in
  dual)
    cp "$HERE/dual-mit-apache-2.0/LICENSE-MIT"    "$ROOT/LICENSE-MIT"
    cp "$HERE/dual-mit-apache-2.0/LICENSE-APACHE" "$ROOT/LICENSE-APACHE"
    cp "$HERE/dual-mit-apache-2.0/NOTICE"         "$ROOT/NOTICE"
    cp "$HERE/dual-mit-apache-2.0/CONTRIBUTING.md" "$ROOT/CONTRIBUTING.md"
    printf 'Jack is licensed under either of\n\n  * MIT (see LICENSE-MIT)\n  * Apache License, Version 2.0 (see LICENSE-APACHE)\n\nat your option.\n' > "$ROOT/LICENSE"
    set_workspace_license "MIT OR Apache-2.0"
    echo "applied: dual (MIT OR Apache-2.0) -> LICENSE, LICENSE-MIT, LICENSE-APACHE, NOTICE, CONTRIBUTING.md; Cargo.toml [workspace.package].license = \"MIT OR Apache-2.0\""
    ;;
  apache)
    cp "$HERE/apache-2.0/LICENSE"          "$ROOT/LICENSE"
    cp "$HERE/apache-2.0/NOTICE"           "$ROOT/NOTICE"
    cp "$HERE/apache-2.0/CONTRIBUTING.md"  "$ROOT/CONTRIBUTING.md"
    rm -f "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-APACHE"
    set_workspace_license "Apache-2.0"
    echo "applied: apache (Apache-2.0) -> LICENSE, NOTICE, CONTRIBUTING.md; Cargo.toml [workspace.package].license = \"Apache-2.0\""
    ;;
  *)
    echo "usage: licensing/apply.sh {dual|apache}" >&2
    exit 2
    ;;
esac
echo "Review with 'git status' and commit. (No files were committed.)"
