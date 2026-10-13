#!/usr/bin/env python3
"""Kanban-to-node gate (#185). Stdlib only; no Cargo, no network.

Two ways a kanban board lies, and this gate asserts the property they share — **what the MODEL
receives**:

1. **The store lie (#185).** `CliTransport::call` had an `is_kanban_tool` bypass that sent all four
   kanban tools (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) to a **process-local**
   `KanbanStore` BEFORE the `TransportMode` match — a second task store (operator ruling `143cabe`
   forbids one). With no node reachable, `sage_backlog` returned `status: ok` with an empty board.
2. **The delivery lie (#191).** `turn::tool_output` passes ANY `Outcome.data` that is a JSON
   **array** straight through as the `tool_result` content blocks, and `agent.rs` lets those blocks
   WIN over the rendered string. `sage_backlog`'s `data` is the task list, so `render_backlog`'s
   text is discarded and the model is handed the raw list — `[]` for an empty board. **The store is
   not the only thing that lies; the delivery did.**

So the gate does NOT check the `Outcome` (a gate on the `Outcome`, or on `--sage-board`, would have
sailed straight through #191): it checks the **tool_result content the model sees**. Feed it either

  * the `jack --invoke-tool <tool>` result (`{tool, status, content, data}`) — the gate applies the
    delivery mapping (a list `data` wins as the model's content), or
  * a real transcript tool_result (`{"tool": …, "is_error": …, "model_content": …}`) captured from a
    live turn's request — the exact bytes the model received.

  check.py --tool-result FILE [--node HOST:PORT | --node-reachable 0|1]
  check.py --self-test        # prove the check goes RED when the model is lied to (plan §6.4.1)

The store lie lived through a fully green pipeline and `--sage-board` is green right now while the
model got `[]` — so a passing suite is NOT evidence: `--self-test` makes the RED reachable by
perturbing exactly what the check compares against.
"""
import argparse
import json
import socket
import sys

KANBAN_TOOLS = ("sage_backlog", "sage_task", "sage_reflect", "sage_turn")


def node_reachable(hostport):
    """Probe a TCP HOST:PORT. Anything that answers counts as a reachable node."""
    if not hostport:
        return False
    host, _, port = hostport.rpartition(":")
    try:
        port = int(port)
    except ValueError:
        return False
    try:
        with socket.create_connection((host or "127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


def model_content(result):
    """The `tool_result` content the MODEL receives (mirrors `turn::tool_output` + `agent.rs`).

    A transcript capture carries the already-received bytes in `model_content`. Otherwise, model
    the delivery: `turn::tool_output` passes an `Outcome.data` that is a JSON **array** straight
    through as the content blocks, and `agent.rs` lets those blocks win over `content` — so a list
    `data` IS what the model gets. Anything else delivers the `content` string.
    """
    if "model_content" in result:
        return result["model_content"]
    data = result.get("data")
    if isinstance(data, list):
        return data
    return result.get("content")


def check_kanban(result, reachable):
    """Return violations for one kanban tool result."""
    violations = []
    tool = result.get("tool", "?")
    status = result.get("status")
    received = model_content(result)

    # (1) The store lie: a kanban tool must not report success with no node reachable.
    if status == "ok" and not reachable:
        violations.append(
            f"{tool}: returned `ok` while NO node was reachable — an absent brain read as a "
            f"silent success (the #185 store lie)"
        )

    # (2) The model-received content must be the rendered board text, never a raw block array.
    #     `tool_output` hands the model `[]` (or the raw task list) for an Ok whose `data` is a
    #     list, discarding `render_backlog`'s string — the #191 delivery lie.
    if isinstance(received, list):
        shape = "an EMPTY list" if not received else f"{len(received)} raw block(s)"
        violations.append(
            f"{tool}: the MODEL receives {shape} as the tool_result content, not the rendered "
            f"board text — the #191 delivery lie (`turn::tool_output` passed the array through)"
        )

    return violations


def _self_test():
    failed = False

    def case(label, result, reachable, want_red):
        nonlocal failed
        got = bool(check_kanban(result, reachable))
        verdict = "ok" if got == want_red else "MISMATCH"
        if got != want_red:
            failed = True
        print(
            f"[self-test] {label:56s} -> {'RED' if got else 'GREEN':5s} "
            f"(want {'RED' if want_red else 'GREEN'}) {verdict}"
        )

    empty_text = "SAGE board: no open tasks (only the calling agent's tasks are returned)"
    task = {"memory_id": "t1", "content": "do it", "task_status": "planned"}

    # The #185 store lie, verbatim: ok + empty, no node.
    case(
        "bug #185: ok/empty board, no node",
        {"tool": "sage_backlog", "status": "ok", "content": empty_text, "data": []},
        False,
        True,
    )
    # The #191 delivery lie: a live node's Ok with a list `data` reaches the model as blocks.
    case(
        "bug #191: live node, empty board -> model gets []",
        {"tool": "sage_backlog", "status": "ok", "content": empty_text, "data": []},
        True,
        True,
    )
    case(
        "bug #191: live node, board with tasks -> raw blocks",
        {"tool": "sage_backlog", "status": "ok", "content": "SAGE board: 1 open task(s):", "data": [task]},
        True,
        True,
    )
    # A real transcript capture: the exact bytes the model received.
    case(
        "real capture: model_content == []",
        {"tool": "sage_backlog", "is_error": False, "model_content": []},
        False,
        True,
    )
    case(
        "real capture: model_content is the board text",
        {"tool": "sage_backlog", "is_error": False, "model_content": empty_text},
        False,
        False,
    )
    # Honest: a loud error names the failure when the node is absent.
    case(
        "fixed #185: error names the failure, no node",
        {
            "tool": "sage_backlog",
            "status": "error",
            "content": "sage_backlog failed: SAGE node unavailable: ...",
            "data": None,
        },
        False,
        False,
    )
    # Fixed delivery: the board text is delivered as a string (the #191 fix).
    case(
        "fixed #191: board text delivered as a string",
        {"tool": "sage_backlog", "status": "ok", "content": empty_text, "data": None},
        True,
        False,
    )

    if failed:
        print("[self-test] FAIL: the check did not go RED when the model was lied to")
        return 1
    print("[self-test] PASS: RED when the model is handed an empty board (store or delivery lie)")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Jack kanban-to-node gate (#185)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument(
        "--tool-result",
        metavar="FILE",
        help="a `jack --invoke-tool <tool>` result, or a transcript tool_result with `model_content`",
    )
    g.add_argument("--self-test", action="store_true", help="prove the check distinguishes")
    ap.add_argument("--node", metavar="HOST:PORT", help="probe this node for reachability")
    ap.add_argument(
        "--node-reachable",
        type=int,
        choices=(0, 1),
        help="assert reachability directly instead of probing",
    )
    args = ap.parse_args()

    if args.self_test:
        return _self_test()

    try:
        result = json.load(open(args.tool_result, encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as err:
        print(f"FAIL: cannot read {args.tool_result}: {err}")
        return 1

    if args.node_reachable is None:
        reachable = node_reachable(args.node)
        where = f"probed {args.node or '<none>'}"
    else:
        reachable = bool(args.node_reachable)
        where = f"declared reachable={reachable}"

    violations = check_kanban(result, reachable)
    if violations:
        print(f"FAIL ({where}): the board lied to the model —")
        for v in violations:
            print(f"  {v}")
        return 1
    print(
        f"ok ({where}): {result.get('tool', '?')} -> the model receives the board, not a silent "
        f"empty list"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
