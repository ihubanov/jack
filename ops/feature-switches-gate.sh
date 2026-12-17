#!/usr/bin/env bash
# Fail while the feature-switch curation and the code disagree, or while a curated row is not honest
# (#824, reshaped for #123).
#
# The table itself is NOT committed any more (#123): docs/feature-switches.md is the generator's
# output over ops/feature-switches.tsv joined to the switches the code reads, so committing it made
# every two branches that add a switch conflict on a generated file. CI regenerates it; the release
# export generates it into the public tree (ops/publish-export.sh — the file IS published).
#
# So what this gate checks is the SOURCE and the GENERATION, in three parts:
#   1. the generator RUNS — a curation it cannot render is RED, and so is an empty table;
#   2. the generated table carries every curated switch name, so a row the generator silently
#      drops (or a table that degenerates to its headings) is RED;
#   3. the generator's own `--check` — a `?` default nobody resolved, a `state` outside the four,
#      a `why` missing from the never-default section, a dead `evidence` path, a switch with no
#      row and a row naming a switch no code reads are all RED.
#
# The table is STILL committed-in-place on a developer's disk (the generator writes it on every
# run), but only `profiles/full.env` is diffed against the tree: the profile is what
# `jack config profile full` INSTALLS, it is still tracked, and a hand-edit there ships values the
# doc and the tsv do not have. Pass --no-doc-diff to drop the docs/feature-switches.md comparison
# as well, for a checkout that has never generated it — that is the CI mode.
#
# The ROOT always stays the real tree (evidence paths are resolved against it, and the scan
# needs `crates/`); only the curation FILE is redirectable, which is what the self-test uses.
#
#   feature-switches-gate.sh                  # PASS(0) / FAIL(1), diffing the table too
#   feature-switches-gate.sh --no-doc-diff    # same, minus the table diff (the CI gate)
#   feature-switches-gate.sh --self-test      # prove the REDs are reachable, then run the real check
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
doc="$root/docs/feature-switches.md"
gen="$here/feature-switches-gen.py"
tsv="$here/feature-switches.tsv"
profile="$root/profiles/full.env"

# One check of one curation file. `$1` is the tsv to judge; empty means the real one.
# `$2`, when set, is a profile file to diff instead of the committed one (the self-test's RED).
# `$3` is "no-doc-diff" to skip the docs/feature-switches.md comparison.
# `$4`, when set, is a recommended-settings page to judge the profile against (the self-test's RED).
check() {
    local use_tsv="${1:-$tsv}"
    local use_prof="${2:-$profile}"
    local mode="${3:-}"
    local use_doc="${4:-}"
    local tmp tmp_prof fail=0 n=0 name
    tmp="$(mktemp)"
    tmp_prof="$(mktemp)"

    # 1. The generator must run at all, and must produce something a reader could use: a table that
    #    came out empty (or heading-only) satisfies every later check for the wrong reason.
    if ! python3 "$gen" --root "$root" --tsv "$use_tsv" --out "$tmp" >/dev/null; then
        printf 'the generator itself failed\n' >&2
        rm -f "$tmp" "$tmp_prof"
        return 1
    fi
    n="$(grep -cE '^\| `JACK_[A-Z0-9_]+`' "$tmp" || true)"
    if [ "${n:-0}" -eq 0 ]; then
        printf 'the generated table has no switch row — generation emitted nothing usable\n' >&2
        fail=1
    fi

    # 2. Every curated switch must appear. Deleting the rows wholesale still leaves a "generated"
    #    file; this is what notices. Comment lines in the tsv are not switch names.
    while IFS=$'\t' read -r name _; do
        case "$name" in ''|'#'*) continue ;; esac
        grep -qF "| \`$name\` |" "$tmp" && continue
        printf 'curated switch %s does not appear in the generated table\n' "$name" >&2
        fail=1
    done < "$use_tsv"

    # 3. The table on disk must be what this curation generates — unless the caller says the tree
    #    has no generated table (CI, where it is gitignored and was never produced here).
    if [ "$mode" != no-doc-diff ]; then
        if ! diff -u "$doc" "$tmp" >&2; then
            printf 'docs/feature-switches.md does not match this curation\n' >&2
            fail=1
        fi
    fi

    # 4. `profiles/full.env` must be the generator's OWN rendering of the same curation (#88).
    #    The profile is what `jack config profile full` INSTALLS, so a hand-edit here ships values
    #    the doc and the tsv do not have; it is checked with the table, in the same pass.
    if python3 "$gen" --root "$root" --tsv "$use_tsv" --profile-out "$tmp_prof" >/dev/null; then
        if ! diff -u "$use_prof" "$tmp_prof" >&2; then
            printf 'profiles/full.env does not match this curation\n' >&2
            fail=1
        fi
    else
        printf 'the generator itself failed on the profile\n' >&2
        fail=1
    fi
    # 5. Every curated row must still be honest, and the recommended-settings doc must agree with
    #    what the profile SHIPS: the page promises they cannot drift, and the profile is generated
    #    while the page is hand-written (#88). Both directions are drift.
    if ! python3 "$gen" --root "$root" --tsv "$use_tsv" --out "$tmp" --check \
        ${use_doc:+--doc "$use_doc"} >/dev/null; then
        printf 'the curation does not satisfy the generator checks (see the FAIL lines above)\n' >&2
        fail=1
    fi
    rm -f "$tmp" "$tmp_prof"
    return "$fail"
}

