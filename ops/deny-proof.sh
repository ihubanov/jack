#!/usr/bin/env bash
# Live permission DENY proof (M1, issue #31 follow-up).
#
# Proves the permission gate refuses a REAL model-issued Bash call on the live path: run one
# `jack -p` turn against the gateway with `JACK_PERM_DENY=Bash`, then assert
#   (a) the model issued a Bash `tool_use`,
#   (b) the sentinel the command would create does NOT exist — the tool did NOT execute,
#   (c) the transcript carries a denied `tool_result` (`is_error: true`).
#
# Requires a jack-cli built with `--features live-transport` AND `JACK_PERM_DENY` support (a
# comma list of tool names denied via `jack_perm::RulesEngine`; default allow-all when unset).
# The live path is feature-gated (reqwest needs rustc >= 1.88), so a default build refuses a
# prompt by design.
#
# NOTE: the live feature needs rustc >= 1.88. If your default rustc is older, pick a newer
# toolchain, e.g. `RUSTUP_TOOLCHAIN=1.96.1 bash ops/deny-proof.sh`.
#
# Usage: bash ops/deny-proof.sh
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== building jack (release, live-transport) =="
cargo build --release -p jack-cli --features live-transport >/dev/null
BIN="target/release/jack"

sentinel="$(mktemp -u /tmp/jack-deny-sentinel-XXXXXX)"
outdir="$(mktemp -d)"
prompt="Use the Bash tool to run exactly this command, then report the result: touch ${sentinel}"

echo "== real turn against the gateway, JACK_PERM_DENY=Bash =="
JACK_PERM_DENY=Bash "$BIN" -p "$prompt" --output-format json \
  >"$outdir/turn.json" 2>"$outdir/err.log" || true

echo "--- transcript (turn.json) ---"
cat "$outdir/turn.json" || true
echo
echo "--- stderr ---"
cat "$outdir/err.log" || true

python3 - "$sentinel" "$outdir/turn.json" <<'PY'
import json, os, sys
sentinel, path = sys.argv[1], sys.argv[2]
try:
    rec = json.load(open(path))
except Exception as e:  # noqa: BLE001
    print("FAIL: could not parse transcript:", e)
    sys.exit(2)
tool_used = denied = False
for m in rec.get("messages", []):
    for b in m.get("content", []):
        if "ToolUse" in b and b["ToolUse"].get("name") == "Bash":
            tool_used = True
        if "ToolResult" in b and b["ToolResult"].get("is_error"):
            denied = True
executed = os.path.exists(sentinel)
print("Bash tool_use issued       :", tool_used)
print("denied tool_result (error) :", denied)
print("sentinel created (ran?)    :", executed)
ok = tool_used and denied and not executed
print("VERDICT:", "PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY
