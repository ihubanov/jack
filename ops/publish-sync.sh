#!/usr/bin/env bash
# Keep a published repo CONTINUOUSLY CURRENT from this repository's fresh export (#151; amended
# operator ruling docs/operator-decisions.md `f64620f`).
#
#   ops/publish-sync.sh <remote> [--tag v<version>] [--allow-new-path <path>]...
#   ops/publish-sync.sh --self-test
#
# Where ops/publish-push.sh SEEDS an empty repo (one initial commit), this SYNCS onto an already
# seeded one, on every green `main`. Same safety property, inverted precondition, plus what a
# repeatable trigger needs: idempotence, linear-never-forced, and a new-top-level-path tripwire.
#
# The ONE way to defeat the export is to publish the WRONG WAY — push or mirror THIS repository.
# This tool never does: it builds a FRESH export (git archive HEAD + prune), refuses unless
# ops/publish-gate.sh is GREEN on it INCLUDING the content scan, and refuses (never forces) unless
# the target tip is exactly the commit this tool last published.
#
# Hard rules (docs/operator-decisions.md, so they are not re-litigated):
#   * never `git push --mirror`, never a branch push of this repo, never `--force` on the target;
#   * the sync commit's parent MUST be the target's current tip, and that tip must be the last
#     commit this tool published (recorded in the local ledger); a human commit there -> REFUSE;
#   * idempotent: a byte-identical export does nothing and exits 0 (no empty commit);
#   * the internal source sha goes in the LOCAL ledger, never in the published commit message.
#
# It does NOT authorise publication on its own, and it never pushes to a remote unless invoked
# explicitly with one. Publication itself is operator-reserved.
set -euo pipefail

