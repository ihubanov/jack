#!/usr/bin/env python3
"""Observe what a real Hunch v2.1.0 child answers for a REPLACES check (#456).

Issue #456 needs one question answered by the judge on the WRITE path: "does NEW replace OLD's
value for the same thing?". This capture pins the wire for that question on the pinned archive:

  * the request shape Jack sends — a `yesno` check whose `question` names both values and whose
    `no_if` names the look-alike cases (the misleading near-matches that must NOT count as a
    replacement);
  * what comes back — `p_yes`, and v2.1.0's added `answer` / `probability` / `reasoned` triple;
  * the documented trap — `probability` is the confidence of the ANSWER, not P(yes), so a check
    whose P(yes) is 0.1 comes back `answer:"no"` at `probability:0.9`;
  * the null case — a result below the caller's `min_probability` comes back `answer:null`, which
    is a shrug and not a verdict (the "keep as-is" case).

    python3 conformance/fixtures/hunch/capture-replaces.py <hunch.pyz> <out.txt>

The stub backend FORCES the model's label distribution, so the capture shows how the WIRE maps a
given distribution onto the result keys. That is the point: the question is what the contract
does with a probability, not what a particular weights file happens to think about one sentence.

Clean-room note: this drives the SHIPPED zipapp's wire only. Nothing reads an upstream source
tree, and nothing reads the reference product's source.
"""
import json
import math
import os
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PYZ = sys.argv[1]
OUT = sys.argv[2]
CALLS = []

# The label distribution the stub backend will emit for the next call. "yes" and "no" are the
# two labels Hunch's one-token yesno call constrains to; the value is P(the label it emits).
FORCED = {"label": "Y", "p": 0.9}

OLD = "The staging database listens on port 6432."
NEW = "The staging database listens on port 6433."

# The check Jack sends for a REPLACES decision. `question` names both values; `no_if` names the
# look-alike cases (this is Hunch's own advice: "Name the look-alike case in no_if").
REPLACES_CHECK = {
    "kind": "yesno",
    "question": ("Does the NEW memory replace the OLD memory's value for the same thing?\n"
                 "OLD: %s\nNEW: %s" % (OLD, NEW)),
    "yes_if": ("both statements describe the SAME property of the SAME thing, and they cannot "
               "both be true, so the NEW value is the current one"),
    "no_if": ("the statements describe DIFFERENT things or different properties; or they are "
              "two independent observations that can both be true; or the difference is only "
              "phrasing, a unit, a spelling, or an abbreviation of the same value; or the "
              "apparent conflict is a reported/quoted/planned value rather than the fact itself; "
              "or the OLD statement is the more specific or better-evidenced one"),
}


def handler_factory():
    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def _send(self, code, body):
            p = json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(p)))
            self.end_headers()
            self.wfile.write(p)

        def do_POST(self):
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0) or b"{}")
            body = json.loads(raw or b"{}")
            CALLS.append(body)
            if self.path != "/v1/chat/completions":
                self._send(404, {"error": self.path})
                return
            choice = (body.get("structured_outputs") or {}).get("choice") or ["Y", "N"]
            label, p = FORCED["label"], FORCED["p"]
            if label not in choice:
                label = choice[0]
            # The constrained one-token call returns the emitted token with a logprob plus its
            # top_logprobs. Hunch derives p_yes from these; the stub sets them directly, so the
            # capture shows the mapping and not a guess about a tokeniser.
            other = [c for c in choice if c != label]
            top = [{"token": label, "logprob": math.log(p)}]
            if other:
                top.append({"token": other[0], "logprob": math.log(1.0 - p)})
            tok = {"token": label, "logprob": math.log(p), "top_logprobs": top}
            self._send(200, {
                "id": "stub", "object": "chat.completion",
                "model": body.get("model") or "stub",
                "choices": [{"index": 0,
                             "message": {"role": "assistant", "content": label},
                             "finish_reason": "stop", "logprobs": {"content": [tok]}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11}})
    return H


class S(ThreadingHTTPServer):
    daemon_threads = True


srv = S(("127.0.0.1", 0), handler_factory())
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()


def drive(label, requests):
    """One child process per pass, so each pass is an independent observation."""
    global CALLS
    CALLS = []
    cfg = {"model": "stub-model", "base_url": "http://127.0.0.1:%d/v1" % port,
           "api_key": "stub-key", "mode": "one_token", "reasoning": "off"}
    cfg_path = os.path.join(os.path.dirname(OUT) or ".", "managed-replaces-%s.json" % label)
    with open(cfg_path, "w") as f:
        json.dump(cfg, f, indent=2)
    payload = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in requests)
    proc = subprocess.run([sys.executable, PYZ, "--config", cfg_path], input=payload,
                          capture_output=True, text=True, timeout=180)
    lines = ["# ---- pass %s (stub forced: %s) ----" % (label, json.dumps(FORCED))]
    lines.append("# stdin")
    for line in payload.splitlines():
        lines.append("REQ  " + line)
    lines.append("# stdout")
    for line in proc.stdout.splitlines():
        lines.append("RESP " + line)
    lines.append("# stderr")
    for line in proc.stderr.splitlines():
        lines.append("ERR  " + line)
    lines.append("# exit=%d backend_calls=%d" % (proc.returncode, len(CALLS)))
    for i, c in enumerate(CALLS):
        lines.append("BACKEND " + str(i) + " " + json.dumps(c, separators=(",", ":")))
    return lines


