#!/usr/bin/env python3
"""Kanban END-TO-END gate (#191): read Jack's LOCAL task board, with the SAGE migration exercised.

WHY THIS EXISTS. `conformance/gates/kanban-node/` is UNIT-TESTED ONLY: it parses `turn.rs` and
proves the `WIRE_BLOCK_TYPES` mirror, and it applies the delivery mapping to a captured tool
result. #191 fixed the delivery; this gate stands the live path up on the shipped binary and
asserts on the bytes the model gets. **#436 re-based it:** tasks live in
`jack-tasks::LocalTaskStore`, so the board is local; the one-time SAGE migration is what imports an
old node board, and this gate exercises that import too.

WHAT IT PROVES (re-based by #436)

  1. **A real shipped binary, a scratch config home.** `jack --invoke-tool sage_backlog` runs the
     installed bundle under its own `JACK_CONFIG_DIR`, so the local store path is the real one.
  2. **The old board can still be imported.** A seed task is created through the NODE'S OWN API
     by the node's OWN client (`sage-gui seed`, `memory_type=task`) signed as the enrolled
     Companion — the identity the shipped binary boots with (#335) — and the first live session's
     one-time migration imports it into the local store.
  3. **Which write path created the SEED.** The step-4 READ assertion is kept independent of the
     write path: the seed enters through the migration, not through the write tool under test at
     step 6. The writer is the node's own CLI, never Jack's `sage_task` route.
  4. **The DELIVERED board is real, not `[]`.** After the import, the model-received `sage_backlog`
     content must be the rendered STRING carrying the task — NOT the raw task array and NOT `[]`
     (the #191 delivery lie). The migration read itself uses Jack's OWN live node (the ownership
     sentinel has a LIVE pid and its recorded address ANSWERS).
  5. **The board does NOT depend on the node (#436).** A fresh config home with only a DEAD-pid
     sentinel and a FOREIGN listener must still serve an honest EMPTY LOCAL board — never an
     error, never a foreign row. A board that still reads the node goes RED.
  6. **`sage_task` CREATE and ADVANCE are stored locally (#436).** `jack --invoke-tool sage_task`
     creates a task, advances it to `in_progress`, and a follow-up `sage_backlog` in a SEPARATE
     process must list it under the returned id at the advanced status — the persistence witness.

**No port is hardcoded or mirrored (#195).** The address a running node binds is chosen at START
time (`sage_node.rs`), and it is recorded in Jack's own **sentinel** `<config home>/sage/jack-node.json`
(`{"pid", "addr", "ports":{...}}`). This gate reads the address **from that sentinel at runtime** for
both the "the read came from Jack's OWN node" assertion (step 4) and the foreign-listener control
(step 5). A gate asserting a constant passes today and breaks the moment the host changes — which is
exactly what #195 was.

**The sentinel is read DURING the run (#218).** #218 stops the node — and removes the sentinel — when
the last attacher exits, so a post-exit read finds nothing and could no longer prove step 4. `jack` is
therefore run in the background and the sentinel polled while it is alive; the ownership predicate
(`jacks_node_violations`) is evaluated on that LIVE snapshot. A missing sentinel is still a RED, never
a vacuous pass — the poll simply never captures one.

MODES

  check.py --self-test                       # pure; prove RED is reachable (no node, no network)
  check.py --e2e                             # the live driver (needs JACK_BIN / JACK_SAGE_BIN)
  check.py --assert-delivery FILE            # assert one captured `--invoke-tool` result
  check.py --assert-ownership FILE           # assert one captured result is the refusal

Env for `--e2e`: JACK_BIN (installed jack), JACK_SAGE_BIN (installed sage-gui; optional — the
bundle beside the binary is found via `find_bin`), JACK_E2E_TIMEOUT (default 90s).

The gate FAILS LOUDLY (a non-zero exit with a NAMED reason) on a missing prerequisite — no binary,
`sage-gui` absent, the node never answering, the seed never appearing. It never skips to a green: a
silent skip reading as a pass would be a second #193 inside the gate meant to catch #193s.
"""
import argparse
import json
import os
import re
import shutil
import signal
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

# The owning sentinel, relative to the config home. `sage_node.rs`'s `sentinel()` = `<data root>/
# jack-node.json`; the data root is `<config home>/sage`. The gate reads the ADDRESS from here at
# runtime — never a mirrored constant (#195).
SENTINEL_REL = os.path.join("sage", "jack-node.json")

# The node's genesis-only first-party Companion bootstrap (#335). `sage_node::spawn_command` hands
# these to a genuinely FRESH node (`first_init`), enrolling Jack's companion key as an ACTIVE
# ORDINARY AGENT owning one home domain. Since #335 the gate starts the node itself (#218), so it
# must mirror them — including the genesis-only gate. A node without it is a Root-only chain no
# shipped binary creates.
#
# The bootstrap makes the chain app-v23 FROM GENESIS (`BootstrapAppV23Genesis{ActivateAtGenesis:
# true}`, `cmd/sage-gui/node.go`), and the Root principal is NOT an agent. The node's own
# `autoImport` signs its submissions with `cfg.AgentKey` = the genesis Root, so on a bootstrapped
# chain every submission is refused (403 "Active local agent required" on `/v1/embed`, "Root is not
# an agent" on `/v1/memory/submit`) and it writes a bare `Imported 0/1`. That is true on v11.23.23
# as well as v11.25.1 — the bootstrap itself activates app-v23, so the pin is not the variable.
# The seed is therefore submitted by the node's OWN CLI (`sage-gui seed`) signed with THIS companion
# key, the identity the shipped product actually writes with. The companion's home domain is the
# seed's domain, so the seed payload stays byte-identical.
#
# THAT IDENTITY IS ONLY WRITE-ADMITTED AFTER app-v24. On the genesis chain the node holds
# first-party companion writes fail-closed until the governed app-v24 upgrade activates, and
# rejects them in FinalizeBlock ("first-party companion memory writes require governed app-v24
# activation", job 164865). The gate therefore waits for the CHAIN to report app-v24 applied before
# seeding — see `_await_app_v24`; it never mistakes "the REST port answers" for "the Companion may
# write". The wait is on `sage-gui upgrade status` (the node's own supported client), not on
# `/ready`'s `vendored_agent`: that block exists only while the genesis-only bootstrap env is
# loaded, so a re-booted attempt reports a healthy `/ready` with no vendored block while the chain
# still refuses the write (job 165313, attempts 2-3).
COMPANION_KEY_REL = os.path.join("agents", "jack", "agent.key")
SEED_DOMAIN = "jack-e2e"

# `sage-gui seed` prints this even when every submission failed (it exits 0 either way), so the
# summary is the verdict — the same trap the old `import-done.txt` marker carried.
_SEED_DONE_RE = re.compile(r"Seeded (\d+)/(\d+) memories successfully\.")

# A failed seed's 4xx body can be long; print it bounded so the trace names the refusal without
# letting a 1 MB error body flood the job log (the client caps its own read at 1 MB).
_SEED_OUTPUT_MAX_LINES = 40

# A lock the previous attempt's node still held must be waited for, not raced (job 164472: attempt 2
# died `rc=73` ~0 ms after a "incomplete reap" reported a group member that was in fact a ZOMBIE —
# no lock — while the launch still raced the dying holder). Bounded, and only the RETRY pays it.
_LOCK_RELEASE_BUDGET_S = 20.0


def _repo_root():
    """The repo root, located relative to THIS file (never the caller's cwd)."""
    here = os.path.dirname(os.path.abspath(__file__))
    # <root>/conformance/gates/kanban-e2e/check.py -> three dirs up.
    return os.path.dirname(os.path.dirname(os.path.dirname(here)))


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


# --- the ownership sentinel (the source of truth for the node's address, #195) -------------------

def read_sentinel(cfg_dir):
    """Jack's own node sentinel `{"pid", "addr", "ports":{...}}`, or None if absent/unreadable.

    Mirrors `sage_node::sentinel_addr`: the ADDRESS is read from here at runtime, never a constant.
    """
    path = os.path.join(cfg_dir, SENTINEL_REL)
    try:
        with open(path, encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, json.JSONDecodeError):
        return None


def pid_alive(pid):
    """`sage_node::is_alive` — a pid with a live `/proc/<pid>` entry (Linux; the gate is CI-side)."""
    return isinstance(pid, int) and pid > 0 and os.path.exists(f"/proc/{pid}")


def addr_answers(hostport, timeout=0.5):
    """`sage_node::addr_answers` — is anything answering on `HOST:PORT`?"""
    if not hostport:
        return False
    host, _, port = hostport.rpartition(":")
    try:
        port = int(port)
    except ValueError:
        return False
    try:
        with socket.create_connection((host or "127.0.0.1", port), timeout=timeout):
            return True
    except OSError:
        return False


def jacks_node_violations(sentinel):
    """Step 4: the read must have come from **Jack's OWN** node — a sentinel whose pid is ALIVE and
    whose recorded address ANSWERS (`sage_node::node_is_jacks`). A bare "something answered" is the
    foreign-brain case; an e2e that would also pass against another project's node measures nothing.

    #218: this is evaluated on the sentinel observed **DURING** the run (see [`_run_jack_observing`]),
    not after exit — the node (and its sentinel) is torn down when jack exits, so a post-exit read
    would see nothing. Called with the live snapshot, the same predicate is the ownership proof.
    """
    if not sentinel:
        return [
            "no live ownership sentinel (sage/jack-node.json) was observed during the board read — "
            "the read did not come from a node Jack started (a foreign brain, or no node at all)"
        ]
    violations = []
    pid = sentinel.get("pid")
    addr = sentinel.get("addr")
    if not pid_alive(pid):
        violations.append(
            f"the sentinel's pid {pid!r} is not alive — the board was read from a node that is not "
            f"Jack's (or from no node)"
        )
    if not addr_answers(addr):
        violations.append(
            f"the sentinel's address {addr!r} does not answer — the read did not come from Jack's "
            f"live node"
        )
    return violations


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
    received = delivered_content(result)
    blob = received if isinstance(received, str) else json.dumps(received)
    if marker not in blob:
        violations.append(
            f"{tool}: the seeded task {marker!r} is NOT in the delivered board — the model was "
            f"handed {blob!r}, not the real board"
        )
    data = result.get("data")
    if not isinstance(data, list) or not data:
        violations.append(
            f"{tool}: `data` is {data!r} — the real node board is not a non-empty task list "
            f"(the store lie or an unwired read)"
        )
    return violations


def write_leg_violations(created, advanced, board, marker):
    """Step 6 (#436): the create/advance must have LANDED IN THE LOCAL STORE, not merely echoed.

    Each `--invoke-tool` call is a separate process, so a follow-up `sage_backlog` reading the task
    under the returned id at the advanced status is a PERSISTENCE witness. The board is now
    `jack-tasks::LocalTaskStore`, not the node (#436); the evidence is the same delivered string a
    user/model sees, not the write call's echo.
    """
    violations = []
    if not isinstance(created, dict) or created.get("status") != "ok":
        violations.append(f"step6 the create call did not succeed: {str(created)[:300]}")
        return violations
    created_data = created.get("data")
    if not isinstance(created_data, dict):
        violations.append(f"step6 create returned no data object: {str(created)[:300]}")
        return violations
    memory_id = created_data.get("memory_id")
    if not isinstance(memory_id, str) or not memory_id or memory_id == "?":
        violations.append(
            f"step6 create returned no usable task id: {json.dumps(created_data)[:300]}"
        )
        return violations
    if created_data.get("task_status") != "planned":
        violations.append(
            f"step6 create reported task_status={created_data.get('task_status')!r}, "
            "not 'planned' (a local create starts planned)"
        )
    if not isinstance(advanced, dict) or advanced.get("status") != "ok":
        violations.append(f"step6 the advance call did not succeed: {str(advanced)[:300]}")
        return violations
    if not isinstance(board, dict) or board.get("status") != "ok":
        violations.append(f"step6 the read-back did not succeed: {str(board)[:300]}")
        return violations
    delivered = board.get("content")
    want = f"- [in_progress] [TASK] {marker} ({memory_id})"
    if not isinstance(delivered, str) or want not in delivered:
        violations.append(
            f"step6 the node's board does not carry the task as advanced: wanted {want!r} in the "
            f"delivered board {delivered!r:.300}"
        )
    return violations


def ownership_violations(result, listener_desc):
    """The old step-5 refusal check (kept for the `--assert-ownership` mode).

    #436: the task board no longer reads the node, so the live step 5 uses
    [`local_board_violations`] instead. This function still grades a captured result that SHOULD
    be a refusal, on the surfaces that still depend on the node (recall / reflect / turn).
    """
    status = result.get("status")
    content = result.get("content") or ""
    if status == "ok":
        return [
            f"jack ATTACHED to {listener_desc} with no live ownership sentinel — the deliberate "
            f"refusal was lost; a foreign brain would be read (state={status!r})"
        ]
    if not re.search(r"not\s+Jack'?s|foreign\s+brain", content, re.I):
        return [f"jack refused the foreign node but did NOT name it as foreign: {content!r}"]
    return []


def local_board_violations(result):
    """Step 5 (#436): with only a FOREIGN node (dead sentinel) on Jack's recorded address, the task
    board must still be served from Jack's LOCAL store — an honest EMPTY board, `ok`, never a node
    read and never a failure.

    A board that errors, or that carries rows a foreign listener could have supplied, means the
    read still depends on the node — the property #436 removed for tasks.
    """
    violations = []
    if not isinstance(result, dict) or result.get("status") != "ok":
        violations.append(
            "step5 the local board must not depend on a node; got "
            f"{str(result)[:300]}"
        )
        return violations
    data = result.get("data")
    if not isinstance(data, list) or data:
        violations.append(
            f"step5 the fresh config's local board must be empty, got data={data!r}"
        )
    content = delivered_content(result)
    if not (isinstance(content, str) and content.startswith("Task board (local): no open tasks")):
        violations.append(
            f"step5 the delivered board is not the local empty board: {content!r}"
        )
    return violations


# --- live driver --------------------------------------------------------------------------------

def _run_jack(jack_bin, tool, env, timeout=60, input_json="{}"):
    """Run `jack --invoke-tool <tool> --input <input_json>` and parse the printed result JSON."""
    result, _snap = _run_jack_observing(
        jack_bin, tool, env, None, timeout=timeout, input_json=input_json
    )
    return result


def _run_jack_observing(jack_bin, tool, env, cfg_dir, timeout=60, input_json="{}"):
    """Run `jack --invoke-tool <tool>` and — WHILE it runs — snapshot Jack's ownership sentinel.

    #218 tears the node down (and removes the sentinel) when the last attacher exits, so a
    post-exit read of `sage/jack-node.json` sees NOTHING and can no longer prove the board came
    from Jack's own node. The sentinel is therefore observed **during** the run: jack is started in
    the background and the sentinel polled until it names a LIVE pid on an ANSWERING address
    (`jacks_node_violations` is evaluated at that instant, not later). Returns `(result_json,
    snapshot)` where `snapshot` is that live, answering sentinel — or `None` if none was ever seen
    while jack ran (a missing sentinel is a RED, never a vacuous pass).
    """
    # `--input` is the caller's own JSON text (a fixed argv element, never shell-interpolated).
    argv = [jack_bin, "--invoke-tool", tool, "--input", input_json]  # noqa: S603 - fixed argv
    snap = None
    with tempfile.TemporaryFile("w+") as out_fh, tempfile.TemporaryFile("w+") as err_fh:
        proc = subprocess.Popen(  # noqa: S603 - fixed argv; the binary is the caller's own artifact
            argv, env=env, stdout=out_fh, stderr=err_fh,
        )
        try:
            deadline = time.time() + timeout
            while proc.poll() is None and time.time() < deadline:
                if cfg_dir is not None and snap is None:
                    candidate = read_sentinel(cfg_dir)
                    # Live AT THIS INSTANT: the check must run here, while the pid is up, because
                    # #218 stops it on exit. A sentinel that only appears after exit is not proof.
                    if candidate and not jacks_node_violations(candidate):
                        snap = candidate
                time.sleep(0.05)
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        out_fh.seek(0)
        out = out_fh.read()
        err_fh.seek(0)
        errtext = err_fh.read()
    out = (out or "").strip()
    if not out:
        raise RuntimeError(
            f"`jack --invoke-tool {tool}` produced no stdout (rc={proc.returncode}): "
            f"{(errtext or '').strip()[:400]}"
        )
    try:
        return json.loads(out.splitlines()[-1]), snap
    except json.JSONDecodeError as err:
        raise RuntimeError(f"`jack --invoke-tool {tool}` stdout was not JSON: {err}: {out[:400]}")


def _free_port(host):
    """A currently-free TCP port on `host` (bind 0, read it back). No hardcoded number."""
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind((host, 0))
        return probe.getsockname()[1]


def _listening_port():
    """A port that ANSWERS right now (for a synthetic 'Jack's node') — opened and left listening."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    sock.listen(1)
    _listening_port._socks = getattr(_listening_port, "_socks", [])
    _listening_port._socks.append(sock)
    return sock.getsockname()[1]


def _foreign_listener(host, port):
    """Bind a bare TCP listener — the 'foreign node' for the ownership control."""
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind((host, port))
    sock.listen(8)
    return sock


def _stop_node(cfg_dir):
    """Best-effort: stop any node Jack started (pid in the sentinel) and wait for the port to free,
    so the ownership control can bind Jack's recorded address itself."""
    sentinel = read_sentinel(cfg_dir)
    if not sentinel:
        return
    pid = sentinel.get("pid")
    if pid_alive(pid):
        try:
            os.kill(pid, 15)
        except OSError:
            pass
    for _ in range(50):
        if not addr_answers(sentinel.get("addr")):
            return
        time.sleep(0.2)


def _proc_starttime(pid):
    """`sage_node::proc_starttime` — field 22 of `/proc/<pid>/stat`: token 19 after the LAST `)`
    (the parenthesised `comm` may itself contain spaces/parens). `None` when unreadable."""
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as handle:
            raw = handle.read()
    except OSError:
        return None
    after = raw.rsplit(")", 1)[-1]
    fields = after.split()
    if len(fields) < 20:
        return None
    try:
        return int(fields[19])
    except ValueError:
        return None


def _group_extinct(pgid):
    """True when the process group has NO members left (`killpg(pgid, 0)` answers ESRCH).

    The DIRECT child exiting is not this signal. A `sage-gui` manages its own children, and a member
    that outlives the leader keeps the `sage.instance.lock` flock held: the next attempt starts a
    fresh node on the same SAGE_HOME ~0 ms later and dies `rc=73` on that lock (job 68801). Waiting
    only on the direct child therefore spends the retry — the one thing that exists for the load
    case — on a state the stop was supposed to have cleared.
    """
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return True
    except OSError:
        return False  # EPERM/misc: the group may still exist; extinction is not proven
    return False


def _await_group_extinct(pgid, timeout):
    """Bounded poll for group extinction; SIGKILL the group once at the deadline, then poll again."""
    deadline = time.time() + timeout
    while time.time() < deadline:
        if _group_extinct(pgid):
            return True
        time.sleep(0.1)
    try:
        os.killpg(pgid, signal.SIGKILL)
    except ProcessLookupError:
        return True
    deadline = time.time() + timeout
    while time.time() < deadline:
        if _group_extinct(pgid):
            return True
        time.sleep(0.1)
    return False


def _stop_proc_group(proc, timeout=8):
    """Stop a node the gate started: SIGTERM its session/group, SIGKILL it if it lingers, and return
    only once the GROUP IS EXTINCT. Returns that post-condition (`False` = declared residual: the
    group outlived both signals, so the caller must not assume its lock was released).

    The pgid used here is `proc.pid`, not `os.getpgid(proc.pid)`. Every caller stops a child started
    with `start_new_session=True`, which makes it a session and group leader, so `pgid == sid ==
    pid`. Resolving the pgid lazily is what broke the leader-exited case: once the leader is reaped
    its pid no longer resolves, yet the kernel keeps the pgid valid for its surviving members — so
    they were unreachable and this function returned without signalling anything at all.
    """
    if proc is None:
        return True
    pgid = proc.pid
    # SIGTERM the GROUP even when the leader is already dead: that is the `:406` case, where the
    # old early return sent no signal at all and the survivors were never reached.
    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        return True
    try:
        proc.wait(timeout=timeout)  # returns at once if the leader has already exited
    except subprocess.TimeoutExpired:
        pass
    return _await_group_extinct(pgid, timeout)


# The node's instance flock, relative to the SAGE_HOME the gate exports to its children
# (`_start_primed_node`): the observed path in job 68801 was
# `/tmp/jack-e2e-18x5i1sk/node/sage/sage.instance.lock`.
LOCK_REL = "sage.instance.lock"


def _lock_ident(path):
    """`(major, minor, inode)` of the lock path NOW, or `None`.

    `/proc/locks` prints the device as `maj:min` in HEX and the inode in DECIMAL, while
    `os.stat().st_dev` is an opaque encoded int — so the identity is built from `os.major`/
    `os.minor`, never from `st_dev` directly (comparing those never matches, and every run would
    read "no row -> free").
    """
    try:
        info = os.stat(path)
    except OSError:
        return None
    return (os.major(info.st_dev), os.minor(info.st_dev), info.st_ino)


def _proc_locks_holders(ident):
    """`/proc/locks` rows for `ident` = `(major, minor, inode)` — ground truth, not an acquisition.

    WHY NOT ACQUIRE A LOCK. `flock(2)` and `fcntl(2)/F_SETLK` are DISJOINT lock spaces over the same
    inode, so a `flock` probe answers "free" on a file a POSIX lock holds — a permanent false green
    on exactly the escape class this witness exists for. `open()`'s creating a FRESH inode when the
    path was unlinked is the second one. Reading the kernel's own table has neither failure mode and
    names the holder's pid and primitive.

    Row format (`/proc/locks`): `<id>: <type: FLOCK|POSIX|OFDLCK> ADVISORY <mode> <pid>
    <maj>:<min>:<inode> <start> <end>` — major/minor in HEX, inode in DECIMAL (matches `st_ino`).
    Returns `(rows, None)` or `(None, why)` when the table cannot be read (non-Linux).
    """
    try:
        with open("/proc/locks", encoding="utf-8") as handle:
            raw = handle.read()
    except OSError as err:
        return None, f"/proc/locks unreadable: {err}"
    rows = []
    for line in raw.splitlines():
        fields = line.split()
        if len(fields) < 6:
            continue
        parts = fields[5].split(":")
        if len(parts) != 3:
            continue
        try:
            major, minor, inode = int(parts[0], 16), int(parts[1], 16), int(parts[2])
        except ValueError:
            continue
        if (major, minor, inode) == ident:
            rows.append({"type": fields[1], "pid": fields[4],
                         "dev_ino": (major, minor, inode)})
    return rows, None


def _describe_holder(row):
    """Name a `/proc/locks` holder. `OFDLCK` rows print pid `-1` (an open file description, not a
    process), so saying "pid -1" would send the next reader looking for a process that never
    existed."""
    if row["type"] == "OFDLCK":
        return "OFDLCK owner = file description (pid -1)"
    return f"{row['type']} held by pid {row['pid']}"


