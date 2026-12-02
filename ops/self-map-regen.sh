#!/usr/bin/env bash
# Self-map regen (#314): regenerate `crates/jack-cli/src/generated/self-map.json`.
#
#   ops/self-map-regen.sh            # write the artifact from the current tree
#   ops/self-map-regen.sh --write    # the same, named explicitly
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
# Exit: 0 GREEN (--check) or WRITTEN; 1 RED (generator wrote nothing, or the artifact drifted);
# 2 usage error (an unknown option — the mode is an exact match, never a silent write).
set -euo pipefail
cd "$(dirname "$0")/.."

ART="crates/jack-cli/src/generated/self-map.json"

# THE FEATURE SET IS PART OF THE CONTRACT. The tool registry is feature-gated (`grep-tool`,
# `webfetch`, ...), so a default-feature binary emits a DIFFERENT `tools` section than the one
# that ships — and the SHIPPED binary is `--workspace --all-features` (the release build). The
# map therefore describes that build, and every path here must reproduce it:
#   * CI drift gate: the `conformance` job already builds `--workspace --all-features`; the check
#     runs on that binary (`JACK_BIN="$CI_PROJECT_DIR/target/debug/jack"`). No second compile.
#   * Locally: build the same feature set (`--workspace --all-features`), then run it.
# A plain `cargo run -p jack-cli` (default features) would look like a drift the moment the
# gate ran, so it is deliberately not offered here.
# NO LOCAL BUILD. `cargo` must never run on the operator's laptop (#412; a 2026-10-12 build took
# the load average to 23). So there is no fallback to compile here: this REQUIRES JACK_BIN. The
# previous `cargo build --quiet --workspace --all-features` fallback was the exact command that
# ran on the laptop, hidden inside a script name the no-local-build hook cannot see.
#   * CI supplies JACK_BIN from the job that already builds --workspace --all-features.
#   * A lane without one builds on the Jetson and pulls the artifact back
#     (.tmp-jack-trial/jetson-regen-self-map.sh).
run_generator() {
  if [ -z "${JACK_BIN:-}" ]; then
    echo "self-map: JACK_BIN is unset, and this script must NOT build locally (#412)." >&2
    echo "  CI:      the job sets JACK_BIN to the --workspace --all-features build." >&2
    echo "  Jetson:  bash .tmp-jack-trial/jetson-regen-self-map.sh (builds remotely, pulls back)" >&2
    exit 3
  fi
  "$JACK_BIN" --dump-self-map
}

# The mode is an EXACT match. An unknown option is a usage error (exit 2), never a silent WRITE: a
# near-miss flag (`--chek`) used to fall through and OVERWRITE the artifact, which is how a typo in
# a CI line would ship a corrupted map instead of failing the job.
case "${1:-}" in
  --check) MODE=check ;;
  ""|--write) MODE=write ;;
  *)
    echo "usage: ops/self-map-regen.sh [--check|--write]" >&2
    echo "self-map: unknown option '$1'" >&2
    exit 2 ;;
esac

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
run_generator > "$tmp"
test -s "$tmp" || { echo "self-map: the generator wrote nothing" >&2; exit 1; }

# --- dev-only crates must not appear in the map (#314) ---------------------------------------
# `SelfMapTool` embeds this artifact with `include_str!`, so every crate NAME the map carries is
# in the shipped binary — and `ops/release-testkit-gate.sh` reds the artifact that carries one.
# MR 1891 learned this the hard way: `crates` listed `jack-sage-testkit` and the shipped `jack`
# was rejected for testkit material.
#
# The ONE list is the release build's own `--exclude` flag in `scripts/release.sh`: a crate it
# excludes is by definition not shipped, so its name must not be in the map either. Reading that
# flag rather than keeping a list here is what makes this check and the gate ask the SAME question
# about the same bytes — a second hand-kept list would drift, which is the defect being fixed.
#
# Runs in BOTH modes, and runs BEFORE the drift comparison, so `--check` cannot report "up to
# date" on an artifact the gate would reject.
excluded_crates() {
  grep -vE '^[[:space:]]*#' scripts/release.sh 2>/dev/null \
    | sed -n 's/.*--exclude[[:space:]]\{1,\}\([A-Za-z0-9_-]\{1,\}\).*/\1/p' \
    | sort -u
}
for crate in $(excluded_crates); do
  if grep -q -e "$crate" "$tmp"; then
    echo "self-map: the map names '$crate', which scripts/release.sh excludes from the release build (#314)." >&2
    echo "self-map: the tool embeds this map, so that name would ship — keep dev-only crates out of 'crates_section'." >&2
    exit 1
  fi
done

if [ "$MODE" = check ]; then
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

# WRITE mode: the artifact is replaced only AFTER a non-empty generation succeeded. Writing
# straight into $ART (`run_generator > "$ART"`) truncated the committed file the instant the
# generator started, so a failing generator left a 0-byte artifact behind (measured: a missing
# mcp-servers.lock did exactly that). Temp + `mv` makes a failed run a no-op on the tree.
mkdir -p "$(dirname "$ART")"
mv "$tmp" "$ART"
trap - EXIT
echo "self-map: wrote $ART ($(wc -c < "$ART") bytes)"
