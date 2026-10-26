#!/usr/bin/env bash
# Self-map regen (#314): regenerate `crates/jack-cli/src/generated/self-map.json`.
#
#   ops/self-map-regen.sh            # write the artifact from the current tree
#   ops/self-map-regen.sh --check    # regenerate into a temp file and compare; RED on drift
#   JACK_BIN=… ops/self-map-regen.sh # use an already-built binary (the CI drift gate does this,
#                                    # with `jack` extracted from the release tarball)
#
# WHY THIS RUNS THE BINARY. The map is GENERATED, never hand-written: it is read from the code
# that registers each row (the workspace crates, the tool registry at its captured environment,
# the MCP-server manifest, the sub-agent types, the permission/stop/provider vocabulary, the
# `JACK_*` literals, the bundled skills, the interactive built-ins, the hook events). Editing a
# registration and not regenerating is therefore a real drift, and `--check` is the gate for it.
#
# `--check` compares against the COMMITTED artifact directly (`cmp`), not with `git diff`:
# `git diff -- path` is blind to an UNTRACKED file, so a missing artifact would pass the drift
# check vacuously. A missing file makes `cmp` fail here.
#
# Exit: 0 GREEN; 1 RED (generator wrote nothing, or the artifact drifted); 2 usage/precondition.
set -euo pipefail
cd "$(dirname "$0")/.."

ART="crates/jack-cli/src/generated/self-map.json"

# THE FEATURE SET IS PART OF THE CONTRACT. The tool registry is feature-gated (`grep-tool`,
# `webfetch`, ...), so a default-feature binary emits a DIFFERENT `tools` section than the one
# that ships — and the SHIPPED binary is `--workspace --all-features` (the release build). The
# map therefore describes that build, and every path here must reproduce it:
#   * CI drift gate: extract `jack` from the release tarball the `build` job produced.
#   * Locally: build the same feature set (`--workspace --all-features`), then run it.
# A plain `cargo run -p jack-cli` (default features) would look like a drift the moment the
# gate ran, so it is deliberately not offered here.
run_generator() {
  if [ -n "${JACK_BIN:-}" ]; then
    "$JACK_BIN" --dump-self-map
    return
  fi
  cargo build --quiet --workspace --all-features
  ./target/debug/jack --dump-self-map
}

if [ "${1:-}" = "--check" ]; then
  tmp="$(mktemp)"
  trap 'rm -f "$tmp"' EXIT
  run_generator > "$tmp"
  test -s "$tmp" || { echo "self-map: the generator wrote nothing" >&2; exit 1; }
  if [ ! -f "$ART" ]; then
    echo "self-map: $ART is MISSING — run 'ops/self-map-regen.sh' and commit the artifact" >&2
    exit 1
  fi
  if ! cmp -s "$tmp" "$ART"; then
    echo "self-map: $ART DRIFTED from the tree — run 'ops/self-map-regen.sh' and commit it" >&2
    diff -u "$ART" "$tmp" | head -60 >&2 || true
    exit 1
  fi
  echo "self-map: $ART is up to date"
  exit 0
fi

mkdir -p "$(dirname "$ART")"
run_generator > "$ART"
test -s "$ART" || { echo "self-map: the generator wrote nothing" >&2; exit 1; }
echo "self-map: wrote $ART ($(wc -c < "$ART") bytes)"
