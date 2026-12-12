#!/usr/bin/env bash
# Regenerate the per-area provenance rollups from their per-issue fragments.
#
# Rows live ONLY in docs/provenance/<area>/<issue>-<slug>.md — one file per issue, so no two
# branches ever touch the same file. A single append-log (or even a per-area file) with more
# than one writer conflicts at EOF every time main moves; per-area was not fine-grained enough
# (issue #79 — it blocked three MRs in one night). This generator builds docs/provenance/<area>.md
# as the deterministic concatenation of that area's fragments; docs/provenance.md stays a
# hand-written index.
#
# The rollups are NOT committed (#123) — .gitignore covers docs/provenance/*.md. Committing them
# made every two branches that touch the same area conflict on a file nobody writes by hand, so
# each merge cost a rebase, a regenerate and a full CI round for nothing. They are produced here,
# in CI, and by the release export; the gate below judges the FRAGMENTS instead.
#
#   ops/provenance-build.sh              # regenerate the rollups in the working tree
#   ops/provenance-build.sh --check      # the CI gate: regenerate, then assert the produced rollup
#                                        # set is exactly the area-dir set, every rollup is non-empty,
#                                        # and none has been committed again
#   ops/provenance-build.sh --self-test  # prove the gates are LOAD-BEARING (#118). RED shapes:
#                                        #   drift      — a committed rollup disagrees with its fragments
#                                        #   under-publish — an area dir with no committed rollup
#                                        #   over-publish  — a committed rollup with no area dir
#                                        #   truncation — an area whose fragments cannot be enumerated
#                                        #                (empty or unreadable); the rollup must be
#                                        #                REFUSED, not rewritten to 0 bytes
#                                        #   Same discipline as ops/publish-gate.sh --self-test.
#   The truncation arm is why the header now says four. It is the sharpest of them: the old code
#   could truncate a rollup to 0 bytes at rc=0 and still pass every other line here, including the
#   one certifying the drift-check is load-bearing, because the planted drift row was regenerated
#   straight back to empty. regen now enumerates before it redirects and refuses instead.
#
# Why --self-test exists (#118): the `provenance` job had executed 5 times and PASSED every time, so
# "keep the rollup committed because the drift-check protects us" was a claim, not a gate (plan
# §6.4.1: a check only ever seen to pass is not a gate). This makes the FAIL reproducible on demand.
# It fires when a committed rollup disagrees with what the fragments generate — the drift the CI job
# catches — AND, since #118's follow-up, when the committed SET of rollups does not match the set of
# area dirs. NB a perturbation must be of the COMMITTED tree: perturbing the working tree is a no-op,
# because the build overwrites it before the diff runs.
#
# Two arms, and neither subsumes the other (this is why both exist):
#   MEMBERSHIP (HEAD↔HEAD) — the committed artifact set is exactly one rollup per area dir. Reads
#     the SAME tree on both sides on purpose: a rollup that exists only in the regenerated tree must
#     NOT satisfy it. That is precisely the under-publish defect (regen would create the missing
#     rollup in the working tree and the content diff would then pass).
#   CONTENT (HEAD↔WORKING) — regen reproduces the committed bytes. Silent on an orphan rollup: regen
#     never reaches it, so the working copy stays byte-identical to HEAD and the diff passes.
# MEMBERSHIP is silent on drift; CONTENT is silent on an orphan. wt-dirs ≡ head-dirs by construction
# because regen writes files only (no mkdir/rmdir/prune); if a prune is ever added inside regen, the
# membership arm changes meaning silently — keep regen write-only.
#
# Precondition for MEMBERSHIP: every top-level *.md under docs/provenance is a generated rollup (the
# basename of an area dir). A hand-written file there (e.g. a README) is an over-publish by this
# contract; keep such files outside docs/provenance.
set -euo pipefail
cd "$(dirname "$0")/.."

