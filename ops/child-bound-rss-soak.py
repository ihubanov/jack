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


def multi_tool_turn(calls):
    """One assistant turn carrying several tool calls at once (concurrent background spawns).

    Each block needs its own `index` and its own `id`: the client pairs a `tool_result` back to the
    call by id, so two calls sharing one id collapse into one entry and the second is never
    dispatched.
    """
    events = [start_block()]
    for i, (name, args) in enumerate(calls):
        events.append(
            {
                "type": "content_block_start",
                "index": i,
                "content_block": {
                    "type": "tool_use",
                    "id": "c%d" % i,
                    "name": name,
                    "input": {},
                },
            }
        )
        events.append(
            {
                "type": "content_block_delta",
                "index": i,
                "delta": {"type": "input_json_delta", "partial_json": json.dumps(args)},
            }
        )
        events.append({"type": "content_block_stop", "index": i})
    events.append(
        {
            "type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": None},
            "usage": {"output_tokens": 1},
        }
    )
    events.append({"type": "message_stop"})
    return events


# The background arm's three children are told apart by a marker in their own prompt. The child's
# request carries its prompt verbatim as message[0], so the marker is structural evidence of WHICH
# child is asking — not a guess from arrival order, which cannot work once they run concurrently.
MARK_LONG = "PROBE-LONG"
MARK_SHORT = "PROBE-SHORT"
MARK_MID = "PROBE-MID"
# A short/mid child finishes with an ordinary EndTurn after this many calls: the incident's six
# normal terminations, which cost nothing.
SHORT_CALLS = 3
# What a SHORT/MID child's tool round returns. Small on purpose — see `child_script`: these are the
# children that must end on their own before the wall clock trips, and a payload as large as the
# long child's makes them trip it too, which destroys the arm's only discriminator.
SHORT_RESULT_KIB = 4


def child_marker(body):
    """Which child sent this request, from the marker in its own first message (or None)."""
    for message in body.get("messages", []):
        content = message.get("content")
        if isinstance(content, str):
            text = content
        elif isinstance(content, list):
            text = " ".join(
                b.get("text", "") for b in content if isinstance(b, dict)
            )
        else:
            continue
        for marker in (MARK_LONG, MARK_SHORT, MARK_MID):
            if marker in text:
                return marker
    return None


def body_text(body):
    """All text in a request body, for the in-process proof that a report was folded in."""
    parts = []
    for message in body.get("messages", []):
        content = message.get("content")
        if isinstance(content, str):
            parts.append(content)
        elif isinstance(content, list):
            for block in content:
                if not isinstance(block, dict):
                    continue
                if isinstance(block.get("text"), str):
                    parts.append(block["text"])
                if isinstance(block.get("content"), str):
                    parts.append(block["content"])
                elif isinstance(block.get("content"), list):
                    for inner in block["content"]:
                        if isinstance(inner, dict) and isinstance(inner.get("text"), str):
                            parts.append(inner["text"])
    return "\n".join(parts)


