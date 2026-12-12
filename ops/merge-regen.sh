#!/usr/bin/env bash
# Regenerate-on-merge driver for the generated self-map (#123).
#
# WHY. `crates/jack-cli/src/generated/self-map.json` is GENERATED but must stay COMMITTED:
# `crates/jack-cli/src/self_map_tool.rs` embeds it with `include_str!`, so a checkout without the
# file does not compile (and `.gitignore`-ing it would mean every fresh checkout is broken). Every
# branch that changes a registration rewrites the map, so any two such branches conflict on it —
# and a textual merge of a generated file is always both a conflict AND a wrong answer. This driver
# throws the three versions away and regenerates from the MERGED TREE instead, which is the only
# copy of the artifact that means anything.
#
# CONTRACT (git merge driver):  ops/merge-regen.sh %O %A %B %L %P
#   %O ancestor · %A ours — MUST hold the result · %B theirs · %L marker size · %P pathname
#   exit 0   -> resolved: %A is the artifact for the merged tree
#   exit !=0 -> unresolved: this script leaves conflict MARKERS in %A, so the merge stops loudly
#               instead of silently keeping a stale or wrong map. (Git would otherwise leave a
#               marker-free %A and the conflict would look half-resolved.)
# %O and %B are never modified.
#
# IT REQUIRES A BINARY, AND NEVER BUILDS ONE. A local `cargo build` is forbidden (#412 — the
# operator's laptop is power-capped). `JACK_BIN` must point at a `--workspace --all-features`
# build: the tool registry is feature-gated, so a DEFAULT-features binary emits a different `tools`
# section and the map it writes would look like drift to the very `--check` gate it has to pass.
# The release build is `--workspace --all-features`, which is why that is the contract.
#
# WHAT A LANE DOES WHEN IT HAS NO BINARY — it does not have to skip the driver:
#   1. Build once on the Jetson (`--workspace --all-features`), rsync the binary back, export
#      JACK_BIN to it. That is the supported path and it covers every merge/`git pull --rebase`
#      in the session.
#   2. Or let a merge stop: `git merge --abort` / `git rebase --abort`, run
#      `JACK_BIN=… ops/self-map-regen.sh --write`, commit that, and retry the merge — the retry
#      then sees an identical %A and the driver is a no-op.
#   3. Or do NOTHING special and resolve the artifact afterwards from a tree that has a binary:
#      the failure only costs the merge, never the bytes — a failed run has written nothing.
#
# THE SERVER-SIDE MERGE BUTTON IGNORES THIS DRIVER (GitHub uses its own merger, `.gitattributes`
# drivers are local-only). A conflict on the merge button is resolved with
# `JACK_BIN=… ops/self-map-regen.sh --write` in a checkout of the branch and a commit.
set -euo pipefail

# Nothing here assumes a cwd: the repo root comes from this script's own path.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
art="$root/crates/jack-cli/src/generated/self-map.json"
regen="$root/ops/self-map-regen.sh"

if [ "$#" -lt 3 ]; then
  echo "merge-regen: usage: $0 %O %A %B %L %P (got $# args)" >&2
  exit 2
fi
ours="$2"
theirs="$3"
path="${5:-$art}"

# Conflict markers, so a failure is an unresolved file rather than a quiet one. `%A` is a scratch
# copy made for us, so overwriting it is safe; `%O`/`%B` are read only.
#
# `> "$ours"` TRUNCATES `%A` before the body runs, so the original is saved first — reading `%A`
# inside the redirected block would otherwise re-read a 0-byte file and lose the "ours" half.
mark_conflict() {
  local kept=""
  if [ -f "$ours" ]; then
    kept="$(mktemp)" && cat "$ours" > "$kept"
  fi
  {
    printf '<<<<<<< ours (%s): driver failed, regenerate by hand — see ops/merge-regen.sh\n' "$path"
    # A missing %A/%B must not trip `set -e`'s caller, so the copies are guarded.
    if [ -n "$kept" ]; then cat "$kept"; fi
    printf '=======\n'
    cat "$theirs" 2>/dev/null || true
    printf '>>>>>>> theirs\n'
  } > "$ours"
  if [ -n "$kept" ]; then rm -f "$kept"; fi
}

# Resolve the binary: JACK_BIN if given, else the standard debug build if one is already there.
# The fallback warns, because nothing can prove from here that that binary was all-features.
bin=""
if [ -n "${JACK_BIN:-}" ]; then
  if [ -x "${JACK_BIN}" ]; then
    bin="$JACK_BIN"
  else
    echo "merge-regen: JACK_BIN=$JACK_BIN is not an executable file." >&2
  fi
elif [ -x "$root/target/debug/jack" ]; then
  bin="$root/target/debug/jack"
  echo "merge-regen: JACK_BIN unset; using $bin. It MUST be a --workspace --all-features build" >&2
  echo "merge-regen: (a default-features build writes a different 'tools' set and looks like drift)." >&2
fi

if [ -z "$bin" ]; then
  echo "merge-regen: no Jack binary, and this driver must not build one (#412)." >&2
  echo "  Set JACK_BIN to a --workspace --all-features build, e.g. built on the Jetson and" >&2
  echo "  rsynced back, then re-run the merge. Or abort the merge, run" >&2
  echo "  'JACK_BIN=… ops/self-map-regen.sh --write', commit the artifact, and retry." >&2
  mark_conflict
  exit 3
fi

# Generate. `--write` is the sanctioned path: it runs the generator's own non-empty check and its
# dev-only-crate check (the latter would red the release build), and replaces the artifact
# atomically, so a failed generation is a no-op on the tree.
if ! JACK_BIN="$bin" "$regen" --write; then
  echo "merge-regen: $regen failed; the map in the merged tree is NOT regenerated." >&2
  mark_conflict
  exit 4
fi

# An empty or non-JSON map is not a resolution. The artifact is proof: a 0-byte file compiles and
# green-lights nothing, and a binary that prints a diagnostic instead of the map is JSON-invalid.
if [ ! -s "$art" ]; then
  echo "merge-regen: the regenerated artifact is EMPTY (0 bytes)." >&2
  mark_conflict
  exit 5
fi
if ! python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if isinstance(d,dict) and "schema" in d else 1)' "$art"; then
  echo "merge-regen: the regenerated artifact is not the {schema, static} JSON object." >&2
  mark_conflict
  exit 6
fi

# %A is the file git will keep; --write wrote the real path, which is the same file for a merge or
# a rebase in this worktree, but copying is cheap and makes the contract explicit either way.
if [ "$ours" != "$art" ]; then
  cp "$art" "$ours"
fi
exit 0
