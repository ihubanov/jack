#!/usr/bin/env bash
# #106 publish-scope decision (one word -> one command).
#
#   ops/publish-scope.sh exclude   # DEFAULT / recommended — the jack-dev plugin is the dev fleet's
#                                  #   tooling, not the Jack product. Exclude `.claude-local/**` from
#                                  #   the publish surface. Enforced by the ONE canonical list
#                                  #   ops/publish-exclude.txt: ops/publish-export.sh prunes it and
#                                  #   the ip-fixtures scanner derives its skip from it. No file
#                                  #   changes here; the entry is already present by default.
#   ops/publish-scope.sh redact    # If the plugin DOES ship — redact the internal identifiers in the
#                                  #   plugin files: reference-tree path -> `<reference-repo>`,
#                                  #   internal GitLab host -> `<gitlab-host>`, gateway/proxy IPs ->
#                                  #   `<gateway>`/`<ci-egress-proxy>`. Also drops `.claude-local/`
#                                  #   from the canonical exclusion list so it is back IN the
#                                  #   publish surface (exported and scanned), not silently skipped.
#
# Either way, review with `git status`, then commit. No commit is made here.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
P="$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev"

case "${1:-}" in
  exclude)
    echo "publish-scope = EXCLUDE .claude-local/** from the publish surface."
    echo "  Enforced by the one canonical list ops/publish-exclude.txt — it already carries"
    echo "  .claude-local/, ops/publish-export.sh prunes it from the export snapshot, and the"
    echo "  ip-fixtures scanner derives its skip from the same list. No file changes needed."
    echo "  The whole leak class (the dev fleet's plugin: roles, hooks, board skills) is out of"
    echo "  the publish surface at once. This decision is recorded in the #106 ledger."
    ;;
  redact)
    [ -d "$P" ] || { echo "no plugin dir at $P" >&2; exit 1; }
    python3 - "$P" <<'PY'
import os, re, sys
p = sys.argv[1]
subs = [
    (r'/media/data/fun-noSync/tools/claude-local', '<reference-repo>'),
    (r'https://gl-dcnf-rwn\.infosec-consult\.com', 'https://<gitlab-host>'),
    (r'\bgl-dcnf-rwn\.infosec-consult\.com\b', '<gitlab-host>'),
    (r'\b172\.30\.40\.254\b', '<ci-egress-proxy>'),
    (r'\b172\.30\.40\.9\b', '<gateway>'),
    (r'gl-dcnf-rwn', '<gitlab-host>'),   # bare token (after the URL forms above)
    (r'dreamteam%2Fjack', '<group>%2F<project>'),
    (r'dreamteam/jack', '<group>/<project>'),
]
n = 0
for base, _d, files in os.walk(p):
    for fn in files:
        f = os.path.join(base, fn)
        try:
            s = open(f, encoding="utf-8").read()
        except OSError:
            continue
        o = s
        for a, b in subs:
            s = re.sub(a, b, s)
        if s != o:
            open(f, "w", encoding="utf-8").write(s)
            print("redacted", os.path.relpath(f, p))
            n += 1
print(f"redacted {n} file(s)")
PY
    # `.claude-local/` is excluded by DEFAULT — that encodes the `exclude` assumption. If we redact
    # instead, the plugin files are IN SCOPE, so drop the entry FROM THE CANONICAL LIST — never edit
    # scan.py, whose skip is derived from that list. Otherwise the export prunes the plugin AND the
    # scanner skips it, and the gate goes green while the plugin ships unscanned.
    LIST="$ROOT/ops/publish-exclude.txt"
    if [ -f "$LIST" ]; then
      sed -i '\#^\.claude-local/\s*$#d' "$LIST"
      echo "removed .claude-local/ from $LIST — the plugin is back in the export + scan scope."
    fi
    echo "NOTE: this changes the plugin's hook defaults — if the plugin ships AND runs on a"
    echo "      machine that has the reference tree, set JACK_REFERENCE_TREE to point at it."
    ;;
  *)
    echo "usage: ops/publish-scope.sh {exclude|redact}" >&2
    exit 2
    ;;
esac
echo "Review with 'git status' and commit. (No commit made.)"