def one_check(cid, extra=None):
    check = dict(REPLACES_CHECK)
    if extra:
        check.update(extra)
    return {"jsonrpc": "2.0", "id": 1, "method": "judge",
            "params": {"context": {"old": OLD, "new": NEW},
                       "checks": {cid: check}}}


sections = [
    "# Observed: a REAL Hunch v2.1.0 zipapp (pinned in bundle.lock: HUNCH_TAG=v2.1.0,",
    "# HUNCH_SHA=ebf197407efbc2a1b405366d36ae00b3f98d1f56), driven the way",
    "# crates/jack-dynmem/src/judge_child.rs drives it (`--config`, newline JSON-RPC).",
    "# Question (#456): what is the wire shape of a REPLACES check, and what does the result mean?",
    "",
    "# PAIR 1 — the same check, WON on both sides. The stub forces the model's label distribution,",
    "# so the only variable between passes is P(yes). This is the inversion trap #455 pinned:",
    "# `probability` follows the ANSWER, not yes.",
]

# Pass A1: model strongly says YES (P(yes)=0.95).
FORCED.update({"label": "Y", "p": 0.95})
sections += drive("a1-strong-yes", [one_check("replaces")])
sections.append("")

# Pass A2: model strongly says NO (P(yes)=0.05). If a caller reads `probability`, it sees 0.95
# on a NO. That is the inverted threshold.
FORCED.update({"label": "N", "p": 0.95})
sections += drive("a2-strong-no", [one_check("replaces")])
sections.append("")

# Pass A3: a genuinely uncertain model — a near-coin-flip.
FORCED.update({"label": "Y", "p": 0.55})
sections += drive("a3-unsure", [one_check("replaces")])
sections.append("")

sections.append(
    "# PAIR 2 — the NULL case. `min_probability` is a per-check knob (Hunch's own judge tool "
    "schema:\n# \"Answers below this probability come back null\"). A shrug must NOT be read as a "
    "verdict:\n# 'keep as-is' is the absence of a yes, not a forced pin and not a retire.")
sections.append("")

# Pass B1: P(yes)=0.55 but the caller demands 0.9 => the answer must be withheld.
FORCED.update({"label": "Y", "p": 0.55})
sections += drive("b1-unsure-under-floor",
                  [one_check("replaces", {"min_probability": 0.9})])
sections.append("")

# Pass B2: P(yes)=0.97 under the same floor => a verdict is delivered.
FORCED.update({"label": "Y", "p": 0.97})
sections += drive("b2-confident-over-floor",
                  [one_check("replaces", {"min_probability": 0.9})])
sections.append("")

# Pass B3: the same call WITHOUT the floor, for the side-by-side.
FORCED.update({"label": "Y", "p": 0.55})
sections += drive("b3-unsure-no-floor", [one_check("replaces")])
sections.append("")

sections.append(
    "# PAIR 3 — several checks in ONE call, which is how a write path should ask:\n# the replacement "
    "decision plus the look-alike discrimination, in one round trip,\n# so the gate can require "
    "BOTH (replaces AND not-a-look-alike) before it supersedes.")
sections.append("")

FORCED.update({"label": "Y", "p": 0.95})
multi = {"jsonrpc": "2.0", "id": 1, "method": "judge",
         "params": {"context": {"old": OLD, "new": NEW},
                    "checks": {
                        "replaces": REPLACES_CHECK,
                        "same_thing": {"kind": "yesno",
                                       "question": ("Do OLD and NEW name the same thing and the "
                                                    "same property of it?\nOLD: %s\nNEW: %s"
                                                    % (OLD, NEW)),
                                       "yes_if": "same entity, same attribute",
                                       "no_if": "different entity, or different attribute, or "
                                                "one is a summary of the other"},
                        "both_true": {"kind": "yesno",
                                      "question": ("Could OLD and NEW both be true at the same "
                                                   "time?\nOLD: %s\nNEW: %s" % (OLD, NEW)),
                                      "yes_if": "they can coexist (different replicas, "
                                                "different times, an addition)",
                                      "no_if": "they are mutually exclusive"},
                    }}}
sections += drive("c1-batched-checks", [multi])
srv.shutdown()

with open(OUT, "w") as f:
    f.write("\n".join(sections) + "\n")
print("wrote %s" % OUT)