# regen <provenance-dir>: rewrite <dir>/<area>.md as the sorted concatenation of <dir>/<area>/*.md.
# Shared by the real build and --self-test, so the self-test exercises the real mechanism.
regen() {
  local pv="$1" d a n_dirs=0 frags
  for d in "$pv"/*/; do
    [ -d "$d" ] || continue
    n_dirs=$((n_dirs + 1))
    a="$(basename "$d")"
    # Enumerate BEFORE the redirect. `for f in $(...)` swallows a failed substitution — errexit and
    # pipefail cannot see it — so the block below still runs (empty) and the redirect TRUNCATES
    # $pv/$a.md to 0 bytes at rc=0. That happens when the area has no fragments at all AND when
    # `ls` itself fails (EACCES); the old code could not tell either from a real regeneration.
    # Refuse instead. The message states the CONSEQUENCE it prevents; `ls`'s own stderr above it is
    # the cause, and this guard must not guess an axis it did not measure.
    frags="$(LC_ALL=C ls "${d}"*.md | LC_ALL=C sort)" || true
    if [ -z "$frags" ]; then
      echo "provenance: FAIL: cannot enumerate ${a}/*.md fragments — refusing to truncate $pv/$a.md (see ls error above)." >&2
      return 1
    fi
    {
      printf '%s\n' "$frags" | while IFS= read -r f; do
        cat "$f"
        printf '\n'
      done
    } > "$pv/${a}.md"
  done
  # A starved tree must not report success. With no area dirs the loop above writes nothing, and
  # the old live arm then printed "regenerated 0 area rollup(s)" at rc=0 — shipping a fragment tree
  # with no rollups (under-publish). `return`, not `exit`: set -e aborts both call sites.
  [ "$n_dirs" -gt 0 ] || {
    echo "provenance: no area dirs under $pv — refusing to report success (a fragments-only tree is under-publish)" >&2
    return 1
  }
}

# set_eq <provenance-dir>: the MEMBERSHIP arm described above (HEAD↔HEAD, set equality).
# Exports the counts as SE_ND (dirs) / SE_NR (rollups) so the caller prints ONE shape.
set_eq() {
  local pv="$1" d r b
  local -a dirs rolls
  local glob_state
  glob_state="$(shopt -p nullglob || true)"
  shopt -s nullglob
  for d in "$pv"/*/; do dirs+=("${d%/}"); done
  for r in "$pv"/*.md; do rolls+=("$r"); done
  eval "$glob_state"
  local nd=${#dirs[@]} nr=${#rolls[@]}
  SE_ND=$nd; SE_NR=$nr
  local dnames rnames
  dnames="$(for d in "${dirs[@]}"; do printf '%s\n' "${d##*/}"; done | LC_ALL=C sort)"
  rnames="$(for r in "${rolls[@]}"; do b="${r##*/}"; printf '%s\n' "${b%.md}"; done | LC_ALL=C sort)"
  if [ "$dnames" = "$rnames" ]; then
    return 0
  fi
  echo "MEMBERSHIP FAIL: ${nd} dir(s) / ${nr} rollup(s) under $pv — the sets are not equal." >&2
  comm -23 <(printf '%s\n' "$dnames") <(printf '%s\n' "$rnames") \
    | sed 's/^/  under-publish (area dir, no committed rollup): /' >&2 || true
  comm -13 <(printf '%s\n' "$dnames") <(printf '%s\n' "$rnames") \
    | sed 's/^/  over-publish (committed rollup, no area dir): /' >&2 || true
  return 1
}

