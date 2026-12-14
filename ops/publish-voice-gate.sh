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
#   claude (covers claude-local) · anthropic · beast · sharpshooter · "the reference" and the BARE
#   noun (`observed reference`, `reference schema` — the article-less reveal) · reimplement* ·
#   "parity with" · "rewrite plan" / REWRITE_PLAN · nirholas
#
# ALLOWLIST — ops/publish-voice-allow.txt, EXACT PATH + EXACT FULL LINE TEXT, each with a reason
# (ruling 2: the wire names stay, as protocol identifiers in code only, with no prose around them).
# A pin is `<path><TAB><exact full line text><TAB><reason>` — NO line number (#431), so it survives
# every insertion or removal above it: re-anchoring a path:line pin on every diff was pure churn and
# reddened four MRs a night. A hit is excused ONLY when its path equals the pin's path AND its whole
# line text equals the pin's text. It is deliberately not a token-substring or a path glob:
# "anthropic" is excused at the ONE wire-header line, not everywhere the word appears. A CHANGED
# line is therefore still RED: it no longer matches its pin (an unlisted hit), and the old pin is
# ORPHANED. A pin excuses ONE OCCURRENCE, exactly as a path:line pin excused one line — two identical
# denylisted lines in one file need two pins, or the second is an unlisted hit. The key is the same
# in BOTH modes: a commit's tree is a tree, so an allowlisted wire line is excused in history as it
# is in the export. `--list` prints each hit as `path:line:<text>`, which carries every field a pin
# needs. A commit MESSAGE hit is never excusable (it has no path/text).
#
# ORPHANED PINS ARE RED (#276, #431). A pin excuses ONE occurrence of its exact line text in its
# file. It is ORPHANED — RED — when (a) that exact text matches NO line of the file the tree carries
# (the line was edited or removed, so the pin is a standing excuse for whatever lands there next),
# (b) the pinned text carries no denylist token at all (it can never equal a hit, so it excuses
# nothing), or (c) the same path+text is pinned MORE times than the file contains that line (each
# surplus pin excuses nothing). A pin whose FILE is absent from the tree being judged is skipped (it
# cannot be judged — the self-test drives synthetic trees, and --history is a per-commit view, never
# the publish surface). The check is the HIT, not the free-text reason: the reason is prose and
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
# SCAN SCOPE IS THE PUBLISHED SET, NOT THE DIRECTORY (#588). In a GIT work tree the content and
# path-name axes read `git ls-files` — TRACKED files only. The gate used to `grep -r .` / `find .`
# across the whole directory, so a lane running it on its own worktree dragged the untracked
# `target/` (1.7 GB here, and `-a` reads binaries) through grep and held the result in a bash
# variable: the kernel logged `Killed process (bash) total-vm:6779808kB, anon-rss:5157732kB` and
# the lane's 5 GB cap took the whole lane with it. A non-git tree (the EXPORT, which
# ops/publish-export.sh builds from `git archive`, so it is already the published set) keeps the
# `find` walk; that is the only path the self-test's synthetic trees ever took. Hits now stream to
# a scratch FILE and `judge` reads it, so no hit list is ever materialised in a variable.
# Two bounded-output guards back this up: a file above VOICE_MAX_BYTES (8 MiB; the largest real
# source file in this repo is under 1 MiB) is scanned for its FIRST match only (`-m1 -o`), because
# a binary blob with no newlines makes grep emit one enormous "line" and THAT was the memory
# spike. Such a hit reports the matched token rather than the full line text, so it can be reported
# but not pinned — deliberate: an 8 MiB file is not a hand-written source line, and a silent skip
# would GREEN a leak to save memory, which is the trade this gate exists to refuse.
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
EXCLUDE="${VOICE_EXCLUDE:-$HERE/publish-exclude.txt}"   # VOICE_EXCLUDE: self-test override only

refuse() { echo "publish-voice-gate: $1" >&2; exit 2; }

# excluded <path> : success when the path is PRUNED from the export by ops/publish-exclude.txt.
#
# A path-name hit is excused by a RENAME or by an EXCLUSION — never by the file:line allowlist
# (see the emission comments below). The gate has always said that and never checked it: a tree
# that is the raw work tree (not the export) still holds the excluded files, so every excluded
# path whose NAME carries a token added itself to the hit list. The `.claude-plugin` manifest of a
# worked example is the shape: the directory name is fixed by the plugin format, so the example
# CANNOT be renamed around it — it is `examples/plugins/` in the exclusion list, and that is the
# whole reason that entry exists. Matched with the SAME glob semantics publish-export.sh prunes
# with (a trailing `/` is a directory subtree), so the two can never disagree.
excluded() {
  local p="$1" pat
  [ -f "$EXCLUDE" ] || return 1
  while IFS= read -r pat || [ -n "$pat" ]; do
    pat="${pat%$'\r'}"
    case "$pat" in ''|\#*) continue ;; esac
    case "$p" in
      $pat|$pat/*) return 0 ;;
    esac
    # A pattern without a trailing slash is a single path; one WITH it is the whole subtree above.
    case "$pat" in
      */) case "$p" in ${pat}*) return 0 ;; esac ;;
    esac
  done < "$EXCLUDE"
  return 1
}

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
#
# The REIMPLEMENTATION terms (operator ruling 2026-10-18): `port of`, `clone of`, `drop-in`,
# `compatible with`, `rewrite`. Each is scoped to its provenance sense, because the bare form is
# ordinary English/idiom and a bare term turns the gate into a false-positive machine that lanes
# would answer by allowlisting real code:
#   - `port of` / `ported from` / `clone of` carry a LEFT boundary excluding the letters they hide
#     inside (`report of`, `import of`, `transport of`, `export of`, `reported from`,
#     `re-exported from`, and Rust's `Clone` in `a clone of the sender`). Without it the term
#     matched 13 legitimate lines and no leak. `ported from` is the VERB form of the same leak and
#     does NOT match `port of`: `crates/jack-sage/src/lib.rs` shipped "— ported from the
#     operator's `memory-orchestration/sageSubmitClassify.ts`" past the merged widen.
#   - bare `rewrite` is 76 lines of correct imperative English in the export ("a session may not
#     rewrite its own evidence log", "Rewrite the path to the bytes") — those are product docs and
#     must NOT be reddened. The leak sense is "a rewrite OF <thing>" / "rewritten FROM <thing>", so
#     only those two forms are listed; `rewrite[ _-]?plan` stays.
#   - `drop-in` is `drop` + one separator + `in` (`drop-in`, `drop_in`, `drop in`), never `dropped`.
# A leak that names an already-denied product ("a rewrite of the reference") is caught by the
# product term itself (`the[[:space:]]+reference`); these terms add cover against the case where the
# wording is the only trace, e.g. "a port of `SubmitClass`" with no vendor name to key on.
#
# THE BARE NOUN. `the[[:space:]]+reference` requires the ARTICLE, so the exact reveal — the witness
# word a lane writes when it records what it looked at, with the article dropped — passed GREEN. It
# was found by running the gate on a real export (ops/publish-export.sh) and reading the tree by
# hand: the shipped `crates/jack-tui/src/lib.rs` carried "event, against the running reference CLI."
# and `crates/jack-core/src/agents.rs` carried "The `input_schema` below mirrors the observed
# reference schema". Both say what "the reference" says; only the article is missing. Two branches
# close it, and each is deliberately NARROW — the same trade the terms above already make:
#   - `(observed|captured|pinned|running)[[:space:]_-]+reference` — the WITNESS qualifier. NO left
#     boundary, unlike `port of`: the word it would exclude is one it should match (`unobserved
#     reference` is the same claim, inverted — a left boundary would be defeated by a one-letter
#     prefix), and no English word hides `observed`/`captured`/`pinned`/`running` the way `report`
#     hides `port`. The separator class takes `_` and `-` because the same reveal is written as an
#     identifier and as a test name: `pinned_reference_request` and `running-reference spawn` are
#     prose in snake_case.
#   - `reference[[:space:]_+-]+(cli|implementation|behaviou?r|schema|mapping|contract|scaffold|
#     definition|output|request|agent|client)` — the NOUN the witness word usually displaces
#     entirely ("our reference implementation" names no witness at all). The list is CLOSED ON
#     PURPOSE. A bare `reference[[:space:]]+` would red 164 lines of the current export and 2,283 of
#     this repo, and nearly all are correct English ("for reference only", "see the reference for
#     the byte layout"): a term that reds the product's own prose is answered by allowlisting real
#     code, which is the failure this whole header is written against. So each listed noun is one
#     whose referent, with `reference` in front of it, is an artefact the observed product PRODUCES —
#     its CLI, implementation, behaviour, schema, mapping, contract, scaffold, definition, output,
#     request, agent, client. A noun is added when a leak shows it, never speculatively.
#   - `reference bytes` is deliberately ABSENT from the noun list. It matches twelve lines of the
#     export, and TEN of them are the SAME innocent identifier — `description_is_the_verbatim_
#     reference_bytes`, the correct name for a correct assertion, repeated across
#     `crates/jack-tools/src/**`. It also buys nothing: the two PROSE lines that genuinely leak
#     ("pinned reference bytes", `jack-tools/src/{description,bash}.rs:84`/`:1564`) are caught by the
#     WITNESS branch, which is the term that should catch them. A noun earns its place by catching a
#     leak the other branches miss; this one catches none.
#
# `vendor` IS NOT A TERM, AND THAT IS EVIDENCED, NOT PREFERRED (#242). Bare `vendor` is the same class
# of reveal — supplier prose in place of a product name — and it was rejected because adding it REDs
# three legitimate senses that this change cannot fix, each verified against the tree:
#   - `bench/judge-qualify/pairs/{lasting,support}.jsonl` — "The vendor contract renews on
#     2027-03-01" is the Hunch judge's supplier-sense QUALIFICATION CORPUS. The word IS the fixture:
#     the pairs exist to test whether the judge keeps a supplier fact, so rewriting them changes what
#     is measured. `bench/` SHIPS (it is not in ops/publish-exclude.txt).
#   - `.github/workflows/windows.yml:51,53` — the comments name `scripts/sage-vendor.sh` as the build the
#     workflow reproduces, which is how a reader learns why it is written out longhand. The file
#     SHIPS (`.github/` is not excluded).
#   - `crates/jack-cli/src/sage_node.rs` — `SAGE_VENDORED_AGENT_KEY_FILE` and
#     `VENDORED_AGENT_HOME_DOMAIN` are EXPORTED INTO A CHILD PROCESS (:6562-:6567), and the
#     `vendored_agent` block they drive is read back out of SAGE's `GET /ready` (:1257-:1268).
#     Renaming them breaks the child: load-bearing external contract names, the class this allowlist
#     already carries (ruling 2).
# Adding the term would force ops/publish-voice-allow.txt to grow against load-bearing names — the
# exact answer this header calls the wrong one. PRECONDITION FOR REVISITING: all three senses are off
# the publish surface first — `bench/` and `.github/` excluded from the export (or the corpus and the
# workflow rewritten into a supplier-free sense), and SAGE's child env names changed UPSTREAM so no
# external contract depends on the word. Until then `vendor` stays out, and the self-test keeps a
# `vendor-neutral prose` GREEN control so a later lane cannot add it silently.
DENY='claude|anthropic|beast|sharpshooter|the[[:space:]]+reference|reimplement|parity[[:space:]]+with|rewrite[ _-]?plan|nirholas|(^|[^[:alnum:]_-])port[[:space:]]+of|(^|[^[:alnum:]_-])ported[[:space:]]+from|(^|[^[:alnum:]_-])clone[[:space:]]+of|drop[ _-]in|compatible[[:space:]]+with|rewrite[[:space:]]+of|rewritten[[:space:]]+from|(observed|captured|pinned|running)[[:space:]_-]+reference|reference[[:space:]_+-]+(cli|implementation|behaviou?r|schema|mapping|contract|scaffold|definition|output|request|agent|client)|jetson|fdef-|hubanov|(^|[^[:alnum:]])kai([^[:alnum:]]|$)|gitlab[[:space:]._-]*runner|gitlab-ci\.yml:[0-9]|(^|[^[:alnum:]_])ivo([^[:alnum:]_]|$)|kaiv2|demobaza|dreamteam|beast-sage|nvidia/|NVFP4|:9510|3T-download'

