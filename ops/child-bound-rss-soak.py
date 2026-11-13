#!/usr/bin/env python3
"""#564 witness: what does a wall-clock-bounded sub-agent's finalisation cost in RSS?

WHAT IS MEASURED.  The OOM incident (`jack-architect`, 14 GB) showed DISCRETE multi-GB bursts
bracketing a sub-agent's end, while a second child that tripped the same wall-clock cap and never
reached that end cost nothing. This drives the SHIPPED binary against a local stub gateway that
makes the LEAD spawn one sub-agent whose own loop is bounded, and samples `/proc/<pid>/status
VmRSS` of that one pid across the run — so "how many bytes does the bound's finalisation cost" is
answered with a number rather than an inference.

WHY A FOREGROUND SPAWN.  The incident's evidence is the FOREGROUND line
`subagent-end … outcome=ChildBound` (`crates/jack-core/src/agents.rs:2146`, whose `outcome={:?}`
prints the `TurnOutcome`). A background child logs `subagent-bg-end … outcome=ok|error`
(`crates/jack-cli/src/subagents.rs:217`) — the outcome word is lost, so a background soak could not
prove from the binary's own log that `ChildBound` was reached. A foreground spawn blocks the lead's
tool call for the child's whole life, which also removes any interleaving between the two request
streams on one gateway port.

HOW THE TWO REQUEST STREAMS ARE TOLD APART.  One port serves both the lead and the child, so every
`POST` must be classified. The discriminator is structural, not textual: the lead's continuation
always carries its own `Agent` tool_use in history, and the child never calls `Agent` — so a body
containing an assistant `tool_use` named `Agent` is the LEAD, and every other body is the CHILD.
That cannot be confused by a prompt echoing a marker into a tool result.

ARCHITECTURE NOTE (why one arm here).  `--arm` selects a BINARY, not a runtime flag: whether a
child's mid-run release runs is decided by `TurnObserver::tool_rounds_are_journaled`, compiled in.
The shipped child answers `false` (its second sink, `TaskProgress`, inherits the trait default), so
a single shipped binary is the `as-shipped` arm. Giving the harness a second binary
(`--journaled-binary`) is how the A/B is run without this script inventing an env var the binary
does not honour.

USAGE
  ops/child-bound-rss-soak.py --binary ~/…/debug/jack [--calls 50] [--result-kib 200]
  ops/child-bound-rss-soak.py --binary A/jack --journaled-binary B/jack     # the A/B
  ops/child-bound-rss-soak.py --self-test        # analyzer only: proves every verdict can fire

EXIT  0 measured and reported · 1 the bound was never reached (the soak proves nothing) ·
      2 inconclusive (no samples) · 3 harness error (bad binary, stub down).
"""

import argparse
import io
import contextlib
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# The child is told to make up to this many tool calls, each returning this much text. The cap is
# set far above what a few seconds reaches, so it is a CEILING, not the bound that fires: the
# wall clock is. The bound is evaluated at every tool-round boundary (`agent.rs:3203`), so a
# wall clock of a few seconds lets the child build tens of calls of payload and THEN trips — the
# incident's shape (subagent-8: wall-clock axis, ~84 calls, 45 minutes). A cap the child could
# reach first would aim the wrong axis and stop it with a smaller transcript.
CALLS_DEFAULT = 400
RESULT_KIB_DEFAULT = 500
# Long enough that the child accumulates tens of calls (so the transcript is material) and short
# enough that it cannot reach CALLS_DEFAULT (so the wall clock, not the ceiling, is what trips).
WALL_SECS_DEFAULT = 5
SAMPLE_INTERVAL_S = 0.1
CHILD_PROMPT = "make tool calls until you are stopped"


def sse(events):
    return "".join("event: %s\ndata: %s\n\n" % (e["type"], json.dumps(e)) for e in events)


def start_block():
    return {
        "type": "message_start",
        "message": {
            "id": "m",
            "type": "message",
            "role": "assistant",
            "model": "stub",
            "content": [],
            "stop_reason": None,
            "stop_sequence": None,
            "usage": {"input_tokens": 1, "output_tokens": 1},
        },
    }