# gate <provenance-dir>: the assertions of --check that do not need a git index — set equality plus
# a per-rollup non-empty test. Split out so --self-test can pin it against a fixture tree, which a
# git-index assertion cannot be (the fixture is never index-tracked).
gate() {
  local pv="$1" r blank=0
  set_eq "$pv" || return 1
  # BLANK, not merely 0 bytes. regen appends a newline per fragment, so a rollup built from an empty
  # fragment is 1 byte and `-s` passes it — measured, not assumed (the EMPTY arm of --self-test first
  # came back GREEN for exactly that reason). The shape worth redding is a rollup with no
  # non-whitespace content at all: the area scrolled past as an empty section.
  for r in "$pv"/*.md; do
    grep -q '[^[:space:]]' "$r" && continue
    echo "provenance: FAIL: generated rollup $r has no content — its fragments are empty/whitespace." >&2
    blank=$((blank + 1))
  done
  [ "$blank" -eq 0 ] || return 1
  return 0
}

case "${1:-}" in
  --self-test)
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    # Faithful model of the CI job: HEAD holds the committed rollups; the working tree is REGENERATED
    # from the fragments; CI diffs the regenerated working rollups against HEAD's.
    #
    # #123: the rollups are no longer COMMITTED, so a checkout has only the fragments. `$tmp/head`
    # models the state CI used to find in the tree — the rollups as regeneration produces them — by
    # regenerating it here. The arms below then still compare "generated once" against "generated
    # after a perturbation", which is the staleness this gate has always been about.
    #
    # #123 also REPLACED the CI gate: `git diff --exit-code` over untracked rewrites is inert, so
    # --check now runs `gate()` (set equality + non-empty) on the real tree. The two arms below that
    # already carried those axes keep them, and the EMPTY arm at the end pins the axis --check adds.
    cp -a docs/provenance "$tmp/head"
    regen "$tmp/head"        # head models the regenerated (previously committed) rollups
    cp -a "$tmp/head" "$tmp/wt"
    regen "$tmp/wt"          # the 0-dir guard is exercised here: a starved tree cannot pass

    # seed <dest>: a pristine area tree WITH rollups, modelled from the regenerated head. #123 made
    # this necessary — the real docs/provenance now holds only fragments, so a plain `cp -a` of it
    # yields a tree with no rollups and every arm below that expects one breaks.
    seed() {
      rm -rf "$1"
      cp -a "$tmp/head" "$1"
    }

    # ARM 1 — MEMBERSHIP (HEAD↔HEAD): every area dir has a committed rollup and vice versa.
    set_eq "$tmp/head" || exit 1
    nd=$SE_ND; n=$SE_NR
    [ "$n" -gt 0 ] || { echo "SELF-TEST FAIL: no rollups found to test."; exit 1; }
    echo "  ok   MEMBERSHIP: ${nd} dirs / ${n} rollups (set-equal)"

    # ARM 2 — CONTENT (HEAD↔WORKING): GREEN on a clean tree means regeneration reproduces HEAD.
    for r in "$tmp/head"/*.md; do
      [ -e "$r" ] || continue
      a="$(basename "$r")"
      if ! diff -q "$r" "$tmp/wt/$a" >/dev/null; then
        echo "SELF-TEST FAIL: clean tree regenerated to a DIFFERENT $a (GREEN expected)."; exit 1
      fi
    done
    echo "  ok   CONTENT: regenerated == committed (${nd} dirs / ${n} rollups)"

    # RED — CONTENT. HEAD's rollup was hand-edited (drifted). The working tree carries that same
    # drift, then regeneration must OVERWRITE it from the fragments and thus DIFFER from HEAD —
    # that difference IS the CI failure. Because the drift is regenerated away (not merely
    # compared), an INERT regen makes the working rollup stay drifted == HEAD, so the diff is empty
    # and this check FAILS — i.e. this negative control catches a regen that does nothing.
    rm -rf "$tmp/wt"; seed "$tmp/wt"
    r="$(LC_ALL=C ls "$tmp/wt"/*.md | head -1)"; a="$(basename "$r")"
    printf '\n| 9999-99-99 | SELF-TEST DRIFT ROW (#118) | n/a | — | — |\n' >> "$r"
    cp "$r" "$tmp/head_drifted"          # HEAD's drifted rollup
    regen "$tmp/wt"                      # CI step 1: regenerate the working tree in place
    if diff -q "$tmp/head_drifted" "$tmp/wt/$a" >/dev/null; then
      echo "SELF-TEST FAIL: a drifted $a was NOT detected — the drift-check is INERT."; exit 1
    fi
    echo "  ok   RED: a drifted $a is detected as staleness"

    # RED — MEMBERSHIP, planted in both directions. Before this arm existed both mutations printed
    # GREEN (measured on a tree with 19 dirs: a 20-dir tree still reported "19 area(s)"), so the
    # control is what makes the arm a gate rather than a claim (plan §6.4.1).
    _planted() {
      local mut="$1" out
      rm -rf "$tmp/ctl"; cp -a "$tmp/head" "$tmp/ctl"   # pristine copy, never the mutated wt
      case "$mut" in
        under) mkdir "$tmp/ctl/zz-planted-under" ;;   # area dir, no committed rollup
        over)  : > "$tmp/ctl/zz-planted-over.md" ;;   # committed rollup, no area dir
      esac
      if out="$(set_eq "$tmp/ctl" 2>&1)"; then
        echo "SELF-TEST FAIL: a planted ${mut}-publish was NOT detected — the membership arm is INERT."; exit 1
      fi
      printf '%s\n' "$out" | grep -q "${mut}-publish" || {
        echo "SELF-TEST FAIL: planted ${mut}-publish went RED for the WRONG reason:"
        printf '%s\n' "$out"
        exit 1
      }
      echo "  ok   RED: a planted ${mut}-publish is detected"
    }
    _planted under
    _planted over

    # RED — TRUNCATION. regen must refuse to overwrite a committed rollup when the area's fragments
    # cannot be enumerated, instead of rewriting it to 0 bytes at rc=0. Measured before this guard:
    # an EMPTY area dir made regen truncate the rollup, and the zero-rollup end state (0-byte
    # rollup + empty area dir) passed EVERY self-test line — including the one certifying the
    # drift-check is load-bearing, because the planted drift row was regenerated straight back to
    # empty. The committed rollup must also SURVIVE the refusal: a guard that fails AFTER the
    # redirect would still have destroyed it.
    _truncation() {
      local mut="$1" out rc=0 probe="zz-planted-trunc"
      rm -rf "$tmp/ctl"; cp -a "$tmp/head" "$tmp/ctl"
      mkdir "$tmp/ctl/$probe"
      printf 'a fragment\n' > "$tmp/ctl/$probe/seed.md"
      printf '| committed row |\n' > "$tmp/ctl/$probe.md"
      case "$mut" in
        empty)  rm -f "$tmp/ctl/$probe/seed.md" ;;          # area dir, no fragments at all
        zeroed) rm -f "$tmp/ctl/$probe/seed.md"; : > "$tmp/ctl/$probe.md" ;;  # the cascade end state
        eacces) chmod 000 "$tmp/ctl/$probe" ;;              # fragments present, unreadable
      esac
      out="$(regen "$tmp/ctl" 2>&1)" || rc=$?
      case "$mut" in eacces) chmod 755 "$tmp/ctl/$probe" ;; esac
      [ "$rc" -ne 0 ] || {
        echo "SELF-TEST FAIL: a ${mut} fragment set was NOT refused — regen still truncates the rollup:"
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out" | grep -q "cannot enumerate" || {
        echo "SELF-TEST FAIL: the ${mut} refusal went RED for the WRONG reason:"
        printf '%s\n' "$out"
        exit 1
      }
      [ -e "$tmp/ctl/$probe.md" ] || {
        echo "SELF-TEST FAIL: the ${mut} refusal DELETED the committed rollup."
        exit 1
      }
      if [ "$mut" != zeroed ] && ! grep -q "committed row" "$tmp/ctl/$probe.md"; then
        echo "SELF-TEST FAIL: the ${mut} refusal TRUNCATED the committed rollup it was protecting."
        exit 1
      fi
      echo "  ok   RED: ${mut} fragments refused, rollup preserved"
    }
    _truncation empty
    _truncation zeroed
    # The permission-bit cell cannot fail as uid 0 (CAP_DAC_OVERRIDE bypasses the mode), and CI runs
    # in the image as root. Skipping is stated, never silent: an unmeasured cell must not read green.
    if [ "$(id -u)" -eq 0 ]; then
      echo "  skip RED: eacces fragments (uid 0 bypasses the mode bits; run as a user to exercise it)"
    else
      _truncation eacces
    fi

    # RED — EMPTY (#123). The axis --check adds and regen's refusal cannot reach: a fragment that
    # enumerates fine but carries no bytes concatenates to a 0-byte rollup and nothing else here
    # notices, because set equality holds and no diff is left to run. gate() must RED on it, and on
    # the right axis. A GREEN here means --check would pass a whitespace-only area. The arm is
    # end-to-end — fragments cleared to one EMPTY file, regen run, gate applied — so it exercises the
    # real path rather than gate() on a hand-emptied rollup.
    rm -rf "$tmp/ctl"; cp -a "$tmp/head" "$tmp/ctl"
    a_ctl="$(basename "$(LC_ALL=C ls -d "$tmp/ctl"/*/ | head -1)")"
    rm -f "$tmp/ctl/$a_ctl"/*.md
    : > "$tmp/ctl/$a_ctl/seed.md"        # enumerates, carries nothing
    regen "$tmp/ctl"                     # succeeds: one fragment exists
    [ -f "$tmp/ctl/$a_ctl.md" ] || { echo "SELF-TEST FAIL: regen did not write $a_ctl.md."; exit 1; }
    out="$(gate "$tmp/ctl" 2>&1)" && {
      echo "SELF-TEST FAIL: an EMPTY rollup passed the gate — --check is blind to it:"; exit 1; }
    printf '%s\n' "$out" | grep -q "has no content" || {
      echo "SELF-TEST FAIL: the empty-rollup case went RED for the WRONG reason:"
      printf '%s\n' "$out"
      exit 1
    }
    echo "  ok   RED: an empty regenerated rollup is detected"

    # Positive control for that arm: the same fixture with bytes in the fragment must go GREEN, so
    # the EMPTY arm above cannot pass by reddening every tree.
    printf 'a row\n' > "$tmp/ctl/$a_ctl/seed.md"
    regen "$tmp/ctl"
    gate "$tmp/ctl" || { echo "SELF-TEST FAIL: a filled rollup REDded the gate (over-broad)."; exit 1; }
    echo "  ok   GREEN: the same fixture with bytes passes"

    echo "SELF-TEST PASS: the gates are load-bearing (GREEN clean; RED on drift, under-publish, over-publish, truncation, empty)."
    ;;
  --check)
    # The CI gate (#123). With the rollups uncommitted, `git diff --exit-code` over them compares a
    # rewrite against nothing and always passes — inert. What is left to prove is that the FRAGMENTS
    # are well formed enough to build from and that the build really produced one non-empty rollup per
    # area dir. The set equality is the only thing that catches an area whose fragments vanished (the
    # rollup would be refused entirely rather than produce an empty one) or a stale rollup left behind
    # by a since-deleted area dir.
    #
    # A committed rollup is RED, not merely redundant: one re-added rollup is enough to bring the
    # per-merge conflict this issue exists to remove straight back.
    tracked="$(git ls-files -- docs/provenance/ 2>/dev/null | grep -E '^docs/provenance/[^/]+\.md$' || true)"
    if [ -n "$tracked" ]; then
      echo "provenance: FAIL: these rollups are committed again — remove them (they are generated):" >&2
      printf '  %s\n' $tracked >&2
      echo "  .gitignore covers docs/provenance/*.md; ops/provenance-build.sh regenerates them." >&2
      exit 1
    fi
    regen docs/provenance
    gate docs/provenance
    echo "provenance: ${SE_ND} dirs / ${SE_NR} rollups, set-equal, every rollup non-empty, none committed"
    ;;
  *)
    regen docs/provenance
    # REPORT only — the guard is the dir check inside regen() and the set-equality arm in
    # --self-test. Both numbers, from the same shape the self-test prints; the old line counted
    # dirs but labelled them "area rollup(s)".
    nd=$(ls -d docs/provenance/*/ | wc -l)
    nr=$(ls -1 docs/provenance/*.md | wc -l)
    echo "provenance: regenerated ${nd} dirs / ${nr} rollups"
    ;;
esac