def _lock_control(path):
    """The node-UP half of the probe control: the CAPTURE, as a PAIR of the path and its row.

    Returns `(captured, line)`. `captured` is `{"dev_ino": (major, minor, inode), "row": row}` — the
    stat triple AND the row read at the moment the row is asserted present. A row-only capture has
    nothing to compare later; a path-only capture cannot see an unlinked inode. If the two disagree
    (the path was replaced between the two reads) the capture is NOT stored as a baseline: it is a
    setup error, and the stop-time verdict must read `unknown`, never `free`.

    The gate never OPENS the lock file: only `os.stat` here. An acquired lock would appear as a
    held row, and for `OFDLCK` the pid is `-1`, so pid-based self-exclusion is unavailable for
    exactly the class that has no pid.
    """
    stat_ident = _lock_ident(path)
    if stat_ident is None:
        return None, (f"lock probe control FAILED: no lock file at {path} while the node was up "
                      "-> the lock state reads UNKNOWN, never 'free'")
    rows, why = _proc_locks_holders(stat_ident)
    if rows is None:
        return None, f"lock probe control UNAVAILABLE: {why} -> the lock state reads UNKNOWN"
    if not rows:
        return None, (f"lock probe control FAILED: no /proc/locks row for {path} while the node "
                      "was up -> the lock state reads UNKNOWN, never 'free'")
    row = rows[0]
    if row["dev_ino"] != stat_ident:
        return None, (f"lock probe control SETUP ERROR: stat {stat_ident} != row {row['dev_ino']} "
                      "-> no baseline captured; the lock state reads UNKNOWN")
    return ({"dev_ino": stat_ident, "row": row},
            f"lock probe control: {_describe_holder(row)} for {path} while the node is up")


def _lock_diagnostic(path):
    """One REPORT-ONLY line about the lock path, for the stand-up that never answered.

    That path has no node-up moment to capture a baseline from, so `_lock_verdict` cannot speak
    there and nothing on it is asserted beyond group extinction. Without this line the incident
    that motivated the whole fix (job 68801) leaves the holder inferable only from the NEXT
    attempt's `rc=73`, so the trace names it instead: absent / present with no row / who holds it.
    """
    ident = _lock_ident(path)
    if ident is None:
        return f"lock {path}: absent at the failed stand-up"
    rows, why = _proc_locks_holders(ident)
    if rows is None:
        return f"lock {path}: present, holders unreadable ({why})"
    if not rows:
        return f"lock {path}: present, no /proc/locks row"
    return f"lock {path}: {_describe_holder(rows[0])} (diagnostic, not a verdict)"


def _lock_verdict(path, captured=None):
    """`(state, detail)` for the node's instance lock, in three states:

    - `held` — a `/proc/locks` row exists for the CAPTURED dev:ino: names the holder and primitive.
    - `free` — the path is still the captured inode AND has no row. Only this state is called free.
    - `unknown` — no capture, the path vanished, or its inode changed. Never "free": a descendant
      may have unlinked the path while holding the old inode, and a recreated path is a fresh inode.
      The comparison is against the CAPTURE, never a fresh stat: an inode recycled by an unrelated
      file can only produce a false free if it is re-matched, so a changed inode is `unknown`.

    `unknown` FAILS every "lock free" assertion — in the retry line, in cases (a), (b) and (c)
    alike. A verdict that says nothing must not green anything.
    """
    if captured is None:
        return "unknown", "no row was seen for the lock inode while the node was up"
    now = _lock_ident(path)
    if now is None:
        return "unknown", f"{path} vanished since its inode was captured"
    if now != captured["dev_ino"]:
        return "unknown", f"{path} inode {now} != captured {captured['dev_ino']}"
    rows, why = _proc_locks_holders(captured["dev_ino"])
    if rows is None:
        return "unknown", why or "no /proc/locks"
    if rows:
        return "held", _describe_holder(rows[0])
    return "free", "no /proc/locks row for the captured inode"


def _lock_state_now(path, absent_is_free=False):
    """`(state, detail)` for the lock path as it stands NOW, without a capture.

    `free` is only claimed when the path EXISTS and has NO `/proc/locks` row: a vanished path is
    `unknown` (a holder may have unlinked the inode while still owning it), never free. This is the
    state the retry acts on — unlike `_lock_verdict`, which compares against the node-up capture to
    diagnose an inode swap. `absent_is_free` is for the PRE-LAUNCH check only: a missing lock file
    cannot make the next `serve` exit `rc=73`, so refusing to launch on it would stall every first
    attempt for the whole budget.
    """
    ident = _lock_ident(path)
    if ident is None:
        if absent_is_free:
            return "free", "no lock file (nothing to hold it)"
        return "unknown", f"{path} is absent (a holder may have unlinked it)"
    rows, why = _proc_locks_holders(ident)
    if rows is None:
        return "unknown", why or "/proc/locks unreadable"
    if rows:
        return "held", _describe_holder(rows[0])
    return "free", "no /proc/locks row"


def _await_lock_free(path, timeout=_LOCK_RELEASE_BUDGET_S, absent_is_free=False):
    """Wait (bounded) until no process holds the node instance lock. Returns `(state, detail, waited)`.

    `held` at the deadline is a LOUD failure, never a licence to launch: a second `sage-gui serve`
    on the same SAGE_HOME exits `rc=73` on this flock, so launching early spends a retry on a race
    instead of on the load case the retry exists for. `unknown` is reported as such and also refuses
    to claim the lock was freed (the kernel table is the only ground truth the gate trusts).
    """
    started = time.time()
    while True:
        state, detail = _lock_state_now(path, absent_is_free)
        # Only `held` is worth waiting on. `unknown` cannot improve with time (an absent/unlinked
        # path or an unreadable table), so returning at once keeps the retry honest instead of
        # spending the budget on a verdict that will not change.
        if state != "held" or time.time() - started >= timeout:
            return state, detail, time.time() - started
        time.sleep(0.1)


def _reap_before_retry(proc, lock_path, captured=None, lock_wait=_LOCK_RELEASE_BUDGET_S):
    """Stop an attempt's process group before the next attempt and say what was actually reaped.

    The lines are deliberately DIFFERENT drift classes, because they need different fixes:
    a group that still has members is an INCOMPLETE reap; a group that is extinct while a
    `/proc/locks` row still exists is an ESCAPE — a member that called `setsid` left the group and
    a group kill cannot reach it, which is not a reap that ran late. `no pid reaped before retry`
    is the negative: nothing was left, so the positive line stays falsifiable.

    BOTH facts are always reported. A group member that keeps `killpg(pid, 0)` answering can be a
    ZOMBIE (its fds are gone, so it holds no lock), so returning early on "group not extinct" hid
    the only fact the retry cares about. And the retry WAITS for the lock (job 164472: a dying
    holder raced attempt 2 into `rc=73`).

    `captured` is the control's row while the node was UP. Without it the verdict is `unknown`,
    and the line says so rather than claiming a lock was freed.
    """
    if proc is None:
        return "no pid reaped before retry"
    pgid = proc.pid
    if _group_extinct(pgid):
        return "no pid reaped before retry"
    _stop_proc_group(proc)
    base = f"killed pid {proc.pid} (group {pgid}) before retry"
    parts = [base]
    group_gone = _group_extinct(pgid)
    if not group_gone:
        parts.append("the GROUP still has members (incomplete reap)")
    # Wait for the flock, not the group: a zombie member cannot hold it, and a live one must be
    # given the bounded chance to exit before the next launch.
    state, detail, waited = _await_lock_free(lock_path, lock_wait)
    verdict, vdetail = _lock_verdict(lock_path, captured)
    if state == "held" or verdict == "held":
        who = ("an ESCAPED holder (the group is extinct)" if group_gone
               else "a GROUP survivor (incomplete reap)")
        parts.append(f"{lock_path} is STILL HELD after {waited:.1f}s: "
                     f"{who} ({detail if state == 'held' else vdetail})")
    elif state == "free" and verdict == "free":
        parts.append(f"lock free after {waited:.1f}s (no /proc/locks row; inode matches the capture)")
    else:
        parts.append(f"lock state UNKNOWN after {waited:.1f}s: "
                     f"{detail if state != 'free' else vdetail} (not 'held' or 'free')")
    return ", ".join(parts)


# The stand-up budget is a FIXED constant, deliberately not env-tunable. A knob CI can widen to
# 600s converts tomorrow's red into a pass and hides exactly the regression this gate exists to
# catch. The failure message prints the effective budget, so a red always says which window it
# measured against. Retry is the fix for an intermittent slow start, not a longer window.
_STANDUP_BUDGET_S = 40

# The ANSWERING attempt of a retry gets a WIDER window than the 5 s arm this file keeps for a
# never-answering child (case (a) in `--self-test`): under a saturated runner the child can take
# seconds to start, and killing the attempt that was about to answer turns a correct retry path
# into a MISMATCH (job 66259, 2026-10-21). Still bounded, and only the failure path pays it.
_ANSWER_BUDGET_S = 30.0

# How long the chain may take to apply app-v24 after the node starts (job 164865, re-measured on
# job 165313). The runtime is fixed by SAGE's own design, not by runner speed:
#   * the personal-node ladder ticks every 30 s and proposes the next rung (app-v24)
#     (`personal-node upgrade ladder armed interval=30000`, `cmd/sage-gui/upgrade_watchdog.go`);
#   * activation is `propose_height + defaultUpgradeDelayBlocks`, and that floor is 200 blocks and
#     is NOT env/config overridable (`internal/abci/upgrade_delay_default.go`; only a
#     `v119testfixture` build tag lowers it, and this gate runs the SHIPPED bundle);
#   * an idle post-app-v12 chain mints no blocks, so the pump heartbeats one block per 5 s
#     (`defaultPumpInterval`, `cmd/sage-gui/upgrade_pump.go:37`) — 30 s + 200 × 5 s = 1030 s.
# 1200 s covers that worst case with ~3 minutes of margin. The budget is computed ONCE per run and
# shared across attempts (the chain persists), so retries cannot multiply it.
_APP_V24_BUDGET_S = 1200.0

# `sage-gui upgrade status` prints the chain's applied app version on this line
# (`runUpgradeStatus`, `cmd/sage-gui/upgrade.go`).
_CHAIN_APP_VERSION_RE = re.compile(r"Chain app version\s*:\s*(\d+)")
_PENDING_PLAN_RE = re.compile(r"Pending plan\s*:\s*(.+)")


def _last_log_line(path, limit=400):
    """The child's own last non-empty log line — the witness a failed stand-up reports.

    The stand-up used to send the child's stdout/stderr to DEVNULL, so "binary missing", "binary
    exited" and "never answered" all printed ONE sentence and the witness was deleted; a red could
    not say which had happened (job 64589). The child now logs into SAGE_HOME and this reads it.
    """
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            lines = [line.strip() for line in handle.read().splitlines() if line.strip()]
    except (OSError, TypeError):
        return ""
    return (lines[-1] if lines else "")[:limit]


def _seconds_since_last_line(path):
    """Seconds since the child last wrote to its capture; `None` when it never wrote or is gone."""
    try:
        return max(0.0, time.time() - os.path.getmtime(path))
    except (OSError, TypeError):
        return None


def _standup_failure(sage_bin, log_path, proc, started, budget):
    """A DISTINCT reason per failure mode: not-a-file / exited rc=N / no answer in Ns.

    Each arm carries its witness (the path, or the child's last log line). The timeout arm also
    carries the elapsed, the effective budget, `os.cpu_count()` and `os.getloadavg()` at the
    moment of failure — the three fields that turn "saturation" from an inference into a number
    on the next red.
    """
    if not sage_bin or not os.path.isfile(sage_bin):
        return f"not a file: {sage_bin}"
    if proc is not None and proc.poll() is not None:
        return f"exited rc={proc.returncode}: {_last_log_line(log_path) or '(no log output)'}"
    elapsed = time.time() - started
    try:
        load = tuple(round(value, 2) for value in os.getloadavg())
    except (AttributeError, OSError):  # getloadavg is Unix-only
        load = None
    # "Silent for N s" separates a WEDGED start from a SLOW one in a single read: the child wrote
    # `chain_id` and then nothing for the last ~27 s of its budget (job 68801), which a bare
    # elapsed cannot show. One mtime stat, no new state.
    silent = _seconds_since_last_line(log_path)
    silent_part = f", silent {silent:.0f}s" if silent is not None else ""
    return (f"no answer in {elapsed:.1f}s (budget {budget:g}s, nproc={os.cpu_count()}, "
            f"loadavg={load}{silent_part}): {_last_log_line(log_path) or '(no log output)'}")


