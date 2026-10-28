#!/usr/bin/env bash
# Publish VOICE gate (#242 B): the public export must name no vendor and carry no wording that
# presents Jack as a reimplementation of "the reference".
#
#   ops/publish-voice-gate.sh [tree]                 # scan a tree (default: a fresh export)
#   ops/publish-voice-gate.sh --history <repo> [rev] # scan EVERY commit of a git repo: its TREE
#                                                     # (path names + contents, BINARY included) AND
#                                                     # its MESSAGE — subject, body, author, committer
#   ops/publish-voice-gate.sh --list [tree]          # print the hits, do not judge (for worklists)
#   ops/publish-voice-gate.sh --self-test
#
# WHY A SEPARATE GATE. ops/publish-gate.sh enforces the PATHS half of the exclusion list and
# scans for a host/IP/internal-path CLASS. It says nothing about vendor names or the "we
# reimplement the reference" Wording — the leak that shipped: README.md read "Jack is a clean-room
# reimplementation of ... the `claude-local` fork". That is a different class, with its own
# precise allowlist, so it is a different gate. Both run on the export (ops/publish-sync.sh).
#
# DENYLIST (case-insensitive) — #242. Any hit refuses the sync until it is scrubbed:
#   claude (covers claude-local) · anthropic · beast · sharpshooter · "the reference" ·
#   reimplement* · "parity with" · "rewrite plan" / REWRITE_PLAN · nirholas
#
# ALLOWLIST — ops/publish-voice-allow.txt, EXACT path:line, each with a reason (ruling 2: the wire
# names stay, as protocol identifiers in code only, with no prose around them). A hit is excused
# ONLY if its exact path:line is listed. It is deliberately not a token-substring or a path glob:
# "anthropic" is excused at the ONE line that is the wire header, not everywhere the word appears.
# Line drift therefore makes the gate RED again — the correct behaviour for a publish gate: re-land
# the allowlist on purpose. `--list` prints the live path:line to refresh it. The key is the same
# `path:line` in BOTH modes: a commit's tree is a tree, so an allowlisted wire line is excused in
# history as it is in the export. A commit MESSAGE hit is never excusable (it has no path:line).
#
# ORPHANED PINS ARE RED (#276). A key whose exact path:line exists in the tree but no longer carries
# a denylist token excuses NOTHING — the constant it was written for was removed, and the pin is now
# a standing excuse for whatever denylisted token lands on that line next. The gate reports such a
# key as ORPHANED and REDs. A key whose FILE or LINE is absent from the tree being judged is skipped
# (it cannot be judged — the self-test drives synthetic trees, and --history is a per-commit view,
# never the publish surface). The check is the HIT, not the free-text reason: the reason is prose and
# cannot be matched mechanically (an honest reason like "Test: expected egress-refusal message text"
# shares no word with its pinned string, and a pin may legitimately carry a token other than the one
# its prose names). "The pinned line still carries a denylist hit" is the sound, exact invariant.
#
# GENERATED FILES ARE NEVER ALLOWLISTABLE (#314). Before any scan, every key is RESOLVED (lexically:
# `./` dropped, `..` popped) and the gate refuses — RED, exit 1 — when the resolved path has a
# `/generated/` component or when the named file's own header declares it generated. The allowlist
# excuses a hand-written wire line; a machine-produced artifact that needs an exemption is a
# generator bug. The header prose below was the only guard until this fence, and prose did not stop
# the `anthropic` hit from landing: regenerate or fix the code — never allowlist a generated file.
#
# SCOPE — the TREE (export) and, with --history, every commit of the export history: each commit's
# TREE (path names AND contents, BINARY blobs included — #245) and each commit's MESSAGE (subject,
# body, author, committer — #245: the public git LOG is a publish surface too). It never reads the
# built binary (that is ops/vendor-voice-gate.sh's job) and it never reads docs/provenance/** or
# conformance/** — those are excluded from the export (#242 A) and are EVIDENCE, never a place to
# edit green.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition error (never a vacuous pass).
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
ALLOW="$HERE/publish-voice-allow.txt"

refuse() { echo "publish-voice-gate: $1" >&2; exit 2; }

