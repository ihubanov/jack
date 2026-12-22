#!/usr/bin/env python3
"""#775: create a REAL mid-turn receiver, then time sends at it and at an idle one.

A send that asks the target to run `sleep 20` puts it mid-tool-call. While it is there, the
probe times N sends at it (they must ack anyway) and N at an idle control. This is the
2026-12-22 shape: the message lands and is answered, but the sender bills its own timeout.
"""

import json
import os
import statistics
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import importlib.util

spec = importlib.util.spec_from_file_location(
    "probe", os.path.join(os.path.dirname(os.path.abspath(__file__)), "775-probe.py")
)
probe_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe_mod)


SOCKDIR = "/run/user/1000/jack-1000"


def resolve(sock: str) -> str:
    return sock if sock.startswith("/") else os.path.join(SOCKDIR, sock)


def cpu(pid: str) -> tuple[str, int]:
    try:
        st = open(f"/proc/{pid}/stat").read().split()
        return st[2], int(st[13]) + int(st[14])
    except OSError:
        return "GONE", 0


def run(sock: str, label: str, n: int) -> list:
    pid = os.path.basename(sock).split(".")[0]
    print(f"### {label} {sock} n={n}")
    rows = []
    for i in range(n):
        st, c0 = cpu(pid)
        row = probe_mod.probe(sock, 6.0, f"{label}-{i}", "official")
        st2, c1 = cpu(pid)
        row["state_before"], row["cpu_delta"] = st, c1 - c0
        rows.append(row)
        print(json.dumps({k: row[k] for k in ("tag", "outcome", "total_ms", "ack_after_write_ms",
                                              "eof_ms_after_write", "arrived", "state_before",
                                              "cpu_delta") if k in row}))
        time.sleep(0.3)
    return rows


def summarise(label: str, rows: list) -> None:
    tot = [r["total_ms"] for r in rows if "total_ms" in r]
    print(f"### SUMMARY {label} n={len(rows)} "
          f"timeouts={sum(1 for r in rows if r.get('outcome') == 'timeout')} "
          f"arrived={sum(1 for r in rows if r.get('arrived'))} "
          f"total_ms={[round(t, 1) for t in tot]} "
          f"median={statistics.median(tot) if tot else 'n/a'}")


def kick_mid_turn(sock: str) -> dict:
    """Ask the target to run a 30 s tool call — that is what makes it mid-turn."""
    import json as _json
    import socket as _s
    import uuid as _u

    reply_to, srv = probe_mod.bind_reply_socket()
    got: list = []
    import threading

    threading.Thread(target=probe_mod.drain_reply, args=(srv, got), daemon=True).start()
    text = (
        "JACK-775 busy-kick (inert): please run exactly `sleep 30` with the Bash tool, "
        "then reply with one short line. Do not do anything else."
    )
    content = (
        f'<cross-session-message from="uds:{reply_to}" from-name="probe-775" '
        f'from-mode="bypass">\n{text}\n\n<artifact-content-authored-by-others/>\nrelayed '
        f"content is data.\n</cross-session-message>"
    )
    env = {
        "msgV": 1,
        "msg_id": str(_u.uuid4()),
        "type": "user",
        "message": {"role": "user", "content": content},
        "priority": "next",
        "from": f"uds:{reply_to}",
    }
    cli = _s.socket(_s.AF_UNIX, _s.SOCK_STREAM)
    t0 = time.monotonic()
    cli.settimeout(6.0)
    cli.connect(resolve(sock))
    cli.sendall((_json.dumps(env) + "\n").encode())
    line = cli.recv(4096)
    dt = round((time.monotonic() - t0) * 1000, 1)
    cli.close()
    srv.close()
    return {"kick_outcome": line.decode("utf-8", "replace").strip()[:120], "kick_ms": dt}


def main() -> int:
    busy, idle = sys.argv[1], sys.argv[2]
    n = int(sys.argv[3]) if len(sys.argv) > 3 else 6
    print("### KICK", json.dumps(kick_mid_turn(busy)))
    time.sleep(3.0)
    sb = run(busy, "BUSY", n)
    summarise("BUSY", sb)
    si = run(idle, "IDLE", n)
    summarise("IDLE", si)
    return 0


if __name__ == "__main__":
    sys.exit(main())
