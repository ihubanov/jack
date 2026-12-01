#!/usr/bin/env python3
"""Deterministic weight-balanced shard of jack-cli's integration test targets (#309).

`feature-live-transport` spends ~6 s compiling and ~400 s RUNNING, one test binary after another
(84 binaries, measured from job 306795). The execution chain — not the build — is the wall time,
and `cargo test` runs those binaries serially, so the only way to shorten it is to run disjoint
target sets in parallel jobs.

That is SAFE only if the union of the nodes' target sets is EXACTLY the full set. A target no
node runs is the vacuous-pass class #330/#566 exists to stop, and it is invisible in a green
pipeline: every node passes, the suite simply executed less. So the property is checked INSIDE
the job, not asserted in a comment:

  * the partition is DETERMINISTIC (same tree + same weights -> same split), so a node re-run
    alone gets its own targets back rather than a different sample;
  * `--verify` asserts every target lands on exactly one node, and that no fixed port is split
    across nodes;
  * `--self-test` drives the REAL checks with a dropped target, a duplicated target, an
    over-split, and a hand-made port split, and requires each to be rejected — a guard only ever
    seen to pass is a claim rather than a gate (§6.4.1).

Targets sharing a fixed loopback port are welded into one unit before assignment. Measured on
this tree: `127.0.0.1:8097` is used by 8 binaries, `:8082` by 3, `:8791` by 3. Two nodes are
separate containers here, so loopback should be isolated — but the partition must not RELY on
that, because a host-networked runner would make two nodes binding 8097 flake. Welding is the
assumption-free fix and costs only a little balance.

Weights are measured medians from real CI traces, in `ops/test-weights.json`. A target with no
measurement gets `DEFAULT_WEIGHT`: the long tail of that job averaged ~0.3 s per target, so that
is the honest prior rather than treating it as free.

This script reads the tree and prints names. It compiles nothing, so it is safe to run before the
toolchain is verified (`ops/` scripts are Python-only for exactly this reason).
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

TESTS_DIR = Path("crates/jack-cli/tests")
WEIGHTS_PATH = Path("ops/test-weights.json")
DEFAULT_WEIGHT = 0.3


def targets(tests_dir: Path = TESTS_DIR) -> list[str]:
    """Integration test targets: one per `.rs` file directly in tests/ (subdirs are not targets)."""
    return sorted(p.stem for p in Path(tests_dir).glob("*.rs"))


def weights(path: Path = WEIGHTS_PATH) -> dict[str, float]:
    """Measured per-target seconds. Keys beginning `_` are documentation, never targets."""
    if not Path(path).is_file():
        return {}
    raw = json.loads(Path(path).read_text())
    return {k: float(v) for k, v in raw.items() if not k.startswith("_")}


def ports_of(name: str, tests_dir: Path = TESTS_DIR) -> set[str]:
    """Fixed loopback ports a test binary mentions. A bind OR a connect counts: one binary
    listening and another dialing the same port must still be welded together."""
    path = Path(tests_dir) / f"{name}.rs"
    if not path.is_file():
        return set()
    return set(re.findall(r"127\.0\.0\.1:(\d{4,5})", path.read_text(errors="replace")))


def collect_ports(names: list[str], tests_dir: Path = TESTS_DIR) -> dict[str, set[str]]:
    return {n: ports_of(n, tests_dir) for n in names}


def port_units(names: list[str], ports: dict[str, set[str]]) -> list[list[str]]:
    """Group targets into connected components sharing a fixed port (union-find, path-halving)."""
    parent = {n: n for n in names}

    def find(x: str) -> str:
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    def union(a: str, b: str) -> None:
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[max(ra, rb)] = min(ra, rb)

    by_port: dict[str, list[str]] = {}
    for n in names:
        for p in ports.get(n, ()):
            by_port.setdefault(p, []).append(n)
    for users in by_port.values():
        for other in users[1:]:
            union(users[0], other)

    groups: dict[str, list[str]] = {}
    for n in names:
        groups.setdefault(find(n), []).append(n)
    return [sorted(g) for g in groups.values()]


def partition(
    names: list[str], w: dict[str, float], total: int, ports: dict[str, set[str]] | None = None
) -> tuple[list[list[str]], list[float]]:
    """Least-loaded assignment of port-units, heaviest unit first, ties broken by name.

    LPT on measured weights: on the real table the two shards land close to equal, which is what
    makes the saving predictable instead of averaging out.
    """
    if total < 1:
        raise SystemExit("shard-test-targets: --total must be >= 1")
    units = port_units(names, ports or {})
    loads = [0.0] * total
    shards: list[list[str]] = [[] for _ in range(total)]
    for unit in sorted(units, key=lambda u: (-sum(w.get(n, DEFAULT_WEIGHT) for n in u), u[0])):
        i = min(range(total), key=lambda k: (loads[k], k))
        shards[i].extend(unit)
        loads[i] += sum(w.get(n, DEFAULT_WEIGHT) for n in unit)
    return [sorted(s) for s in shards], loads


def coverage_problems(names: list[str], got: list[str], total: int) -> list[str]:
    """Every target on exactly one node, and no node left empty."""
    problems: list[str] = []
    missing = sorted(set(names) - set(got))
    doubled = sorted(n for n in set(got) if got.count(n) > 1)
    if missing:
        problems.append(f"shard-test-targets: {len(missing)} target(s) NO shard runs: {missing}")
    if doubled:
        problems.append(f"shard-test-targets: {len(doubled)} target(s) run by MORE THAN ONE shard: {doubled}")
    # `cargo test` with no `--test` filter runs the WHOLE suite, so an empty node silently
    # re-runs everything and still reports green — the vacuous pass, reached by over-splitting.
    if total > len(names):
        problems.append(f"shard-test-targets: {total} shards for {len(names)} targets leaves a node empty")
    return problems


def port_split_problems(shards: list[list[str]], ports: dict[str, set[str]]) -> list[str]:
    """A fixed port used by two DIFFERENT nodes — a latent flake, not a layout preference."""
    problems: list[str] = []
    seen: dict[str, int] = {}
    for idx, shard in enumerate(shards):
        for n in shard:
            for p in ports.get(n, ()):
                if p in seen and seen[p] != idx:
                    problems.append(f"shard-test-targets: port {p} is used by shard {seen[p]} AND shard {idx}")
                else:
                    seen.setdefault(p, idx)
    return problems


def verify(
    names: list[str], w: dict[str, float], total: int, ports: dict[str, set[str]] | None = None
) -> tuple[list[str], list[list[str]]]:
    shards, _ = partition(names, w, total, ports)
    got = [n for s in shards for n in s]
    problems = coverage_problems(names, got, total)
    if ports:
        problems.extend(port_split_problems(shards, ports))
    return problems, shards


def best_gap(items: list[float], total: int) -> float:
    """Smallest achievable gap between the heaviest and lightest node, by brute force.

    Used only by the self-test, on a handful of items, to state what "balanced" MEANS for a given
    weight set instead of hard-coding a tolerance that can be wrong: a fixed gap is unreachable
    for some item sets, so a hard-coded bound would reject a perfectly good split.
    """
    best = float("inf")
    for mask in range(total ** len(items)):
        loads = [0.0] * total
        m = mask
        for v in items:
            loads[m % total] += v
            m //= total
        best = min(best, max(loads) - min(loads))
    return best


def self_test() -> int:
    """Prove each guard fires on the shape it exists for, then passes on a good split."""
    names = ["heavy_a", "heavy_b", "mid_c", "small_d", "small_e", "small_f"]
    w = {"heavy_a": 50.0, "heavy_b": 40.0, "mid_c": 20.0, "small_d": 2.0, "small_e": 1.0, "small_f": 1.0}
    failures: list[str] = []

    # (1) A correct split must verify clean AND actually balance.
    problems, shards = verify(names, w, 2)
    if problems:
        failures.append(f"self-test: a correct split was rejected: {problems}")
    _, loads = partition(names, w, 2)
    if abs(loads[0] - loads[1]) > best_gap([w[n] for n in names], 2) + 2.0:
        failures.append(f"self-test: split is worse than the achievable optimum: {loads}")

    flat = [n for s in shards for n in s]

    # (2) A DROPPED target — green while executing less — must be caught.
    if not any("NO shard runs" in p for p in coverage_problems(names, flat[1:], 2)):
        failures.append("self-test: a DROPPED target was not detected")

    # (3) A DUPLICATED target must be caught (it hides a node that ran nothing new).
    if not any("MORE THAN ONE" in p for p in coverage_problems(names, flat + [flat[0]], 2)):
        failures.append("self-test: a DUPLICATED target was not detected")

    # (4) Over-splitting past the target count must be caught, not silently pass.
    if not any("leaves a node empty" in p for p in coverage_problems(names, flat, len(names) + 1)):
        failures.append("self-test: an over-split was not detected")

    # (5) An over-split really does leave a shard empty, so the emitter must refuse it.
    if not any(len(s) == 0 for s in partition(["a"], {}, 3)[0]):
        failures.append("self-test: an over-split produced no empty shard")

    # (6) Port welding: two targets sharing 8097 must land on ONE node...
    pw = {"x_a": 10.0, "x_b": 10.0, "y_c": 9.0, "y_d": 9.0}
    pports = {"x_a": {"8097"}, "x_b": {"8097"}, "y_c": {"8791"}, "y_d": {"8791"}}
    pshards, _ = partition(list(pw), pw, 2, pports)
    for port, users in (("8097", {"x_a", "x_b"}), ("8791", {"y_c", "y_d"})):
        homes = {i for i, s in enumerate(pshards) if users & set(s)}
        if len(homes) != 1:
            failures.append(f"self-test: port {port} was welded across {len(homes)} shards")
    if port_split_problems(pshards, pports):
        failures.append(f"self-test: the welded split reported a port clash: {port_split_problems(pshards, pports)}")

    # (7) ...and a hand-made split WITH the clash must be rejected, so (6) is not just "passes".
    bad = [sorted(set(pshards[0])), sorted(set(pshards[1]) | {"x_b"})]
    if not any("port 8097" in p for p in port_split_problems(bad, pports)):
        failures.append("self-test: a split port across nodes was not detected")

    if failures:
        for f in failures:
            print(f, file=sys.stderr)
        return 1
    print(
        "shard-test-targets self-test: OK (good split accepted; dropped, duplicated, over-split "
        "and split-port layouts rejected)"
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--tests-dir", default=str(TESTS_DIR))
    ap.add_argument("--weights", default=str(WEIGHTS_PATH))
    ap.add_argument("--node", type=int, default=None, help="this node's index (CI_NODE_INDEX)")
    ap.add_argument("--total", type=int, default=1, help="node count (CI_NODE_TOTAL)")
    ap.add_argument("--verify", action="store_true", help="assert every target runs exactly once")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--verbose", action="store_true", help="print the per-shard loads to stderr")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    names = targets(Path(args.tests_dir))
    if not names:
        print(f"shard-test-targets: no test targets under {args.tests_dir}", file=sys.stderr)
        return 1
    w = weights(Path(args.weights))
    ports = collect_ports(names, Path(args.tests_dir))

    if args.verify:
        problems, _ = verify(names, w, args.total, ports)
        if problems:
            for p in problems:
                print(p, file=sys.stderr)
            print(
                "shard-test-targets: refusing to shard — the union of these nodes is not the full "
                "suite, so a green would vouch for tests that never ran",
                file=sys.stderr,
            )
            return 1
        print(
            f"shard-test-targets: {len(names)} targets over {args.total} shard(s), each exactly "
            "once, no fixed port split — union verified",
            file=sys.stderr,
        )
        if args.node is None:
            return 0

    if args.node is None:
        print("shard-test-targets: --node is required to emit a shard", file=sys.stderr)
        return 2
    if not 0 <= args.node < args.total:
        print(f"shard-test-targets: --node {args.node} outside 0..{args.total - 1}", file=sys.stderr)
        return 2

    shards, loads = partition(names, w, args.total, ports)
    if args.verbose:
        print(f"shard-test-targets: loads {[round(x, 1) for x in loads]}", file=sys.stderr)
    if not shards[args.node]:
        print(
            f"shard-test-targets: node {args.node}/{args.total} drew no targets; refusing to emit an "
            "empty shard (cargo would then run the whole suite)",
            file=sys.stderr,
        )
        return 1
    for name in shards[args.node]:
        print(name)
    return 0


if __name__ == "__main__":
    sys.exit(main())