# has_hits <hit-list> : success when the list carries a NON-whitespace byte.
# A LINEAR test. The old inline `${survivors//[[:space:]]/}` rescanned the whole string for every
# match and was quadratic: ~335 KB of raw-archive survivors took ~19 s, and a multi-MB archive spun
# for tens of minutes. A `case` glob is a single bounded pass (~0.02 s on the same input). It
# deliberately treats an all-whitespace (but NON-EMPTY) list as NO HITS — the same answer the old
# expression gave; a naive `[ -n "$survivors" ]` would change that answer.
# NOT `printf ... | grep -q`: under `set -o pipefail` an early `grep -q` exit SIGPIPEs printf and
# the pipeline reports 141, i.e. "no hits" — that would silently GREEN a RED gate.
has_hits() {
  case "${1:-}" in
    *[![:space:]]*) return 0 ;;
    *)              return 1 ;;
  esac
}

# #242 denylist, case-insensitive ERE. `claude` covers `claude-local`; `rewrite[ _-]?plan` covers
# "rewrite plan", "rewrite-plan", "rewrite_plan" and JACK_REWRITE_PLAN.
DENY='claude|anthropic|beast|sharpshooter|the[[:space:]]+reference|reimplement|parity[[:space:]]+with|rewrite[ _-]?plan|nirholas'

# ---------------------------------------------------------------------------------------------
# allowlist: path:line -> reason. Read once into a newline-delimited "path:line" set.
allow_keys() {
  [ -f "$ALLOW" ] || return 0
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    case "$line" in ''|\#*) continue ;; esac
    # entry is `path:line<TAB>reason` (or whitespace-separated); the KEY is the FIRST field.
    local key; key="$(printf '%s' "$line" | awk '{print $1}')"
    [ -n "$key" ] && printf '%s\n' "$key"
  done < "$ALLOW"
}

# #314 FENCE — a GENERATED file may never be allowlisted. The allowlist exists to excuse a
# hand-written WIRE LINE, not to bless a machine-produced artifact: a generated file that needs an
# exemption is evidence the GENERATOR should own the value (or that the file should not be
# published), never that the exemption should be widened. Its header prose was the only guard until
# this arm, and prose did not stop the `anthropic` hit.
#
# The test is on the RESOLVED path, not the literal key text: `a/generated/../plugins/x.rs` names
# nothing generated and must stay GREEN, while any key whose resolved form has a `/generated/`
# component is RED. Resolution is lexical (`./` dropped, `..` popped, no symlink or fs lookup), so
# it is deterministic and cannot be steered by a planted symlink in the export.
norm_path() {  # lexical normalization of a repo-relative path
  local p="$1" seg
  local -a parts=() out=()
  IFS='/' read -r -a parts <<< "$p"
  for seg in "${parts[@]}"; do
    case "$seg" in
      ''|.) ;;
      ..) [ "${#out[@]}" -gt 0 ] && unset 'out[-1]' ;;
      *) out+=("$seg") ;;
    esac
  done
  local IFS='/'
  printf '%s' "${out[*]}"
}

# generated_guard : exit 1 (RED) when any allowlist KEY resolves into a `/generated/` directory, or
# when the file it names declares itself generated in its HEADER. A key is `path:line`; the path is
# everything before the LAST colon.
generated_guard() {
  [ -f "$ALLOW" ] || return 0
  local key path norm
  while IFS= read -r key; do
    [ -n "$key" ] || continue
    path="${key%:*}"
    norm="$(norm_path "$path")"
    case "/$norm/" in
      *"/generated/"*)
        echo "publish-voice-gate RED: allowlist key '$key' resolves into a GENERATED directory ('$norm') — regenerate or fix the code — never allowlist a generated file" >&2
        exit 1 ;;
    esac
    [ -f "$ROOT/$norm" ] || continue
    if sed -n '1,8p' "$ROOT/$norm" | grep -qiE 'generated'; then
      echo "publish-voice-gate RED: allowlist key '$key' names a file whose HEADER declares it generated ('$norm') — regenerate or fix the code — never allowlist a generated file" >&2
      exit 1
    fi
  done < <(allow_keys)
}

# scan_tree <tree> : print "path:line:content" for every CONTENT hit, plus "<path>:0:<reason>" for
# every PATH whose NAME matches the denylist. A vendor token in a FILENAME is a MENTION in the
# public repo (it shows in the GitHub file tree) even when the contents are clean — and the content
# grep cannot see it, because `grep -r` matches line CONTENT, not names.
scan_tree() {
  local tree="$1"
  # -a (NOT -I): a BINARY blob whose NAME carries no token is a leak that a text-only scan misses
  # (#245). The path-NAME axis below stays distinct — it is a `find`+grep on names, not content.
  ( cd "$tree" && grep -rnaE -i -- "$DENY" . 2>/dev/null ) \
    | sed 's|^\./||' | LC_ALL=C sort || true
  # path-name hits: never excusable by the file:line allowlist (you RENAME or EXCLUDE a path, you
  # do not allowlist it) — emitted as `<path>:0:<reason>` so `judge` reports them as survivors.
  ( cd "$tree" && find . -type f -print 2>/dev/null ) \
    | sed 's|^\./||' \
    | grep -iE -- "$DENY" \
    | sed 's|$|:0:path-name matches the vendor denylist|' || true
}

