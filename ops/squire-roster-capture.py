#!/usr/bin/env python3
"""Capture a real Squire release's advertised roster (tools/list) into jack's shipped manifest.

Exists because `crates/jack-cli/builtin/squire-tools.json` is a checked-in copy of what the Squire
server advertises, and a newer release can drift from it. Re-typing descriptors by hand is how that
file silently becomes a lie; this asks the server itself and records the answer.

Usage:
    python3 ops/squire-roster-capture.py --version 1.31.6 --out crates/jack-cli/builtin/squire-tools.json

It speaks newline-delimited JSON-RPC 2.0 on stdio to `npx -y @sniffski/squire@<version>` — the same
framing and the same launch Jack uses — and issues only `initialize`, `notifications/initialized`
and `tools/list`. No tool is called, so nothing drives a browser or a device.
"""

import argparse
import json
import subprocess
import sys

PROTOCOL_VERSION = "2025-06-18"

# Declared renames for CAPTURED prose (#242 voice gate), applied on the way in so a re-capture
# cannot reintroduce the vendor word. This is prose, not a wire identifier: ruling 2 allows a
# protocol name in code and says "no prose around them", so the description is RENAMED here
# rather than excused with an allowlist pin. Squire resolves its vision endpoint from its own
# Hunch config, which is what the sentence is actually describing.
VOICE_SUBSTITUTIONS = (
    ("the claude-local hunch config", "Squire's own Hunch config"),
)


def apply_voice_substitutions(text: str) -> str:
    for observed, shipped in VOICE_SUBSTITUTIONS:
        text = text.replace(observed, shipped)
    return text


def rpc(proc, msg):
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line:
        raise SystemExit(f"server closed the stream after {msg.get('method')!r}")
    return json.loads(line)


def capture(version: str):
    cmd = ["npx", "-y", f"@sniffski/squire@{version}"]
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,  # the server's own logging is not part of the roster
        text=True,
        bufsize=1,
    )
    try:
        init = rpc(
            proc,
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "jack-roster-capture", "version": "0"},
                },
            },
        )
        server_version = (init.get("result") or {}).get("serverInfo", {}).get("version")
        proc.stdin.write(
            json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n"
        )
        proc.stdin.flush()
        listed = rpc(proc, {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    finally:
        proc.stdin.close()
        proc.terminate()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()

    tools = (listed.get("result") or {}).get("tools") or []
    if not tools:
        raise SystemExit("tools/list returned no tools — refusing to write an empty manifest")
    for tool in tools:
        if isinstance(tool.get("description"), str):
            tool["description"] = apply_voice_substitutions(tool["description"])
    # Shape must match the checked-in file exactly (`"server": "squire"`), or running this script
    # rewrites the descriptor metadata and produces a diff that is not the roster. The release is
    # NOT recorded here: the Squire owner confirms `serverInfo.version` is hardcoded, so it is
    # evidence only, and the durable record of the version is `squire-last-good.txt`.
    return {"server": "squire", "tools": tools}, server_version


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--version", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    doc, reported = capture(args.version)
    if reported != args.version:
        # Expected rather than alarming: `serverInfo.version` is hardcoded in the package, so it
        # carries no information about which release npm resolved. Report it, do not gate on it.
        print(
            f"note: asked for {args.version}, server reports {reported!r} "
            f"(hardcoded upstream — not a mismatch)",
            file=sys.stderr,
        )
    with open(args.out, "w") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    names = [t.get("name") for t in doc["tools"]]
    print(f"wrote {len(names)} tools for {args.version} to {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