def tool_turn(name, args):
    """One assistant turn carrying a single tool call.

    The arguments ride `input_json_delta` partial JSON: an `input` object on
    `content_block_start` is ignored by the client (the lesson `live-545.sh` records).
    """
    return [
        start_block(),
        {
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "tool_use", "id": "c1", "name": name, "input": {}},
        },
        {
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": json.dumps(args)},
        },
        {"type": "content_block_stop", "index": 0},
        {
            "type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": None},
            "usage": {"output_tokens": 1},
        },
        {"type": "message_stop"},
    ]


def text_turn(text):
    return [
        start_block(),
        {
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": text},
        },
        {"type": "content_block_stop", "index": 0},
        {
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": None},
            "usage": {"output_tokens": 1},
        },
        {"type": "message_stop"},
    ]


def is_lead_request(body):
    """The LEAD's continuation carries its own `Agent` tool_use in history; the child never calls
    `Agent`. Structural, so a prompt echoed into a tool result cannot flip it."""
    for message in body.get("messages", []):
        content = message.get("content")
        if not isinstance(content, list):
            continue
        for block in content:
            if (
                isinstance(block, dict)
                and block.get("type") == "tool_use"
                and block.get("name") == "Agent"
            ):
                return True
    return False


class Gateway:
    def __init__(self, calls, result_kib):
        self.calls = calls
        self.result_kib = result_kib
        self.child_turn = 0
        self.lead_turns = 0
        self.srv = None

    def handler(self):
        gw = self

        class H(BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_POST(self):
                try:
                    body = json.loads(
                        self.rfile.read(int(self.headers.get("content-length", 0) or 0)) or b"{}"
                    )
                except Exception:
                    body = {}
                # The lead's FIRST request carries no `Agent` block yet (it is the one that will
                # emit it), so it must be claimed by arrival order — otherwise the lead's own turn
                # is answered with the child's tool script and the spawn never happens.
                lead = is_lead_request(body) or gw.lead_turns == 0
                if lead:
                    gw.lead_turns += 1
                    if gw.lead_turns == 1:
                        ev = tool_turn(
                            "Agent",
                            {
                                "description": "memory probe",
                                "prompt": CHILD_PROMPT,
                                "subagent_type": "general-purpose",
                            },
                        )
                    else:
                        ev = text_turn("spawned and waited")
                else:
                    gw.child_turn += 1
                    if gw.child_turn > gw.calls:
                        ev = text_turn("child finished its calls")
                    else:
                        ev = tool_turn(
                            "Bash",
                            {
                                "command": "python3 -c 'print(\"R\"*%d)'" % (gw.result_kib * 1024),
                                "description": "emit a big result",
                            },
                        )
                out = sse(ev).encode()
                try:
                    self.send_response(200)
                    self.send_header("content-type", "text/event-stream")
                    self.send_header("content-length", str(len(out)))
                    self.end_headers()
                    self.wfile.write(out)
                except BrokenPipeError:
                    pass

        return H

    def start(self):
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        return self.srv.server_address[1]

    def stop(self):
        if self.srv:
            self.srv.shutdown()
            self.srv.server_close()


def rss_kb(pid):
    """This pid's `VmRSS` in KiB, or None if it is gone. One process, not the box."""
    try:
        with open("/proc/%d/status" % pid) as f:
            for line in f:
                if line.startswith("VmRSS:"):
                    return int(line.split()[1])
    except (FileNotFoundError, ProcessLookupError):
        return None
    return None


def sample_until(proc, stop_flag, samples):
    while not stop_flag.is_set():
        kb = rss_kb(proc.pid)
        if kb is None:
            break
        samples.append((time.time(), kb))
        time.sleep(SAMPLE_INTERVAL_S)


def run_arm(binary, label, args):
    work = tempfile.mkdtemp(prefix="cbrss-%s-" % label)
    cfg = os.path.join(work, "cfg")
    os.makedirs(cfg, exist_ok=True)
    gw = Gateway(args.calls, args.result_kib)
    port = gw.start()
    env = dict(os.environ)
    env.update(
        {
            "JACK_CONFIG_DIR": cfg,
            "JACK_API_KEY": "stub",
            "JACK_BASE_URL": "http://127.0.0.1:%d" % port,
            # The bound under test is the WALL CLOCK — the axis the incident met (subagent-8:
            # wall-clock trip, then `outcome=ChildBound`). The tool-call cap is a ceiling set far
            # above what a few seconds can reach, so it cannot become the axis that fires and stop
            # the child with a smaller transcript than the wall clock would have allowed.
            "JACK_CHILD_MAX_WALL_SECS": str(args.wall_secs),
            "JACK_CHILD_MAX_TOOL_CALLS": str(args.calls),
        }
    )
    subprocess.run(
        [binary, "--trust-workspace"],
        cwd=work,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
        check=False,
    )
    # `--debug` alone writes under the config home keyed by the child process's pid, which the
    # harness cannot know in advance. `--debug-file` pins the path, so the log the verdict reads is
    # the log this run wrote.
    debug_path = os.path.join(work, "debug.txt")
    proc = subprocess.Popen(
        [
            binary,
            "-p",
            "spawn a sub-agent that makes tool calls until stopped, then report",
            "--model",
            "stub-model",
            "--allowed-tools",
            "Agent,Bash",
            "--allow-no-guardrails",
            "--debug-file",
            debug_path,
        ],
        cwd=work,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    samples = []
    stop = threading.Event()
    threading.Thread(target=sample_until, args=(proc, stop, samples), daemon=True).start()
    try:
        out, err = proc.communicate(timeout=args.timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, err = proc.communicate()
    stop.set()
    gw.stop()
    # The `subagent-end`/`jack-child-bound` lines go to the debug SINK (a file), not stderr —
    # reading stderr alone would report "the bound was never reached" for a run that reached it.
    log = (err or b"").decode(errors="replace").splitlines()
    try:
        with open(debug_path, errors="replace") as f:
            log += f.read().splitlines()
    except FileNotFoundError:
        pass
    return {
        "arm": label,
        "rc": proc.returncode,
        "samples": samples,
        "log": log,
        "work": work,
        "lead_turns": gw.lead_turns,
        "child_turns": gw.child_turn,
    }


def classify(result):
    text = "\n".join(result["log"])
    return {
        "tripped": "jack-child-bound: tripped" in text,
        "reached_bound": "outcome=ChildBound" in text,
        "mid_run_releases": len(re.findall(r"jack-resident: mid-run evicted=(\d+)", text)),
        "peak_kb": max((kb for _, kb in result["samples"]), default=0),
        "samples": len(result["samples"]),
    }


def report(results, margin_kb):
    facts = {}
    print("\n== per-arm samples (VmRSS of the jack pid only)")
    for r in results:
        f = classify(r)
        facts[r["arm"]] = f
        series = r["samples"]
        first = series[0][1] if series else 0
        print(
            "  %-12s samples=%d first=%d KiB peak=%d KiB (%.1f MiB) rc=%d lead=%d child=%d"
            % (
                r["arm"],
                f["samples"],
                first,
                f["peak_kb"],
                f["peak_kb"] / 1024.0,
                r["rc"],
                r["lead_turns"],
                r["child_turns"],
            )
        )
        print(
            "               tripped=%s reached_child_bound=%s mid_run_releases=%d"
            % (f["tripped"], f["reached_bound"], f["mid_run_releases"])
        )
        if not series:
            print("               (no samples — inconclusive for this arm)")
    ok = True
    for arm, f in facts.items():
        if not f["samples"]:
            print("INCONCLUSIVE[%s]: the sampler never saw the process." % arm)
            ok = False
        elif not f["reached_bound"]:
            print(
                "FAIL[%s]: the child never reached ChildBound, so this arm proves nothing. "
                "Check JACK_CHILD_MAX_WALL_SECS, that the spawn ran, and look at the log." % arm
            )
            ok = False
    if not ok:
        return 1
    a = facts.get("as-shipped")
    b = facts.get("journaled")
    if not b:
        only = facts["as-shipped"]
        print(
            "\nSINGLE ARM — peak %d KiB (%.1f MiB). Pass --journaled-binary for the relation."
            % (only["peak_kb"], only["peak_kb"] / 1024.0)
        )
        return 0
    delta = a["peak_kb"] - b["peak_kb"]
    print(
        "\n== relation: as-shipped - journaled = %+d KiB (%+.1f MiB), margin %d KiB"
        % (delta, delta / 1024.0, margin_kb)
    )
    if delta > margin_kb:
        print(
            "RELATION OBSERVED: skipping the child's mid-run release costs %.1f MiB more peak RSS."
            % (delta / 1024.0)
        )
    elif -delta > margin_kb:
        print("RELATION INVERTED: the journaled arm peaked HIGHER by %.1f MiB." % (-delta / 1024.0))
    else:
        print(
            "NO RELATION at this margin: the arms agree within %d KiB, so the mid-run journaling "
            "gate is NOT what drove the peak at this transcript size." % margin_kb
        )
    return 0


def self_test():
    """Prove every verdict arm can fire, with no binary and no gateway."""
    ok = True

    def case(name, results, expect, expect_rc=None):
        nonlocal ok
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = report(results, 1024)
        text = buf.getvalue()
        hit = expect in text and (expect_rc is None or rc == expect_rc)
        print("%-32s rc=%d %s" % (name, rc, "ok" if hit else "MISSING: " + expect))
        if not hit:
            ok = False

    def res(arm, log, samples, lead=2, child=10):
        return {
            "arm": arm,
            "rc": 0,
            "log": log,
            "samples": samples,
            "work": "/tmp",
            "lead_turns": lead,
            "child_turns": child,
        }

    good = ["subagent-end agent=subagent-1 outcome=ChildBound"]
    case(
        "relation observed",
        [
            res("as-shipped", good, [(0, 10_000), (1, 90_000)]),
            res("journaled", good, [(0, 10_000), (1, 20_000)]),
        ],
        "RELATION OBSERVED",
        0,
    )
    case(
        "no relation",
        [
            res("as-shipped", good, [(0, 10_000), (1, 50_000)]),
            res("journaled", good, [(0, 10_000), (1, 50_500)]),
        ],
        "NO RELATION",
        0,
    )
    case(
        "never reached the bound",
        [res("as-shipped", ["subagent-end outcome=EndTurn"], [(0, 1_000)])],
        "never reached ChildBound",
        1,
    )
    case(
        "no samples",
        [res("as-shipped", good, [])],
        "INCONCLUSIVE",
        1,
    )
    print("\nself-test:", "ok" if ok else "FAILED")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--binary")
    ap.add_argument("--journaled-binary", help="second binary for the A/B (see ARCHITECTURE NOTE)")
    ap.add_argument("--calls", type=int, default=CALLS_DEFAULT)
    ap.add_argument("--result-kib", type=int, default=RESULT_KIB_DEFAULT)
    ap.add_argument("--wall-secs", type=int, default=WALL_SECS_DEFAULT)
    ap.add_argument("--timeout", type=int, default=600)
    ap.add_argument("--margin-kib", type=int, default=4096)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    for path in (args.binary, args.journaled_binary):
        if path and not os.path.exists(path):
            print("harness error: no such binary: %s" % path, file=sys.stderr)
            return 3
    if not args.binary:
        print("harness error: --binary is required", file=sys.stderr)
        return 3
    results = [run_arm(args.binary, "as-shipped", args)]
    if args.journaled_binary:
        results.append(run_arm(args.journaled_binary, "journaled", args))
    return report(results, args.margin_kib)


if __name__ == "__main__":
    sys.exit(main())
