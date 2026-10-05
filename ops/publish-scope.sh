#!/usr/bin/env bash
# #106 publish-scope decision (one word -> one command).
#
#   ops/publish-scope.sh exclude   # DEFAULT / recommended — the jack-dev plugin is the dev fleet's
#                                  #   tooling, not the Jack product. Exclude `.claude-local/**` from
#                                  #   the publish surface (the ip-fixtures scanner already skips it).
#                                  #   No file changes; records the decision.
#   ops/publish-scope.sh redact    # If the plugin DOES ship — redact the internal identifiers in the
#                                  #   plugin files: reference-tree path -> `<reference-repo>`,
#                                  #   internal GitLab host -> `<gitlab-host>`, gateway/proxy IPs ->
#                                  #   `<gateway>`/`<ci-egress-proxy>`.
#
# Either way, review with `git status`, then commit. No commit is made here.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
P="$ROOT/.claude-local/plugins/jack-marketplace/plugins/jack-dev"

case "${1:-}" in
  exclude)
    echo "publish-scope = EXCLUDE .claude-local/** from the publish surface."
    echo "  No file changes. The ip-fixtures scanner's SKIP set already drops .claude-local/,"
    echo "  so the whole leak class (the dev fleet's plugin: roles, hooks, board skills) is out"
    echo "  of the scanned publish surface at once. Record this decision in the #106 ledger."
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
    # The gate skips `.claude-local` by DEFAULT — that encodes the `exclude` assumption. If we redact
    # instead, the plugin files are IN SCOPE, so drop the skip or the gate stays green while the
    # plugin still leaks (a green that no longer means what it says).
    SCANPY="$ROOT/conformance/gates/ip-fixtures/scan.py"
    if [ -f "$SCANPY" ]; then
      sed -i 's/"\.claude-local", //' "$SCANPY"
      echo "un-skipped .claude-local in scan.py — the plugin is now in the gate's scope."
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
