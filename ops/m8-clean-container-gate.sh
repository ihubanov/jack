#!/usr/bin/env bash
# M8 clean-container install gate (#97) -- the one command the architect re-runs independently.
#
# Runs the #99 release artifact inside ONE stock container that provably has NO Rust toolchain and
# NO cargo cache: proves cargo/rustc/rustup are absent there, installs Jack via the artifact's own
# installer, and runs the INSTALLED binary -- `jack --version` plus one real `-p` turn that must
# echo a fresh nonce. PASS is decided by files the container wrote to the mounted scratch plus a
# structural parse of the shipped ELF; see docs/gates/m8-clean-container-gate.md for the design,
# the assert set, and the explicit NOT-COVERED list.
#
#   bash ops/m8-clean-container-gate.sh              # the gate (needs a container engine + gateway)
#   bash ops/m8-clean-container-gate.sh --self-test  # CI-safe: assertion engine + negatives, no deps
#   bash ops/m8-clean-container-gate.sh --negative-control  # prove the FAILURE branch: a
#                                                    # cargo-needing artifact must be REJECTED
#
# Env: JACK_ARTIFACT (the #99 tarball) / JACK_ARTIFACT_URL, M8_IMAGE (default debian:bookworm-slim),
#      CONTAINER_ENGINE (docker|podman), JACK_BASE_URL (gateway for the one -p turn; #153 renamed
#      it — `M8_GATEWAY_URL` is the gate's own override, which takes precedence), JACK_MODEL, and
#      JACK_PROVIDER (`anthropic-wire`|`openai-compat`; `M8_PROVIDER` takes precedence — the
#      binary's default anthropic wire 401s against an OpenAI-only gateway).
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v python3 >/dev/null 2>&1; then
  echo "FAIL: m8 clean-container gate requires python3, not found on PATH" >&2
  exit 1
fi

exec python3 ops/m8_clean_container_gate.py "$@"