def _captured_tail(log_path, lines=5):
    """The last few non-empty lines of a child capture — printed on a failed stand-up."""
    try:
        with open(log_path, encoding="utf-8", errors="replace") as handle:
            rows = [line.rstrip() for line in handle.read().splitlines() if line.strip()]
    except (OSError, TypeError):
        return "(capture unreadable)"
    return "\n".join(rows[-lines:]) if rows else "(no output captured)"


def _run_attempts(attempt_fn, attempts=3):
    """Drive the step-1 attempts, stopping at the first success.

    `attempt_fn(index)` returns `(ok, outcome, reason)`. A failed attempt's reason is recorded; a
    non-None `outcome` from a failed attempt is still returned so a bad board read is diagnosed
    specifically instead of collapsing into "could not stand up". Returns
    `(ok, last_outcome, failures)`.

    RE-PRIME, CONCRETELY. Each call must be a FRESH stand-up: `_start_primed_node` picks four new
    free ports, writes a new sentinel, launches a NEW `sage-gui serve` process (new pid) and opens
    a NEW capture file; the caller stops the previous attempt's process group first. Re-polling
    the child an earlier attempt started is NOT a retry — the (b) control in `--self-test` fails
    if attempt 3 is served by an earlier child.
    """
    failures = []
    last_outcome = None
    for index in range(attempts):
        ok, outcome, reason = attempt_fn(index)
        if outcome is not None:
            last_outcome = outcome
        if ok:
            return True, outcome, failures
        failures.append(f"attempt {index + 1}/{attempts}: {reason or 'unknown failure'}")
    return False, last_outcome, failures


def _start_primed_node(sage_bin, sage_home, timeout=_STANDUP_BUDGET_S):
    """Stand up the SHIPPED node (`sage-gui serve`) on freshly-chosen free ports and record Jack's
    ownership sentinel, mirroring `sage_node::spawn_and_wait`. Returns
    `(proc, sentinel, reason, capture)`; on failure `proc`/`sentinel` are `None` and `reason` is a
    DISTINCT, self-explaining sentence (`not a file: …` / `exited rc=N: …` / `no answer in Ns …`)
    naming the witness.

    The child's stdout+stderr go to a UNIQUE file under `sage_home` (`mkstemp`, one per attempt) —
    the only witness a crashed or wedged node leaves. `capture` is that path (`None` only when no
    child was launched); the caller prints its tail on failure.

    WHY THE GATE STARTS THE NODE (#218). A `jack` run now STOPS its node on exit (last attacher
    out), and the seed submit must happen while the node is up. A begin-and-immediately-read run
    would tear the node down before the seed landed — the pre-#218 gate only saw the seed because
    the node PERSISTED across its retry loop (retry 2 attached to the still-running node the first
    retry started). With teardown, every retry is a fresh node that dies too early, so the seed
    never lands (observed: 90s of an empty board).

    The gate therefore starts the node once, lets the node's own client seed the board, and lets
    `jack` ATTACH (the sentinel records a LIVE pid on an ANSWERING address, so `sage_node::ensure()`
    attaches rather than starts) and read the delivered bytes — the path under test (#191). Jack's
    own START path is covered by `ops/sage-url-ownership-gate.sh` CASE C.

    BEFORE LAUNCH, wait for a free instance lock: on a retry the previous node may still be dying,
    and a second `serve` on the same SAGE_HOME would exit `rc=73` instead of starting (job 164472).

    An ANSWERING REST port is deliberately the whole stand-up predicate here (the self-test's stub
    arms depend on that); write readiness of the enrolled Companion is a SEPARATE wait the seed
    step performs (`_seed_via_node` → `_await_app_v24`), because "the port answers" is
    not "the Companion may write" on a fresh app-v23 genesis (job 164865).
    """
    started = time.time()
    if not sage_bin or not os.path.isfile(sage_bin):
        return None, None, _standup_failure(sage_bin, None, None, started, timeout), None
    # Never launch into a lock the previous attempt's node still owns: `sage-gui serve` acquires the
    # flock NON-BLOCKING and exits `rc=73` when it is held. Waiting here is the retry's wait.
    lock_state, lock_detail, lock_waited = _await_lock_free(
        os.path.join(sage_home, LOCK_REL), _LOCK_RELEASE_BUDGET_S, absent_is_free=True
    )
    if lock_state == "held":
        return (None, None,
                f"the instance lock is STILL HELD after {lock_waited:.1f}s: {lock_detail} — "
                "another node owns the SAGE home; not launching", None)
    ports = {name: _free_port("127.0.0.1") for name in ("rest", "tls", "cmt_rpc", "cmt_p2p")}
    rest = f"127.0.0.1:{ports['rest']}"
    # Exactly the env `sage_node::spawn_command` hands the node (#147): the four isolation vars and,
    # on a genuinely FRESH home only, the first-party Companion bootstrap (#335), which enrols
    # Jack's companion key as an active ordinary agent owning one home domain. `first_init` is the
    # shipped predicate (`!config.yaml exists`), so a re-prime mirrors the binary: the persisted
    # genesis keeps the enrolment, and the node validates any re-sent manifest against it.
    env = dict(os.environ)
    env["SAGE_HOME"] = sage_home
    env["REST_ADDR"] = rest
    env["SAGE_TLS_ADDR"] = f"127.0.0.1:{ports['tls']}"
    env["SAGE_CMT_RPC_ADDR"] = f"tcp://127.0.0.1:{ports['cmt_rpc']}"
    env["SAGE_CMT_P2P_ADDR"] = f"tcp://127.0.0.1:{ports['cmt_p2p']}"
    env["SAGE_NO_BROWSER"] = "1"
    for name in ("SAGE_VENDORED_AGENT_KEY_FILE", "SAGE_VENDORED_AGENT_HOME_DOMAIN",
                 "SAGE_VENDORED_AGENT_CLEARANCE"):
        env.pop(name, None)
    if not os.path.exists(os.path.join(sage_home, "config.yaml")):
        env["SAGE_VENDORED_AGENT_KEY_FILE"] = os.path.join(sage_home, COMPANION_KEY_REL)
        env["SAGE_VENDORED_AGENT_HOME_DOMAIN"] = SEED_DOMAIN
        env["SAGE_VENDORED_AGENT_CLEARANCE"] = "1"
    # One UNIQUE capture per attempt: a fixed name would be truncated by the next attempt, so the
    # witness for attempt N could vanish before a human reads the red.
    fd, log_path = tempfile.mkstemp(prefix="sage-gui-", suffix=".log", dir=sage_home)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as log_fh:
            proc = subprocess.Popen(  # noqa: S603 - fixed argv; the binary is the caller's artifact
                [sage_bin, "serve"], env=env, start_new_session=True,
                stdin=subprocess.DEVNULL, stdout=log_fh, stderr=subprocess.STDOUT,
            )
    except OSError as err:
        return None, None, f"could not start: {err} (capture {log_path})", log_path
    sentinel = {
        "pid": proc.pid,
        "starttime": _proc_starttime(proc.pid),
        "addr": rest,
        "ports": ports,
        "attachers": [],
    }
    with open(os.path.join(sage_home, os.path.basename(SENTINEL_REL)), "w",
              encoding="utf-8") as handle:
        json.dump(sentinel, handle)
    deadline = started + timeout
    while time.time() < deadline:
        if proc.poll() is not None:
            # The LEADER exited on its own; its group may still have members holding the lock, so
            # this path must stop the group too — it used to return without signalling anything.
            # Measure the reason first: SIGTERM may add teardown noise to the capture.
            reason = _standup_failure(sage_bin, log_path, proc, started, timeout)
            _stop_proc_group(proc)
            return None, None, reason, log_path
        if addr_answers(rest):
            return proc, sentinel, "", log_path
        time.sleep(0.2)
    # Measure BEFORE stopping: the reason reports the window the gate actually waited, and the
    # child's last line as it stood at the deadline (SIGTERM may add teardown noise).
    reason = _standup_failure(sage_bin, log_path, proc, started, timeout)
    _stop_proc_group(proc)
    return None, None, reason, log_path


