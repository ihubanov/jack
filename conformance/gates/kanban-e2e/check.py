#!/usr/bin/env python3
"""Kanban END-TO-END gate (#191): read a board THROUGH Jack's own SAGE node.

WHY THIS EXISTS. `conformance/gates/kanban-node/` is UNIT-TESTED ONLY: it parses `turn.rs` and
proves the `WIRE_BLOCK_TYPES` mirror, and it applies the delivery mapping to a captured tool
result — but **no test has ever read a board through Jack's own SAGE node**. #185 moved the kanban
tools onto the node; #191 fixed the delivery; the live path (`sage_node::ensure()` attach-or-start
→ signed `GET /v1/memory/tasks` → `sage_backlog` → what the MODEL receives) was never exercised.
This gate stands that path up for real and asserts on the bytes the model gets.

WHAT IT PROVES (the five steps in the issue)

  1. **A real node, Jack's own.** `jack --invoke-tool sage_backlog` under a scratch
     `JACK_CONFIG_DIR` makes `sage_node::ensure()` start Jack's OWN node and attach to it (the
     proven path; the harness does not stand up a node itself, so it verifies the SHIPPED one).
  2. **A task really exists on that node.** A seed task is created through the NODE'S OWN API (see
     step 3 below) — never a process-local store.
  3. **Which write path created the task.** Jack has NO task-write route: `sage_task` fails loudly
     naming the missing write RPC (`crates/jack-beast/src/wire.rs`, `HttpSageTransport::call`). So
     the harness seeds the task through **the node's own auto-import** — a `pending-import.json`
     under Jack's SAGE data root, which the node signs and submits with its OWN key at startup
     (`cmd/sage-gui`, `autoImport`; `memory_type=task`, `task_status=planned`). This is the node's
     own API, not a second store. The path used is reported in the output either way.
  4. **The DELIVERED board is real, not `[]`.** After the seed, the model-received `sage_backlog`
     content must be the rendered STRING carrying the task — NOT the raw task array and NOT `[]`
     (the #191 delivery lie). Asserted on the delivered content, the same property `kanban-node`
     checks, now over a LIVE node.
  5. **The foreign-brain refusal is provable.** With Jack's own node ABSENT (no sentinel) and a
     FOREIGN listener answering on Jack's own port, `sage_backlog` must **REFUSE** (a loud error
     naming the foreign brain), never attach. A future change that silently attaches goes RED.

MODES

  check.py --self-test                       # pure; prove RED is reachable (no node, no network)
  check.py --e2e                             # the live driver (needs JACK_BIN / JACK_SAGE_BIN)
  check.py --assert-delivery FILE            # assert one captured `--invoke-tool` result
  check.py --assert-ownership FILE           # assert one captured result is the refusal

Env for `--e2e`: JACK_BIN (installed jack), JACK_SAGE_BIN (installed sage-gui; optional — the
bundle beside the binary is found via `find_bin`), JACK_E2E_TIMEOUT (default 90s).

The gate FAILS LOUDLY on a missing prerequisite (no binary, node did not answer, seed never
appeared) — a vacuous PASS is the defect this whole family of gates exists to deny.
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

# --- content-block vocabulary: MUST equal `turn.rs`'s `WIRE_BLOCK_TYPES` (#191) ------------------
# The same list `kanban-node/check.py` mirrors; parsed from the shipped source on every run so a
# hand-copied constant cannot rot (a comment asserting its own correctness is not a check).
CONTENT_BLOCK_TYPES = (
    "text",
    "image",
    "document",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
)

WIRE_SOURCE_REL = os.path.join("crates", "jack-cli", "src", "turn.rs")
_WIRE_CONST_RE = re.compile(
    r"pub\(crate\)\s+const\s+WIRE_BLOCK_TYPES\s*:\s*&\s*\[\s*&str\s*\]\s*=\s*&\s*\[(.*?)\]\s*;",
    re.DOTALL,
)

# Jack's own node REST address, mirrored from the shipped constant. `sage_node.rs` is the single
# source of the port; the harness must not invent its own (a wrong port would test a foreign node).
SAGE_NODE_SOURCE_REL = os.path.join("crates", "jack-cli", "src", "sage_node.rs")
_NODE_ADDR_RE = re.compile(r'const\s+JACK_NODE_ADDR\s*:\s*&str\s*=\s*"([^"]+)"\s*;')


def _repo_root():
    """The repo root, located relative to THIS file (never the caller's cwd)."""
    here = os.path.dirname(os.path.abspath(__file__))
    # <root>/conformance/gates/kanban-e2e/check.py -> three dirs up.
    return os.path.dirname(os.path.dirname(os.path.dirname(here)))


def _parse_string_const(source, rel, const_re, name):
    """Ordered string literals of a `const <name>: &str = "…";` in `source`.

    Strips comments first so a commented-out value cannot enter the comparison. Raises ValueError
    when the const is absent — a source we cannot parse must FAIL, never silently pass.
    """
    match = const_re.search(source)
    if not match:
        raise ValueError(f"{name} const not found in {rel} (pattern did not match)")
    body = re.sub(r"/\*.*?\*/", "", match.group(0), flags=re.DOTALL)
    body = re.sub(r"//[^\n]*", "", body)
    values = re.findall(r'"((?:[^"\\]|\\.)*)"', body)
    if not values:
        raise ValueError(f"{name} matched in {rel} but contained no string literal")
    return values


def wire_mirror_violation():
    """A violation string if the gate's list != `turn.rs`'s `WIRE_BLOCK_TYPES`, else None."""
    path = os.path.join(_repo_root(), WIRE_SOURCE_REL)
    try:
        with open(path, encoding="utf-8") as handle:
            source = handle.read()
    except OSError as err:
        return f"cannot read {WIRE_SOURCE_REL} to verify the #191 mirror: {err}"
    match = _WIRE_CONST_RE.search(source)
    if not match:
        return f"cannot parse WIRE_BLOCK_TYPES in {WIRE_SOURCE_REL} (const not found)"
    body = re.sub(r"/\*.*?\*/", "", match.group(1), flags=re.DOTALL)
    body = re.sub(r"//[^\n]*", "", body)
    parsed = re.findall(r'"((?:[^"\\]|\\.)*)"', body)
    if not parsed:
        return f"cannot parse WIRE_BLOCK_TYPES in {WIRE_SOURCE_REL} (no string literals)"
    if parsed != list(CONTENT_BLOCK_TYPES):
        return (
            f"DRIFT: {WIRE_SOURCE_REL} WIRE_BLOCK_TYPES = {parsed} != gate "
            f"CONTENT_BLOCK_TYPES = {list(CONTENT_BLOCK_TYPES)}"
        )
    return None


def jack_node_addr():
    """Jack's own node `HOST:PORT`, read from the shipped `sage_node.rs`. Raises on failure."""
    path = os.path.join(_repo_root(), SAGE_NODE_SOURCE_REL)
    with open(path, encoding="utf-8") as handle:
        source = handle.read()
    values = _parse_string_const(source, SAGE_NODE_SOURCE_REL, _NODE_ADDR_RE, "JACK_NODE_ADDR")
    return values[0]


# --- the delivery mapping (the #191 property, over a LIVE result) --------------------------------

def is_content_block(value):
    """One element is a content block iff it is an object with a recognised `type` (#191)."""
    return isinstance(value, dict) and value.get("type") in CONTENT_BLOCK_TYPES


def is_content_block_array(blocks):
    """A `data` list is wire-shaped only as a NON-EMPTY array of real content blocks (#191)."""
    return bool(blocks) and all(is_content_block(b) for b in blocks)


def delivered_content(result):
    """The `tool_result` content the MODEL receives (mirrors the FIXED `turn::route_read_payload`
    + `agent.rs:432`, #191).

    A `data` array wins as the model's content ONLY when it is a genuine non-empty array of content
    blocks; every other array (an empty `[]`, or `sage_backlog`'s task list) is NOT model content —
    the tool's rendered `content` string stays what the model gets.
    """
    if "model_content" in result:
        return result["model_content"]
    data = result.get("data")
    if isinstance(data, list) and is_content_block_array(data):
        return data
    return result.get("content")


def delivery_violations(result):
    """The #191 invariant, general to any tool: the model must receive the rendered string, never a
    bare non-block list. A real image `tool_result` array (#107) is legitimate and not flagged."""
    violations = []
    tool = result.get("tool", "?")
    status = result.get("status")
    received = delivered_content(result)
    if isinstance(received, list) and not is_content_block_array(received):
        shape = "an EMPTY list" if not received else f"{len(received)} raw item(s)"
        violations.append(
            f"{tool}: the MODEL receives {shape} as the tool_result content, not the tool's "
            f"rendered string — the #191 delivery lie"
        )
    if status == "ok" and isinstance(received, str) and not received.strip():
        violations.append(f"{tool}: the tool returned `ok` but delivered an EMPTY string")
    if status == "ok" and received is None:
        violations.append(f"{tool}: the tool returned `ok` but delivered no content at all")
    return violations


def board_violations(result, marker):
    """Step 4: the delivered board must be the REAL node board — `ok`, the marker task present, and
    the model receiving the rendered string (not the raw array)."""
    violations = delivery_violations(result)
    tool = result.get("tool", "?")
    if result.get("status") != "ok":
        violations.append(
            f"{tool}: the board read did not succeed (status={result.get('status')!r}): "
            f"{result.get('content')!r} — a board through Jack's own node must be readable"
        )
        return violations
    # The delivered content the model sees must carry the marker task.
    received = delivered_content(result)
    blob = json.dumps(received) if not isinstance(received, str) else received
    if marker not in blob:
        violations.append(
            f"{tool}: the seeded task {marker!r} is NOT in the delivered board — the model was "
            f"handed {blob!r}, not the real board"
        )
    # The node's own data must be a NON-EMPTY list (the raw board), independent of the string.
    data = result.get("data")
    if not isinstance(data, list) or not data:
        violations.append(
            f"{tool}: `data` is {data!r} — the real node board is not a non-empty task list "
            f"(the store lie or an unwired read)"
        )
    return violations


def ownership_violations(result, listener_desc):
    """Step 5: with a FOREIGN node on Jack's port and no sentinel, Jack must REFUSE, naming it."""
    violations = []
    status = result.get("status")
    content = result.get("content") or ""
    if status == "ok":
        violations.append(
            f"jack ATTACHED to {listener_desc} on its OWN port with no ownership sentinel — the "
            f"deliberate refusal was lost; a foreign brain would be read (state={status!r})"
        )
    elif not re.search(r"not\s+Jack'?s|foreign\s+brain", content, re.I):
        violations.append(
            f"jack refused the foreign node but did NOT name it as foreign: {content!r}"
        )
    return violations


# --- live driver --------------------------------------------------------------------------------

def _run_jack(jack_bin, tool, env, timeout=60):
    """Run `jack --invoke-tool <tool> --input {}` and parse the printed result JSON."""
    proc = subprocess.run(  # noqa: S603 - argv is fixed; the binary is the caller's own artifact
        [jack_bin, "--invoke-tool", tool, "--input", "{}"],
        env=env, capture_output=True, text=True, timeout=timeout,
    )
    out = proc.stdout.strip()
    if not out:
        raise RuntimeError(
            f"`jack --invoke-tool {tool}` produced no stdout (rc={proc.returncode}): "
            f"{proc.stderr.strip()[:400]}"
        )
    try:
        return json.loads(out.splitlines()[-1])
    except json.JSONDecodeError as err:
        raise RuntimeError(f"`jack --invoke-tool {tool}` stdout was not JSON: {err}: {out[:400]}")


def _foreign_listener(host, port):
    """Bind a bare TCP listener on Jack's own port — the 'foreign node' for the ownership control.

    Returns the listening socket; the caller closes it before starting the real node.
    """
    family = socket.AF_INET
    sock = socket.socket(family, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind((host, port))
    sock.listen(8)
    return sock


def e2e(jack_bin, sage_bin, timeout_s):
    """The five-step driver. Returns (ok, report_lines)."""
    report = []
    host, _, port = jack_node_addr().rpartition(":")
    port = int(port)
    root = tempfile.mkdtemp(prefix="jack-e2e-")

    def env_for(cfg_dir):
        env = dict(os.environ)
        env["JACK_CONFIG_DIR"] = cfg_dir
        env.setdefault("HOME", tempfile.gettempdir())
        if sage_bin:
            env["JACK_SAGE_BIN"] = sage_bin
        return env

    try:
        # ---- STEP 5 (run FIRST, before any node exists) — the foreign-brain refusal -------------
        cfg_foreign = os.path.join(root, "foreign")
        os.makedirs(os.path.join(cfg_foreign, "sage"), exist_ok=True)
        listener = _foreign_listener(host or "127.0.0.1", port)
        try:
            r = _run_jack(jack_bin, "sage_backlog", env_for(cfg_foreign), timeout=timeout_s)
        finally:
            listener.close()
        v = ownership_violations(r, f"a foreign listener on {host}:{port}")
        report.append(
            f"[step5] foreign node on {host}:{port}, no sentinel -> "
            f"{'REFUSED (ok)' if not v else 'ATTACHED (RED)'}"
        )
        if v:
            return False, report

        # ---- STEPS 2+3 — seed a task through the NODE'S OWN API ----------------------------------
        cfg = os.path.join(root, "node")
        sage_home = os.path.join(cfg, "sage")
        os.makedirs(sage_home, exist_ok=True)
        marker = "jack-e2e-probe-" + os.urandom(4).hex()
        # The node's own auto-import: it signs and submits each entry with its OWN key at startup
        # (cmd/sage-gui autoImport). `type:"task"` + the node's REST projection assign the task to
        # the submitting agent, which is the same key Jack reads with. This is the node's API.
        with open(os.path.join(sage_home, "pending-import.json"), "w", encoding="utf-8") as handle:
            json.dump(
                [{"content": f"[TASK] {marker}", "domain": "jack-e2e",
                  "type": "task", "confidence": 0.9}],
                handle,
            )
        report.append(
            "[step2/3] task seeded via the node's OWN auto-import "
            "(pending-import.json; Jack's sage_task write route is unimplemented and fails loudly)"
        )

        # ---- STEP 1 — Jack starts its OWN node and reads the board ------------------------------
        env = env_for(cfg)
        result = None
        deadline = time.time() + timeout_s
        while time.time() < deadline:
            try:
                result = _run_jack(jack_bin, "sage_backlog", env, timeout=timeout_s)
            except (RuntimeError, subprocess.TimeoutExpired) as err:
                report.append(f"[step1] board read error: {err}")
                result = None
                time.sleep(2)
                continue
            if result.get("status") == "ok" and marker in json.dumps(result.get("data")):
                break
            time.sleep(2)
        if result is None:
            report.append(f"[step1] Jack's node never answered on {host}:{port} — no board read")
            return False, report
        report.append(
            f"[step1/4] board read back THROUGH Jack's own node: "
            f"delivered content = {json.dumps(delivered_content(result))[:200]}"
        )

        # ---- STEP 4 — assert the delivered board -------------------------------------------------
        v = board_violations(result, marker)
        if v:
            report.extend(v)
            return False, report
        report.append("[step4] the DELIVERED board carries the seeded task and is the real list")
        return True, report
    finally:
        # Best-effort teardown: kill any node Jack started (its pid is in the sentinel).
        for cfg_dir in (os.path.join(root, "node"),):
            sentinel = os.path.join(cfg_dir, "sage", "jack-node.json")
            try:
                with open(sentinel, encoding="utf-8") as handle:
                    pid = json.load(handle).get("pid")
                if pid:
                    os.kill(int(pid), 15)
            except (OSError, ValueError, json.JSONDecodeError):
                pass
        shutil.rmtree(root, ignore_errors=True)


# --- self-test (plan §6.4.1): the red branches must be reachable --------------------------------

def _self_test():
    failed = False

    mirror = wire_mirror_violation()
    if mirror:
        failed = True
    print(f"[self-test] {'mirror: gate list == turn.rs WIRE_BLOCK_TYPES':54s} -> "
          f"{'RED' if mirror else 'GREEN':5s} (want GREEN){': ' + mirror if mirror else ''}")

    try:
        addr = jack_node_addr()
        addr_ok = bool(re.fullmatch(r"127\.0\.0\.1:\d+", addr))
    except (OSError, ValueError) as err:
        addr, addr_ok = str(err), False
    if not addr_ok:
        failed = True
    print(f"[self-test] {'JACK_NODE_ADDR mirrored from sage_node.rs':54s} -> "
          f"{'RED' if not addr_ok else 'GREEN':5s} (want GREEN) {addr}")

    marker = "jack-e2e-probe-abcd1234"
    task = {"memory_id": "t1", "content": f"[TASK] {marker}", "task_status": "planned"}
    empty_text = "SAGE board: no open tasks (only the calling agent's tasks are returned)"

    def case(label, violations, want_red):
        nonlocal failed
        got = bool(violations)
        ok = got == want_red
        if not ok:
            failed = True
        print(f"[self-test] {label:54s} -> {'RED' if got else 'GREEN':5s} "
              f"(want {'RED' if want_red else 'GREEN'}) {'ok' if ok else 'MISMATCH'}")

    # ---- step 4 (delivery) -------------------------------------------------------------------
    case("step4 honest: live node, marker in the string",
         board_violations({"tool": "sage_backlog", "status": "ok",
                           "content": f"SAGE board: 1 open task(s):\n- [planned] [TASK] {marker}",
                           "data": [task]}, marker), False)
    # The #191 lie, verbatim: the model receives `[]` (an empty board) while the node has a task.
    case("step4 #191 lie: model gets [] for a non-empty board",
         board_violations({"tool": "sage_backlog", "status": "ok", "content": empty_text,
                           "data": [task]}, marker), True)
    # The other #191 shape: the raw task list wins as the model content (a real transcript).
    case("step4 #191 lie: model gets the raw task array",
         delivery_violations({"tool": "sage_backlog", "status": "ok",
                              "model_content": [task]}), True)
    case("step4 store lie: ok but the marker task is absent",
         board_violations({"tool": "sage_backlog", "status": "ok", "content": empty_text,
                           "data": []}, marker), True)
    case("step4 vacuous: ok with empty string content",
         board_violations({"tool": "sage_backlog", "status": "ok", "content": "",
                           "data": [task]}, marker), True)
    case("step4 loud error when the node is absent",
         board_violations({"tool": "sage_backlog", "status": "error",
                           "content": "sage_backlog failed: SAGE node unavailable", "data": None},
                          marker), True)

    # ---- step 5 (ownership) ------------------------------------------------------------------
    case("step5 honest refusal names the foreign brain",
         ownership_violations({"tool": "sage_backlog", "status": "error",
                               "content": "a SAGE node is listening on Jack's address but it is "
                                          "not Jack's ... refusing to attach to a foreign brain"},
                              "foreign listener"), False)
    case("step5 RED: attached to a foreign node on Jack's port",
         ownership_violations({"tool": "sage_backlog", "status": "ok", "content": empty_text,
                               "data": []}, "foreign listener"), True)
    case("step5 RED: refused but did not name it foreign",
         ownership_violations({"tool": "sage_backlog", "status": "error",
                               "content": "connection refused"}, "foreign listener"), True)

    # ---- the general #191 property, on an arbitrary tool -------------------------------------
    case("general: list data delivers the string (not flagged)",
         delivery_violations({"tool": "todo", "status": "ok", "content": "todos: 2 open",
                              "data": [{"id": 1}, {"id": 2}]}), False)
    case("general #191: bare list as content is flagged",
         delivery_violations({"tool": "sage_backlog", "is_error": False,
                              "model_content": []}), True)

    if failed:
        print("[self-test] FAIL: a branch did not go RED/GREEN as required")
        return 1
    print("[self-test] PASS: step4 (delivery/store) and step5 (ownership) both go RED on a lie; "
          "the #191 mirror and JACK_NODE_ADDR match the shipped source")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Jack kanban end-to-end gate (#191)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--self-test", action="store_true", help="prove the checks distinguish")
    g.add_argument("--e2e", action="store_true", help="run the live driver")
    g.add_argument("--assert-delivery", metavar="FILE",
                   help="assert one captured `--invoke-tool` result keeps its string")
    g.add_argument("--assert-ownership", metavar="FILE",
                   help="assert one captured result is the foreign-brain refusal")
    ap.add_argument("--marker", default="jack-e2e-probe", help="task marker for --assert-delivery")
    args = ap.parse_args()

    if args.self_test:
        return _self_test()

    mirror = wire_mirror_violation()
    if mirror:
        print(f"FAIL: {mirror}")
        return 1

    if args.assert_delivery or args.assert_ownership:
        path = args.assert_delivery or args.assert_ownership
        try:
            result = json.load(open(path, encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as err:
            print(f"FAIL: cannot read {path}: {err}")
            return 1
        if args.assert_ownership:
            v = ownership_violations(result, "the captured foreign listener")
        else:
            v = delivery_violations(result)
        if v:
            print("FAIL:")
            for item in v:
                print(f"  {item}")
            return 1
        print(f"ok: {result.get('tool', '?')} passed")
        return 0

    # --e2e
    jack_bin = os.environ.get("JACK_BIN", "")
    sage_bin = os.environ.get("JACK_SAGE_BIN", "")
    if not jack_bin or not os.path.isfile(jack_bin):
        print(f"FAIL: JACK_BIN is not a file: {jack_bin!r} — the E2E runs against the release "
              f"artifact's installed binary")
        return 1
    timeout_s = int(os.environ.get("JACK_E2E_TIMEOUT", "90"))
    try:
        ok, report = e2e(jack_bin, sage_bin, timeout_s)
    except Exception as err:  # noqa: BLE001 - report any driver failure as a named RED
        print(f"FAIL: e2e driver error: {err}")
        return 1
    for line in report:
        print(line)
    if ok:
        print("PASS: a board read THROUGH Jack's own SAGE node delivered the REAL task list to the "
              "model (not []); the foreign-brain refusal is asserted (step 5)")
        return 0
    print("FAIL: the end-to-end board path did not hold (see the named reason above)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