# #588 — a file above this size is scanned for its FIRST match only (see the SCOPE note above).
VOICE_MAX_BYTES=8388608

# ---------------------------------------------------------------------------------------------
# allow_rows : print `<path><TAB><exact full line text><TAB><reason>` for every pin (#431).
#
# The entry is split at the FIRST tab (the path) and the LAST tab (the reason), so the pinned line
# text may itself contain tabs (tab-indented source). A line's text never contains a newline, so one
# pin is always one allowlist line. An entry without a tab is malformed; generated_guard REDs it
# before any scan — it is never silently dropped.
allow_rows() {
  [ -f "$ALLOW" ] || return 0
  local raw path rest text reason
  local tab=$'\t'
  while IFS= read -r raw || [ -n "$raw" ]; do
    raw="${raw%$'\r'}"
    case "$raw" in ''|\#*) continue ;; esac
    case "$raw" in *"$tab"*) ;; *) continue ;; esac
    path="${raw%%"$tab"*}"
    rest="${raw#*"$tab"}"
    case "$rest" in
      *"$tab"*) reason="${rest##*"$tab"}"; text="${rest%"$tab"*}" ;;
      *)        reason="";                text="$rest" ;;
    esac
    printf '%s\t%s\t%s\n' "$path" "$text" "$reason"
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

# generated_guard : exit 1 (RED) when any allowlist pin's PATH resolves into a `/generated/`
# directory, when the file it names declares itself generated in its HEADER, or when an entry is
# malformed (no path/text TAB — the retired path:line form is never silently ignored).
generated_guard() {
  [ -f "$ALLOW" ] || return 0
  local raw path norm
  local tab=$'\t'
  while IFS= read -r raw || [ -n "$raw" ]; do
    raw="${raw%$'\r'}"
    case "$raw" in ''|\#*) continue ;; esac
    case "$raw" in
      *"$tab"*) ;;
      *) echo "publish-voice-gate RED: malformed allowlist entry '$raw' — a pin is <path><TAB><exact full line text><TAB><reason>; path:line pins are retired (#431)" >&2
         exit 1 ;;
    esac
    path="${raw%%"$tab"*}"
    norm="$(norm_path "$path")"
    case "/$norm/" in
      *"/generated/"*)
        echo "publish-voice-gate RED: allowlist pin '$path' resolves into a GENERATED directory ('$norm') — regenerate or fix the code — never allowlist a generated file" >&2
        exit 1 ;;
    esac
    [ -f "$ROOT/$norm" ] || continue
    if sed -n '1,8p' "$ROOT/$norm" | grep -qiE 'generated'; then
      echo "publish-voice-gate RED: allowlist pin '$path' names a file whose HEADER declares it generated ('$norm') — regenerate or fix the code — never allowlist a generated file" >&2
      exit 1
    fi
  done < "$ALLOW"
}