# scan_history <repo> [rev] : "commit:path:line:content" over every commit reachable from rev, plus
# "commit:MSG:0:<line>" for a denylist hit in a commit MESSAGE (subject/body/author/committer #245).
scan_history() {
  local repo="$1" rev="${2:-}" g c line
  [ -d "$repo/.git" ] || refuse "not a git repo: $repo"
  local -a revs=()
  while IFS= read -r g; do [ -n "$g" ] && revs+=("$g"); done \
    < <(git -C "$repo" rev-list ${rev:+--all} ${rev:-HEAD} 2>/dev/null)
  for c in "${revs[@]}"; do
    # (a) path-NAME hits in this commit's TREE (a filename that carries a token, contents clean).
    #     `<commit>:<path>:0:<reason>` — the path is carried so the report names the file, and the
    #     line field is 0 so it can never collide with an allowlisted path:line (rename or exclude).
    git -C "$repo" ls-tree -r --name-only "$c" 2>/dev/null \
      | grep -iE -- "$DENY" \
      | sed "s|^|$c:|; s|\$|:0:path-name matches the vendor denylist|" || true
    # (b) TREE CONTENT hits, already prefixed by `git grep` as `<commit>:<path>:<line>:<content>`.
    #     Do NOT prepend `$c:` again: that produced `sha:sha:path:line` and made judge key on
    #     `<sha>:<sha>`, so no allowlisted path:line could ever match and a green tree reported RED
    #     in history. --text so a BINARY blob in the commit is scanned too (#245): a vendored
    #     binary whose name is clean is invisible to a text-only grep.
    git -C "$repo" grep --text -nE -i -- "$DENY" "$c" -- . 2>/dev/null || true
    # (c) the commit MESSAGE (#245): the public git LOG is a publish surface. subject, author and
    #     committer each on their own tag line; the body may run over several lines. A hit is
    #     emitted as `<commit>:MSG:0:<offending line>`; judge keys on `<commit>:MSG`, which is never
    #     a path:line allowlist entry — a message violation is never excusable.
    while IFS= read -r line; do
      printf '%s\n' "$line" | grep -qiE -- "$DENY" || continue
      printf '%s:MSG:0:%s\n' "$c" "$line"
    done < <(git -C "$repo" show -s \
               --format='subject%x09%s%x0aauthor%x09%an <%ae>%x0acommitter%x09%cn <%ce>%x0abody%x09%b' \
               "$c" 2>/dev/null)
  done
}

judge() {  # $1 = tree|history ; stdin: hits ; stdout: hits whose path:line is NOT allowlisted
  local mode="${1:-tree}" keyf; keyf="$(mktemp)"; allow_keys > "$keyf"
  # one awk pass, keyed on `path:line` in BOTH modes — the allowlist excuses a wire line wherever it
  # appears, and the same line in a published commit is the same line as in the export tree:
  #   tree    hit: `path:line:content`         -> key `$1:$2`
  #   history hit: `commit:path:line:content`  -> key `$2:$3`
  # The key is taken from the LEFT, never by stripping the trailing fields: a CONTENT colon
  # (e.g. `egress.rs:23:  DENYLIST: x`) must not truncate the key.
  # The one exception is a commit MESSAGE hit (`commit:MSG:0:...`): it keys on `$1:MSG`, which is
  # never a path:line allowlist entry — a message violation is never excusable.
  awk -F: -v kf="$keyf" -v mode="$mode" '
    BEGIN { while ((getline k < kf) > 0) if (k != "") allow[k] = 1 }
    {
      if (mode == "history") {
        if ($2 == "MSG") { print; next }
        pl = $2 ":" $3
      } else {
        pl = $1 ":" $2
      }
      if (!(pl in allow)) print
    }
  '
  rm -f "$keyf"
}