mode=""
case "${1:-}" in
    --no-doc-diff) mode=no-doc-diff ;;
    --self-test)
        work="$(mktemp -d)"
        trap 'rm -rf "$work"' EXIT

        # The self-test pins the CI mode: that is the arm CI runs, and it is the stricter contract
        # in one direction (it must RED without ever comparing the on-disk table).
        st=no-doc-diff

        # Baseline: the REAL curation must be green, or a RED below proves nothing.
        check "$tsv" "" "$st" >/dev/null 2>&1 || {
            echo "self-test: baseline is not green" >&2; exit 1; }

        # RED 1 — an uncurated switch with no row (drift). Falls out of the generator's own --check
        # AND the name-coverage assertion, and the failure is asserted to NAME the switch so it
        # cannot pass for an unrelated reason.
        grep -v '^JACK_GRAPH	' "$tsv" > "$work/drop.tsv"
        out="$(check "$work/drop.tsv" "" "$st" 2>&1)" && {
            echo "self-test: a missing row stayed green" >&2; exit 1; }
        printf '%s\n' "$out" | grep -q 'JACK_GRAPH' || {
            echo "self-test: a missing row went RED for the WRONG reason:" >&2
            printf '%s\n' "$out" >&2; exit 1; }

        # RED 2 — a stale row naming a switch no code reads.
        cp "$tsv" "$work/stale.tsv"
        printf 'JACK_NOT_A_REAL_SWITCH\texperimental\toff\tnone\t\t\n' >> "$work/stale.tsv"
        out="$(check "$work/stale.tsv" "" "$st" 2>&1)" && {
            echo "self-test: a stale row stayed green" >&2; exit 1; }
        printf '%s\n' "$out" | grep -q 'JACK_NOT_A_REAL_SWITCH' || {
            echo "self-test: a stale row went RED for the WRONG reason:" >&2
            printf '%s\n' "$out" >&2; exit 1; }

        # RED 3 — a profile that lost a switch the curation tags.
        grep -v '^export JACK_COMPANION=' "$profile" > "$work/full.env"
        check "$tsv" "$work/full.env" "$st" >/dev/null 2>&1 && {
            echo "self-test: a profile missing a tagged switch stayed green" >&2; exit 1; }

        # RED 4 — the doc never sets a switch the profile ships, so the page and the profile are not
        # the same setup. Asserted to NAME the switch: a prose-only reference must not count.
        grep -vE '^[[:space:]]*export JACK_CAP_ESCAPE=' "$doc" > "$work/noset.md"
        out="$(check "$tsv" "" "$st" "$work/noset.md" 2>&1)" && {
            echo "self-test: a doc omitting a shipped switch stayed green" >&2; exit 1; }
        printf '%s\n' "$out" | grep -q 'JACK_CAP_ESCAPE' || {
            echo "self-test: an omitting doc went RED for the WRONG reason:" >&2
            printf '%s\n' "$out" >&2; exit 1; }

        # RED 5 — the doc sets a switch the profile does not ship, so following the page gives a
        # different setup from installing the profile.
        cp "$doc" "$work/extra.md"
        printf 'export JACK_NOT_TAGGED_ANYWHERE=1\n' >> "$work/extra.md"
        out="$(check "$tsv" "" "$st" "$work/extra.md" 2>&1)" && {
            echo "self-test: a doc setting an unshipped switch stayed green" >&2; exit 1; }
        printf '%s\n' "$out" | grep -q 'JACK_NOT_TAGGED_ANYWHERE' || {
            echo "self-test: an over-setting doc went RED for the WRONG reason:" >&2
            printf '%s\n' "$out" >&2; exit 1; }

        # RED 6 — a curated default that the code's own definition comment contradicts (#403).
        # This is the defect the issue names: a default-ON switch curated as `off`.
        sed 's/^JACK_FORWARD_INTENT_CONTINUE\texperimental\t\ton\t/JACK_FORWARD_INTENT_CONTINUE\texperimental\t\toff\t/' \
            "$tsv" > "$work/contra.tsv"
        out="$(check "$work/contra.tsv" "" "$st" 2>&1)" && {
            echo "self-test: a curated default the code contradicts stayed green" >&2; exit 1; }
        printf '%s\n' "$out" | grep -q 'JACK_FORWARD_INTENT_CONTINUE' || {
            echo "self-test: a contradicted default went RED for the WRONG reason:" >&2
            printf '%s\n' "$out" >&2; exit 1; }

        echo "self-test: green baseline; RED on a missing row, a stale row, a contested default, a stale profile, a doc omitting a shipped switch and a doc setting an unshipped one (all in the CI mode)"
        exit 0
        ;;
esac

if [ ! -f "$gen" ] || [ ! -f "$tsv" ]; then
    printf 'missing one of: %s %s\n' "${gen#"$root"/}" "${tsv#"$root"/}" >&2
    printf 'regenerate with: ops/feature-switches-gen.py\n' >&2
    exit 1
fi
if [ "$mode" != no-doc-diff ] && [ ! -f "$doc" ]; then
    printf 'missing %s — generate it (ops/feature-switches-gate.sh has a --no-doc-diff mode)\n' "${doc#"$root"/}" >&2
    exit 1
fi

if ! check "$tsv" "" "$mode"; then
    printf 'feature-switches gate: RED\n' >&2
    exit 1
fi
printf 'feature-switches gate: green (%s curated switches)\n' \
    "$(awk -F'\t' '$1 !~ /^#/ && $1 != "" {n++} END{print n+0}' "$tsv")"
