#!/usr/bin/env bash
# Seed a public repo's INITIAL commit from a FRESH publish export (#112, #126, plan §6.4.1).
#
#   ops/publish-push.sh <remote>
#   ops/publish-push.sh --self-test
#
# The ONE way to defeat ops/publish-export.sh + ops/publish-gate.sh is to publish the WRONG WAY:
# push or mirror THIS repository instead of consuming the export. That ships this history plus the
# excluded paths (.claude-local/**, ops/shift-log.md) — and a later `git rm` does not un-ship them.
# This script makes "publication consumes the export" ENFORCED rather than documented: it seeds the
# target from a freshly built export tree and REFUSES (non-zero, with a NAMED reason) unless ALL of
#
#   1. ops/publish-gate.sh is GREEN on a FRESHLY BUILT export — built here at run time into a temp
#      dir; a stale directory left lying around is never trusted (see the freshness check below);
#   2. the target has NO history — no refs exist yet (it is an empty, un-seeded repo);
#   3. the remote does NOT resolve to THIS repository — neither this repo's root nor any of its
#      configured remotes.
#
# It does NOT authorise publication and does NOT publish on its own: it acts ONLY when invoked
# explicitly with a remote. There is no default remote, no cron, no auto-push. Publication itself
# is operator-reserved (#112).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"

refuse() { echo "REFUSE [$1]: $2" >&2; exit 1; }

# --- canonicalize a remote (local path or URL) for the self-remote comparison ---------------
# Local paths -> realpath (trailing `.git`/`/` stripped). URLs / scp-like -> scheme and user
# stripped, trailing `.git` removed: "host/path". No network is consulted here.
canon_remote() {
  local u="$1" p
  u="${u%/}"
  case "$u" in
    *://*)  u="${u#*://}"; u="${u#*@}"; echo "${u%.git}"; return ;;
    *@*:*)  u="${u#*@}"; echo "${u%%:*}/${u#*:}"; return ;;
  esac
  if [ -e "$u" ] || [ -L "$u" ]; then
    p="$(realpath -m -- "${u%.git}")"; echo "${p%/}"; return
  fi
  echo "${u%.git}"
}

# --- does <remote> resolve to THIS repository (its root or any configured remote)? ----------
self_remote_matches() {
  local target rt u cu
  target="$(canon_remote "$1")"
  rt="$(realpath -m -- "$ROOT")"; rt="${rt%/}"
  [ "$target" = "$rt" ] && return 0
  while IFS= read -r u; do
    [ -n "$u" ] || continue
    cu="$(canon_remote "$u")"
    [ "$target" = "$cu" ] && return 0
  done < <(git -C "$ROOT" remote -v 2>/dev/null | awk '{print $2}' | LC_ALL=C sort -u)
  return 1
}

case "${1:-}" in
  --self-test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    fails=0
    ok()  { echo "  ok:   $1"; }
    bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

    # --- GREEN on the clean path: a fresh export, an empty local bare repo, no self-remote ----
    clean_bare="$tmp/clean.git"; git init -q --bare "$clean_bare"
    if out="$(unset PUBLISH_PUSH_EXPORT_DIR; "$HERE/publish-push.sh" "$clean_bare" 2>&1)"; then
      n="$(git -C "$clean_bare" rev-list --count refs/heads/main 2>/dev/null || echo 0)"
      if [ "$n" = "1" ] \
         && ! git -C "$clean_bare" ls-tree -r --name-only refs/heads/main \
              | grep -qE '(^|/)\.claude-local/|^ops/shift-log\.md$'; then
        ok "clean path GREEN — seeded 1 initial commit, no excluded path in the tree"
      else
        bad "clean path seeded, but commit/exclusion check failed (commits=$n)"
      fi
    else
      bad "clean path REFUSED (expected GREEN): $out"
    fi

    # --- RED: stale export (a directory that is NOT a fresh build of HEAD) --------------------
    stale="$tmp/stale"; "$HERE/publish-export.sh" "$stale" >/dev/null
    : > "$stale/STALE_MARKER"        # perturbs the tree: not byte-identical to HEAD's export
    empty_bare="$tmp/empty.git"; git init -q --bare "$empty_bare"
    if out="$(PUBLISH_PUSH_EXPORT_DIR="$stale" "$HERE/publish-push.sh" "$empty_bare" 2>&1)"; then
      bad "stale-export: expected REFUSE, got SUCCESS"
    elif printf '%s' "$out" | grep -q 'REFUSE \[stale-export\]'; then
      ok "stale-export RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
    else
      bad "stale-export: refused for the WRONG reason: $out"
    fi

    # --- RED: non-empty target (already has history) ------------------------------------------
    busy="$tmp/busy.git"; git init -q --bare "$busy"
    seed="$tmp/seed"; git init -q "$seed"; : > "$seed/x"
    git -C "$seed" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
    git -C "$seed" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m x
    git -C "$seed" push -q "$busy" HEAD:refs/heads/main
    if out="$(unset PUBLISH_PUSH_EXPORT_DIR; "$HERE/publish-push.sh" "$busy" 2>&1)"; then
      bad "non-empty target: expected REFUSE, got SUCCESS"
    elif printf '%s' "$out" | grep -q 'REFUSE \[target-not-empty\]'; then
      ok "non-empty target RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
    else
      bad "non-empty target: refused for the WRONG reason: $out"
    fi

    # --- RED: self-remote (the target IS this repository / one of its remotes) -----------------
    origin_url="$(git -C "$ROOT" remote get-url origin 2>/dev/null || true)"
    [ -n "$origin_url" ] || origin_url="$ROOT"
    if out="$(unset PUBLISH_PUSH_EXPORT_DIR; "$HERE/publish-push.sh" "$origin_url" 2>&1)"; then
      bad "self-remote: expected REFUSE, got SUCCESS"
    elif printf '%s' "$out" | grep -q 'REFUSE \[self-remote\]'; then
      ok "self-remote RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
    else
      bad "self-remote: refused for the WRONG reason: $out"
    fi

    if [ "$fails" -ne 0 ]; then
      echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
    fi
    echo "SELF-TEST PASS: clean path GREEN; stale-export, target-not-empty and self-remote all RED."
    exit 0
    ;;
  ""|--help|-h)
    echo "usage: ops/publish-push.sh <remote>     (seed an EMPTY remote from a fresh export)" >&2
    echo "       ops/publish-push.sh --self-test  (prove the refusals are real; no network)" >&2
    exit 2
    ;;