# #276 ORPHANED PINS. An allowlist key exists for exactly one purpose: to excuse a denylist hit at
# its exact path:line. When that line carries NO denylist token, the entry excuses nothing — a stale
# pin left behind by a refactor, and a standing excuse for whatever token may land there next. Emit
# "<path:line><TAB><reason>" for each orphan so the report names the entry, not just the key.
#
# Only a PRESENT line is judged: a key whose file or line is absent from THIS tree cannot be judged
# (the self-test's synthetic trees do not carry every pinned file; --history is per-commit, never the
# publish surface) and is skipped. A real export always carries every allowlisted file, so a missing
# one is a genuine stale key the human sees as a skip; the arm does not guess from absence.
orphan_pins() {  # $1 = tree ; stdout: one orphaned entry per line
  local tree="$1" raw key path ln reason content
  [ -f "$ALLOW" ] || return 0
  while IFS= read -r raw || [ -n "$raw" ]; do
    raw="${raw%$'\r'}"
    case "$raw" in ''|\#*) continue ;; esac
    key="$(printf '%s' "$raw" | awk '{print $1}')"
    [ -n "$key" ] || continue
    reason="${raw#"$key"}"; reason="${reason#"${reason%%[![:space:]]*}"}"
    path="${key%:*}"; ln="${key##*:}"
    case "$ln" in ''|*[!0-9]*) continue ;; esac    # not a path:line key
    [ -f "$tree/$path" ] || continue                # file not in this tree: cannot judge
    content="$(sed -n "${ln}p" "$tree/$path" 2>/dev/null)"
    [ -n "$content" ] || continue                   # line beyond EOF: cannot judge
    if printf '%s\n' "$content" | grep -iE -- "$DENY" >/dev/null 2>&1; then
      continue                                      # a live hit: a real excuse
    fi
    printf '%s\t%s\n' "$key" "$reason"
  done < "$ALLOW"
}