class BackgroundGateway:
    """Serves the LEAD and N concurrent BACKGROUND children on one port.

    The lead is told to spawn every child in one turn with `run_in_background`, then arm monitors
    and keep working. Each child is identified by the marker in its own prompt, so three concurrent
    children do not have to be told apart by arrival order.

    One child (`PROBE-LONG`) is answered with an endless tool script so the wall clock trips it;
    the others finish with an ordinary EndTurn. That is the incident's discriminator: six normal
    terminations cost nothing, and only the one that reached ChildBound was bracketed by bursts.
    """

    def __init__(self, args):
        self.args = args
        self.lead_turns = 0
        self.child_turns = {MARK_LONG: 0, MARK_SHORT: 0, MARK_MID: 0}
        self.started = time.time()
        self.srv = None
        # In-process proof that the ChildBound finalisation path ran AND its report entered the
        # lead's context: the deposited report text appears in a later LEAD request. A background
        # child's own log line says `outcome=ok`, so this — not the log — is what proves reach.
        self.bound_report_folded = False
        self.saw_child_request = False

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
                marker = child_marker(body)
                # The lead's FIRST request has no `Agent` block yet (it is the one that emits
                # them), so it must be claimed by arrival order.
                lead = marker is None and (is_lead_request(body) or gw.lead_turns == 0)
                if lead:
                    gw.lead_turns += 1
                    if "child bound reached" in body_text(body):
                        gw.bound_report_folded = True
                    ev = gw.lead_script()
                else:
                    gw.saw_child_request = True
                    if marker is None:
                        ev = text_turn("unclassified request")
                    else:
                        gw.child_turns[marker] += 1
                        ev = gw.child_script(marker)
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

    def lead_script(self):
        a = self.args
        if self.lead_turns == 1:
            spawns = [
                (
                    "Agent",
                    {
                        "description": "long child that trips the bound",
                        "prompt": "%s make tool calls until you are stopped" % MARK_LONG,
                        "subagent_type": "general-purpose",
                        "run_in_background": True,
                    },
                ),
                (
                    "Agent",
                    {
                        "description": "short child that ends normally",
                        "prompt": "%s make a few tool calls then report" % MARK_SHORT,
                        "subagent_type": "general-purpose",
                        "run_in_background": True,
                    },
                ),
                (
                    "Agent",
                    {
                        "description": "mid child that ends normally",
                        "prompt": "%s make a few tool calls then report" % MARK_MID,
                        "subagent_type": "general-purpose",
                        "run_in_background": True,
                    },
                ),
            ]
            return multi_tool_turn(spawns[: max(2, a.children)])
        if self.lead_turns == 2:
            # Monitors streaming into the session for the rest of the run (#564's 108 calls).
            return multi_tool_turn(
                [
                    (
                        "Monitor",
                        {
                            "command": (
                                "i=0; while [ $i -lt %d ]; do echo \"watcher-%d line $i\"; "
                                "i=$((i+1)); sleep 1; done" % (a.lead_secs + 5, n)
                            ),
                            "description": "soak watcher %d" % n,
                            "timeoutSeconds": a.lead_secs + 30,
                        },
                    )
                    for n in range(a.monitors)
                ]
            )
        # Keep the lead in one long turn while the children run and finalise. `-p` does not wait
        # for background children at exit, so a lead that ended here would kill the very
        # finalisation this arm is measuring.
        if time.time() - self.started < a.lead_secs:
            return tool_turn(
                "Bash",
                {
                    "command": "python3 -c 'print(\"L\"*%d)'" % (a.lead_result_kib * 1024),
                    "description": "grow the lead transcript",
                },
            )
        return text_turn("soak complete: children finalised")

    def child_script(self, marker):
        if marker == MARK_LONG:
            return tool_turn(
                "Bash",
                {
                    "command": "python3 -c 'print(\"R\"*%d)'" % (self.args.result_kib * 1024),
                    "description": "emit a big result",
                },
            )
        # The short/mid children are the incident's SIX NORMAL TERMINATIONS: they cost nothing, and
        # that is what makes the long child's cost attributable. Their payload must therefore be
        # CHEAP, not the same size as the long child's — at --result-kib 4000 the first scaled run
        # had all three children trip the wall clock (trips=3), so the arm lost the discriminator it
        # exists to measure: "one child that reached ChildBound" against "two that ended normally".
        # 4 KiB keeps each round near-instant, so these two finish inside SHORT_CALLS well before the
        # bound, whatever --wall-secs the long child is given.
        if self.child_turns[marker] > SHORT_CALLS:
            return text_turn("%s: done after a few calls" % marker)
        return tool_turn(
            "Bash",
            {
                "command": "python3 -c 'print(\"r\"*%d)'" % (SHORT_RESULT_KIB * 1024),
                "description": "emit a small result",
            },
        )

    def start(self):
        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        return self.srv.server_address[1]

    def stop(self):
        if self.srv:
            self.srv.shutdown()
            self.srv.server_close()


