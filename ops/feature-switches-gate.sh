#!/usr/bin/env bash
# Fail while docs/feature-switches.md is not what the code and the curation produce (#824).
#
# Two jobs, deliberately in this order:
#   1. regenerate into a temp file and diff it against the committed one, so a hand-edited
#      table, a new switch without a row, or a row whose switch was deleted is RED;
#   2. run the generator's own `--check`, so a `?` default nobody resolved, a `state` outside
#      the four, a `why` missing from the never-default section, and a dead `evidence` path
#      are all RED as well.
#
# Deterministic: the generator sorts by name and stamps nothing, so a rerun on an unchanged
# tree is a no-op — which is exactly what makes the diff meaningful.
#
# The ROOT always stays the real tree (evidence paths are resolved against it, and the scan
# needs `crates/`); only the curation FILE is redirectable, which is what the self-test uses.
#
#   feature-switches-gate.sh              # PASS(0) / FAIL(1)
#   feature-switches-gate.sh --self-test  # prove BOTH REDs are reachable, then run the real check
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(dirname "$here")"
doc="$root/docs/feature-switches.md"
gen="$here/feature-switches-gen.py"
tsv="$here/feature-switches.tsv"
profile="$root/profiles/full.env"

# One check of one curation file. `$1` is the tsv to judge; empty means the real one.
# `$2`, when set, is a profile file to diff instead of the committed one (the self-test's RED).
check() {
    local use_tsv="${1:-$tsv}"
    local use_prof="${2:-$profile}"
    local tmp tmp_prof fail=0
    tmp="$(mktemp)"
    tmp_prof="$(mktemp)"

    # 1. The table must be the generator's OWN output for this curation.
    if ! python3 "$gen" --root "$root" --tsv "$use_tsv" --out "$tmp" >/dev/null; then
        printf 'the generator itself failed\n' >&2
        rm -f "$tmp"
        return 1
    fi
    if ! diff -u "$doc" "$tmp" >&2; then
        printf 'docs/feature-switches.md does not match this curation\n' >&2
        fail=1
    fi
    # 2. `profiles/full.env` must be the generator's OWN rendering of the same curation (#88).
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
    # 3. Every curated row must still be honest.
    if ! python3 "$gen" --root "$root" --tsv "$use_tsv" --out "$tmp" --check >/dev/null; then
        printf 'the curation does not satisfy the generator checks (see the FAIL lines above)\n' >&2
        fail=1
    fi
    rm -f "$tmp" "$tmp_prof"
    return "$fail"
}

if [ "${1:-}" = "--self-test" ]; then
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT

    # Baseline: the REAL curation must be green, or a RED below proves nothing.
    check "$tsv" >/dev/null 2>&1 || { echo "self-test: baseline is not green" >&2; exit 1; }

    # RED 1 — an uncurated switch missing from the table (the drift direction).
    grep -v '^JACK_GRAPH	' "$tsv" > "$work/drop.tsv"
    check "$work/drop.tsv" >/dev/null 2>&1 && {
        echo "self-test: a missing row stayed green" >&2; exit 1; }

    # RED 2 — a stale row naming a switch no code reads.
    cp "$tsv" "$work/stale.tsv"
    printf 'JACK_NOT_A_REAL_SWITCH\texperimental\toff\tnone\t\t\n' >> "$work/stale.tsv"
    check "$work/stale.tsv" >/dev/null 2>&1 && {
        echo "self-test: a stale row stayed green" >&2; exit 1; }

    # RED 3 — a profile that lost a switch the curation tags.
    grep -v '^export JACK_COMPANION=' "$profile" > "$work/full.env"
    check "$tsv" "$work/full.env" >/dev/null 2>&1 && {
        echo "self-test: a profile missing a tagged switch stayed green" >&2; exit 1; }

    echo "self-test: green baseline, RED on a missing row, a stale row and a stale profile"
    exit 0
fi

if [ ! -f "$gen" ] || [ ! -f "$tsv" ] || [ ! -f "$doc" ]; then
    printf 'missing one of: %s %s %s\n' "${gen#"$root"/}" "${tsv#"$root"/}" "${doc#"$root"/}" >&2
    printf 'regenerate with: ops/feature-switches-gen.py\n' >&2
    exit 1
fi

if ! check "$tsv"; then
    printf 'feature-switches gate: RED\n' >&2
    exit 1
fi
printf 'feature-switches gate: green (%s switches)\n' \
    "$(awk '/^## The switches$/{s=1;next} s && /^## /{exit} s && /^\| `JACK_/{n++} END{print n+0}' "$doc")"