# scan_tree <tree> : print "path:line:content" for every CONTENT hit, plus "<path>:0:<reason>" for
# every PATH whose NAME matches the denylist. A vendor token in a FILENAME is a MENTION in the
# public repo (it shows in the GitHub file tree) even when the contents are clean — and the content
# grep cannot see it, because `grep -r` matches line CONTENT, not names.
scan_tree() {  # $1 = tree ; $2 (optional) = file to receive the hits
  local tree="$1" out="${2:-}"
  [ -n "$out" ] || out="$(mktemp)"
  : > "$out"
  local list; list="$(mktemp)"
  local sm="$list.small" bg="$list.big"
  : > "$sm"; : > "$bg"

  # THE FILE LIST (#588). A git work tree is asked for its TRACKED files only, so the untracked
  # `target/` (1.7 GB in a real lane worktree) is never walked. `git ls-files` is cwd-relative and
  # must run AT the tree root; `--is-inside-work-tree` — not a `.git` existence probe — is the
  # right question, because a subdirectory of a repo has no `.git` of its own while the EXPORT tree
  # (a bare dir `git archive` piped into tar made) is not a repo at all. The non-git fallback keeps
  # `find`, which is correct there: the export IS the published set, and every self-test tree is
  # synthetic and not a repo.
  if ( cd "$tree" && [ "$(git rev-parse --is-inside-work-tree 2>/dev/null)" = true ] ); then
    ( cd "$tree" && git ls-files 2>/dev/null ) > "$list"
  else
    ( cd "$tree" && find . -type f -print 2>/dev/null ) | sed 's|^\./||' > "$list"
  fi

  # SIZE SPLIT. A file above VOICE_MAX_BYTES is scanned for its FIRST match only: a blob with no
  # newlines makes grep emit one enormous "line" and that, not the walk, was the other half of the
  # memory spike. Batched `stat` (one process per 200 files) rather than a stat per file in a loop.
  # It runs AT THE TREE: the list holds tree-relative paths, so a stat from the caller's CWD would
  # resolve them against the wrong root and silently empty the scan.
  ( cd "$tree" && xargs -r -d '\n' -a "$list" -n 200 stat -c "%s"$'\t'"%n" -- 2>/dev/null ) \
    | awk -F'\t' -v cap="$VOICE_MAX_BYTES" -v sm="$sm" -v bg="$bg" '
        { if ($1 + 0 > cap) print $2 > bg; else print $2 > sm }' || true

  # CONTENT axis. -a (NOT -I): a BINARY blob is a leak a text-only scan misses (#245), and that
  # still holds for a TRACKED binary — which is exactly the case #245 pins. BATCHED (`-n 256`) so
  # no single grep accumulates a whole tree's output, and file-backed so nothing lands in a bash
  # variable. `-H` is explicit: a one-file batch would otherwise print `line:content` with no path
  # and judge, which keys on the path, would see a hit it cannot excuse or report.
  if [ -s "$sm" ]; then
    ( cd "$tree" && xargs -r -d '\n' -a "$sm" -n 256 \
        grep -naH -i -E -e "$DENY" -- 2>/dev/null ) >> "$out" || true
  fi
  local p
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    ( cd "$tree" && grep -naH -i -E -m1 -o -e "$DENY" -- "$p" 2>/dev/null ) >> "$out" || true
  done < "$bg"

  # path-name hits: never excusable by the file:line allowlist (you RENAME or EXCLUDE a path, you
  # do not allowlist it) — emitted as `<path>:0:<reason>` so `judge` reports them as survivors.
  # EXCLUDE is the escape hatch and is checked HERE, not in `judge`: exclusion is a property of the
  # PATH, and a path-name hit carries exactly one. A path the export prunes is not on the publish
  # surface, so its name cannot leak; reporting it made a RAW-work-tree scan demand voice-cleanliness
  # of files that never ship.
  while IFS= read -r p; do
    [ -n "$p" ] || continue
    excluded "$p" || printf '%s:0:path-name matches the vendor denylist\n' "$p"
  done < <(grep -iE -e "$DENY" "$list" 2>/dev/null) >> "$out"

  rm -f "$list" "$sm" "$bg"
  LC_ALL=C sort -o "$out" "$out" 2>/dev/null || true
  [ -n "${2:-}" ] || cat "$out"
  [ -n "${2:-}" ] || rm -f "$out"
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
    #     An EXCLUDED path is skipped for the same reason as in scan_tree: a commit's tree is a raw
    #     tree, so EVERY excluded file would otherwise hit in EVERY commit that ever held it.
    while IFS= read -r p; do
      [ -n "$p" ] || continue
      excluded "$p" || printf '%s:%s:0:path-name matches the vendor denylist\n' "$c" "$p"
    done < <(git -C "$repo" ls-tree -r --name-only "$c" 2>/dev/null | grep -iE -- "$DENY")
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

judge() {  # $1 = tree|history ; stdin: hits ; stdout: hits NOT excused by a pin
  local mode="${1:-tree}" keyf; keyf="$(mktemp)"; allow_rows > "$keyf"
  # one awk pass, keyed on `path` + the hit's EXACT LINE TEXT in BOTH modes (#431; the same line in
  # a published commit is the same line as in the export tree):
  #   tree    hit: `path:line:content`         -> path $1, text after 2 fields
  #   history hit: `commit:path:line:content`  -> path $2, text after 3 fields
  # The text is taken by stripping whole leading fields with index(), never by a greedy regex: a
  # CONTENT colon (e.g. `egress.rs:23:  DENYLIST: x`) must survive verbatim, because it is part of
  # the key. A commit MESSAGE hit (`commit:MSG:0:...`) is never excusable — no path/text pin can
  # equal it.
  #
  # `cnt` is reset per SCOPE — one export tree, or one COMMIT's tree — and one pin consumes ONE
  # occurrence of its text. That is exactly the old path:line scope: a duplicate of the pinned line
  # needs a second pin, and the same pinned line in an older commit is judged in that commit's own
  # tree, not consumed by an earlier one.
  awk -F: -v kf="$keyf" -v mode="$mode" -v tab=$'\t' '
    function load(   line, n, A, i, t) {
      delete cnt
      while ((getline line < kf) > 0) {
        if (line == "") continue
        n = split(line, A, tab)
        if (n < 2 || A[1] == "") continue
        t = A[2]
        for (i = 3; i < n; i++) t = t tab A[i]     # the pinned text may itself contain tabs
        if (t == "") continue                      # an empty pin can never equal a hit
        cnt[A[1] SUBSEP t]++
      }
      close(kf)
    }
    function after(s, n,   i) {
      while (n-- > 0) { i = index(s, ":"); if (i == 0) return ""; s = substr(s, i + 1) }
      return s
    }
    BEGIN { load() }
    {
      if (mode == "history") {
        if ($2 == "MSG") { print; next }
        if ($1 != cur) { cur = $1; load() }
        k = $2 SUBSEP after($0, 3)
      } else {
        k = $1 SUBSEP after($0, 2)
      }
      if ((k in cnt) && cnt[k] > 0) { cnt[k]--; next }
      print
    }
  '
  rm -f "$keyf"
}

# #276/#431 ORPHANED PINS. A pin exists for exactly one purpose: to excuse ONE occurrence of its
# exact line text in its file. It excuses nothing — and is RED as ORPHANED — when:
#   (a) the exact text matches NO line of the file (the line was edited or removed: the pin is now a
#       standing excuse for whatever denylisted token lands there next),
#   (b) the pinned text carries NO denylist token (it can never equal a hit, so it excuses nothing),
#   (c) the same path+text is pinned MORE times than the file contains that line (the surplus pins
#       excuse nothing). Two pins are exactly right for two identical denylisted lines, and the
#       duplicate is a HIT until the second pin exists — that is the same scope a path:line pin had.
# Emit "<path><TAB><text><TAB><reason>" for each orphan so the report names the entry itself.
#
# Only a PRESENT file is judged: a pin whose FILE is absent from THIS tree cannot be judged (the
# self-test's synthetic trees do not carry every pinned file; --history is per-commit, never the
# publish surface) and is skipped. A real export always carries every allowlisted file, so a missing
# one is a genuine stale pin the human sees as a skip; the arm does not guess from absence.
orphan_pins() {  # $1 = tree ; stdout: one orphaned pin per line
  local tree="$1" raw path rest text reason key occ
  [ -f "$ALLOW" ] || return 0
  local tab=$'\t'
  local -A total=() live_n=() used=()
  # pass 1 — how many pins name each path+text
  while IFS= read -r raw || [ -n "$raw" ]; do
    path="${raw%%"$tab"*}"; rest="${raw#*"$tab"}"
    case "$rest" in
      *"$tab"*) text="${rest%"$tab"*}" ;;
      *)        text="$rest" ;;
    esac
    key="$path"$'\t'"$text"
    total[$key]=$(( ${total[$key]:-0} + 1 ))
  done < <(allow_rows)
  # resolve each distinct key once: how many of its pins a live hit can absorb
  for key in "${!total[@]}"; do
    path="${key%%"$tab"*}"; text="${key#*"$tab"}"
    if [ ! -f "$tree/$path" ]; then live_n[$key]=-1; continue; fi   # file absent: cannot judge
    occ=0
    if [ -n "$text" ] && printf '%s\n' "$text" | grep -qiE -- "$DENY"; then
      occ="$(grep -Fxc -- "$text" "$tree/$path" 2>/dev/null || true)"
      [ -n "$occ" ] || occ=0
    fi
    live_n[$key]=$(( occ < ${total[$key]} ? occ : ${total[$key]} ))
  done
  # pass 2 — excuse occurrences in file order; the surplus pins are the orphans
  while IFS= read -r raw || [ -n "$raw" ]; do
    path="${raw%%"$tab"*}"; rest="${raw#*"$tab"}"
    case "$rest" in
      *"$tab"*) reason="${rest##*"$tab"}"; text="${rest%"$tab"*}" ;;
      *)        reason="";                text="$rest" ;;
    esac
    key="$path"$'\t'"$text"
    [ "${live_n[$key]:--1}" -ge 0 ] 2>/dev/null || continue
    used[$key]=$(( ${used[$key]:-0} + 1 ))
    if [ "${used[$key]}" -gt "${live_n[$key]}" ]; then
      printf '%s\t%s\t%s\n' "$path" "$text" "$reason"
    fi
  done < <(allow_rows)
}