def run_background_arm(binary, label, args):
    """The incident's real shape: a BACKGROUND child trips the bound while other children and
    several monitors are live in the same process.

    A background child runs on the lead's OWN tokio runtime (`subagents.rs:74`, `RuntimeDispatcher`),
    so its transcript lives in the lead's address space. `rss_kb(proc.pid)` on the lead therefore
    measures the child too — which the foreground arm, with the child in the same pid only because
    the call blocks, could not show alongside concurrent load.
    """
    work = tempfile.mkdtemp(prefix="cbrss-bg-%s-" % label)
    cfg = os.path.join(work, "cfg")
    os.makedirs(cfg, exist_ok=True)
    gw = BackgroundGateway(args)
    port = gw.start()
    env = dict(os.environ)
    env.update(
        {
            "JACK_CONFIG_DIR": cfg,
            "JACK_API_KEY": "stub",
            "JACK_BASE_URL": "http://127.0.0.1:%d" % port,
            # The WALL CLOCK is the axis the incident met (subagent-8: wall-clock trip, then
            # `outcome=ChildBound`). The tool-call cap is a ceiling set far above what the window
            # can reach, so it cannot become the axis that fires.
            "JACK_CHILD_MAX_WALL_SECS": str(args.wall_secs),
            "JACK_CHILD_MAX_TOOL_CALLS": str(args.calls),
            # The architect ran a fold on every turn. A small payload budget makes the resident
            # release engage on a short transcript instead of needing megabytes to cross the
            # default 5 MiB (#564 note 2: "jack-fold ... runs every turn").
            "JACK_PAYLOAD_BUDGET_BYTES": str(args.payload_budget_bytes),
        }
    )
    debug_path = os.path.join(work, "debug.txt")
    # `-p` refuses to start in a directory that is not recorded as trusted, and it refuses BEFORE
    # building a provider or a tool set — so an untrusted run reaches no gateway and measures
    # nothing. The foreground arm does this too; skipping it here made the arm fail instantly with
    # "no background child ever reached the gateway", which reads like a product bug and is not.
    subprocess.run(
        [binary, "--trust-workspace"],
        cwd=work,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
        check=False,
    )
    proc = subprocess.Popen(
        [
            binary,
            "-p",
            "spawn background sub-agents, watch them with monitors, and keep working",
            "--model",
            "stub-model",
            "--allowed-tools",
            "Agent,Bash,Monitor",
            "--allow-no-guardrails",
            "--debug-file",
            debug_path,
            # #277 R1: sample BOTH sides of the run-entry release, so "nothing accumulated" can be
            # told apart from "eviction worked". Without it the release still runs but writes no
            # line, and a zero-line log would read as "the fold never engaged" — which is exactly
            # the mistake a run-length-only report invites.
            "--resident-stats",
            str(args.payload_budget_bytes // 1024 + 1),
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
        "child_turns": gw.child_turns,
        "bound_report_folded": gw.bound_report_folded,
        "saw_child_request": gw.saw_child_request,
        "mode": "background",
        # The window the samples span, so a peak can be placed against the trip instant. Taken
        # from the first sample, which is the earliest moment the process existed.
        "started_at": samples[0][0] if samples else None,
        "trip_at": trip_wall_time(log),
    }


TRIP_RE = re.compile(
    r"^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z).*jack-child-bound: tripped", re.MULTILINE
)


def trip_wall_time(log_lines):
    """The wall-clock instant the bound tripped, from the debug log's own timestamped line.

    The peak's POSITION relative to the trip is the whole question — the incident claims the bursts
    bracket the finalisation — so the harness reads the trip's instant out of the log rather than
    inferring it from when the child stopped asking. `None` when no trip line is present (the arm
    then reports that it found none, rather than silently comparing against a guess).
    """
    text = "\n".join(log_lines)
    m = TRIP_RE.search(text)
    if not m:
        return None
    try:
        return time.mktime(time.strptime(m.group(1), "%Y-%m-%dT%H:%M:%S.%fZ")) - time.timezone
    except ValueError:
        return None


def classify_background(result):
    text = "\n".join(result["log"])
    trips = len(re.findall(r"jack-child-bound: tripped", text))
    # WHICH children tripped, not merely how many. The arm exists to compare a child that reached the
    # bound against children that ended normally; if every child trips, there is no control and the
    # cost cannot be attributed to the finalisation. The trip line names its agent, so the
    # distinction is read from the line rather than inferred from the count.
    tripped_agents = sorted(
        set(re.findall(r"jack-child-bound: tripped agent=([\w-]+)", text))
    )
    # `--resident-stats` writes to STDERR (a plain `eprintln!`), not to the debug sink. Reading the
    # debug file alone would report "the release never engaged" for a run where it did, so both
    # streams are searched here — the harness concatenates stderr and the debug file into `log`.
    stats = re.findall(r"RESIDENT-STATS turn=(\d+) pre=(\d+) post=(\d+)", text)
    return {
        "tripped": trips,
        "tripped_agents": tripped_agents,
        "bg_end": len(re.findall(r"subagent-bg-end", text)),
        "peak_kb": max((kb for _, kb in result["samples"]), default=0),
        "samples": len(result["samples"]),
        "bound_report_folded": result.get("bound_report_folded", False),
        "child_turns": result.get("child_turns") or {},
        "resident_stats": [(int(t), int(p), int(q)) for t, p, q in stats],
    }


def report_background(result):
    f = classify_background(result)
    series = result["samples"]
    print("\n== background arm (VmRSS of the LEAD pid, which holds every background child)")
    print(
        "  %-12s samples=%d peak=%d KiB (%.1f MiB) rc=%d lead=%d"
        % (
            result["arm"],
            f["samples"],
            f["peak_kb"],
            f["peak_kb"] / 1024.0,
            result["rc"],
            result["lead_turns"],
        )
    )
    turns = ", ".join("%s=%d" % (k, v) for k, v in f["child_turns"].items())
    print("               child requests: %s" % (turns or "none"))
    print(
        "               child-bound trips=%d agents=%s bg_end_lines=%d report_folded=%s"
        % (
            f["tripped"],
            ",".join(f["tripped_agents"]) or "none",
            f["bg_end"],
            f["bound_report_folded"],
        )
    )
    if f["resident_stats"]:
        # pre > post is the only evidence the release actually FREED bytes rather than finding
        # nothing to do. This is the distinction the #564 note-2 own-log claim needs.
        for turn, pre, post in f["resident_stats"]:
            print(
                "               RESIDENT-STATS turn=%d pre=%d post=%d (%s)"
                % (turn, pre, post, "freed %d" % (pre - post) if pre > post else "nothing to free")
            )
    else:
        print("               RESIDENT-STATS: none (the release did not report this run)")
    if series:
        first = series[0][1]
        print(
            "               first=%d KiB peak=%d KiB growth=%+d KiB"
            % (first, f["peak_kb"], f["peak_kb"] - first)
        )
        # WHEN the peak happened, against the bound trip. The incident's claim is that the burst is
        # BRACKETED BY the finalisation — a peak anywhere else is a different phenomenon, and a
        # run-length report that hides the timing would call both of them the same shape.
        #
        # The peak is reported over EVERY sample that reached it, not the first one. RSS that hits
        # its maximum twice — once before the trip and again after it — is not "BEFORE" in any
        # sense a reader would act on, and `max(series, key=...)` silently kept only the first
        # occurrence, so a run whose post-trip window plainly printed the same maximum was labelled
        # with the earlier instant. Both instants are named when they differ.
        peak_kb = f["peak_kb"]
        peak_times = [t for t, kb in series if kb >= peak_kb]
        started = result.get("started_at", peak_times[0])
        trip = result.get("trip_at")
        print(
            "               peak %d KiB first reached at t+%.2fs, %d sample(s) at or above it"
            % (peak_kb, peak_times[0] - started, len(peak_times))
        )
        print(
            "               trip at t+%s; peak %s the trip"
            % (
                ("%.2fs" % (trip - started)) if trip else "never",
                "AFTER"
                if trip and peak_times[0] >= trip
                else "BEFORE"
                if trip
                else "unplaceable (no trip)",
            )
        )
        # SPANNING means the plateau CONTAINS the trip: one sample at or above the maximum before
        # it and one after. More than one sample at the maximum is NOT enough — a plateau that lies
        # wholly before the trip can have many samples at the maximum and still be entirely
        # BEFORE. Testing `len(peak_times) > 1` printed "SPANS the trip" directly under a correct
        # "peak BEFORE the trip" on a real run, which is how the first version of this line was
        # wrong.
        if trip and peak_times[0] < trip <= peak_times[-1]:
            print(
                "               the peak is reached at t+%.2fs..t+%.2fs, so it SPANS the trip and "
                "is not attributable to one side of it"
                % (peak_times[0] - started, peak_times[-1] - started)
            )
        if result.get("trip_at"):
            # The window that matters: did RSS grow across the finalisation itself?
            around = [kb for t, kb in series if t >= result["trip_at"]]
            if around:
                print(
                    "               after the trip: min=%d max=%d growth=%+d KiB over %d samples"
                    % (
                        min(around),
                        max(around),
                        max(around) - min(around),
                        len(around),
                    )
                )
    ok = True
    if not f["samples"]:
        print("INCONCLUSIVE: the sampler never saw the process.")
        ok = False
    if not result.get("saw_child_request"):
        print("FAIL: no background child ever reached the gateway, so nothing was measured.")
        ok = False
    elif not f["tripped"]:
        print(
            "FAIL: no child tripped the wall-clock bound, so this arm proves nothing. Check "
            "JACK_CHILD_MAX_WALL_SECS (%ss) against how long the long child actually ran."
            % result.get("wall_secs", "?")
        )
        ok = False
    elif f["bg_end"] and len(f["tripped_agents"]) >= f["bg_end"]:
        # EVERY child that ended also tripped: the arm has no control, so "the child that reached
        # the bound cost X" has nothing to be measured against, and a peak could belong to any of
        # them. This is a HARNESS defect (a child's payload too expensive to finish before the
        # wall clock), not a product finding, and it must fail rather than report a confident peak.
        print(
            "FAIL: all %d children tripped the bound (%s) — there is no normally-ending child left "
            "to attribute the cost to. Lower --result-kib or raise --wall-secs so the short/mid "
            "children finish first."
            % (f["bg_end"], ",".join(f["tripped_agents"]))
        )
        ok = False
    elif not f["bound_report_folded"]:
        # Reach without materialisation is still a measurement; it just is not the path.
        print(
            "PARTIAL: the bound tripped and the child ended, but its bound report never appeared "
            "in a lead request — the finalisation path did not deposit it into the lead's context."
        )
    return 0 if ok else 1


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
    # The background arm has its own verdicts, and a self-test that never exercises them would let
    # a broken branch print a confident green. Each case below is a real way that arm fails.
    def bg(result):
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = report_background(result)
        return buf.getvalue(), rc

    def bg_res(log, samples, saw_child=True, folded=False):
        return {
            "arm": "background",
            "rc": 0,
            "log": log,
            "samples": samples,
            "lead_turns": 5,
            "child_turns": {"PROBE-LONG": 40, "PROBE-SHORT": 4, "PROBE-MID": 4},
            "bound_report_folded": folded,
            "saw_child_request": saw_child,
            "wall_secs": 5,
        }

    trip = ["jack-child-bound: tripped agent=child tag=wall-clock calls=40 elapsed=5s"]
    for name, res, expect, want_rc in (
        ("bg: measured", bg_res(trip, [(0, 20_000), (1, 90_000)], folded=True), "peak=", 0),
        ("bg: no child reached us", bg_res(trip, [(0, 1_000)], saw_child=False), "no background child", 1),
        ("bg: bound never tripped", bg_res([], [(0, 1_000)]), "no child tripped", 1),
        ("bg: no samples", bg_res(trip, []), "INCONCLUSIVE", 1),
        (
            "bg: tripped but never folded",
            bg_res(trip, [(0, 10_000)]),
            "PARTIAL",
            0,
        ),
        (
            # No control left: three children ended, all three tripped. A peak measured here cannot
            # be attributed to the finalisation, so it is a harness failure, not a green.
            "bg: every child tripped",
            bg_res(
                [
                    "jack-child-bound: tripped agent=subagent-0 tag=wall-clock calls=3 elapsed=7s",
                    "jack-child-bound: tripped agent=subagent-1 tag=wall-clock calls=3 elapsed=7s",
                    "jack-child-bound: tripped agent=subagent-2 tag=wall-clock calls=3 elapsed=7s",
                    "subagent-bg-end spawn_id=1 outcome=ok",
                    "subagent-bg-end spawn_id=2 outcome=ok",
                    "subagent-bg-end spawn_id=3 outcome=ok",
                ],
                [(0, 10_000), (1, 90_000)],
                folded=True,
            ),
            "no normally-ending child left",
            1,
        ),
    ):
        text, rc = bg(res)
        hit = expect in text and rc == want_rc
        print("%-32s rc=%d %s" % (name, rc, "ok" if hit else "MISSING: " + expect))
        if not hit:
            ok = False

    # The timing verdict. The incident's claim is that the burst is BRACKETED BY the finalisation,
    # so a comparator that silently reported "BEFORE" for everything would call an unrelated peak
    # the same shape. Both directions must fire, and the post-trip window must be measured.
    timed = bg_res(trip, [(0, 10_000), (10, 20_000), (20, 30_000), (30, 26_000)], folded=True)
    timed["started_at"] = 0
    timed["trip_at"] = 15
    text, _ = bg(timed)
    print("%-32s %s" % ("bg: peak after the trip", "ok" if "peak AFTER the trip" in text else "MISSING: AFTER"))
    if "peak AFTER the trip" not in text:
        ok = False
    print(
        "%-32s %s"
        % (
            "bg: post-trip window measured",
            "ok" if "after the trip: min=26000 max=30000" in text else "MISSING: post-trip window",
        )
    )
    if "after the trip: min=26000 max=30000" not in text:
        ok = False

    early = bg_res(trip, [(0, 30_000), (10, 20_000), (20, 10_000)], folded=True)
    early["started_at"] = 0
    early["trip_at"] = 15
    text, _ = bg(early)
    print("%-32s %s" % ("bg: peak before the trip", "ok" if "peak BEFORE the trip" in text else "MISSING: BEFORE"))
    if "peak BEFORE the trip" not in text:
        ok = False

    # A peak attained on BOTH sides of the trip must be called what it is. The first real soaked run
    # hit its maximum twice and this comparator reported only the earlier instant while the post-trip
    # window printed the same maximum — a verdict that read as "the finalisation cost nothing" over a
    # run where the post-trip window had grown. The spanning case is therefore its own arm.
    spanning = bg_res(trip, [(0, 10_000), (10, 30_000), (20, 20_000), (25, 30_000)], folded=True)
    spanning["started_at"] = 0
    spanning["trip_at"] = 15
    text, _ = bg(spanning)
    for label, needle in (
        ("bg: peak spans the trip", "SPANS the trip"),
        ("bg: spanning peak is not one-sided", "reached at t+10.00s..t+25.00s"),
    ):
        print("%-32s %s" % (label, "ok" if needle in text else "MISSING: " + needle))
        if needle not in text:
            ok = False

    # A PLATEAU wholly before the trip: several samples at the maximum, none of them after the
    # trip. This is the exact shape soak5 had (plateau t+5.82s..t+6.82s, trip t+6.95s) and the
    # first version of the spanning test called it "SPANS the trip" because it counted samples at
    # the maximum instead of asking whether the trip fell INSIDE the plateau. One sample at the
    # maximum — the `early` arm above — cannot catch that, so this arm has three.
    plateau = bg_res(
        trip, [(0, 10_000), (2, 30_000), (4, 30_000), (6, 30_000), (20, 10_000)], folded=True
    )
    plateau["started_at"] = 0
    plateau["trip_at"] = 10
    text, _ = bg(plateau)
    for label, needle in (
        ("bg: pre-trip plateau is BEFORE", "peak BEFORE the trip"),
        ("bg: pre-trip plateau does not span", "3 sample(s) at or above it"),
    ):
        # The plateau's three samples all sit before the trip at t+10s, so the verdict must be
        # BEFORE and the spanning line must NOT appear. Both halves matter: the bug being guarded
        # against printed a true BEFORE and a false SPANS on the same run.
        good = needle in text and "SPANS the trip" not in text
        print("%-32s %s" % (label, "ok" if good else "MISSING: " + needle))
        if not good:
            ok = False

    notrip = bg_res(trip, [(0, 10_000)])
    text, _ = bg(notrip)
    print(
        "%-32s %s"
        % ("bg: no trip instant", "ok" if "trip at t+never" in text else "MISSING: never")
    )
    if "trip at t+never" not in text:
        ok = False
    print(
        "%-32s %s"
        % (
            "bg: no trip is unplaceable",
            "ok" if "unplaceable (no trip)" in text else "MISSING: unplaceable",
        )
    )
    if "unplaceable (no trip)" not in text:
        ok = False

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
    ap.add_argument(
        "--mode",
        choices=("foreground", "background"),
        default="foreground",
        help=(
            "foreground: one blocking child (the bound's reach is proved by `outcome=ChildBound`). "
            "background: the incident's real shape — concurrent background children, several "
            "monitors and a long folding turn in one process, with the bound tripped by a background "
            "child. A background child logs `outcome=ok`, so reach is proved by the trip line and by "
            "the bound report appearing in a later lead request."
        ),
    )
    ap.add_argument("--children", type=int, default=3, help="background children to spawn (2..3)")
    ap.add_argument("--monitors", type=int, default=3, help="monitors armed alongside them")
    ap.add_argument(
        "--lead-secs",
        type=int,
        default=45,
        help="how long the lead keeps working after arming (must exceed --wall-secs)",
    )
    ap.add_argument("--lead-result-kib", type=int, default=200)
    ap.add_argument(
        "--payload-budget-bytes",
        type=int,
        default=256 * 1024,
        help="JACK_PAYLOAD_BUDGET_BYTES for the background arm, so the fold releases mid-run",
    )
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    if args.mode == "background":
        # The lead must outlive the bound, or `-p` exits and kills the finalisation being measured.
        if args.lead_secs <= args.wall_secs:
            print(
                "harness error: --lead-secs (%d) must exceed --wall-secs (%d), or the lead exits "
                "before the bound can trip" % (args.lead_secs, args.wall_secs),
                file=sys.stderr,
            )
            return 3
        if not 2 <= args.children <= 3:
            print("harness error: --children must be 2 or 3", file=sys.stderr)
            return 3
    for path in (args.binary, args.journaled_binary):
        if path and not os.path.exists(path):
            print("harness error: no such binary: %s" % path, file=sys.stderr)
            return 3
    if not args.binary:
        print("harness error: --binary is required", file=sys.stderr)
        return 3
    if args.mode == "background":
        result = run_background_arm(args.binary, "background", args)
        result["wall_secs"] = args.wall_secs
        return report_background(result)
    results = [run_arm(args.binary, "as-shipped", args)]
    if args.journaled_binary:
        results.append(run_arm(args.journaled_binary, "journaled", args))
    return report(results, args.margin_kib)


if __name__ == "__main__":
    sys.exit(main())