esac

remote="$1"

# 1. The target must NOT be this repository (nor one of its remotes) — the wrong-way guard. -----
if self_remote_matches "$remote"; then
  refuse self-remote "target '$remote' resolves to THIS repository or one of its remotes; consume the EXPORT, do not mirror this repo"
fi

# 2. The target must have NO history yet. -------------------------------------------------------
if ! lsout="$(git ls-remote --heads --tags "$remote" 2>/dev/null)"; then
  refuse target-unreadable "cannot read target '$remote' (unreachable, or not a repository)"
fi
if [ -n "$lsout" ]; then
  refuse target-not-empty "target '$remote' already has refs/history — refusing to seed an initial commit over it"
fi

# 3. Fresh export at run time + gate GREEN on it. Publicity: only a fresh build is trusted. -----
# PUBLISH_PUSH_EXPORT_DIR is a SELF-TEST seam ONLY: a supplied tree is accepted ONLY if it is
# byte-identical to a fresh build of HEAD, so a stale directory left lying around is refused. It is
# NOT a production shortcut — the same bytes a fresh build would produce are all it can ever supply.
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
"$HERE/publish-export.sh" "$tmp" >/dev/null
export_dir="$tmp"
if [ -n "${PUBLISH_PUSH_EXPORT_DIR:-}" ]; then
  if [ ! -d "$PUBLISH_PUSH_EXPORT_DIR" ] \
     || ! diff -rq "$tmp" "$PUBLISH_PUSH_EXPORT_DIR" >/dev/null 2>&1; then
    refuse stale-export "provided export dir '${PUBLISH_PUSH_EXPORT_DIR}' is not a fresh build of HEAD — build the export at run time"
  fi
  export_dir="$PUBLISH_PUSH_EXPORT_DIR"
fi
if ! "$HERE/publish-gate.sh" "$export_dir" >/dev/null; then
  refuse gate-red "publish-gate is RED on the fresh export — an excluded path is present; refusing to publish"
fi

# 4. Seed the initial commit from the export tree and push it. ---------------------------------
stage="$(mktemp -d)"; trap 'rm -rf "$tmp" "$stage"' EXIT
cp -a "$export_dir"/. "$stage"/
sha="$(git -C "$ROOT" rev-parse --short HEAD)"
git -C "$stage" init -q
git -C "$stage" -c user.name="jack-publish" -c user.email="jack-publish@localhost" \
  -c commit.gpgsign=false add -A
git -C "$stage" -c user.name="jack-publish" -c user.email="jack-publish@localhost" \
  -c commit.gpgsign=false commit -q -m "Initial public export of Jack (source $sha)"
git -C "$stage" push "$remote" HEAD:refs/heads/main

echo "publish-push: seeded '$remote' from a fresh export (source $sha; no prior history, no excluded path)."
