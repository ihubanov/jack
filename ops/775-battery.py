#!/usr/bin/env python3
"""#775 battery: timed sends to a BUSY and an IDLE live session, N each, and a summary.

Prints one JSON line per send plus a summary block. Idle must be fast; if idle is fast and
busy times out, the loss is on the busy path.
"""

import json
import os
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PROBE = os.path.join(HERE, "775-probe.py")
SOCKDIR = "/run/user/1000/jack-1000"


def state_of(sock: str) -> str:
    pid = os.path.basename(sock).split(".")[0]
    try:
        st = open(f"/proc/{pid}/stat").read().split()
        return f"{st[2]} cpu={int(st[13]) + int(st[14])}"
    except OSError:
        return "GONE"


def one(sock: str, tag: str, dialect: str) -> dict:
    cmd = [sys.executable, PROBE, sock, "--tag", tag, "--timeout", "5"]
    if dialect == "official":
        cmd.append("--official")
    out = subprocess.run(cmd, capture_output=True, text=True).stdout.strip()
    try:
        return json.loads(out)
    except ValueError:
        return {"target": sock, "error": out}


def battery(sock: str, label: str, n: int, dialect: str) -> list:
    print(f"### {label}: {sock} state={state_of(sock)} n={n} dialect={dialect}")
    rows = []
    for i in range(n):
        before = state_of(sock)
        row = one(sock, f"{label}-{i}", dialect)
        row["state_before"] = before
        rows.append(row)
        print(json.dumps(row))
        time.sleep(0.4)
    return rows


def summarise(label: str, rows: list) -> None:
    tot = [r["total_ms"] for r in rows if "total_ms" in r]
    ack = [r["ack_after_write_ms"] for r in rows if "ack_after_write_ms" in r]
    tos = [r for r in rows if r.get("outcome") == "timeout"]
    got = [r for r in rows if r.get("arrived")]
    print(
        f"### SUMMARY {label}: n={len(rows)} timeouts={len(tos)} arrived={len(got)}"
        + (f" total_ms min={min(tot):.1f} med={statistics.median(tot):.1f} max={max(tot):.1f}" if tot else "")
        + (f" ack_ms min={min(ack):.1f} med={statistics.median(ack):.1f} max={max(ack):.1f}" if ack else "")
    )


def main() -> int:
    busy, idle = sys.argv[1], sys.argv[2]
    n = int(sys.argv[3]) if len(sys.argv) > 3 else 8
    dialect = sys.argv[4] if len(sys.argv) > 4 else "official"
    for sock, label in ((idle, "IDLE"), (busy, "BUSY")):
        rows = battery(sock, label, n, dialect)
        summarise(label, rows)
        print(f"### FILES {label}:", sock)
    return 0


if __name__ == "__main__":
    sys.exit(main())
