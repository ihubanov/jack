#!/usr/bin/env bash
# M3 gate (#55) — a REAL, pre-existing third-party MCP server, driven through config, with the
# model invoking one of its tools in a real turn against the live gateway.
#
# The server is `@modelcontextprotocol/server-everything` (the official MCP "Everything Server"),
# fetched by npx — NOT written for this test. Jack connects it over stdio (config-driven), the
# model calls `mcp__everything__echo`, and the result is fed back.
#
# Requires: JACK_BASE_URL + JACK_MODEL (the live gateway), `npx`, and a rustc >= 1.88 (the toolchain
# that builds jack-mcp). Run it: `bash ops/m3-mcp-gate.sh`.
#
# Env names — part of the gate, not an afterthought. #153 DELETED the legacy `CLAUDE_*` /
# `ANTHROPIC_*` fallbacks; the binary resolves ONLY `jack_config::BASE_URL_KEYS` (== `["JACK_BASE_URL"]`)
# and `MODEL_KEYS` (== `["JACK_MODEL"]`). This gate READ the deleted names until #183, so it demanded
# an env Jack no longer consults and then launched the binary with no base URL. The old names are
# **not a substitute**: the precheck below REJECTS them (exit 2) rather than proceeding.
#
# Kept honest (this is a MANUAL gate — it is NOT in .gitlab-ci.yml, which is exactly why #153 was
# able to rename the env past it unnoticed):
#   (a) it fails LOUDLY (exit 2) when its env is missing or is only the deleted name — it cannot fake
#       a verdict by launching a misconfigured binary;
#   (b) `bash ops/m3-mcp-gate.sh --self-test` needs NO gateway and re-proves the rejection + that its
#       required names still match `jack_config`'s key chains. The LIVE run cannot be CI-wired (it
#       needs a live model endpoint + `npx` network + a >= 1.88 toolchain), but the self-test can —
#       proposed as a CI item in the #183 MR.
set -euo pipefail
cd "$(dirname "$0")/.."

# require_env <VAR> <legacy-var> — demand VAR (the post-#153 name); reject the deleted legacy name.
require_env() {
    local var="$1" legacy="$2"
    if [ -n "${!var:-}" ]; then
        return 0
    fi
    if [ -n "${!legacy:-}" ]; then
        echo "FAIL: $legacy is set but $var is not — #153 DELETED the legacy name; the binary reads" >&2
        echo "      $var only (jack_config::*_KEYS). The old name is NOT a substitute (this gate" >&2
        echo "      would otherwise launch the binary with no base URL). Set $var." >&2
        exit 2
    fi
    echo "FAIL: set $var to the live gateway (and $2's family is gone — see #153)." >&2
    exit 2
}

if [ "${1:-}" = "--self-test" ]; then
    fails=0
    # (1) the deleted name ALONE must not satisfy the requirement.
    if (unset JACK_BASE_URL; ANTHROPIC_BASE_URL="http://stale.example:1" require_env JACK_BASE_URL ANTHROPIC_BASE_URL) >/dev/null 2>&1; then
        echo "FAIL: deleted ANTHROPIC_BASE_URL was ACCEPTED as a substitute"; fails=$((fails + 1))
    else
        echo "ok:   deleted ANTHROPIC_BASE_URL rejected as a substitute"
    fi
    # (2) the current name satisfies.
    if (JACK_BASE_URL="http://127.0.0.1:1" require_env JACK_BASE_URL ANTHROPIC_BASE_URL) >/dev/null 2>&1; then
        echo "ok:   JACK_BASE_URL accepted"
    else
        echo "FAIL: JACK_BASE_URL was rejected"; fails=$((fails + 1))
    fi
    # (3) nothing set -> loud failure, not a silent proceed.
    if (unset JACK_BASE_URL ANTHROPIC_BASE_URL; require_env JACK_BASE_URL ANTHROPIC_BASE_URL) >/dev/null 2>&1; then
        echo "FAIL: missing env did NOT fail loudly"; fails=$((fails + 1))
    else
        echo "ok:   missing env fails loudly"
    fi
    # (4) the gate's required names still match jack_config's key chains (the drift that caused #183).
    if grep -qE 'BASE_URL_KEYS: &\[&str\] = &\["JACK_BASE_URL"\]' crates/jack-config/src/lib.rs &&
        grep -qE 'MODEL_KEYS: &\[&str\] = &\["JACK_MODEL"\]' crates/jack-config/src/lib.rs; then
        echo "ok:   jack_config::BASE_URL_KEYS/MODEL_KEYS are JACK_BASE_URL/JACK_MODEL only"
    else
        echo "FAIL: jack_config's key chains changed — this gate's env requirement has drifted"; fails=$((fails + 1))
    fi
    if [ "$fails" -eq 0 ]; then echo "SELF-TEST PASS: deleted name rejected; current name accepted; loud on missing; keys match"; exit 0; fi
    echo "SELF-TEST FAIL: $fails case(s)"; exit 1
fi

require_env JACK_BASE_URL ANTHROPIC_BASE_URL
require_env JACK_MODEL ANTHROPIC_MODEL

CARGO="${CARGO:-cargo +1.96.1}"
$CARGO build -q -p jack-cli --features live-transport

MCP='{"mcpServers":{"everything":{"command":"npx","args":["-y","@modelcontextprotocol/server-everything"]}}}'

exec target/debug/jack -p \
    "Use the MCP tool mcp__everything__echo to echo exactly this text: hello-from-mcp" \
    --mcp-config "$MCP" --output-format json