do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # the gate UNDER TEST, as a COPY under a new name with an observable marker after the shebang.
  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"VOICE-COPY\\n\" >&2"; next } { print }' "$SELF" > "$tmp/ops/publish-voice-gate.sh"
  chmod +x "$tmp/ops/publish-voice-gate.sh"
  local GATE="$tmp/ops/publish-voice-gate.sh"
  # a COPY of the allowlist, seeded with ONE exact path:line (a wire line at line 7).
  mkdir -p "$tmp/tree/crates/jack-provider/src"
  printf 'crates/jack-provider/src/wire.rs:7\twire header (self-test)\n' > "$tmp/ops/publish-voice-allow.txt"
  run() { "$GATE" "$1" 2>&1; }

  # 1. a clean tree -> GREEN, and the copy marker proves the copy ran.
  printf 'pub const X: &str = "ok";\n' > "$tmp/tree/src.rs"
  if out="$(run "$tmp/tree")"; then
    printf '%s' "$out" | grep -q 'VOICE-COPY' \
      && ok "copy control: the run printed the COPY marker" || bad "copy control: marker absent"
    ok "clean -> GREEN"
  else
    bad "clean: expected GREEN, got: $out"
  fi

  # 2. a "the reference" prose hit -> RED
  printf 'Jack reimplements the reference CLI.\n' > "$tmp/tree/bad.md"
  if out="$(run "$tmp/tree")"; then bad "prose-hit: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'RED' && printf '%s' "$out" | grep -q 'bad.md:1'; then
    ok "prose 'the reference'/'reimplements' hit -> RED"
  else bad "prose-hit: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/bad.md"

  # 3. a vendor word at an UNLISTED line -> RED (the allowlist is not a blanket)
  printf 'let s = "anthropic.com";\n' > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "unlisted-line: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'wire.rs:1'; then ok "vendor at an UNLISTED line -> RED"
  else bad "unlisted-line: RED for the WRONG reason: $out"; fi

  # 4. the vendor word AT the allowlisted exact path:line -> excused (GREEN). The line CONTENT
  # itself carries a colon, so this pins judge's key to `path:line` — NOT a truncated
  # `path:line:<content-up-to-last-colon>`, which would make a colon-bearing hit unexcusable.
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf 'let v = "anthropic-version: 2023-06-01";\n'; } \
     > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then ok "allowlisted exact path:line (colon in content) -> GREEN (excused)"
  else bad "allowlist: a listed path:line with colon-bearing content was still RED: $out"; fi

  # 4b. NON-VACUITY of the #242 allowlist: the SAME denylist token class used by the jack-sage
  #     entries ("beast") in ordinary PROSE, at a file/line that is NOT allowlisted, is still RED.
  #     This is the control that proves the exemption excuses an exact path:line, not the word.
  printf 'The beast fleet shares one memory node.\n' > "$tmp/tree/notes.md"
  if out="$(run "$tmp/tree")"; then bad "beast-prose: expected RED (unlisted), got GREEN — the allowlist is excusing the WORD"
  elif printf '%s' "$out" | grep -q 'notes.md:1'; then ok "prose 'beast' at an UNLISTED path:line -> RED (exemption is narrow, not the word)"
  else bad "beast-prose: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/notes.md"

  # 5. the SAME token at a DIFFERENT line -> RED (per-line, not per-token)
  printf 'let v = "anthropic-version";\n// extra\n' > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "line-drift: expected RED (token moved off line 7), got GREEN"
  elif printf '%s' "$out" | grep -q 'wire.rs:1'; then ok "the same token at a DIFFERENT line -> RED (allowlist is exact path:line)"
  else bad "line-drift: RED for the WRONG reason: $out"; fi

  # 6. a denylisted DIRECTORY/name in the path is caught through the file content path
  printf 'pub fn f() {}\n' > "$tmp/tree/crates/jack-beast-marker.rs"
  # a path is not content; the gate judges CONTENT. A path-only leak (e.g. crates/jack-beast/) is
  # caught by the exclusion list / a rename, so this asserts the CONTENT path still works after a
  # beast word appears in content:
  printf 'let beast = 1;\n' > "$tmp/tree/crates/jack-beast-marker.rs"
  if out="$(run "$tmp/tree")"; then bad "beast-content: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'jack-beast-marker.rs:1'; then ok "'beast' in content -> RED"
  else bad "beast-content: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/crates/jack-beast-marker.rs"

  # 7. --history scans every commit and reports per-commit
  local h="$tmp/hist"; mkdir -p "$h"; git -C "$h" init -q
  printf 'clean\n' > "$h/a.txt"
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm one
  printf 'Jack is a reimplementation of the reference.\n' > "$h/a.txt"
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm two
  printf 'clean again\n' > "$h/a.txt"
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$h" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm three
  if out="$("$GATE" --history "$h" 2>&1)"; then bad "history: expected RED (a MIDDLE commit leaks), got GREEN"
  elif printf '%s' "$out" | grep -q 'a.txt:1'; then ok "--history -> RED (a commit that no longer exists in the tip still leaks)"
  else bad "history: RED for the WRONG reason: $out"; fi

  # 8. a denylisted token in a FILENAME (contents clean) -> RED (the content grep cannot see it)
  printf 'pub fn f() {}\n' > "$tmp/tree/crates/jack-anthropic-turn.rs"
  if out="$(run "$tmp/tree")"; then bad "path-name: expected RED, got GREEN"
  elif printf '%s' "$out" | grep -q 'jack-anthropic-turn.rs'; then ok "vendor token in a FILENAME -> RED"
  else bad "path-name: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/crates/jack-anthropic-turn.rs"

  # --- #245 additions. Each is a WATCHED NEGATIVE CONTROL: on the pre-#245 gate (content grep
  # -I; history scanned trees only) the positive cases below come back GREEN, i.e. they FAIL. ---

  # 9. a deny term in a commit MESSAGE only — subject, and separately author — with EVERY commit's
  # TREE clean. Pre-#245 --history scanned trees only, so this leaked silently.
  local hm="$tmp/histmsg"; mkdir -p "$hm"; git -C "$hm" init -q
  printf 'clean\n' > "$hm/a.txt"
  git -C "$hm" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hm" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "clean subject"
  printf 'more\n' > "$hm/a.txt"
  git -C "$hm" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hm" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "port the beast judge"
  if out="$("$GATE" --history "$hm" 2>&1)"; then bad "history-msg: expected RED (a deny term in the commit SUBJECT), got GREEN"
  elif printf '%s' "$out" | grep -q ':MSG:'; then ok "--history -> RED on a deny term in a commit MESSAGE (subject); every TREE is clean"
  else bad "history-msg: RED for the WRONG reason: $out"; fi
  # the AUTHOR field on its own (message clean, tree clean) must also be caught.
  local ha="$tmp/histauthor"; mkdir -p "$ha"; git -C "$ha" init -q
  printf 'clean\n' > "$ha/a.txt"
  git -C "$ha" -c user.name='beast bot' -c user.email=b@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$ha" -c user.name='beast bot' -c user.email=b@t -c commit.gpgsign=false commit -qm "compilerident"
  if out="$("$GATE" --history "$ha" 2>&1)"; then bad "history-author: expected RED (a deny term in the commit AUTHOR), got GREEN"
  elif printf '%s' "$out" | grep -q ':MSG:'; then ok "--history -> RED on a deny term in a commit AUTHOR (name); message and tree clean"
  else bad "history-author: RED for the WRONG reason: $out"; fi

  # 10. a deny term inside a BINARY file in the TREE -> RED. Pre-#245 the content grep used -I,
  # which SKIPS binary blobs, so a vendored binary whose NAME is clean passed both scans. Its own
  # clean tree so the hit is unambiguous (the shared tree still carries case 5's wire.rs hit).
  local bt="$tmp/tree-bin"; mkdir -p "$bt"
  printf 'blob\0beast\0blob\n' > "$bt/blob.bin"
  if out="$("$GATE" "$bt" 2>&1)"; then bad "binary-content: expected RED, got GREEN (grep still skips binary)"
  elif printf '%s' "$out" | grep -q 'blob.bin:'; then ok "deny term inside a BINARY file -> RED (content scan is -a, not -I)"
  else bad "binary-content: RED for the WRONG reason: $out"; fi

  # 11. a deny term inside a BINARY blob in a commit's TREE -> RED via --history (git grep --text).
  local hb="$tmp/histbin"; mkdir -p "$hb"; git -C "$hb" init -q
  printf 'clean\n' > "$hb/a.txt"
  git -C "$hb" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hb" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm one
  printf 'blob\0beast\0blob\n' > "$hb/blob.bin"
  git -C "$hb" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hb" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm two
  if out="$("$GATE" --history "$hb" 2>&1)"; then bad "history-binary: expected RED (a binary blob in a commit tree leaks), got GREEN"
  elif printf '%s' "$out" | grep -q 'blob.bin:'; then ok "--history -> RED on a deny term inside a BINARY blob in a commit TREE"
  else bad "history-binary: RED for the WRONG reason: $out"; fi

  # 12. an ALLOWLISTED path:line inside a commit's TREE must be EXCUSED in --history too — the same
  # wire line that greens the export tree. THE KEY BUG: git grep <commit> ALREADY prefixes its
  # output with the commit, and scan_history prepended `$c:` a second time, so hits read
  # `sha:sha:path:line` and judge keyed on `<sha>:<sha>`. No allowlisted path:line could ever match:
  # a single-commit repo whose tree was GREEN reported RED with every allowlisted wire line listed.
  # On the pre-fix gate this case FAILS (RED instead of GREEN).
  local hk="$tmp/histkey"; mkdir -p "$hk/crates/jack-provider/src"; git -C "$hk" init -q
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf 'let v = "anthropic-version";\n'; } \
    > "$hk/crates/jack-provider/src/wire.rs"
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "initial import"
  if out="$("$GATE" --history "$hk" 2>&1)"; then
    ok "--history -> GREEN when every hit is an allowlisted exact path:line (one clean commit)"
  else bad "history-allowlist: the SAME allowlisted path:line that greens the TREE went RED in --history: $out"; fi

  # 13. the SAME file with the token moved ONE line down (an unlisted line) -> RED, and the reported
  # hit must name the commit ONCE (`commit:path:line:...`). This pins BOTH halves of the key: the
  # allowlist is still per-line in history, and the sha is not doubled.
  { for i in 1 2 3 4 5 6 7; do printf '// filler %d\n' "$i"; done; printf 'let v = "anthropic-version";\n'; } \
    > "$hk/crates/jack-provider/src/wire.rs"
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "move the wire line"
  if out="$("$GATE" --history "$hk" 2>&1)"; then
    bad "history-line-drift: expected RED (the wire line moved to line 8), got GREEN"
  elif printf '%s' "$out" | grep -qE '^  [0-9a-f]{40}:crates/jack-provider/src/wire\.rs:8:'; then
    ok "--history -> RED at the drifted line, reported as commit:path:line (ONE sha)"
  elif printf '%s' "$out" | grep -qE '^  [0-9a-f]{40}:[0-9a-f]{40}:'; then
    bad "history-key: a hit still carries the sha TWICE (sha:sha:path:line): $out"
  else bad "history-line-drift: RED for the WRONG reason: $out"; fi

  # 14. the hit-list EMPTINESS predicate (#242 perf): an all-whitespace (but NON-EMPTY) list is NO
  # HITS — exactly what the old `${survivors//[[:space:]]/}` meant — and one real hit is HITS.
  # Extract the SHIPPED helper from the script under test so this pins the gate's own form rather
  # than a test-local copy. The naive `[ -n "$survivors" ]` regression fails the whitespace half.
  local pred; pred="$(awk '/^has_hits\(\)/{f=1} f{print} f&&/^}/{exit}' "$SELF")"
  if [ -z "$pred" ]; then bad "predicate: has_hits() not found in the script under test"
  else
    eval "$pred"
    local ws=$' \t\n \n\t\n'
    if has_hits ""; then bad "predicate: an EMPTY list was reported as hits"
    elif has_hits "$ws"; then bad "predicate: an all-whitespace (non-empty) list was reported as hits (the naive [ -n ] regression)"
    else ok "predicate: empty AND all-whitespace (non-empty) hit lists are NO HITS"; fi
    if has_hits $'crates/x.rs:1:  anthropic-version'; then ok "predicate: one real hit is HITS (gate RED)"
    else bad "predicate: a real hit was reported as NO HITS"; fi
  fi

  # --- #314 fence: the allowlist may never name a GENERATED file. Every planted key carries its
  # own PLANTED-…-KEY marker so a grepper can tell a real RED from the arm's fixture prose. ---
  local fb="$tmp/allow.bak" fg="$tmp/tree-clean"
  mkdir -p "$fg"; printf 'pub fn clean() {}\n' > "$fg/lib.rs"
  cp "$tmp/ops/publish-voice-allow.txt" "$fb"

  # 15a. a key that resolves into a /generated/ directory -> RED with the mandated sentence.
  printf 'crates/jack-cli/src/generated/self-map.json:1\tPLANTED-GENERATED-KEY (self-test) — a generated artifact must never be allowlisted\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    bad "generated-key: expected RED (a /generated/ allowlist key), got GREEN"
  elif printf '%s' "$out" | grep -q 'never allowlist a generated file'; then
    ok "allowlist key resolving into a /generated/ dir -> RED (PLANTED-GENERATED-KEY, mandated text)"
  else bad "generated-key: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15b. a key whose LITERAL text contains /generated/ but RESOLVES out of it -> GREEN. This is the
  # arm that pins resolution over substring matching: a literal-only check reds here.
  printf 'crates/jack-cli/src/generated/../plugins/ok.rs:1\tPLANTED-TRAVERSAL-KEY (self-test) — resolves out of generated/\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    ok "key whose literal contains /generated/ but resolves away -> GREEN (the fence RESOLVES the path)"
  else bad "traversal-key: a key that resolves OUT of generated/ was still RED (substring, not resolution): $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15c. a path that is NOT under /generated/, but whose file HEADER declares itself generated -> RED.
  # The file lives at $ROOT/$norm (the copy's repo root), because that is what the guard resolves.
  mkdir -p "$tmp/crates/jack-cli/src"
  printf '// @generated by a tool — do not edit by hand\npub const T: u8 = 1;\n' > "$tmp/crates/jack-cli/src/gen_table.rs"
  printf 'crates/jack-cli/src/gen_table.rs:2\tPLANTED-HEADER-KEY (self-test) — the file header declares it generated\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    bad "generated-header: expected RED (the allowlisted file's header says generated), got GREEN"
  elif printf '%s' "$out" | grep -q 'never allowlist a generated file'; then
    ok "allowlisted file whose HEADER says generated -> RED (PLANTED-HEADER-KEY, mandated text)"
  else bad "generated-header: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/crates/jack-cli/src/gen_table.rs"
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15d. THE CLEAN RUN AFTER THE PLANTED REDS: the restored allowlist is GREEN on the same tree.
  # Without this half, 15a/15c would be satisfied by a gate that reds on every allowlist.
  if out="$(run "$fg")"; then ok "restored allowlist after the planted keys -> GREEN"
  else bad "clean-after-plant: expected GREEN, got: $out"; fi

  # --- #276 orphan-pin arm. A key pinned to a PRESENT line that carries NO denylist token excuses
  # nothing: it is a stale standing excuse. The arm must RED it. The CONTROL is the SAME tree GREEN
  # before the pin is planted — the key is the sole difference, so the RED can only come from the
  # orphan arm and never from a hit (a pre-#276 gate would GREEN it, since judge never consults a
  # key when there is no hit). ---
  local or="$tmp/orphan"; mkdir -p "$or/crates/jack-provider/src"
  printf 'pub fn harmless() {}\n' > "$or/crates/jack-provider/src/wire.rs"      # line 1: NO token
  if out="$(run "$or")"; then
    ok "orphan control: tree whose pin points at a present, tokenless line -> GREEN before planting"
  else bad "orphan control: expected GREEN before the orphan pin was planted, got: $out"; fi
  printf 'crates/jack-provider/src/wire.rs:1\tPLANTED-ORPHAN-KEY (self-test) — this line carries no denylist token\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$or")"; then
    bad "orphan-pin: expected RED for a pin that excuses nothing (no hit at wire.rs:1), got GREEN"
  elif printf '%s' "$out" | grep -q 'ORPHANED allowlist pin'; then
    ok "a pin at a present line with NO denylist token -> RED (PLANTED-ORPHAN-KEY; the arm fires)"
  else bad "orphan-pin: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  if [ "$fails" -ne 0 ]; then echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; fi
  echo "SELF-TEST PASS: clean GREEN; 'the reference'/reimplement prose RED; a vendor word at an UNLISTED line RED; at the allowlisted exact path:line (even with a colon in the content) GREEN; the same token at a different line RED (allowlist is per-line); 'beast' content RED; a vendor token in a FILENAME RED; --history catches a leak present only in a non-tip commit; #245: a deny term in a commit SUBJECT and in a commit AUTHOR RED; a deny term inside a BINARY file in the tree RED; inside a BINARY blob in a commit TREE RED; an allowlisted exact path:line is excused in --history as it is in the tree; the same line drifted in history RED with ONE commit prefix (never sha:sha); the hit-list predicate treats an all-whitespace list as NO HITS and one real hit as HITS; #314: an allowlist key resolving into /generated/ RED, a key that only LOOKS generated but resolves out GREEN, an allowlisted file whose header says generated RED, and the restored allowlist GREEN; the copy is exercised; #276: a pin at a present line with NO denylist token REDs as ORPHANED (planted control), and the same tree is GREEN before the plant."
  exit 0
}