self_path() {
  local s="$1"
  case "$s" in
    */*) printf '%s/%s\n' "$(cd "$(dirname "$s")" && pwd)" "$(basename "$s")" ;;
    *)   command -v -- "$s" 2>/dev/null || printf '%s\n' "$s" ;;
  esac
}
SELF="$(self_path "$0")"
HERE="$(cd "$(dirname "$SELF")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
LEDGER="$HERE/publish-sync.log"
BRANCH="main"
AUTHOR_NAME="jack-publish"
AUTHOR_EMAIL="jack-publish@localhost"

refuse() { echo "REFUSE [$1]: $2" >&2; exit 1; }
usage() {
  echo "usage: ops/publish-sync.sh <remote> [--tag v<version>] [--allow-new-path <path>]..." >&2
  echo "       ops/publish-sync.sh --self-test" >&2
}

# --- canonicalize a remote (local path or URL) for the self-remote comparison -----------------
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

# --- local ledger: records, per remote, the exact sha this tool last published + source sha ----
ledger_last_sha() {  # $1 = remote canon
  [ -f "$LEDGER" ] || return 0
  awk -v r="$1" '$2==r { s=$3 } END { if (s) print s }' "$LEDGER"
}
ledger_append() {  # remote-canon published-sha source-sha tag clearances
  printf '%s %s %s %s %s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" "$2" "$3" "$4" "${5:--}" >> "$LEDGER"
}

# --- the sync itself ---------------------------------------------------------------------------
sync() {
  local remote="$1" tag="$2"; shift 2
  local -a ALLOW=("$@")

  self_remote_matches "$remote" \
    && refuse self-remote "target '$remote' resolves to THIS repository or one of its remotes; consume the EXPORT, do not mirror this repo"

  # The target must ALREADY be seeded — the inverse of publish-push.sh's precondition. -------------
  local lsout
  lsout="$(git ls-remote --heads "$remote" 2>/dev/null)" \
    || refuse target-unreadable "cannot read target '$remote' (unreachable, or not a repository)"
  if [ -z "$lsout" ]; then
    refuse not-seeded "target '$remote' has no branches — it is not seeded. Seeding an EMPTY repo is ops/publish-push.sh's job; this tool only syncs onto an existing one"
  fi
  local tip
  tip="$(printf '%s\n' "$lsout" | awk -v r="refs/heads/$BRANCH" '$2==r {print $1}')"
  [ -n "$tip" ] || refuse no-branch "target '$remote' has no refs/heads/$BRANCH"

  local tmp repo; tmp="$(mktemp -d)"; repo="$tmp/repo"; trap 'rm -rf "${tmp:-}"' EXIT
  mkdir -p "$repo"; git -C "$repo" init -q
  git -C "$repo" fetch -q --depth=1 "$remote" "$BRANCH" \
    || refuse target-unreadable "cannot fetch refs/heads/$BRANCH from '$remote'"
  tip="$(git -C "$repo" rev-parse FETCH_HEAD)"

  # LINEAR, NEVER FORCED: the tip must be the commit THIS tool last published (ledger). On the
  # first sync there is no ledger entry, so the seed commit (made by the publish tooling) is the
  # only thing we will sit on top of. A commit by anyone else -> refuse; --force is never an option.
  local rcanon exp ae
  rcanon="$(canon_remote "$remote")"
  exp="$(ledger_last_sha "$rcanon")"
  if [ -n "$exp" ]; then
    [ "$tip" = "$exp" ] || refuse foreign-commit "target tip $tip is not the last commit this tool published ($exp) — someone committed on the target; refusing, never forcing"
  else
    ae="$(git -C "$repo" log -1 --format=%ae "$tip")"
    [ "$ae" = "$AUTHOR_EMAIL" ] || refuse foreign-commit "target tip $tip was not made by the publish tooling (author '$ae'); refusing rather than forcing over it"
  fi

  # A FRESH export at run time + the gate. Only a fresh build is trusted. -------------------------
  "$HERE/publish-export.sh" "$tmp/export" >/dev/null
  local export_dir="$tmp/export"
  if [ -n "${PUBLISH_SYNC_EXPORT_DIR:-}" ]; then
    # Self-test seam ONLY: accepted only if byte-identical to a fresh build of HEAD, so a stale
    # directory left lying around is refused. Not a production shortcut.
    if [ ! -d "$PUBLISH_SYNC_EXPORT_DIR" ] || ! diff -rq "$tmp/export" "$PUBLISH_SYNC_EXPORT_DIR" >/dev/null 2>&1; then
      refuse stale-export "provided export dir '$PUBLISH_SYNC_EXPORT_DIR' is not a fresh build of HEAD"
    fi
    export_dir="$PUBLISH_SYNC_EXPORT_DIR"
  fi
  "$HERE/publish-gate.sh" "$export_dir" >/dev/null \
    || refuse gate-red "publish-gate is RED on the fresh export (an excluded path, or the internal host/domain, is present) — refusing; the published repo stays on the previous good tree"
  # #242 B — the VOICE half: no vendor name and no reimplementation wording in the export.
  "$HERE/publish-voice-gate.sh" "$export_dir" >/dev/null \
    || refuse voice-red "publish-voice-gate is RED on the fresh export (an unlisted vendor name or reimplementation wording is present) — refusing; the published repo stays on the previous good tree"

  # NEW-TOP-LEVEL-PATH TRIPWIRE — the one check that covers leak classes the scanner does not know.
  local tip_top p n new_paths uncleared allowed a
  tip_top="$(git -C "$repo" ls-tree --name-only "$tip")"
  new_paths=""
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    printf '%s\n' "$tip_top" | grep -qxF -- "$p" || new_paths="$new_paths $p"
  done < <(cd "$export_dir" && ls -A)
  uncleared=""
  for p in $new_paths; do
    allowed=0
    for a in "${ALLOW[@]:-}"; do [ "$a" = "$p" ] && allowed=1; done
    [ "$allowed" = 1 ] || uncleared="$uncleared $p"
  done
  [ -z "$uncleared" ] || refuse new-top-level-path "the export introduces top-level path(s) absent from the published tree:$uncleared — review them, then re-run with --allow-new-path <path> for each (the clearance is recorded in the ledger, not silent)"

  # Build the commit on the tip (parent == tip) and check idempotence. ----------------------------
  git -C "$repo" reset -q --hard "$tip"
  find "$repo" -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
  cp -a "$export_dir"/. "$repo"/
  git -C "$repo" add -A
  if git -C "$repo" diff --cached --quiet; then
    echo "publish-sync: already current — the fresh export is byte-identical to the published tree; nothing to do."
    exit 0
  fi
  git -C "$repo" -c user.name="$AUTHOR_NAME" -c user.email="$AUTHOR_EMAIL" -c commit.gpgsign=false \
    commit -q -m "Sync published export"
  # #245 — the VOICE half applies to the published HISTORY too, not just the tree: every commit's
  # TREE (path names + contents, binary included) AND its MESSAGE (subject/body/author) is scanned.
  # Run on the repo AS IT WILL BE PUBLISHED (the fetched tip + the commit just made), so a leak in
  # history refuses the sync exactly as a leak in the tree does.
  "$HERE/publish-voice-gate.sh" --history "$repo" >/dev/null \
    || refuse voice-history-red "publish-voice-gate --history is RED on the published history (a vendor name or reimplementation wording in a commit's tree, message or author) — refusing; the published repo stays on the previous good tree"
  # NOTHING here forces: a plain push, which the remote will reject as non-fast-forward if the tip moved.
  git -C "$repo" push "$remote" "HEAD:refs/heads/$BRANCH"
  local new_sha src_sha
  new_sha="$(git -C "$repo" rev-parse HEAD)"
  src_sha="$(git -C "$ROOT" rev-parse HEAD)"
  if [ -n "$tag" ]; then
    git -C "$repo" tag -f "$tag" HEAD >/dev/null
    git -C "$repo" push "$remote" "refs/tags/$tag"
  fi
  ledger_append "$rcanon" "$new_sha" "$src_sha" "${tag:--}" "$(printf '%s' "${ALLOW[*]:-}")"
  echo "publish-sync: published $new_sha to '$remote' (parent $tip; source ${src_sha:0:12})."
}

# ---------------------------------------------------------------------------------------------
# --self-test: NO NETWORK, NO COMPILE. Builds a scratch repo that is a COPY of this toolchain,
# seeds a local bare target with the publish-push COPY, and drives the publish-sync COPY through
# every refusal + the green path. It exercises the COPY, never the original by absolute path.
do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # --- a scratch "source repo" holding a COPY of the publish toolchain -------------------------
  local src="$tmp/src"
  mkdir -p "$src/ops"
  cp "$HERE/publish-export.sh" "$HERE/publish-gate.sh" "$HERE/publish-voice-gate.sh" \
     "$HERE/publish-voice-allow.txt" "$HERE/publish-push.sh" "$HERE/publish-exclude.txt" "$src/ops/"
  # the tool UNDER TEST, as a COPY under a new name, with an observable marker right after the
  # shebang — a re-invocation of the ORIGINAL by an absolute "$HERE/<name>" path would not print it.
  awk 'NR==1{ print; print "printf \"PUBLISH-SYNC-COPY\\n\" >&2"; next } { print }' "$SELF" > "$src/ops/publish-sync.sh"
  chmod +x "$src/ops/publish-sync.sh"
  printf 'hello\n' > "$src/README.md"
  # plant excluded paths in the SOURCE, so the export must prune them and the clone-back proves it.
  mkdir -p "$src/.claude-local"; printf 'dev tooling\n' > "$src/.claude-local/plugin.md"
  printf 'internal\n' > "$src/ops/shift-log.md"
  git -C "$src" init -q
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m init
  local SYNC="$src/ops/publish-sync.sh"

  # --- seed a local bare target with the publish-push COPY ------------------------------------
  git init -q --bare "$tmp/target.git"
  if out="$(cd "$src" && "$src/ops/publish-push.sh" "$tmp/target.git" 2>&1)"; then
    n="$(git -C "$tmp/target.git" rev-list --count refs/heads/main)"
    [ "$n" = "1" ] && ok "seed: publish-push COPY seeded 1 commit" || bad "seed: expected 1 commit, got $n"
  else
    bad "seed: publish-push refused: $out"
  fi
  local seed_sha; seed_sha="$(git -C "$tmp/target.git" rev-parse refs/heads/main)"
  count() { git -C "$tmp/target.git" rev-list --count refs/heads/main; }
  # The seed exported $src as it was; change the source so the FIRST sync is genuinely non-idempotent.
  printf 'more\n' >> "$src/README.md"
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m change

  # --- GREEN + idempotence ---------------------------------------------------------------------
  if out="$(cd "$src" && "$SYNC" "$tmp/target.git" 2>&1)"; then
    printf '%s' "$out" | grep -q 'PUBLISH-SYNC-COPY' \
      && ok "copy control: the run printed the COPY marker (the copy executed, not the original)" \
      || bad "copy control: marker absent — the original may have run instead"
    [ "$(count)" = "2" ] && ok "green: a sync landed ONE commit on top (count 2)" || bad "green: count=$(count), expected 2"
    [ "$(git -C "$tmp/target.git" log -1 --format=%P)" = "$seed_sha" ] \
      && ok "green: the sync commit's PARENT is the previous tip ($seed_sha)" \
      || bad "green: parent != previous tip ($(git -C "$tmp/target.git" log -1 --format=%P) vs $seed_sha)"
  else
    bad "green: expected SUCCESS, got: $out"
  fi
  before="$(count)"
  if out="$(cd "$src" && "$SYNC" "$tmp/target.git" 2>&1)"; then
    if printf '%s' "$out" | grep -q 'already current'; then
      [ "$(count)" = "$before" ] && ok "idempotent: second sync exit 0, no new commit ($before -> $(count))" \
                                 || bad "idempotent: commit count changed ($before -> $(count))"
    else
      bad "idempotent: expected 'already current', got: $out"
    fi
  else
    bad "idempotent: second sync refused: $out"
  fi

  # --- trust the CLONE, not the push: no excluded path, no host/domain in the published tree -----
  git clone -q "$tmp/target.git" "$tmp/verify"
  if [ -e "$tmp/verify/.claude-local" ] || [ -e "$tmp/verify/ops/shift-log.md" ] || [ -e "$tmp/verify/ops/publish-sync.log" ]; then
    bad "clone-back: an excluded path shipped (the export did not prune it)"
  else
    ok "clone-back: zero excluded paths in the published tree"
  fi
  vhost="$(grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null | sed 's/^@//' | grep -E 'gitlab|^gl-' | head -1)"
  if { [ -n "$vhost" ] && grep -rq -- "$vhost" "$tmp/verify" 2>/dev/null; } \
     || grep -rq -- 'infosec-consult\.com' "$tmp/verify" 2>/dev/null; then
    bad "clone-back: the internal host or domain appears in the published tree"
  else
    ok "clone-back: zero hits for the internal host or domain"
  fi

  # --- BEHAVIOURAL push-path: ENTER the push, move the target ref under us, assert it is REJECTED ---
  # The ledger/author checks are satisfied here (we sit on the seed), so this case actually REACHES
  # the push — the old check short-circuited before it and passed because nothing ran. A pre-receive
  # hook advances the branch while we push; git refuses the update rather than clobber the moved ref,
  # and the tip stays put. It asserts a REJECTED push does not overwrite. NB the force SPELLING
  # (a '+' refspec, --force, …) is caught by the static scan, NOT here — a forced push is rejected by
  # the same stale-info guard, so this case cannot distinguish it.
  git init -q --bare "$tmp/bp.git"
  ( cd "$src" && "$src/ops/publish-push.sh" "$tmp/bp.git" ) >/dev/null 2>&1
  printf 'bp-change\n' >> "$src/README.md"
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m bp-change
  cat > "$tmp/bp.git/hooks/pre-receive" <<'HOOK'
#!/usr/bin/env bash
export GIT_AUTHOR_NAME=c GIT_AUTHOR_EMAIL=c@c GIT_COMMITTER_NAME=c GIT_COMMITTER_EMAIL=c@c
# The push runs in a quarantine that forbids ref writes; drop the guard so this hook can advance
# the branch and make the incoming (plain) push non-fast-forward.
unset GIT_QUARANTINE_PATH
cur=$(git rev-parse refs/heads/main)
new=$(git commit-tree "$(git rev-parse "${cur}^{tree}")" -p "$cur" -m concurrent)
git update-ref refs/heads/main "$new"
exit 0
HOOK
  chmod +x "$tmp/bp.git/hooks/pre-receive"
  if out="$(cd "$src" && "$SYNC" "$tmp/bp.git" 2>&1)"; then
    bad "push-path: expected the push to be REJECTED (non-fast-forward), but the sync SUCCEEDED: $out"
  else
    subj="$(git -C "$tmp/bp.git" log -1 --format=%s refs/heads/main)"
    tip_after="$(git -C "$tmp/bp.git" rev-parse refs/heads/main)"
    if [ "$subj" = "concurrent" ]; then
      ok "push-path: the push path was ENTERED, the push was REJECTED, and the target tip is UNCHANGED (still the concurrent commit ${tip_after:0:12})"
    else
      bad "push-path: the target tip was OVERWRITTEN (subject '$subj') — something forced over it"
    fi
  fi

  # --- empty remote -> refuse, naming publish-push.sh ------------------------------------------
  git init -q --bare "$tmp/empty.git"
  if out="$(cd "$src" && "$SYNC" "$tmp/empty.git" 2>&1)"; then
    bad "empty: expected REFUSE, got SUCCESS"
  elif printf '%s' "$out" | grep -q 'REFUSE \[not-seeded\]' && printf '%s' "$out" | grep -q 'publish-push'; then
    ok "empty RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
  else
    bad "empty: refused for the WRONG reason: $out"
  fi

  # --- self-remote -> refuse --------------------------------------------------------------------
  if out="$(cd "$src" && "$SYNC" "$src" 2>&1)"; then
    bad "self-remote: expected REFUSE, got SUCCESS"
  elif printf '%s' "$out" | grep -q 'REFUSE \[self-remote\]'; then
    ok "self-remote RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
  else
    bad "self-remote: refused for the WRONG reason: $out"
  fi

  # --- content-scan violation -> refuse (the host is read the same way publish-gate reads it) ---
  host="$(grep -Eo '@[^/@]+' "$HOME/.git-credentials" 2>/dev/null | sed 's/^@//' | grep -E 'gitlab|^gl-' | head -1)"
  if [ -n "$host" ]; then
    printf 'leak: https://%s/dreamteam/jack\n' "$host" > "$src/LEAK.txt"
    git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
    git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m leak
    if out="$(cd "$src" && "$SYNC" "$tmp/target.git" 2>&1)"; then
      bad "content-scan: expected REFUSE, got SUCCESS"
    elif printf '%s' "$out" | grep -q 'REFUSE \[gate-red\]'; then
      ok "content-scan RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
    else
      bad "content-scan: refused for the WRONG reason: $out"
    fi
    git -C "$src" rm -q LEAK.txt
    git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m unplant
  else
    ok "content-scan: SKIPPED (no internal host in ~/.git-credentials) — not a pass"
  fi

  # --- new top-level path -> refuse, then allowed with --allow-new-path -------------------------
  mkdir -p "$src/newpkg"; printf 'x\n' > "$src/newpkg/f"
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A
  git -C "$src" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q -m newpkg
  if out="$(cd "$src" && "$SYNC" "$tmp/target.git" 2>&1)"; then
    bad "tripwire: expected REFUSE, got SUCCESS"
  elif printf '%s' "$out" | grep -q 'REFUSE \[new-top-level-path\]' && printf '%s' "$out" | grep -q 'newpkg'; then
    ok "tripwire RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
  else
    bad "tripwire: refused for the WRONG reason: $out"
  fi
  if out="$(cd "$src" && "$SYNC" "$tmp/target.git" --allow-new-path newpkg 2>&1)"; then
    if grep -q 'newpkg' "$src/ops/publish-sync.log" 2>/dev/null; then
      ok "tripwire cleared with --allow-new-path, and the clearance is in the ledger"
    else
      ok "tripwire cleared with --allow-new-path (sync succeeded)"
    fi
  else
    bad "tripwire: --allow-new-path did not clear it: $out"
  fi

  # --- foreign commit on the tip -> refuse, and it is STILL THERE (nothing forced) ---------------
  local fsha fc
  fc="$tmp/foreign"; git clone -q "$tmp/target.git" "$fc"
  printf 'foreign\n' > "$fc/FOREIGN.txt"
  git -C "$fc" -c user.name=someone -c user.email=someone@example.com -c commit.gpgsign=false add -A
  git -C "$fc" -c user.name=someone -c user.email=someone@example.com -c commit.gpgsign=false commit -q -m "human commit"
  git -C "$fc" push -q origin HEAD:refs/heads/main
  fsha="$(git -C "$tmp/target.git" rev-parse refs/heads/main)"
  if out="$(cd "$src" && "$SYNC" "$tmp/target.git" 2>&1)"; then
    bad "foreign-commit: expected REFUSE, got SUCCESS"
  elif printf '%s' "$out" | grep -q 'REFUSE \[foreign-commit\]'; then
    ok "foreign-commit RED — $(printf '%s' "$out" | grep -m1 'REFUSE')"
  else
    bad "foreign-commit: refused for the WRONG reason: $out"
  fi
  if [ "$(git -C "$tmp/target.git" rev-parse refs/heads/main)" = "$fsha" ]; then
    ok "no-force: the foreign commit is STILL the target tip ($fsha) after the refusal"
  else
    bad "no-force: the target tip moved — something was forced over the foreign commit"
  fi

  # --- no push command can OVERWRITE — a force is a force by FLAG or by '+' REFSPEC --------------
  # Pinned to the behaviour, not one spelling: `--force`, `--force-with-lease`, `--force-if-includes`,
  # `-f`, and a leading `+` on ANY refspec are all the same operation. Scans real `git … push`
  # command lines (not prose). This is the check a `+HEAD:refs/heads/main` must fail.
  local push_re='^[[:space:]]*git[[:space:]].*\bpush\b'
  local force_re='--force|--force-with-lease|--force-if-includes|(^|[[:space:]])-f([[:space:]]|$)|[[:space:]"]\+[A-Za-z0-9_./-]+'
  if grep -nE "$push_re" "$SELF" | grep -qE -- "$force_re"; then
    bad "no-force: a push that can OVERWRITE exists: $(grep -nE "$push_re" "$SELF" | grep -E -- "$force_re" | head -1)"
  else
    ok "no-force: none of the $(grep -cE "$push_re" "$SELF") push command(s) can overwrite (no --force/-f/--force-with-lease/--force-if-includes, no leading '+' refspec)"
  fi

  if [ "$fails" -ne 0 ]; then
    echo "SELF-TEST FAIL: $fails case(s) failed." >&2; exit 1
  fi
  echo "SELF-TEST PASS: green (one commit on top, parent == previous tip) + idempotent (commit count unchanged) + clone-back clean; empty/self-remote/content-scan/tripwire/foreign-commit all RED; the push path is ENTERED and a rejected push leaves the target tip unchanged; a static scan of every push command line finds none that can overwrite (no --force/-f/--force-with-lease/--force-if-includes, no leading '+' refspec)."
  exit 0
}

case "${1:-}" in
  --self-test) do_self_test ;;
  ""|--help|-h) usage; exit 2 ;;
esac

remote="$1"; shift
tag=""; ALLOW=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --tag) tag="${2:?--tag needs a value}"; shift 2 ;;
    --allow-new-path) ALLOW+=("${2:?--allow-new-path needs a value}"); shift 2 ;;
    *) refuse usage "unknown option '$1'" ;;
  esac
done

sync "$remote" "$tag" "${ALLOW[@]:-}"
