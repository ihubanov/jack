#!/usr/bin/env python3
"""Kanban-to-node gate (#185). Stdlib only; no Cargo, no network.

The defect this gate exists for: `CliTransport::call` had an `is_kanban_tool` bypass that sent all
four kanban tools (`sage_backlog`/`sage_task`/`sage_reflect`/`sage_turn`) to a **process-local**
`KanbanStore` BEFORE the `TransportMode` match — so with **no node reachable** `sage_backlog`
returned `status: ok` with an EMPTY board, and Jack reported "Board's empty" to the operator **as a
fact**. That second store violates the operator ruling `143cabe` (SAGE is the single task store).

So this gate's load-bearing check is the **honesty** of a kanban tool result:

  A kanban tool MUST NOT return `ok` (a success) when no node is reachable.

An absent brain and an empty board must be distinguishable **in the tool result the model sees**
(`content`/`is_error`), not merely in a log. `--tool-result` consumes exactly the JSON
`jack --invoke-tool <tool>` prints (`{tool, status, content, data}`).

  check.py --tool-result FILE [--node HOST:PORT | --node-reachable 0|1]
  check.py --self-test        # prove the check goes RED when a kanban tool lies (plan §6.4.1)

This defect lived through a fully green pipeline, so a passing suite is NOT evidence: `--self-test`
makes the RED reachable by perturbing exactly what the check compares against.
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


def check_kanban(result, reachable):
    """Return violations for one kanban tool result. `result` is `{tool, status, content, data}`.

    The one rule: a kanban tool that returns `ok` while no node is reachable is the #185 lie — an
    empty board reported as fact. An error (with the reason in `content`) is honest.
    """
    violations = []
    tool = result.get("tool", "?")
    status = result.get("status")
    if status == "ok" and not reachable:
        data = result.get("data")
        shape = "empty" if data in (None, [], {}) else "non-empty"
        violations.append(
            f"{tool}: returned `ok` ({shape} board) while NO node was reachable — an absent brain "
            f"read as a silent success (the #185 lie)"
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
            f"[self-test] {label:58s} -> {'RED' if got else 'GREEN':5s} "
            f"(want {'RED' if want_red else 'GREEN'}) {verdict}"
        )

    # The #185 defect, verbatim: sage_backlog returned ok + empty content with no node.
    case(
        "bug: sage_backlog ok/empty, no node",
        {"tool": "sage_backlog", "status": "ok", "content": "", "data": []},
        False,
        True,
    )
    # Any ok with no node is a lie, even if it (wrongly) carries data.
    case(
        "bug: sage_task ok with data, no node",
        {"tool": "sage_task", "status": "ok", "content": "created", "data": {"memory_id": "x"}},
        False,
        True,
    )
    # Honest: a loud error names the failure when the node is absent.
    case(
        "fixed: sage_backlog error, no node",
        {
            "tool": "sage_backlog",
            "status": "error",
            "content": "sage_backlog failed: SAGE node unavailable: ...",
            "data": None,
        },
        False,
        False,
    )
    # With a live node, `ok` (a real board, empty or not) is correct.
    case(
        "live node: sage_backlog ok, reachable",
        {"tool": "sage_backlog", "status": "ok", "content": "SAGE board: no tasks", "data": []},
        True,
        False,
    )
    # A write tool with a live node may still error (its write RPC is not on the wire) — honest.
    case(
        "live node: sage_task error (no write RPC), reachable",
        {
            "tool": "sage_task",
            "status": "error",
            "content": "sage_task failed: ... write RPC ...",
            "data": None,
        },
        True,
        False,
    )

    if failed:
        print("[self-test] FAIL: the check did not go RED when a kanban tool lied")
        return 1
    print("[self-test] PASS: RED when a kanban tool returns success with no node; GREEN otherwise")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Jack kanban-to-node gate (#185)")
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--tool-result", metavar="FILE", help="a `jack --invoke-tool <tool>` result")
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
        print(f"FAIL ({where}): the kanban tool lied —")
        for v in violations:
            print(f"  {v}")
        return 1
    print(f"ok ({where}): {result.get('tool', '?')} -> {result.get('status')} — no silent empty board")
    return 0


if __name__ == "__main__":
    sys.exit(main())