# ---------------------------------------------------------------------------------------------
# #314 FENCE: refuse an allowlist that blesses a generated file, BEFORE any scan — including
# --self-test, so a dirty REAL allowlist cannot be exercised past its own guard. Applies to gate,
# --list and --history alike: the allowlist is consumed by all three, and --list prints hits but
# still refuses, so a worklist refresh cannot quietly carry a generated key forward.
generated_guard

MODE=gate; TREE=""; HISTORY=""; REV=""
case "${1:-}" in
  --self-test) do_self_test ;;
  --list)      MODE=list; shift ;;
  --history)   MODE=history; HISTORY="${2:?--history needs a repo}"; shift 2; REV="${1:-}"; shift || true ;;
  --help|-h)
    echo "usage: ops/publish-voice-gate.sh [tree]" >&2
    echo "       ops/publish-voice-gate.sh --history <repo> [rev]" >&2
    echo "       ops/publish-voice-gate.sh --list [tree]" >&2
    echo "       ops/publish-voice-gate.sh --self-test" >&2
    exit 2 ;;
esac

orphans=""
if [ "$MODE" = history ]; then
  hits="$(scan_history "$HISTORY" "$REV")"
else
  TREE="${1:-}"
  if [ -z "$TREE" ]; then
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    "$HERE/publish-export.sh" "$tmp" >/dev/null || refuse "fresh export failed"
    TREE="$tmp"
  fi
  [ -d "$TREE" ] || refuse "not a directory: $TREE"
  hits="$(scan_tree "$TREE")"
  # #276: an allowlist key that no longer excuses a hit is a stale standing excuse — judge it too.
  orphans="$(orphan_pins "$TREE")"