do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # out_has <ERE> : does the captured $out match? ALWAYS use this, NEVER `printf '%s' "$out" |
  # grep -q`. `grep -q` exits at its FIRST match; the pipeline's `printf` then still has bytes to
  # write, takes SIGPIPE, and under `set -o pipefail` the PIPELINE reports 141 — a FAILURE — for
  # output that in fact matched. Under `set -e` inside an `if`/`elif` chain the branch is skipped
  # and the case falls to `bad "… RED for the WRONG reason"`. That is a scheduler race, not a
  # content answer: it scales with $out's size and the machine's load, which is exactly why the
  # byte-identical tree passed on an MR pipeline and failed on main (#828). A here-string is a
  # temp FILE, so there is no producer process left to SIGPIPE. `-E` because most call sites are
  # EREs, and `--` so a pattern may start with `-`. (`<<<` is bash-only; this script is bash.)
  out_has() { grep -qE -- "$1" <<<"$out"; }

  # the gate UNDER TEST, as a COPY under a new name with an observable marker after the shebang.
  mkdir -p "$tmp/ops"
  awk 'NR==1{ print; print "printf \"VOICE-COPY\\n\" >&2"; next } { print }' "$SELF" > "$tmp/ops/publish-voice-gate.sh"
  chmod +x "$tmp/ops/publish-voice-gate.sh"
  local GATE="$tmp/ops/publish-voice-gate.sh"
  # a COPY of the allowlist, seeded with ONE pin: path + the EXACT line text, no line number (#431).
  # The text carries a colon, so it also pins that judge keys on the WHOLE text, not a truncated
  # `content-up-to-the-last-colon`.
  mkdir -p "$tmp/tree/crates/jack-provider/src"
  local PIN='let v = "anthropic-version: 2023-06-01";'
  printf 'crates/jack-provider/src/wire.rs\t%s\twire header (self-test)\n' "$PIN" > "$tmp/ops/publish-voice-allow.txt"
  cp "$tmp/ops/publish-voice-allow.txt" "$tmp/allow-seed"
  run() { "$GATE" "$1" 2>&1; }

  # 1. a clean tree -> GREEN, and the copy marker proves the copy ran.
  printf 'pub const X: &str = "ok";\n' > "$tmp/tree/src.rs"
  if out="$(run "$tmp/tree")"; then
    out_has 'VOICE-COPY' \
      && ok "copy control: the run printed the COPY marker" || bad "copy control: marker absent"
    ok "clean -> GREEN"
  else
    bad "clean: expected GREEN, got: $out"
  fi

  # 2. a "the reference" prose hit -> RED
  printf 'Jack reimplements the reference CLI.\n' > "$tmp/tree/bad.md"
  if out="$(run "$tmp/tree")"; then bad "prose-hit: expected RED, got GREEN"
  elif out_has 'RED' && out_has 'bad.md:1'; then
    ok "prose 'the reference'/'reimplements' hit -> RED"
  else bad "prose-hit: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/bad.md"

  # 3. a vendor word at an UNLISTED line -> RED (the allowlist is not a blanket)
  printf 'let s = "anthropic.com";\n' > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "unlisted-line: expected RED, got GREEN"
  elif out_has 'wire.rs:1'; then ok "vendor at an UNLISTED line -> RED"
  else bad "unlisted-line: RED for the WRONG reason: $out"; fi

  # 4. the vendor line AT the pinned path with the pinned EXACT text -> excused (GREEN). The text
  # carries a colon, so this also pins judge's key to the WHOLE line: a truncated
  # `content-up-to-the-last-colon` key would make a colon-bearing hit unexcusable.
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf '%s\n' "$PIN"; } \
     > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then ok "pinned exact path+text (colon in content) -> GREEN (excused)"
  else bad "allowlist: a pinned path+text with colon-bearing content was still RED: $out"; fi

  # 4a. THE POINT OF #431: the SAME pinned text, MOVED to a different line -> still GREEN. A
  #     path:line pin reddened here; that is the churn this change removes.
  { for i in 1 2 3 4 5 6 7 8 9 10 11; do printf '// filler %d\n' "$i"; done; printf '%s\n' "$PIN"; } \
     > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then ok "the pinned text MOVED to a new line -> GREEN (the pin carries no line number)"
  else bad "line-movement: the moved pinned text was still RED: $out"; fi

  # 4b. NON-VACUITY of the #242 allowlist: the SAME denylist token class used by the jack-sage
  #     entries ("beast") in ordinary PROSE, at a path that is NOT pinned, is still RED.
  #     This is the control that proves the exemption excuses an exact path+text, not the word.
  printf 'The beast fleet shares one memory node.\n' > "$tmp/tree/notes.md"
  if out="$(run "$tmp/tree")"; then bad "beast-prose: expected RED (unlisted), got GREEN — the allowlist is excusing the WORD"
  elif out_has 'notes.md:1'; then ok "prose 'beast' at an UNPINNED path -> RED (exemption is narrow, not the word)"
  else bad "beast-prose: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/notes.md"

  # 5. a CHANGED line still fails: the pinned line's text changes (it still carries a token) ->
  #    the new line is an UNLISTED hit AND the old pin is ORPHANED (its text is gone).
  printf 'let v = "anthropic-version"; // edited\n' > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "changed-line: expected RED (the pinned text was edited), got GREEN"
  elif out_has 'wire.rs:1' && out_has 'ORPHANED allowlist pin'; then
    ok "a CHANGED line -> RED as an unlisted hit AND its old pin -> RED as ORPHANED"
  else bad "changed-line: RED for the WRONG reason (want the unlisted hit AND the orphan): $out"; fi

  # 5b. a NEW hit still fails: the pinned line is intact, a second, different denylisted line is
  #     added in the SAME file -> RED at the new line, and the pin is NOT orphaned (it is live), so
  #     the RED can only be the new hit.
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf '%s\n' "$PIN"; printf 'let w = "anthropic-beta";\n'; } \
     > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "new-hit: expected RED (an unpinned denylisted line was added), got GREEN"
  elif out_has 'wire.rs:8' && ! out_has 'ORPHANED'; then
    ok "a NEW denylisted line in a pinned file -> RED at that line (the pin is live, not an orphan)"
  else bad "new-hit: RED for the WRONG reason: $out"; fi

  # 5c. a DUPLICATE of the pinned exact text in the same file is a HIT unless listed: one pin,
  #     two identical lines -> the second occurrence REDs; a second identical pin -> GREEN.
  #     This is the old path:line scope (one pin per occurrence) kept exactly.
  { for i in 1 2 3 4 5; do printf '// filler %d\n' "$i"; done; printf '%s\n' "$PIN"; printf '%s\n' "$PIN"; } \
     > "$tmp/tree/crates/jack-provider/src/wire.rs"
  if out="$(run "$tmp/tree")"; then bad "duplicate: expected RED (the same pinned text twice, ONE pin), got GREEN"
  elif out_has 'wire.rs:7'; then
    ok "a DUPLICATE of the pinned text (one pin, two lines) -> RED at the unexcused copy"
  else bad "duplicate: RED for the WRONG reason: $out"; fi
  printf 'crates/jack-provider/src/wire.rs\t%s\tsecond copy of the same wire line (self-test)\n' "$PIN" \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$tmp/tree")"; then ok "a SECOND pin for the duplicate text -> GREEN (each pin excuses one occurrence)"
  else bad "duplicate-listed: the second pin did not excuse the second occurrence: $out"; fi
  cp "$tmp/allow-seed" "$tmp/ops/publish-voice-allow.txt"

  # 5d. THE REIMPLEMENTATION TERMS (operator ruling 2026-10-18: `port of`, `clone of`,
  #     `drop-in`, `compatible with`, `rewrite`). Each MUST red on its provenance sense — this is
  #     the control that stops a later edit silently dropping a term from DENY — and must NOT red
  #     on the ordinary-English/idiomatic forms that scoped them, which is why the terms carry
  #     boundaries rather than being bare.
  local t4="$tmp/terms"; mkdir -p "$t4"
  local t_case t_line
  for t_case in \
    'submit.rs|//! A direct port of the operator'"'"'s classifier.|port of' \
    'verb.rs|// The classifier was ported from the operator'"'"'s module.|ported from' \
    'handle.rs|// the store is a clone of the lead'"'"'s handle|clone of' \
    'swap.rs|// It stops being a drop-in replacement.|drop-in' \
    'compat.rs|// The wire shape stays compatible with the node.|compatible with' \
    'plan.rs|// A rewrite of the whole fold path.|rewrite of' \
    'from.rs|// The row is rewritten from the recorded range.|rewritten from'
  do
    local f="${t_case%%|*}"; local rest="${t_case#*|}"
    t_line="${rest%%|*}"; local why="${rest##*|}"
    rm -f "$t4"/*; printf '%s\n' "$t_line" > "$t4/$f"
    if out="$(run "$t4")"; then bad "term '$why': expected RED, got GREEN"
    elif out_has "$f:1"; then ok "term '$why' -> RED ($f:1)"
    else bad "term '$why': RED for the WRONG reason: $out"; fi
  done
  # the scoping controls: these are ordinary English / Rust idiom and MUST stay GREEN, or the term
  # is bare and the gate reds correct product prose.
  for t_line in \
    '// this is a report of what changed' \
    '// one-time import of the legacy rows' \
    '// every writer shares a transport of the same shape' \
    '// the symbol is re-exported from the crate root' \
    '// the count is reported from the caller'"'"'s own branch' \
    '// the rows were exported from the ledger' \
    '// a session may not rewrite its own evidence log' \
    '// rewrite the path to the bytes stored here' \
    '// it was dropped in a later pass'
  do
    rm -f "$t4"/*; printf '%s\n' "$t_line" > "$t4/ok.rs"
    if out="$(run "$t4")"; then ok "scoping: ordinary English stays GREEN: ${t_line:0:52}"
    else bad "scoping: ordinary English was REDDENED (term is bare): $t_line -> $out"; fi
  done
  rm -rf "$t4"

  # 5e. THE BARE NOUN (#242). `the[[:space:]]+reference` needs the ARTICLE, so the article-less
  #     reveal — the form that actually shipped — passed GREEN. Each case below is the exact shape
  #     found in a real export, one file each, and MUST red at `f:1`: the witness-qualifier branch
  #     (`observed|captured|pinned|running` + separator + `reference`) and the closed noun list
  #     (`reference` + separator + the artefact it names). The negatives below carry three `vendor`
  #     GREEN controls: bare `vendor` is deliberately NOT a term (see the header), and those cases
  #     make a later lane's silent addition RED here rather than in the export.
  #
  #     EACH BRANCH NEEDS A CASE ONLY IT CAN SATISFY (#828). The shipped witness form — "against
  #     the running reference CLI." — matches the WITNESS branch (`running` + separator +
  #     `reference`) AND the NOUN branch (`reference` + separator + `cli`), and the witness branch
  #     is listed EARLIER in DENY. So that line reds whether or not the noun branch exists at all:
  #     as the only `cli` case it proved nothing about the noun rule, and a later edit deleting
  #     `cli` from the noun list would have passed. e.rs is therefore the noun form with the `a`
  #     ARTICLE and no witness word — only the noun branch can answer it — and the shipped real
  #     export line is kept as its own e2.rs case for fidelity, labelled for the branch it actually
  #     exercises.
  local t5="$tmp/bare"; mkdir -p "$t5"
  for t_case in \
    'a.rs|// event, against the observed reference.|observed reference' \
    'b.rs|// match is captured later, per tool, against the captured reference.|captured reference' \
    'c.rs|    fn the_default_output_cap_matches_the_pinned_reference_request() {}|pinned_reference_request' \
    'd.rs|/// Observed from a running-reference spawn (fixture hooks/subagent-start.json).|running-reference spawn' \
    'e.rs|//! event, against a reference CLI.|reference CLI (noun branch only: an article, no witness word)' \
    'e2.rs|//! event, against the running reference CLI.|reference CLI, real export line (the witness branch fires first)' \
    'f.rs|//! its reference implementation and **real captured frames**.|reference implementation' \
    'g.rs|//! reproduce a specific reference behaviour, so it carries no fixture.|reference behaviour' \
    'h.rs|/// The `input_schema` below mirrors the observed reference schema.|reference schema' \
    'i.rs|// means the key is absent (the neutral default). Mirrors the observed reference mapping.|reference mapping' \
    'j.rs|// Observed reference contract (entrypoint, stdin closed): the requirement is on.|reference contract' \
    'k.rs|/// The `Agent` tool'"'"'s model-facing description — the **observed reference scaffold**, verbatim.|reference scaffold' \
    'l.rs|/// Name, description and input schema are the captured reference definition.|reference definition' \
    'm.rs|/// The shipped default must be the observed reference output cap.|reference output' \
    'n.rs|// the pinned reference request capture records `max_tokens: 32000`.|reference request' \
    'o.rs|/// The observed reference agent advertised only `roots` and `elicitation`.|reference agent' \
    'p.rs|/// the observed reference client advertised only `roots` and `elicitation`.|reference client'
  do
    local f5="${t_case%%|*}"; local rest5="${t_case#*|}"
    t_line="${rest5%%|*}"; local why5="${rest5##*|}"
    rm -f "$t5"/*; printf '%s\n' "$t_line" > "$t5/$f5"
    if out="$(run "$t5")"; then bad "bare noun '$why5': expected RED, got GREEN"
    elif out_has "$f5:1"; then ok "bare noun '$why5' -> RED ($f5:1)"
    else bad "bare noun '$why5': RED for the WRONG reason: $out"; fi
  done
  # THE NEGATIVES. These are the false-positive classes the noun list is closed against: ordinary
  # English, Rust ownership idiom, and correct identifiers. Each MUST stay GREEN, or the widen has
  # become the false-positive machine the header warns about.
  for t_line in \
    '// reference-counted handle' \
    '// an Arc<T> reference' \
    '// dereference the pointer' \
    '// for reference only' \
    '// cross-reference the two tables' \
    '// Reference the issue in the MR' \
    '// Rc<T> reference' \
    '// a bare &T reference is enough here' \
    'fn description_is_the_verbatim_reference_bytes() {}' \
    'fn invalid_effort_is_the_reference_parser_error() {}' \
    'fn remember_is_unreachable_exactly_as_the_reference_reports() {}' \
    'fn init_matches_reference_key_set_and_order() {}' \
    'fn assistant_matches_reference_shape() {}' \
    'fn discovery_loads_all_three_like_the_reference_probe() {}' \
    '// The vendor contract renews on 2027-03-01.' \
    '// The monitoring vendor'"'"'s notice said the outage lasted 31 minutes.' \
    '// vendor-neutral prose: the supplier shipped it, and bare `vendor` is not a term the gate holds'
  do
    rm -f "$t5"/*; printf '%s\n' "$t_line" > "$t5/ok.rs"
    if out="$(run "$t5")"; then ok "bare-noun scoping: stays GREEN: ${t_line:0:56}"
    else bad "bare-noun scoping: REDDENED a legitimate line: $t_line -> $out"; fi
  done
  rm -rf "$t5"

  # 5f. OPERATOR-SPECIFIC NAMES (#860). A clean-room product must not ship the fleet it was written
  #     on: operator host names, "GitLab Runner N" and `.gitlab-ci.yml:NNNN` comment references, the
  #     operator's own name, internal/client project names, and the GitLab group. Each case is the
  #     exact shape the 2026-12-07 scrub found in the export, one file each, and MUST red at `f:1`.
  #     The neutral rewrites ("an arm64 CI host", "the operator's rule") are the intended landing
  #     place, so the negative block below keeps them GREEN — a later widen that reds the cure is a
  #     gate nobody can satisfy.
  #
  #     THE NICK IS NOT EXCUSED (supervisor ruling on !2055, 2026-12-07). "Keep the IRC look" means
  #     keep the FORMAT — `[nick] > `, `<nick>`, `nick(+jack)`, the timestamp column — not the
  #     operator's personal name: the product renders whatever nick the user configures, so the
  #     fixtures carry a neutral one (`bob`/`alice`) and the format assertions stay exactly as
  #     strict. An allowlist pin would silently re-adopt the personal name, so the name is a DENY
  #     term and the fixture-shaped case below proves it.
  local t6="$tmp/names"; mkdir -p "$t6"
  for t_case in \
    'a.rs|// Measured on jetson-agx-orin at `0ed5cb571`.|operator host (arm64 CI host)|jetson-agx-orin' \
    'b.rs|// runner `fdef-mac-mini` (`macos-arm64`), `status=failed`.|operator host (macOS CI runner)|fdef-mac-mini' \
    'b2.rs|const CMD: &str = "H=FDEF-kai-base-camp-AD\\n\\.|operator host, UPPERCASE + different suffix (case-blind family match)|fdef-' \
    'c.rs|// Runner 6 (`fdef-mac-mini`, GitLab Runner 18.11, SHELL executor, darwin/arm64).|"GitLab Runner 6"|gitlab[[:space:]._-]*runner' \
    'd.rs|// the macOS arm64 runner (`.gitlab-ci.yml:1911`).|`.gitlab-ci.yml:NNNN` comment ref|gitlab-ci\.yml:[0-9]' \
    'e.rs|//! Ivo'"'"'s rule: Jack never answers from cut information.|the operator'"'"'s name|ivo' \
    'f.rs|// The measured failure (issue #768, KAIv2 `pptp-fix`).|internal deployment name|kai' \
    'f2.rs|        const TURN: &str = "the plugin goes under kai-v2-app, and the runner stays";|internal deployment name, HYPHENATED (the `kaiv2` form missed it)|kai' \
    'g.rs|// (`bin/` in squire, demobaza and thedotmack).|internal project name|demobaza' \
    'h.rs|// https://gitlab.example.com/dreamteam/jack/-/merge_requests/1150|the GitLab group|dreamteam' \
    'i.rs|pub const OBSERVED_PROVIDER: &str = "beast-sage";|the internal downstream name (wire VALUE)|beast-sage' \
    'j.rs|        assert_eq!(nick(Some("ivo"), Some("sniffski")), "ivo");|the operator nick in a TEST FIXTURE|(^|[^[:alnum:]_])ivo([^[:alnum:]_]|$)' \
    'k.rs|// A request to https://h:9510/v1/messages was rejected.|the internal gateway port|:9510' \
    'l.rs|        model: "a-vendor/Qwen3.8-Flash-Next-NVFP4".into(),|the vendor prefix|nvidia/' \
    'm.rs|/// A quantization suffix, `-NVFP4`, which says nothing to a reader.|the quantization suffix|NVFP4' \
    'n.rs|//! #805 review of the 3T-download session: one report stated it three ways.|the upstream session name|3T-download'
  do
    local f6="${t_case%%|*}"; local rest6="${t_case#*|}"
    t_line="${rest6%%|*}"; rest6="${rest6#*|}"
    local why6="${rest6%%|*}"; local pat6="${rest6##*|}"
    rm -f "$t6"/*; printf '%s\n' "$t_line" > "$t6/$f6"
    if out="$(run "$t6")"; then bad "name class '$why6': expected RED, got GREEN"
    elif out_has "$f6:1"; then ok "name class '$why6' -> RED ($f6:1)"
    else bad "name class '$why6': RED for the WRONG reason: $out"; fi
    # the branch that must catch it: assert DENY itself judges this line, so a case that only
    # matches by accident (or a declared pattern that is not in DENY) cannot pass as coverage.
    printf '%s\n' "$t_line" | grep -qiE -- "$DENY" \
      || bad "name class '$why6' is not covered by DENY (claimed pattern: $pat6)"
  done
  # THE NEGATIVES: the neutral rewrites this scrub lands on, plus ordinary English that merely
  # resembles a term. Each MUST stay GREEN.
  for t_line in \
    '// Measured on an arm64 CI host at `0ed5cb571`.' \
    '        const CMD: &str = "H=build-host-1\\n\\.' \
    '// Runner 6 on a macOS CI runner, SHELL executor, darwin/arm64.' \
    '//! The operator'"'"'s rule: Jack never answers from cut information.' \
    '// The measured failure (issue #768, a downstream deployment'"'"'s `pptp-fix` fleet).' \
    '// https://gitlab.example.com/example-org/example-repo/-/merge_requests/1150' \
    '// the divisor is recomputed' \
    '// a survivor row' \
    '        assert_eq!(nick(Some("bob"), Some("alice")), "bob");' \
    '        assert_eq!(prompt_label("bob"), "[bob] > ");' \
    '// the archive is pruned'
  do
    rm -f "$t6"/*; printf '%s\n' "$t_line" > "$t6/ok.rs"
    if out="$(run "$t6")"; then ok "name scoping: stays GREEN: ${t_line:0:56}"
    else bad "name scoping: REDDENED a legitimate line: $t_line -> $out"; fi
  done
  rm -rf "$t6"

  # 6. a denylisted DIRECTORY/name in the path is caught through the file content path
  printf 'pub fn f() {}\n' > "$tmp/tree/crates/jack-beast-marker.rs"
  # a path is not content; the gate judges CONTENT. A path-only leak (e.g. crates/jack-beast/) is
  # caught by the exclusion list / a rename, so this asserts the CONTENT path still works after a
  # beast word appears in content:
  printf 'let beast = 1;\n' > "$tmp/tree/crates/jack-beast-marker.rs"
  if out="$(run "$tmp/tree")"; then bad "beast-content: expected RED, got GREEN"
  elif out_has 'jack-beast-marker.rs:1'; then ok "'beast' in content -> RED"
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
  elif out_has 'a.txt:1'; then ok "--history -> RED (a commit that no longer exists in the tip still leaks)"
  else bad "history: RED for the WRONG reason: $out"; fi

  # 8. a denylisted token in a FILENAME (contents clean) -> RED (the content grep cannot see it)
  printf 'pub fn f() {}\n' > "$tmp/tree/crates/jack-anthropic-turn.rs"
  if out="$(run "$tmp/tree")"; then bad "path-name: expected RED, got GREEN"
  elif out_has 'jack-anthropic-turn.rs'; then ok "vendor token in a FILENAME -> RED"
  else bad "path-name: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/tree/crates/jack-anthropic-turn.rs"

  # 8b. a vendor token in the FILENAME of an EXCLUDED path -> GREEN, and the SAME filename once the
  #     path is NOT excluded -> RED. This is the control for the exclusion arm, and both halves are
  #     needed: a gate that simply stopped reporting path-name hits would pass the first half alone.
  #     `examples/plugins/` is the real shape (the manifest directory name is fixed by the format,
  #     so the example cannot be renamed around it) — that entry exists for exactly this.
  local xl="$tmp/xexclude.txt"
  printf 'examples/plugins/\n' > "$xl"
  mkdir -p "$tmp/tree/examples/plugins/demo/.claude-plugin"
  printf 'pub fn f() {}\n' > "$tmp/tree/examples/plugins/demo/.claude-plugin/plugin.json"
  # EXPORT, not a bare assignment: `run` is a shell FUNCTION, and a `VAR=x run` prefix is not
  # exported to the gate script it then spawns.
  export VOICE_EXCLUDE="$xl"
  # The verdict is asserted on THIS path, not on the exit code: the tree carries a deliberately
  # unlisted `wire.rs` line from an earlier case, so it is RED either way.
  out="$(run "$tmp/tree")" || true
  if out_has 'examples/plugins/demo/.claude-plugin/plugin.json'; then
    bad "excluded path-name: the path was still REPORTED (the exclusion did not fire): $out"
  else ok "vendor token in the FILENAME of an EXCLUDED path -> absent (the export prunes it)"; fi
  export VOICE_EXCLUDE="$tmp/nosuch.txt"
  if out="$(run "$tmp/tree")"; then
    bad "path-name control: with NO exclusion list the same filename must stay RED, got GREEN"
  elif out_has 'examples/plugins/demo/.claude-plugin/plugin.json'; then
    ok "path-name control: the same filename is still RED when its path is NOT excluded"
  else bad "path-name control: RED for the WRONG reason: $out"; fi
  unset VOICE_EXCLUDE
  rm -rf "$tmp/tree/examples"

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
  elif out_has ':MSG:'; then ok "--history -> RED on a deny term in a commit MESSAGE (subject); every TREE is clean"
  else bad "history-msg: RED for the WRONG reason: $out"; fi
  # the AUTHOR field on its own (message clean, tree clean) must also be caught.
  local ha="$tmp/histauthor"; mkdir -p "$ha"; git -C "$ha" init -q
  printf 'clean\n' > "$ha/a.txt"
  git -C "$ha" -c user.name='beast bot' -c user.email=b@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$ha" -c user.name='beast bot' -c user.email=b@t -c commit.gpgsign=false commit -qm "compilerident"
  if out="$("$GATE" --history "$ha" 2>&1)"; then bad "history-author: expected RED (a deny term in the commit AUTHOR), got GREEN"
  elif out_has ':MSG:'; then ok "--history -> RED on a deny term in a commit AUTHOR (name); message and tree clean"
  else bad "history-author: RED for the WRONG reason: $out"; fi

  # 10. a deny term inside a BINARY file in the TREE -> RED. Pre-#245 the content grep used -I,
  # which SKIPS binary blobs, so a vendored binary whose NAME is clean passed both scans. Its own
  # clean tree so the hit is unambiguous (the shared tree still carries case 5's wire.rs hit).
  local bt="$tmp/tree-bin"; mkdir -p "$bt"
  printf 'blob\0beast\0blob\n' > "$bt/blob.bin"
  if out="$("$GATE" "$bt" 2>&1)"; then bad "binary-content: expected RED, got GREEN (grep still skips binary)"
  elif out_has 'blob.bin:'; then ok "deny term inside a BINARY file -> RED (content scan is -a, not -I)"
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
  elif out_has 'blob.bin:'; then ok "--history -> RED on a deny term inside a BINARY blob in a commit TREE"
  else bad "history-binary: RED for the WRONG reason: $out"; fi

  # 12. a pinned path+text inside a commit's TREE must be EXCUSED in --history too — the same wire
  # line that greens the export tree — and in EVERY commit that carries it: the pin count is reset
  # per commit, never consumed by an earlier one. THE KEY BUG this pins: git grep <commit> ALREADY
  # prefixes its output with the commit, and scan_history prepended `$c:` a second time, so hits
  # read `sha:sha:path:line` and judge keyed on `<sha>:<sha>`; no pin could ever match and a GREEN
  # tree reported RED in history.
  local hk="$tmp/histkey"; mkdir -p "$hk/crates/jack-provider/src"; git -C "$hk" init -q
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf '%s\n' "$PIN"; } \
    > "$hk/crates/jack-provider/src/wire.rs"
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "initial import"
  if out="$("$GATE" --history "$hk" 2>&1)"; then
    ok "--history -> GREEN when every hit is a pinned exact path+text (one clean commit)"
  else bad "history-allowlist: the SAME pinned path+text that greens the TREE went RED in --history: $out"; fi
  printf 'more\n' > "$hk/b.txt"
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "second commit, wire line unchanged"
  if out="$("$GATE" --history "$hk" 2>&1)"; then
    ok "--history -> the pin is excused in a SECOND commit too (per-commit scope, not consumed globally)"
  else bad "history-scope: the pin excused the first commit but not the second: $out"; fi

  # 13. a CHANGED line in a later commit -> RED, and the reported hit must name the commit ONCE
  # (`commit:path:line:...`). This pins BOTH halves: the old commit's pinned line stays excused, the
  # edited line is an unlisted hit, and the sha is not doubled.
  { for i in 1 2 3 4 5 6; do printf '// filler %d\n' "$i"; done; printf 'let v = "anthropic-version"; // edited\n'; } \
    > "$hk/crates/jack-provider/src/wire.rs"
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$hk" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm "edit the wire line"
  if out="$("$GATE" --history "$hk" 2>&1)"; then
    bad "history-changed-line: expected RED (the pinned text was edited in a later commit), got GREEN"
  elif out_has '^  [0-9a-f]{40}:crates/jack-provider/src/wire\.rs:7:'; then
    ok "--history -> RED at the CHANGED line, reported as commit:path:line (ONE sha)"
  elif out_has '^  [0-9a-f]{40}:[0-9a-f]{40}:'; then
    bad "history-key: a hit still carries the sha TWICE (sha:sha:path:line): $out"
  else bad "history-changed-line: RED for the WRONG reason: $out"; fi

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

  # 15a. a pin whose path resolves into a /generated/ directory -> RED with the mandated sentence.
  printf 'crates/jack-cli/src/generated/self-map.json\t{}\tPLANTED-GENERATED-KEY (self-test) — a generated artifact must never be allowlisted\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    bad "generated-key: expected RED (a /generated/ allowlist pin), got GREEN"
  elif out_has 'never allowlist a generated file'; then
    ok "allowlist pin resolving into a /generated/ dir -> RED (PLANTED-GENERATED-KEY, mandated text)"
  else bad "generated-key: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15b. a pin whose LITERAL text contains /generated/ but RESOLVES out of it -> GREEN. This is the
  # arm that pins resolution over substring matching: a literal-only check reds here.
  printf 'crates/jack-cli/src/generated/../plugins/ok.rs\t{}\tPLANTED-TRAVERSAL-KEY (self-test) — resolves out of generated/\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    ok "pin whose literal contains /generated/ but resolves away -> GREEN (the fence RESOLVES the path)"
  else bad "traversal-key: a pin that resolves OUT of generated/ was still RED (substring, not resolution): $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15c. a path that is NOT under /generated/, but whose file HEADER declares itself generated -> RED.
  # The file lives at $ROOT/$norm (the copy's repo root), because that is what the guard resolves.
  mkdir -p "$tmp/crates/jack-cli/src"
  printf '// @generated by a tool — do not edit by hand\npub const T: u8 = 1;\n' > "$tmp/crates/jack-cli/src/gen_table.rs"
  printf 'crates/jack-cli/src/gen_table.rs\tpub const T: u8 = 1;\tPLANTED-HEADER-KEY (self-test) — the file header declares it generated\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$fg")"; then
    bad "generated-header: expected RED (the allowlisted file's header says generated), got GREEN"
  elif out_has 'never allowlist a generated file'; then
    ok "allowlisted file whose HEADER says generated -> RED (PLANTED-HEADER-KEY, mandated text)"
  else bad "generated-header: RED for the WRONG reason: $out"; fi
  rm -f "$tmp/crates/jack-cli/src/gen_table.rs"
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"

  # 15d. THE CLEAN RUN AFTER THE PLANTED REDS: the restored allowlist is GREEN on the same tree.
  # Without this half, 15a/15c would be satisfied by a gate that reds on every allowlist.
  if out="$(run "$fg")"; then ok "restored allowlist after the planted keys -> GREEN"
  else bad "clean-after-plant: expected GREEN, got: $out"; fi

  # --- #276/#431 orphan-pin arms. A pin that excuses nothing is a stale standing excuse, and every
  # arm below must RED it: (a) its text is present but carries NO denylist token; (b) its text is
  # ABSENT from the file (an edited/removed line); (c) it is pinned more times than the file contains
  # that line. Each arm's CONTROL is the SAME tree GREEN before the pin is planted — the pin is the
  # sole difference, so the RED can only come from the orphan arm and never from a hit. The tree uses
  # a path the seed pin does not name, so the seed pin's file is absent and skipped (never orphan). ---
  local or="$tmp/orphan"; mkdir -p "$or/crates/jack-provider/src"
  printf 'pub fn harmless() {}\n' > "$or/crates/jack-provider/src/unpinned.rs"      # NO denylist token
  if out="$(run "$or")"; then
    ok "orphan control: tree with no pins planted -> GREEN before planting"
  else bad "orphan control: expected GREEN before the orphan pins were planted, got: $out"; fi
  # (a) the pinned text is PRESENT but carries no denylist token: it can never equal a hit.
  printf 'crates/jack-provider/src/unpinned.rs\tpub fn harmless() {}\tPLANTED-ORPHAN-KEY (self-test) — this text carries no denylist token\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$or")"; then
    bad "orphan-pin: expected RED for a pin whose text carries no denylist token, got GREEN"
  elif out_has 'ORPHANED allowlist pin'; then
    ok "a pin whose PRESENT text carries NO denylist token -> RED (PLANTED-ORPHAN-KEY; the arm fires)"
  else bad "orphan-pin: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"
  # (b) the pinned text is ABSENT from the file (the line was edited or removed): the pin would be a
  #     standing excuse for whatever lands there next.
  printf 'crates/jack-provider/src/unpinned.rs\tlet v = "anthropic-version";\tPLANTED-GONE-KEY (self-test) — the pinned line is absent from the file\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$or")"; then
    bad "orphan-gone: expected RED for a pin whose exact text is absent from the file, got GREEN"
  elif out_has 'ORPHANED allowlist pin'; then
    ok "a pin whose exact text is ABSENT from the file -> RED (PLANTED-GONE-KEY; an edited line orphans its pin)"
  else bad "orphan-gone: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"
  # (c) the same path+text pinned TWICE against ONE occurrence: the surplus pin excuses nothing.
  printf 'let v = "anthropic-version";\n' > "$or/crates/jack-provider/src/unpinned.rs"
  printf 'crates/jack-provider/src/unpinned.rs\tlet v = "anthropic-version";\tPLANTED-SURPLUS-KEY A (self-test) — the one live occurrence\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  printf 'crates/jack-provider/src/unpinned.rs\tlet v = "anthropic-version";\tPLANTED-SURPLUS-KEY B (self-test) — a second pin for ONE occurrence\n' \
    >> "$tmp/ops/publish-voice-allow.txt"
  if out="$(run "$or")"; then
    bad "orphan-surplus: expected RED for two identical pins against one occurrence, got GREEN"
  elif out_has 'ORPHANED allowlist pin'; then
    ok "two pins for ONE occurrence of the same text -> RED (PLANTED-SURPLUS-KEY; the surplus pin is orphaned)"
  else bad "orphan-surplus: RED for the WRONG reason: $out"; fi
  cp "$fb" "$tmp/ops/publish-voice-allow.txt"
  printf 'pub fn harmless() {}\n' > "$or/crates/jack-provider/src/unpinned.rs"
  if out="$(run "$or")"; then ok "orphan control: restored tree and allowlist -> GREEN again"
  else bad "orphan control: expected GREEN after the planted pins were removed, got: $out"; fi

  # --- #588: the scan reads the PUBLISHED set, not whatever sits in the directory. On a lane
  # worktree the old `grep -r`/`find` walk read the untracked 1.7 GB `target/` into bash memory and
  # the kernel logged `Killed process … total-vm:6779808kB, anon-rss:5157732kB`. THIS CASE IS THE
  # WITNESS and it FAILS on the pre-#588 gate (verified against `git show HEAD:…` before the fix):
  # an untracked blob under `target/` carrying a deny token must not be scanned. It carries its own
  # TRACKED control directly below, so it cannot pass by the gate having stopped reading binaries
  # altogether — a silent `-I` would satisfy the first half and fail the second. ---
  local gh="$tmp/ghost"; mkdir -p "$gh/src" "$gh/target"; git -C "$gh" init -q
  printf 'pub fn clean() {}\n' > "$gh/src/lib.rs"
  git -C "$gh" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$gh" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm init
  # a genuinely LARGE untracked binary with NO newline: the exact shape that made the old walk hold
  # a whole-file "line" in a bash variable (measured on a 172 MB target/: 120,744 kB peak RSS
  # pre-fix, 8,824 kB after). It carries a deny token, so a content scan WOULD find it — the point
  # is that the file is never read at all.
  { head -c 3000000 /dev/zero 2>/dev/null | tr '\0' 'Q'; printf '\nbeast\0blob\n'; } > "$gh/target/blob.bin"
  # Capture to a FILE, never a variable: the hit line of a no-newline blob is megabytes long, and a
  # pipeline `grep -q` SIGPIPEs on it — under `set -o pipefail` that returns 141 and a correct RED
  # would be scored as a wrong-reason failure. A command substitution would also drop the NUL byte
  # and warn. Reading from a file has neither problem, so these two arms are deliberately NOT routed
  # through `out_has` — they already have the property `out_has` buys (#828): no producer process to
  # SIGPIPE. They are also the proof the helper's shape is right.
  local gout="$tmp/ghost.out"
  if "$GATE" "$gh" > "$gout" 2>&1; then
    ok "#588: an UNTRACKED blob under target/ is NOT scanned -> GREEN (tracked set only, no walk)"
  else
    bad "#588: the gate walked the UNTRACKED target/ blob and went RED — the directory walk is back: $(head -c 300 "$gout")"
  fi
  # the TRACKED control: a small binary (one NUL byte still needs -a) is committed and must RED.
  # The fix NARROWS the walk to tracked files; it must not stop reading binaries (#245's -a).
  rm -f "$gh/target/blob.bin"
  printf 'beast\0blob\n' > "$gh/target/blob.bin"
  git -C "$gh" -c user.name=t -c user.email=t@t -c commit.gpgsign=false add -A >/dev/null
  git -C "$gh" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm two
  if "$GATE" "$gh" > "$gout" 2>&1; then
    bad "#588: a TRACKED binary blob carrying a deny token went GREEN — scope the walk, do not drop -a"
  elif grep -q 'target/blob.bin:' "$gout"; then
    ok "#588: the SAME blob once TRACKED is still RED (#245 -a survives the scope change)"
  else bad "#588: tracked-binary RED for the WRONG reason: $(head -c 300 "$gout")"; fi

  # ...and the LARGE-FILE branch: a file over VOICE_MAX_BYTES is still RED (first match only). The
  # cap bounds a hit's OUTPUT; it must never SKIP the file, because a silent skip greens a leak.
  local gl="$tmp/ghostlarge"; mkdir -p "$gl"
  head -c 8500000 /dev/zero | tr '\0' 'x' > "$gl/big.bin"; printf '\nbeast\n' >> "$gl/big.bin"
  if out="$("$GATE" "$gl" 2>&1)"; then
    bad "#588: a file over VOICE_MAX_BYTES was SKIPPED and the gate went GREEN: $out"
  elif out_has 'big.bin:'; then
    ok "#588: a file above VOICE_MAX_BYTES is still scanned (first match only) -> RED, never skipped"
  else bad "#588: large-file RED for the WRONG reason: $out"; fi
  rm -rf "$gl"

  if [ "$fails" -ne 0 ]; then echo "SELF-TEST FAIL: $fails case(s)." >&2; exit 1; fi
  echo "SELF-TEST PASS: every assertion reads the captured output through out_has() (a here-string), never a \`printf | grep -q\` pipeline, so no case can lose its branch to a SIGPIPE/pipefail 141 race (#828); clean GREEN; 'the reference'/reimplement prose RED; a vendor word at an UNPINNED path RED; at the pinned exact path+text (even with colons in the content) GREEN; the SAME pinned text MOVED to another line GREEN (#431: no line numbers); 'beast' prose/content RED; a vendor token in a FILENAME RED; a CHANGED line RED as an unlisted hit AND its old pin RED as ORPHANED; a NEW denylisted line in a pinned file RED; a DUPLICATE of the pinned text RED with one pin and GREEN with a second pin (one pin per occurrence); --history catches a leak present only in a non-tip commit; #245: a deny term in a commit SUBJECT and in a commit AUTHOR RED; a deny term inside a BINARY file in the tree RED; inside a BINARY blob in a commit TREE RED; a pinned path+text is excused in --history in EVERY commit that carries it; a CHANGED line in a later commit RED with ONE commit prefix (never sha:sha); the hit-list predicate treats an all-whitespace list as NO HITS and one real hit as HITS; #314: a pin resolving into /generated/ RED, a pin that only LOOKS generated but resolves out GREEN, an allowlisted file whose header says generated RED, and the restored allowlist GREEN; the copy is exercised; #276/#431: a pin whose present text carries NO denylist token REDs as ORPHANED, a pin whose text is ABSENT from the file REDs as ORPHANED, two pins for ONE occurrence RED as ORPHANED, and the restored tree is GREEN (planted controls); #588: an UNTRACKED blob under target/ is NOT scanned (GREEN, the walk is the tracked set), the SAME blob once TRACKED is still RED, and a file above the size cap is still scanned rather than skipped."
  echo "SELF-TEST PASS (+#242 bare noun): the ARTICLE-LESS reveal — 'observed reference', 'captured reference', 'pinned_reference_request', 'running-reference spawn', and 'reference <cli|implementation|behaviour|schema|mapping|contract|scaffold|definition|output|request|agent|client>' — all RED, which 'the reference' alone let through GREEN. Each BRANCH carries a case only it can satisfy (#828): 'reference CLI' is asserted with the article and NO witness word, so the NOUN branch alone answers it, while the shipped export form 'the running reference CLI' is kept separately and is labelled for the WITNESS branch that actually fires on it — as the one \`cli\` case it proved nothing, because the witness branch precedes the noun branch in DENY. And the false-positive classes stay GREEN: 'for reference only', 'cross-reference', 'Reference the issue', 'reference-counted', 'dereference', 'Arc<T>'/'Rc<T>'/'&T' references, the 'reference_' test-name identifiers (_bytes, _parser, _reports, _key_set, _shape, _probe), and vendor-neutral supplier prose (bare 'vendor' is deliberately NOT a term — the header records the three evidenced senses that keep it out)."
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
# #588: the hit list lives in a FILE, never in a bash variable. A variable was where the 1.7 GB
# `target/` walk ended up (`bash` at anon-rss 5.16 GB, then the lane's own cap killed it). `judge`
# already reads stdin, so it is fed by redirection instead of `printf`.
HITFILE="$(mktemp)"; trap 'rm -f "${HITFILE:-}"' EXIT
if [ "$MODE" = history ]; then
  scan_history "$HISTORY" "$REV" > "$HITFILE" || true
else
  TREE="${1:-}"
  if [ -z "$TREE" ]; then
    tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"; rm -f "${HITFILE:-}"' EXIT
    "$HERE/publish-export.sh" "$tmp" >/dev/null || refuse "fresh export failed"
    TREE="$tmp"
  fi
  [ -d "$TREE" ] || refuse "not a directory: $TREE"
  scan_tree "$TREE" "$HITFILE" || true
  # #276/#431: a pin that no longer excuses a hit is a stale standing excuse — judge it too.
  # This list is bounded by the allowlist (tens of lines), so a variable is safe here.
  orphans="$(orphan_pins "$TREE")"
fi

if [ "$MODE" = list ]; then
  [ -s "$HITFILE" ] && cat "$HITFILE" || echo "(no denylist hits)"
  if has_hits "$orphans"; then
    echo "publish-voice-gate: $(printf '%s\n' "$orphans" | grep -c .) ORPHANED allowlist pin(s) — pinned exact line text absent, tokenless, or pinned more times than it occurs (excuses nothing):" >&2
    printf '  %s\n' "$orphans" >&2
  fi
  exit 0
fi

SURVFILE="$(mktemp)"; trap 'rm -f "${HITFILE:-}" "${SURVFILE:-}"' EXIT
judge "$MODE" < "$HITFILE" > "$SURVFILE" || true
red=0
# File-backed on purpose (#588): `has_hits "$(cat …)"` would pull the whole survivor list back into
# a bash variable, which is the very allocation this change removes. `grep -q '[^[:space:]]'` on the
# FILE gives the same answer has_hits gives for a string — one non-whitespace byte anywhere means
# HITS — without materialising it. (No `printf | grep -q` here: under pipefail that SIGPIPEs.)
if grep -q '[^[:space:]]' "$SURVFILE" 2>/dev/null; then
  n="$(grep -c . "$SURVFILE" || true)"
  echo "publish-voice-gate RED: $n unlisted vendor/wording hit(s) — do NOT publish:" >&2
  sed 's|^|  |' "$SURVFILE" >&2
  echo "  (allowlist: $ALLOW — exact path + exact line text only)" >&2
  red=1
fi
if has_hits "$orphans"; then
  n="$(printf '%s\n' "$orphans" | grep -c .)"
  echo "publish-voice-gate RED: $n ORPHANED allowlist pin(s) — the pinned exact line text is absent from the file, carries no denylist token, or is pinned more times than the file contains it, so the entry excuses nothing (a standing excuse). Delete it, or re-pin it to the line that now carries the token:" >&2
  printf '  %s\n' "$orphans" >&2
  echo "  (allowlist: $ALLOW — exact path + exact line text only)" >&2
  red=1
fi
if [ "$red" -ne 0 ]; then exit 1; fi
echo "publish-voice-gate GREEN: no unlisted vendor name or reimplementation wording in the publish surface."