def _chain_app_version(sage_bin, rpc, client_home):
    """`(version, detail)` from the node's own `sage-gui upgrade status --rpc <rpc>`.

    `upgrade status` is a read-only ABCI query (`/upgrade/governance-status`,
    `cmd/sage-gui/upgrade.go:244`), i.e. the node's SUPPORTED client surface: it needs no instance
    lock (only `serve` acquires it, `cmd/sage-gui/main.go`) and no config (`runUpgradeStatus` never
    calls LoadConfig). `client_home` is scratch, so the node's own home is never touched. `rpc` must
    be an `http://` URL: the client builds it with string concatenation and Go's http client has no
    `tcp` scheme (`readABCIQueryValue`, `cmd/sage-gui/upgrade_lineage.go:541`).
    """
    env = {
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", tempfile.gettempdir()),
        "SAGE_HOME": client_home,
    }
    try:
        done = subprocess.run(  # noqa: S603 - fixed argv; the binary is the caller's artifact
            [sage_bin, "upgrade", "status", "--rpc", rpc],
            env=env, capture_output=True, text=True, timeout=20, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as err:
        return None, f"`upgrade status` could not run: {err}"
    output = (done.stdout or "") + (done.stderr or "")
    match = _CHAIN_APP_VERSION_RE.search(output)
    if not match:
        last = output.strip().splitlines()[-1] if output.strip() else "no output"
        return None, f"`upgrade status` printed no chain app version ({last})"
    plan = _PENDING_PLAN_RE.search(output)
    return int(match.group(1)), (f" ({plan.group(1).strip()})" if plan else "")


def _await_app_v24(sage_bin, rpc, client_home, proc=None, deadline=None):
    """Wait until the CHAIN reports app-v24 applied — the condition FinalizeBlock enforces.

    WHY THIS WAIT EXISTS (job 164865, re-measured job 165313). A genuinely fresh SAGE home boots the
    chain at app-v23 FROM GENESIS with the Companion enrolled (`SAGE_VENDORED_AGENT_*`, #335).
    `requireAppV24ForDirectGenesisCompanion` (`internal/abci/appv24_memory_lifecycle.go:135-152`)
    rejects EVERY `/v1/memory/submit` signed as that companion until app-v24 is applied, and
    `sage-gui seed` honestly reports `Seeded 0/1`. The predicate is `IsAppV24ActiveForNextTx()` =
    `Height+1 > appliedHeight`, driven only by an APPLIED app-v24 UpgradePlan
    (`refreshAppV24Fork`, same file) — so the chain's own app version is the authoritative witness.

    NOT `/ready`'s `vendored_agent` (job 165313): that block is populated only when
    `cfg.VendoredAgentBootstrap != nil` (`cmd/sage-gui/node.go:917`), which on a re-boot is nil
    because the bootstrap env is genesis-only (`first_init`). A retry therefore answered `/ready`
    200 with NO vendored block while the chain still refused the write, and the old
    `required == false ⇒ admitted` shortcut seeded straight into the refusal (attempts 2-3).

    ONE deadline per run (the chain persists across attempts) so retries cannot multiply the
    budget. A node that never activates still fails, naming the last version and pending plan it
    saw. Returns `(active, reason)`.
    """
    seen = "no `upgrade status` answer yet"
    while time.time() < deadline:
        if proc is not None and proc.poll() is not None:
            return False, (f"the node exited rc={proc.returncode} before app-v24 activated "
                           f"(last: {seen})")
        version, detail = _chain_app_version(sage_bin, rpc, client_home)
        if version is not None:
            if version >= 24:
                return True, ""
            seen = f"chain at app-v{version}{detail}"
        else:
            seen = detail
        time.sleep(5.0)
    return False, (f"app-v24 did not activate within the {_APP_V24_BUDGET_S:g}s budget "
                   f"(last: {seen}) — the personal-node ladder needs its 30 s propose tick plus "
                   "200 blocks, and an idle chain mints one block per 5 s heartbeat")


def _seed_verdict(text):
    """`(landed, detail)` from `sage-gui seed`'s own summary line.

    `runSeed` exits 0 even when every submission failed (it prints `[n/N] FAIL:` and continues), so
    the summary line is the only verdict. A bare exit-status check would report a refused seed as
    landed — the same trap the old `Imported <ok>/<total>` marker carried (#191/#193).
    """
    match = _SEED_DONE_RE.search(text or "")
    if not match:
        return False, "the seed command printed no 'Seeded N/M memories successfully.' summary"
    landed, total = int(match.group(1)), int(match.group(2))
    if total > 0 and landed == total:
        return True, match.group(0)
    return False, f"the node rejected the seed ({match.group(0)})"


def _seed_via_node(sage_bin, root, sage_home, rest, marker, index, rpc, deadline, proc=None):
    """Seed the board through the node's OWN client, signed as the enrolled Companion.

    The node's `autoImport` signs submissions with the genesis Root, which app-v23 refuses (see the
    COMPANION_KEY_REL note), so it can only ever write `Imported 0/1` on a bootstrapped chain.
    `sage-gui seed` is a separate client invocation — NOT Jack's `sage_task` route — given its own
    scratch `SAGE_HOME` whose config names the companion key the node enrolled at genesis. Returns
    `(landed, detail, output)`; the node's home is never mutated.

    BEFORE SUBMITTING, wait for the CHAIN to report app-v24 applied (`_await_app_v24`, job 164865 /
    165313). On a fresh app-v23 genesis the node rejects every first-party companion write until
    the upgrade activates, so seeding the instant the REST port answers can only produce
    `Seeded 0/1` — a startup STATE, not a refusal. The deadline is computed once per run and shared
    across attempts: the chain persists, so a retry continues the same climb.
    """
    status_home = os.path.join(root, f"status-client-{index}")
    os.makedirs(status_home, exist_ok=True)
    active, why = _await_app_v24(sage_bin, rpc, status_home, proc=proc, deadline=deadline)
    if not active:
        return False, why, ""
    seed_path = os.path.join(root, f"seed-{index}.json")
    with open(seed_path, "w", encoding="utf-8") as handle:
        json.dump(
            [{"content": f"[TASK] {marker}", "domain": SEED_DOMAIN,
              "type": "task", "confidence": 0.9}],
            handle,
        )
    client_home = os.path.join(root, f"seed-client-{index}")
    os.makedirs(client_home, exist_ok=True)
    with open(os.path.join(client_home, "config.yaml"), "w", encoding="utf-8") as handle:
        handle.write(
            f"agent_key_file: {os.path.join(sage_home, COMPANION_KEY_REL)}\n"
            f"data_dir: {os.path.join(client_home, 'data')}\n"
            f"rest_addr: {rest}\n"
        )
    # A MINIMAL env: the seed client must not inherit the node's SAGE_HOME/REST_ADDR or the
    # genesis-only bootstrap vars (those would make `validate()` demand a node config it is not).
    env = {
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "HOME": os.environ.get("HOME", tempfile.gettempdir()),
        "SAGE_HOME": client_home,
        "SAGE_API_URL": f"http://{rest}",
    }
    try:
        done = subprocess.run(  # noqa: S603 - fixed argv; the binary is the caller's artifact
            [sage_bin, "seed", seed_path, "--domain", SEED_DOMAIN],
            env=env, capture_output=True, text=True, timeout=60, check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as err:
        return False, f"could not run the seed command: {err}", ""
    output = (done.stdout or "") + (done.stderr or "")
    landed, verdict = _seed_verdict(output)
    return landed, verdict, output


def e2e(jack_bin, sage_bin, timeout_s):
    """The five-step driver. Returns (ok, report_lines)."""
    report = []
    root = tempfile.mkdtemp(prefix="jack-e2e-")

    def env_for(cfg_dir):
        env = dict(os.environ)
        env["JACK_CONFIG_DIR"] = cfg_dir
        env.setdefault("HOME", tempfile.gettempdir())
        if sage_bin:
            env["JACK_SAGE_BIN"] = sage_bin
        return env

    try:
        cfg = os.path.join(root, "node")
        sage_home = os.path.join(cfg, "sage")
        os.makedirs(sage_home, exist_ok=True)
        marker = "jack-e2e-probe-" + os.urandom(4).hex()

        # ---- STEPS 2+3 — seed a task through the NODE'S OWN API ----------------------------------
        # The node's own client (`sage-gui seed`) signs and submits each entry as the enrolled
        # Companion — the identity the shipped binary boots with (#335) and the only one app-v23
        # admits. `type:"task"` + the node's REST projection assign the task to the submitting
        # agent, which is the same identity Jack reads with. This is the node's API, never Jack's
        # `sage_task` route.
        report.append(
            "[step2/3] task seeded via the node's OWN client (`sage-gui seed`, signed as the "
            "enrolled Companion; this gate does not exercise Jack's sage_task write route)"
        )

        # ---- STEP 1 — a board read THROUGH Jack's own node --------------------------------------
        # #218: `jack` STOPS its node on last detach, so a jack-started node lives too briefly for
        # the seed submit to land (see `_start_primed_node`). The gate stands the SHIPPED node up,
        # seeds its board through the node's own client, then lets `jack` ATTACH to that live node
        # and read it — the delivered-bytes path under test (#191). Up to three attempts, each a
        # FRESH child on the SAME persisted SAGE home.
        env = env_for(cfg)
        # What the previous attempt's stop actually reaped. Printed at the TOP of the next attempt
        # (`before retry` only means something where a retry follows), and it separates a reap that
        # worked from a group that was already empty (68801: attempt 2 died `rc=73` on a lock the
        # previous stop never freed).
        reap_line = ["no pid reaped before retry"]

        def attempt(index):
            """One attempt: stand up a FRESH child, seed its board, then read it back.

            RE-PRIME means a fresh install/launch, not another poll: `_start_primed_node` chooses
            new free ports, writes a new sentinel, launches a NEW process (new pid) and opens a NEW
            capture file. The previous attempt's process group is stopped (below, or in the
            failure branch) before the next call, and the launch waits for the lock it held.
            """
            if index:
                report.append(f"[step1] {reap_line[0]}")
            # #436: the one-time migration marker and local store are per-attempt state. Rotate
            # them before the read so a retry re-runs the migration against the node board; a
            # marker from a failed attempt would otherwise make the next read stale.
            shutil.rmtree(os.path.join(cfg, "tasks"), ignore_errors=True)
            prime, _primed, standup_why, capture = _start_primed_node(sage_bin, sage_home)
            if prime is None:
                # RETRY the stand-up exactly like the seed step: an intermittent slow start
                # (job 64589) must not fail the gate on its first miss. The reason is distinct
                # per failure mode, and the child's capture is the witness DEVNULL used to throw
                # away.
                report.append(
                    f"[step1] stand-up attempt {index + 1}/3 failed: {standup_why}"
                )
                if capture:
                    report.append(
                        f"[step1] child capture {capture} (tail): {_captured_tail(capture)}")
                report.append(
                    f"[step1] {_lock_diagnostic(os.path.join(sage_home, LOCK_REL))}")
                reap_line[0] = "no pid reaped before retry"  # the stand-up stopped its own group
                _stop_node(cfg)
                return False, None, standup_why
            # The node-UP half of the probe control: a /proc/locks row for its lock inode while it
            # is alive. That row is the captured baseline the stop-time verdict compares against —
            # without it, "no row now" could mean a freed lock OR an unlinked inode, and the line
            # would say UNKNOWN rather than free. The row's type token is the only ground truth on
            # which primitive the SHIPPED node picks.
            lock_path = os.path.join(sage_home, LOCK_REL)
            captured, control_line = _lock_control(lock_path)
            report.append(f"[step1] {control_line}")
            try:
                landed, why, seed_out = _seed_via_node(
                    sage_bin, root, sage_home, _primed["addr"], marker, index,
                    f"http://127.0.0.1:{_primed['ports']['cmt_rpc']}", app_v24_deadline,
                    proc=prime)
                if not landed:
                    report.append(
                        f"[step1] the seed did not land (attempt {index + 1}/3): {why} — the "
                        "E2E cannot run; refusing to pass"
                    )
                    # Print the seed client's transcript IN FULL (bounded). The node's own
                    # rejection reason is the 4xx body the client echoes, and that body is
                    # often MULTI-LINE: a last-3 tail can print only blank lines and hide the
                    # line that names the refusal (job 164865: two blank lines + the summary).
                    lines = seed_out.strip().splitlines()
                    for line in lines[:_SEED_OUTPUT_MAX_LINES]:
                        report.append(f"[step1]   seed output: {line}")
                    if len(lines) > _SEED_OUTPUT_MAX_LINES:
                        report.append(
                            f"[step1]   seed output: … {len(lines) - _SEED_OUTPUT_MAX_LINES} "
                            "more line(s) truncated")
                    # The node's own log is the OTHER witness: it records the refusal from the
                    # server side (identity, signature, domain policy, judge) rather than through
                    # the client's rendering, so the two together name the class.
                    if capture:
                        report.append(
                            f"[step1] node capture {capture} (tail): "
                            f"{_captured_tail(capture, lines=20)}")
                    return False, None, f"the seed did not land: {why}"
                try:
                    result, sentinel = _run_jack_observing(
                        jack_bin, "sage_backlog", env, cfg, timeout=timeout_s
                    )
                except (RuntimeError, subprocess.TimeoutExpired) as err:
                    report.append(f"[step1] board read error: {err}")
                    return False, None, f"board read error: {err}"
                if result.get("status") == "ok" and marker in json.dumps(result.get("data")):
                    return True, (result, sentinel), None
                report.append(
                    f"[step1] attempt {index + 1}/3 read the board but did not carry the seed "
                    f"(status={result.get('status')!r})")
                return False, (result, sentinel), "the board did not carry the seeded task"
            finally:
                # `jack` stops the node it attached to on exit; this covers a run that did not, and
                # frees the four ports so the next attempt (or step 5) can bind them. Returns the
                # post-condition, not just "signalled": a group member that outlives the leader
                # keeps `sage.instance.lock` and the retry dies `rc=73` on it (job 68801).
                reap_line[0] = _reap_before_retry(prime, lock_path, captured)
                _stop_node(cfg)

        # ONE app-v24 deadline for the whole run: every attempt re-uses the SAME persisted chain, so
        # the climb continues across retries and the budget must not restart with each attempt.
        app_v24_deadline = time.time() + _APP_V24_BUDGET_S
        ok, outcome, failures = _run_attempts(attempt, attempts=3)
        result, sentinel = outcome if outcome is not None else (None, None)
        if not ok and result is None:
            report.append(
                "[step1] no attempt produced the seeded board in 3 tries — the E2E cannot run; "
                "refusing to pass"
            )
            report.extend(f"[step1]   {failure}" for failure in failures)
            return False, report
        if not ok:
            report.append(
                "[step1] no attempt produced a clean board read; the last result is reported "
                "against below for the specific violation"
            )
        report.append(
            f"[step1/4] board read back THROUGH Jack's own node: "
            f"delivered content = {json.dumps(delivered_content(result))[:200]}"
        )

        # ---- STEP 4 — the delivered board AND that it came from Jack's OWN node -----------------
        # `sentinel` is the snapshot taken DURING the run above (#218): the node is torn down at
        # exit, so a post-exit read would find none and could not prove the read came from Jack.
        # Ownership was proven live AT CAPTURE TIME (#218): `sentinel` is non-None only when
        # `jacks_node_violations` held while the node was up. Re-running the predicate here would
        # re-probe `pid_alive`/`addr_answers` AFTER jack exited — the node is torn down on last
        # detach, so the pid reads dead and the gate falsely reds. The snapshot IS the verdict.
        ownership = [] if sentinel is not None else jacks_node_violations(None)
        v = board_violations(result, marker) + ownership
        report.append(
            f"[step4] ownership: sentinel(during run)={json.dumps(sentinel)} -> "
            f"{'Jack`s own node (ok)' if sentinel is not None else 'NOT Jacks (RED)'}"
        )
        if v:
            report.extend(v)
            return False, report
        report.append("[step4] the DELIVERED board carries the seeded task and is the real list")

        # ---- STEP 5 — the board does NOT depend on the node (#436) ------------------------------
        # Jack's node is stopped; a FRESH config home (no LIVE-pid sentinel) records the SAME address
        # in its own sentinel, and a FOREIGN listener answers there. The board read must still be an
        # honest EMPTY local board: a read through a foreign brain would be the wrong-store defect.
        _stop_node(cfg)
        cfg_foreign = os.path.join(root, "foreign")
        os.makedirs(os.path.join(cfg_foreign, "sage"), exist_ok=True)
        # A sentinel naming a DEAD pid at Jack's recorded address — the source of truth for the port
        # (never a constant).
        foreign_addr = sentinel.get("addr") if sentinel and sentinel.get("addr") \
            else f"127.0.0.1:{_free_port('127.0.0.1')}"
        with open(os.path.join(cfg_foreign, SENTINEL_REL), "w", encoding="utf-8") as handle:
            json.dump({"pid": 999_999_999, "addr": foreign_addr}, handle)
        fhost, _, fport = foreign_addr.rpartition(":")
        # #218: `jack` already stopped the node it attached to, and removed the sentinel, so
        # `_stop_node` above was a no-op — wait for the recorded port to stop answering before we
        # bind it ourselves (SO_REUSEADDR does not cover a port a live process still holds).
        for _ in range(50):
            if not addr_answers(foreign_addr):
                break
            time.sleep(0.2)
        listener = _foreign_listener(fhost or "127.0.0.1", int(fport))
        try:
            r = _run_jack(jack_bin, "sage_backlog", env_for(cfg_foreign), timeout=timeout_s)
        finally:
            listener.close()
        v = local_board_violations(r)
        report.append(
            f"[step5] foreign node on {foreign_addr} (sentinel pid dead) -> "
            f"{'local empty board (ok)' if not v else 'the board depended on the node (RED)'}"
        )
        if v:
            report.extend(v)
            return False, report

        # ---- STEP 6 — sage_task CREATE and ADVANCE land in the LOCAL store (#436) ----------------
        # The acceptance is a real Jack session creating AND advancing a board task on the installed
        # bundle. Each call is its own process, so the read-back below is a PERSISTENCE witness: a
        # later process still lists what the writer stored in `<config-home>/tasks/local-tasks.json`.
        # The step-4 seed enters through the ONE-TIME SAGE migration (a board the node's own
        # client seeded), which is why the read still exercises the legacy import too.
        write_marker = "jack-e2e-write-" + os.urandom(4).hex()
        created = advanced = board = None
        try:
            created = _run_jack(
                jack_bin, "sage_task", env, timeout=timeout_s,
                input_json=json.dumps(
                    {"content": f"[TASK] {write_marker}", "domain": "jack-e2e"}
                ),
            )
            created_data = created.get("data") if isinstance(created, dict) else None
            memory_id = created_data.get("memory_id") if isinstance(created_data, dict) else None
            if isinstance(memory_id, str) and memory_id:
                advanced = _run_jack(
                    jack_bin, "sage_task", env, timeout=timeout_s,
                    input_json=json.dumps({"memory_id": memory_id, "status": "in_progress"}),
                )
            board = _run_jack(jack_bin, "sage_backlog", env, timeout=timeout_s)
        except (RuntimeError, subprocess.TimeoutExpired) as err:
            report.append(f"[step6] write leg error: {err}")
            return False, report
        advance_desc = advanced.get("content") if isinstance(advanced, dict) else advanced
        report.append(
            f"[step6] sage_task create -> {str(created.get('content'))[:160]!r}; "
            f"advance -> {str(advance_desc)[:160]!r}"
        )
        v = write_leg_violations(created, advanced, board, write_marker)
        if v:
            report.extend(v)
            return False, report
        report.append(
            "[step6] the local board carries the created task at `in_progress` under the id the "
            "create returned — create AND advance are stored, not echoed"
        )
        return True, report
    finally:
        _stop_node(os.path.join(root, "node"))
        shutil.rmtree(root, ignore_errors=True)


# --- self-test (plan §6.4.1): the red branches must be reachable --------------------------------

def _self_test():
    failed = False

    mirror = wire_mirror_violation()
    if mirror:
        failed = True
    print(f"[self-test] {'mirror: gate list == turn.rs WIRE_BLOCK_TYPES':54s} -> "
          f"{'RED' if mirror else 'GREEN':5s} (want GREEN){': ' + mirror if mirror else ''}")

    def case(label, violations, want_red):
        nonlocal failed
        got = bool(violations)
        ok = got == want_red
        if not ok:
            failed = True
        print(f"[self-test] {label:54s} -> {'RED' if got else 'GREEN':5s} "
              f"(want {'RED' if want_red else 'GREEN'}) {'ok' if ok else 'MISMATCH'}")

    marker = "jack-e2e-probe-abcd1234"
    task = {"memory_id": "t1", "content": f"[TASK] {marker}", "task_status": "planned"}
    empty_text = "Task board (local): no open tasks (Jack keeps its tasks in its own store)"
    good_sentinel = {"pid": os.getpid(), "addr": f"127.0.0.1:{_listening_port()}"}

    # ---- step 4 (delivery) -------------------------------------------------------------------
    case("step4 honest: live node, marker in the string",
         board_violations({"tool": "sage_backlog", "status": "ok",
                           "content": f"Task board (local): 1 open task(s):\n- [planned] [TASK] {marker}",
                           "data": [task]}, marker), False)
    case("step4 #191 lie: model gets [] for a non-empty board",
         board_violations({"tool": "sage_backlog", "status": "ok", "content": empty_text,
                           "data": [task]}, marker), True)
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

    # ---- step 4 (ownership: the read came from Jack's OWN node) ------------------------------
    case("step4 ownership: live sentinel pid + live port = Jack's",
         jacks_node_violations(good_sentinel), False)
    case("step4 ownership: a foreign reader (no sentinel) is RED",
         jacks_node_violations(None), True)
    case("step4 ownership: sentinel pid dead is RED",
         jacks_node_violations({"pid": 999_999_999, "addr": good_sentinel["addr"]}), True)
    case("step4 ownership: sentinel addr does not answer is RED",
         jacks_node_violations({"pid": os.getpid(), "addr": "127.0.0.1:1"}), True)

    # ---- step 5 (#436: the board never depends on the node) ----------------------------------
    local_empty = ("Task board (local): no open tasks (Jack keeps its tasks in its own store)")
    case("step5 honest: foreign node present, empty LOCAL board",
         local_board_violations({"tool": "sage_backlog", "status": "ok",
                                 "content": local_empty, "data": []}), False)
    case("step5 RED: the board read failed (it depended on the node)",
         local_board_violations({"tool": "sage_backlog", "status": "error",
                                 "content": "sage_backlog failed: SAGE node unavailable",
                                 "data": None}), True)
    case("step5 RED: a foreign node's rows leaked into the board",
         local_board_violations({"tool": "sage_backlog", "status": "ok",
                                 "content": f"Task board (local): 1 open task(s):\n"
                                            f"- [planned] foreign (t1)",
                                 "data": [task]}), True)
    case("step5 RED: ok but not the local board text",
         local_board_violations({"tool": "sage_backlog", "status": "ok",
                                 "content": "SAGE board: 1 open task(s)", "data": []}), True)

    # ---- step 6 (#382: create + advance are STORED, not echoed) ------------------------------
    wmarker = "jack-e2e-write-abcd1234"
    created_ok = {"tool": "sage_task", "status": "ok", "content": "SAGE task t-9: planned",
                  "data": {"memory_id": "t-9", "task_status": "planned"}}
    advanced_ok = {"tool": "sage_task", "status": "ok", "content": "SAGE task t-9: in_progress",
                   "data": {"memory_id": "t-9", "task_status": "in_progress"}}
    board_advanced = {"tool": "sage_backlog", "status": "ok",
                      "content": f"SAGE board: 2 open task(s):\n"
                                 f"- [in_progress] [TASK] {wmarker} (t-9)",
                      "data": [{"memory_id": "t-9", "task_status": "in_progress"}]}
    case("step6 honest: create planned, advance in_progress, board shows it",
         write_leg_violations(created_ok, advanced_ok, board_advanced, wmarker), False)
    case("step6 RED: the advance never landed (board still planned)",
         write_leg_violations(
             created_ok, advanced_ok,
             {"tool": "sage_backlog", "status": "ok",
              "content": f"SAGE board: 1 open task(s):\n- [planned] [TASK] {wmarker} (t-9)"},
             wmarker), True)
    case("step6 RED: create refused",
         write_leg_violations({"tool": "sage_task", "status": "error",
                               "content": "sage_task failed: HTTP 403"},
                              advanced_ok, board_advanced, wmarker), True)
    case("step6 RED: create ok but no id",
         write_leg_violations({"tool": "sage_task", "status": "ok", "content": "SAGE task ?: planned",
                               "data": {"task_status": "planned"}},
                              advanced_ok, board_advanced, wmarker), True)
    case("step6 RED: advance refused",
         write_leg_violations(created_ok, {"tool": "sage_task", "status": "error",
                                           "content": "sage_task failed: HTTP 404"},
                              board_advanced, wmarker), True)
    case("step6 RED: board lists a different id (the echo lie)",
         write_leg_violations(created_ok, advanced_ok,
                              {"tool": "sage_backlog", "status": "ok",
                               "content": f"- [in_progress] [TASK] {wmarker} (t-other)"},
                              wmarker), True)

    # ---- the general #191 property, on an arbitrary tool -------------------------------------
    case("general: list data delivers the string (not flagged)",
         delivery_violations({"tool": "todo", "status": "ok", "content": "todos: 2 open",
                              "data": [{"id": 1}, {"id": 2}]}), False)
    case("general #191: bare list as content is flagged",
         delivery_violations({"tool": "sage_backlog", "is_error": False,
                              "model_content": []}), True)

    # ---- the seed's own landing signal (exit 0 is not a success) ----------------------------
    # `sage-gui seed` exits 0 even when every submission failed (`[n/N] FAIL:` then a
    # `Seeded <ok>/<total>` summary). A bare exit-status check therefore reports a refused seed as
    # landed — the empty-vs-broken confusion (#191/#193). Watched here in both directions.
    def holds(label, ok, why=""):
        """A self-test must fail LEGIBLY. On job 66259 (2026-10-21) an unreadable fixture file
        raised `ValueError: invalid literal for int() with base 10: ''` from inside the harness:
        the traceback named the line, not the reason, and read as a node defect on an innocent
        lane. Every assertion that can fail for a FIXTURE reason passes one here."""
        nonlocal failed
        if not ok:
            failed = True
        detail = f" ({why})" if (why and not ok) else ""
        print(f"[self-test] {label:54s} -> {'ok' if ok else 'MISMATCH'}{detail}")

    held, _why = _seed_verdict(
        "[1/1] FAIL: HTTP 403: Active local agent required\n\nSeeded 0/1 memories successfully.")
    holds("seed: a refused seed ('Seeded 0/1') is NOT landed", not held)
    held, _why = _seed_verdict("\nSeeded 1/1 memories successfully.")
    holds("seed: a complete seed ('Seeded 1/1') IS landed", held)
    held, why = _seed_verdict("sage-gui seed: usage error")
    holds("seed: no summary line is NOT landed",
          not held and "no 'Seeded N/M" in why)

    # ---- the app-v24 wait reads the CHAIN, not /ready ----------------------------------------
    # Job 165313: attempts 2-3 answered `/ready` 200 with NO vendored_agent block (that block is
    # populated only while the genesis-only bootstrap env is loaded) while the chain still refused
    # the Companion's write, so the old `required == false ⇒ admitted` shortcut seeded straight
    # into `Seeded 0/1`. Both directions are watched here: a chain BELOW 24 must keep waiting (and
    # name what it saw), a chain AT/PAST 24 must release the seed immediately.
    with tempfile.TemporaryDirectory(prefix="kanban-e2e-appv24-") as home:
        def status_stub(name, body):
            path = os.path.join(home, name)
            with open(path, "w", encoding="utf-8") as handle:
                handle.write("#!/bin/sh\ncat <<'EOF'\n" + body + "\nEOF\n")
            os.chmod(path, 0o755)
            return path

        below = status_stub(
            "sage-below",
            "Chain app version : 23 (app-v23)\nPending plan      : app-v24 "
            "(target app-v24, activation height 201)")
        at24 = status_stub("sage-at24", "Chain app version : 24 (app-v24)")
        active, _why = _await_app_v24(at24, "http://127.0.0.1:1", home,
                                      proc=None, deadline=time.time() + 5)
        holds("app-v24: a chain AT app-v24 releases the seed", active)
        active, why = _await_app_v24(below, "http://127.0.0.1:1", home,
                                     proc=None, deadline=time.time() + 0.1)
        holds("app-v24: a chain BELOW it is NOT admitted",
              not active and "app-v23" in why and "app-v24" in why)

    # ---- the stand-up reason must be DISTINCT per failure mode -------------------------------
    # Job 64589 red with one sentence that could have meant "absent", "exited" or "too slow",
    # because the child's stdout/stderr went to DEVNULL. Each arm now names its own witness, and
    # the third assertion — that the messages DIFFER — is the one that would have made 64589
    # self-explaining, so it lives here, not only in the unit test.
    with tempfile.TemporaryDirectory(prefix="kanban-e2e-standup-") as home:
        log_path = os.path.join(home, "sage-serve.log")
        missing = _standup_failure(os.path.join(home, "absent-sage-gui"), log_path, None,
                                   time.time(), _STANDUP_BUDGET_S)
        holds("stand-up: not-a-file names the path",
              "not a file:" in missing and "absent-sage-gui" in missing)

        with open(log_path, "w", encoding="utf-8") as handle:
            handle.write("boot: listening\nbind: address already in use\n")

        class _Exited:  # the only surface `_standup_failure` reads off a Popen
            returncode = 1

            def poll(self):
                return 1

        exited = _standup_failure(sys.executable, log_path, _Exited(), time.time(),
                                  _STANDUP_BUDGET_S)
        holds("stand-up: exits-1 names rc=1 and the child's own line",
              "rc=1" in exited and "address already in use" in exited)

        slow = _standup_failure(sys.executable, log_path, None,
                                time.time() - _STANDUP_BUDGET_S, _STANDUP_BUDGET_S)
        holds("stand-up: timeout names elapsed, budget, nproc and loadavg",
              "no answer in 40.0s" in slow and f"budget {_STANDUP_BUDGET_S}s" in slow
              and "nproc=" in slow and "loadavg=" in slow)
        holds("stand-up: the three reasons DIFFER (the 64589 assertion)",
              len({missing, exited, slow}) == 3)

    # ---- the RETRY control: live stubs, not another poll of the same child ----------------------
    # The reason cases above prove the messages distinguish. They cannot prove the 3-attempt retry
    # does anything: a loop that re-polls a dead child passes them all. These stubs drive the
    # SHIPPED `_start_primed_node` / `_run_attempts` with REAL processes, and (b) is GREEN only if
    # attempt 3 launched its own child (new pid, new ports, new capture file).
    def stub(path, body):
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("#!/usr/bin/env python3\n" + body)
        os.chmod(path, 0o755)
        return path

    def standup_home(root, name):
        path = os.path.join(root, name, "sage")
        os.makedirs(path, exist_ok=True)
        return path

    with tempfile.TemporaryDirectory(prefix="kanban-e2e-standup-live-") as root:
        missing = os.path.join(root, "absent-sage-gui")
        _p, _s, why_missing, cap_missing = _start_primed_node(
            missing, standup_home(root, "missing"), timeout=0.2)
        holds("stand-up live: a not-a-file binary names the path, no capture",
              why_missing.startswith("not a file:") and missing in why_missing
              and cap_missing is None)

        exit_stub = stub(os.path.join(root, "sage-gui-exit1"), (
            "import sys\n"
            "print('stub: the node refused to start', file=sys.stderr)\n"
            "sys.exit(1)\n"
        ))
        _p, _s, why_exit, cap_exit = _start_primed_node(
            exit_stub, standup_home(root, "exit"), timeout=5.0)
        holds("stand-up live: an exit-1 child reports rc=1 AND its own stderr line",
              "rc=1" in why_exit and "the node refused to start" in why_exit)
        holds("stand-up live: the capture is a unique file under SAGE_HOME",
              bool(cap_exit)
              and os.path.dirname(os.path.abspath(cap_exit))
              == os.path.abspath(standup_home(root, "exit")))
        holds("stand-up live: the not-a-file and exit-1 messages DIFFER",
              why_missing != why_exit)

        # (a) never answers -> RED, timeout reason, elapsed + nproc/loadavg on the message.
        hang = stub(os.path.join(root, "sage-gui-hang"), "import time\ntime.sleep(60)\n")
        _p, _s, why_hang, cap_hang = _start_primed_node(
            hang, standup_home(root, "hang"), timeout=0.6)
        holds("retry (a): a never-answering child is RED with the timeout reason",
              _p is None
              and re.search(r"no answer in \d+\.\d+s \(budget 0\.6s, nproc=", why_hang)
              is not None
              and f"nproc={os.cpu_count()}" in why_hang and "loadavg=" in why_hang)

        # ---- the REAP post-condition: the GROUP dies, and the lock ROW goes with it -------------
        # Job 68801: attempt 1 timed out, the stop returned on the DIRECT child alone, and attempts
        # 2/3 died `rc=73` on a `sage.instance.lock` still held by a member that outlived the
        # leader. The two facts are measured separately and never merged: `killpg(pgid, 0)` ->
        # ESRCH is group extinction; the lock is a `/proc/locks` READ keyed on the full dev:ino
        # triple captured while the holder was up. ESRCH does not imply the lock is free (a
        # `setsid` holder leaves the group with its fd), and "no row now" does not either unless a
        # capture exists — hence `unknown`, which FAILS every "lock free" row rather than noting it.
        #
        # The fixtures are FORCED STOPS at low load: holder stubs, no node, no waiting. A green
        # `--e2e` could not prove this — a successful attempt never takes the stop path.
        def holder_stub(name, body):
            return stub(os.path.join(root, name),
                        "import fcntl, os, sys, time\n"
                        "home = os.environ['SAGE_HOME']\n" + body)

        def launch_holder(stub_path, home):
            env = dict(os.environ, SAGE_HOME=home)
            proc = subprocess.Popen([stub_path], env=env, start_new_session=True,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                    stderr=subprocess.STDOUT)
            deadline = time.time() + 5.0
            while (time.time() < deadline
                   and not os.path.exists(os.path.join(home, "held.marker"))):
                time.sleep(0.05)
            return proc

        def verdict_detail(verdict):
            return f"lock state {verdict[0]}: {verdict[1]}"

        # (a) the leader is ALIVE at the stop — the ordinary timeout arm's shape. The stub holds
        # the lock exactly as a node does, so the capture control runs against a real row.
        alive_body = (
            "fd = os.open(os.path.join(home, 'sage.instance.lock'),\n"
            "             os.O_RDWR | os.O_CREAT, 0o644)\n"
            "fcntl.flock(fd, fcntl.LOCK_EX)\n"
            "open(os.path.join(home, 'held.marker'), 'w').write('1')\n"
            "time.sleep(60)\n"
        )
        alive_home = standup_home(root, "reap-alive")
        alive_proc = launch_holder(holder_stub("holder-alive", alive_body), alive_home)
        alive_path = os.path.join(alive_home, LOCK_REL)
        alive_cap, alive_ctl = _lock_control(alive_path)
        holds("probe control (a): a FLOCK row is VISIBLE while the holder is up — captured",
              alive_cap is not None and "FLOCK" in alive_ctl, alive_ctl)
        try:
            _stop_proc_group(alive_proc)
            holds("reap (a): leader ALIVE at the stop -> the GROUP is extinct",
                  _group_extinct(alive_proc.pid), "group still has members")
            verdict_a = _lock_verdict(alive_path, alive_cap)
            holds("reap (a): the lock is FREE — an 'unknown' verdict FAILS here too",
                  verdict_a[0] == "free", verdict_detail(verdict_a))
        finally:
            _stop_proc_group(alive_proc)

        # (b) the LEADER is DEAD before the stop (it exits rc=3; a forked member keeps the group
        # and the lock). Main's `:406` early return sent NO signal on this path: the survivors
        # were unreachable because the pgid was resolved lazily from a reaped pid. This is the
        # red->green differential; (a) is a regression guard on the ordinary timeout path.
        dead_body = (
            "if os.fork() == 0:\n"
            "    fd = os.open(os.path.join(home, 'sage.instance.lock'),\n"
            "                 os.O_RDWR | os.O_CREAT, 0o644)\n"
            "    fcntl.flock(fd, fcntl.LOCK_EX)\n"
            "    open(os.path.join(home, 'held.marker'), 'w').write('1')\n"
            "    time.sleep(60)\n"
            "    os._exit(0)\n"
            "sys.exit(3)\n"
        )
        dead_home = standup_home(root, "reap-dead-leader")
        dead_proc = launch_holder(holder_stub("holder-dead-leader", dead_body), dead_home)
        dead_path = os.path.join(dead_home, LOCK_REL)
        dead_cap, dead_ctl = _lock_control(dead_path)
        holds("probe control (b): the surviving member's row is VISIBLE while the leader is gone",
              dead_cap is not None, dead_ctl)
        try:
            dead_proc.wait(timeout=5)  # reap the leader: the `:406` precondition
            holds("reap (b): the leader HAS exited before the stop (the :406 precondition)",
                  dead_proc.poll() is not None)
            _stop_proc_group(dead_proc)
            holds("reap (b): leader DEAD at reap time -> the surviving member's GROUP is stopped",
                  _group_extinct(dead_proc.pid), "group still has members")
            verdict_b = _lock_verdict(dead_path, dead_cap)
            holds("reap (b): the lock is FREE — 'unknown' fails hard, distinct from held/free",
                  verdict_b[0] == "free", verdict_detail(verdict_b))
        finally:
            _stop_proc_group(dead_proc)

        # (c) the ESCAPE class must be NAMED, not merged into "incomplete reap": a member that
        # called `setsid` leaves the process group, so the group kill CANNOT reach it and the row
        # survives. `_reap_before_retry` must say ESCAPE and name the holder — the alternative
        # message ("group still has members") would send the next reader to the wrong fix.
        escape_body = (
            "if os.fork() == 0:\n"
            "    os.setsid()\n"
            "    fd = os.open(os.path.join(home, 'sage.instance.lock'),\n"
            "                 os.O_RDWR | os.O_CREAT, 0o644)\n"
            "    fcntl.flock(fd, fcntl.LOCK_EX)\n"
            "    open(os.path.join(home, 'held.marker'), 'w').write('1')\n"
            "    open(os.path.join(home, 'escaped.pid'), 'w').write(str(os.getpid()))\n"
            "    time.sleep(60)\n"
            "    os._exit(0)\n"
            "time.sleep(60)\n"
        )
        escape_home = standup_home(root, "reap-escape")
        escape_proc = launch_holder(holder_stub("holder-escape", escape_body), escape_home)
        escape_path = os.path.join(escape_home, LOCK_REL)
        escape_cap, escape_ctl = _lock_control(escape_path)
        escaped_pid = None
        try:
            try:
                with open(os.path.join(escape_home, "escaped.pid"), encoding="utf-8") as handle:
                    escaped_pid = int(handle.read() or 0) or None
            except (OSError, ValueError):
                pass
            escape_line = _reap_before_retry(escape_proc, escape_path, escape_cap, lock_wait=0.5)
            holds("escape: group extinct + the row survives -> named ESCAPE, not 'incomplete'",
                  "ESCAPE" in escape_line and _group_extinct(escape_proc.pid), escape_line)
            holds("escape: the line names the holder (pid + primitive), not just 'held'",
                  "pid" in escape_line and ("FLOCK" in escape_line or "POSIX" in escape_line),
                  escape_line)
        finally:
            if escaped_pid:
                try:
                    os.kill(escaped_pid, signal.SIGKILL)
                except OSError:
                    pass
            _stop_proc_group(escape_proc)

        # The read must be PRIMITIVE-AGNOSTIC: `flock(2)` and `fcntl(2)/F_SETLK` are disjoint lock
        # spaces, and an acquisition probe would answer "free" on the second. A POSIX-locked inode
        # has to be visible here too, or the witness is green only for the primitive it was written
        # against — the false green this probe replaced.
        posix_body = (
            "fd = os.open(os.path.join(home, 'sage.instance.lock'),\n"
            "             os.O_RDWR | os.O_CREAT, 0o644)\n"
            "fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)\n"
            "open(os.path.join(home, 'held.marker'), 'w').write('1')\n"
            "time.sleep(60)\n"
        )
        # The UNLINK class: the holder lives, the path is gone. A path-only probe would call this
        # free; the verdict must be `unknown` (no path to match the capture) and the retry line must
        # say UNKNOWN — the state is asserted reachable so the branch cannot rot into a silent pass.
        unlink_home = standup_home(root, "reap-unlink")
        unlink_proc = launch_holder(
            holder_stub("holder-unlink", (
                "fd = os.open(os.path.join(home, 'sage.instance.lock'),\n"
                "             os.O_RDWR | os.O_CREAT, 0o644)\n"
                "fcntl.flock(fd, fcntl.LOCK_EX)\n"
                "open(os.path.join(home, 'held.marker'), 'w').write('1')\n"
                "time.sleep(60)\n"
            )), unlink_home)
        unlink_path = os.path.join(unlink_home, LOCK_REL)
        unlink_cap, unlink_ctl = _lock_control(unlink_path)
        try:
            os.remove(unlink_path)  # the holder still has the fd; the PATH is what disappeared
            holds("unlink: path gone while the holder lives -> 'unknown', never 'free'",
                  _lock_verdict(unlink_path, unlink_cap)[0] == "unknown",
                  verdict_detail(_lock_verdict(unlink_path, unlink_cap)))
            unlink_line = _reap_before_retry(unlink_proc, unlink_path, unlink_cap)
            holds("unlink: the retry line says UNKNOWN, and does not claim a freed lock",
                  "lock state UNKNOWN" in unlink_line and "lock free" not in unlink_line,
                  unlink_line)
        finally:
            _stop_proc_group(unlink_proc)

        posix_home = standup_home(root, "reap-posix")
        posix_proc = launch_holder(holder_stub("holder-posix", posix_body), posix_home)
        posix_path = os.path.join(posix_home, LOCK_REL)
        posix_cap, posix_ctl = _lock_control(posix_path)
        holds("probe control (posix): an fcntl/F_SETLK lock is VISIBLE too (primitive-agnostic)",
              posix_cap is not None and "POSIX" in posix_ctl, posix_ctl)
        try:
            _stop_proc_group(posix_proc)
            verdict_posix = _lock_verdict(posix_path, posix_cap)
            holds("probe control (posix): the row is GONE after the holder stops",
                  verdict_posix[0] == "free", verdict_detail(verdict_posix))
        finally:
            _stop_proc_group(posix_proc)

        # The ANSWERING attempt's budget (30 s in `retry_attempt` below) cannot be shown by the
        # retry fixture itself: on an idle machine that stub answers well inside 5 s, so reverting
        # 30.0 -> 5.0 leaves the whole suite GREEN (measured on this tree, 2026-10-21 — the
        # saturation in job 66259 was the trigger, not the code). This pair makes the budget
        # load-INDEPENDENT: a stub that BINDS 6 s after exec is RED under a 5 s arm and GREEN
        # under the 30 s one, so reverting either number reds a named row on any machine.
        slow_stub = stub(os.path.join(root, "sage-gui-slow"), (
            "import os, socket, time\n"
            "time.sleep(6)\n"
            "host, _, port = os.environ['REST_ADDR'].rpartition(':')\n"
            "sock = socket.socket()\n"
            "sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
            "sock.bind((host, int(port)))\n"
            "sock.listen(1)\n"
            "time.sleep(60)\n"
        ))
        _p5, _s5, why_slow5, _c5 = _start_primed_node(
            slow_stub, standup_home(root, "slow5"), timeout=5.0)
        holds("budget: a 6 s start is RED under a 5 s arm (the 66259 shape)",
              _p5 is None
              and re.search(r"no answer in \d+\.\d+s \(budget 5(?:\.0)?s", why_slow5) is not None,
              why_slow5)
        slow_proc, slow_sentinel, why_slow30, _c30 = _start_primed_node(
            slow_stub, standup_home(root, "slow30"), timeout=_ANSWER_BUDGET_S)
        try:
            holds("budget: the same 6 s start is GREEN under the answering budget",
                  slow_proc is not None and slow_sentinel is not None and why_slow30 == "",
                  why_slow30)
        finally:
            if slow_proc is not None:
                _stop_proc_group(slow_proc)

        # (b) fails on attempts 1 and 2, answers on attempt 3 -> GREEN. The counter file lives in
        # SAGE_HOME and is bumped by each LAUNCH, so a retry that re-polls an existing child never
        # reaches 3 and this is RED.
        #
        # THE COUNTER UPDATE IS ATOMIC, and that is a fix, not a style choice (job 66259,
        # 2026-10-21). It used to be `open(counter,'w').write(...)` — truncate-then-write on the
        # LIVE file. The trace shows the two HALVES and not the moment between them: attempt 3
        # missed its stand-up deadline (both retry (b) rows MISMATCHed at 11:43:42), and 22 s
        # later this harness's own read below died on `int('')` — i.e. the counter file was
        # ZERO-BYTE, so the truncate had happened and the write had not. Where exactly the kill
        # landed is not observable from the trace; that the window exists is. Writing a sibling
        # temp and `os.replace`-ing it closes the window whatever the timing: a reader sees the
        # old count or the new one, and a blank counter is read as 0 rather than crashing.
        retry_stub = stub(os.path.join(root, "sage-gui-retry"), (
            "import os, socket, sys, time\n"
            "home = os.environ['SAGE_HOME']\n"
            "counter = os.path.join(home, 'stub-attempts')\n"
            "try:\n"
            "    n = int(open(counter).read() or 0) + 1\n"
            "except (OSError, ValueError):\n"
            "    n = 1\n"
            "tmp = counter + '.tmp'\n"
            "open(tmp, 'w').write(str(n))\n"
            "os.replace(tmp, counter)\n"
            "if n < 3:\n"
            "    print('stub: attempt %d of 3 not ready' % n, file=sys.stderr)\n"
            "    sys.exit(3)\n"
            "host, _, port = os.environ['REST_ADDR'].rpartition(':')\n"
            "sock = socket.socket()\n"
            "sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n"
            "sock.bind((host, int(port)))\n"
            "sock.listen(1)\n"
            "time.sleep(60)\n"
        ))
        retry_home = standup_home(root, "retry")
        launched, captures = [], []

        def retry_attempt(_index):
            # The ANSWERING attempt is not a timeout arm: it must not be adjudicated by the 5 s
            # budget a never-answering child is entitled to. In job 66259 the stub child existed
            # and was making progress, yet attempt 3 produced no outcome at all — and the only
            # path leaving a live, non-exiting child without an answer is the stand-up deadline,
            # so the group was killed mid-start and a correct retry path read as a MISMATCH. 30 s
            # is still bounded, and only the failure path pays it.
            proc, sentinel, reason, capture = _start_primed_node(
                retry_stub, retry_home, timeout=_ANSWER_BUDGET_S)
            if capture:
                captures.append(capture)
            try:
                with open(os.path.join(retry_home, "jack-node.json"), encoding="utf-8") as fh:
                    launched.append(json.load(fh)["pid"])
            except (OSError, KeyError, json.JSONDecodeError):
                launched.append(None)
            if proc is None:
                return False, None, reason
            return True, (proc, sentinel), None

        ok_retry, outcome_retry, retry_failures = _run_attempts(retry_attempt, attempts=3)
        try:
            holds("retry (b): a child failing twice then answering is GREEN on attempt 3",
                  ok_retry and len(retry_failures) == 2 and outcome_retry is not None)
            holds("retry (b): each attempt launched a FRESH child (3 distinct pids)",
                  len(launched) == 3 and None not in launched
                  and len(set(launched)) == 3)
            holds("retry (b): each attempt has its own capture file",
                  len(captures) == 3 and len(set(captures)) == 3
                  and all(os.path.dirname(os.path.abspath(path))
                          == os.path.abspath(retry_home) for path in captures))
            holds("retry (b): attempt 3's own child is the one that answered",
                  outcome_retry is not None and outcome_retry[1]["pid"] == launched[2],
                  retry_failures[-1] if retry_failures
                  else "attempt 3 answered, but not by its own fresh child")
            counter_path = os.path.join(retry_home, "stub-attempts")
            try:
                with open(counter_path, encoding="utf-8") as handle:
                    seen = int(handle.read() or 0)
            except (OSError, ValueError) as err:
                seen, counter_why = None, f"unreadable counter {counter_path}: {err}"
            else:
                counter_why = f"counter reads {seen}, want 3"
            holds("retry (b): the stub ran exactly 3 times (no re-poll of a dead child)",
                  seen == 3, counter_why)
        finally:
            if outcome_retry is not None:
                _stop_proc_group(outcome_retry[0])

    if failed:
        print("[self-test] FAIL: a branch did not go RED/GREEN as required")
        return 1
    print("[self-test] PASS: step4 (delivery/store/ownership), step5 (local board, no node) and step6 "
          "(create/advance stored) all go RED on a lie; the #191 mirror matches the shipped "
          "source; no port is hardcoded; a refused seed (exit 0, 'Seeded 0/1') is NOT landed; "
          "the stand-up reasons DIFFER and attempt 3 of a failing child is a FRESH launch")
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
        v = ownership_violations(result, "the captured foreign listener") if args.assert_ownership \
            else delivery_violations(result)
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
              "model (not []); the read came from Jack's own node (live sentinel pid + live port); "
              "the foreign-brain refusal is asserted (step 5)")
        return 0
    print("FAIL: the end-to-end board path did not hold (see the named reason above)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
