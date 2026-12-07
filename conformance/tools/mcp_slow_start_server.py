#!/usr/bin/env python3
"""An MCP stdio server that is DELIBERATELY slow to start (#839).

The startup splash animates only while the session is loading, and the load window is normally a
few milliseconds — far too short for a pty gate to sample a frame inside it. This wrapper sleeps
`MCP_SLOW_START_SECS` (default 3) BEFORE speaking, so the window stays open long enough for the
gate to read the animated frame and, crucially, to prove the picture is on screen while the
composer is still inert (`starting…`) rather than only afterwards.

It then becomes the ordinary probe server: anything after the sleep is exactly
`mcp_probe_server.py`, run in-process so there is no exec and no second log file.

Usage:  python3 mcp_slow_start_server.py [SECONDS]

`SECONDS` is argv[1] and defaults to 3. It is an ARGUMENT rather than an environment variable
because an `mcpServers` stdio entry is `{command, args}` only — there is no `env` field to set.
"""
import os
import runpy
import sys
import time

time.sleep(float(sys.argv[1]) if len(sys.argv) > 1 else 3.0)

# Hand over to the real probe server. It reads/writes the same stdio this wrapper was given and
# exits on EOF, so the process stays a single pid for the whole session.
sys.argv = [os.path.join(os.path.dirname(os.path.abspath(__file__)), "mcp_probe_server.py")]
runpy.run_path(sys.argv[0], run_name="__main__")