fi

if [ "$MODE" = list ]; then
  [ -n "$hits" ] && printf '%s\n' "$hits" || echo "(no denylist hits)"
  if has_hits "$orphans"; then
    echo "publish-voice-gate: $(printf '%s\n' "$orphans" | grep -c .) ORPHANED allowlist pin(s) — pinned line carries no denylist token (excuses nothing):" >&2
    printf '  %s\n' "$orphans" >&2
  fi
  exit 0
fi

survivors="$(printf '%s\n' "$hits" | judge "$MODE")"
red=0
if has_hits "$survivors"; then
  n="$(printf '%s\n' "$survivors" | grep -c .)"
  echo "publish-voice-gate RED: $n unlisted vendor/wording hit(s) — do NOT publish:" >&2
  printf '  %s\n' "$survivors" >&2
  echo "  (allowlist: $ALLOW — exact path:line only)" >&2
  red=1
fi
if has_hits "$orphans"; then
  n="$(printf '%s\n' "$orphans" | grep -c .)"
  echo "publish-voice-gate RED: $n ORPHANED allowlist pin(s) — the pinned line carries no denylist token, so the entry excuses nothing (a standing excuse). Delete it, or re-anchor it to the line that now carries the token:" >&2
  printf '  %s\n' "$orphans" >&2
  echo "  (allowlist: $ALLOW — exact path:line only)" >&2
  red=1
fi
if [ "$red" -ne 0 ]; then exit 1; fi
echo "publish-voice-gate GREEN: no unlisted vendor name or reimplementation wording in the publish surface."
