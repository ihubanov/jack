#!/usr/bin/env python3
"""Flag-gated A/B harness — one instrument for every default-off Jack flag.

An ARM is one replay of one fixture corpus against one built `jack` binary, with exactly one
environment variable differing. Arm A has the flag absent; arm B has it set to "1". Nothing
else may differ, and the harness enforces that in code (see `build_arm_envs`).

The harness MEASURES. It never infers a number. Three rules follow, and each is a hard failure
rather than a warning:

  1. Exactly one environment variable differs between arms. Two differences measure nothing.
  2. An observation that could not be taken is `scored: false` with a reason — never a 0.
  3. An arm whose flag did not demonstrably take effect is "not activated", which is reported
     as INCONCLUSIVE. It is never reported as a measured zero.

Rule 3 exists because this repository already contains a run that read 0/78 on a flag the node
never applied: conformance/ab/replaces/RESULTS.md. A clean zero from an unactivated arm is the
most expensive mistake this harness can help make, so it is refused by construction.

Subcommands:
  verify-fixture  validate a fixture set (schema + boundary arithmetic), print its digest
  run             run one arm of one fixture
  score           compare arm A against arm B, report effect size + significance + verdict
  self-test       prove the instrument works with no node, no build, no network

No subcommand other than `run` touches a live node, and `run` needs a built binary. This file is
therefore safe to run in CI in full.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import itertools
import json
import math
import os
import queue
import random
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

SCHEMA = "jack.ab.flag-gated/1"

#: The separator that makes ONE `--flag` argument a GROUP of switches.
#:
#: Every arm before this one differed by exactly one variable, and that stays the common case. #711
#: is the first arm whose two sides are "the whole companion" versus "none of it", and the companion
#: is four switches in the tree BY DESIGN — S1 `JACK_COMPANION`, S2 `JACK_COMPANION_MEMORY`, S3
#: `JACK_COMPANION_STEER` and S4 `JACK_COMPANION_INTERRUPT` are separate on purpose so one stage's
#: effect stays attributable (`docs/spec/dynmem/companion.md`). Switching one on alone would measure
#: a stage against a companion that barely exists; the A/B the design asks for is S1-S4 as ONE
#: treatment. S4 joined the group rather than getting an arm of its own because its whole claim is
#: an ESCALATION of S3's triggers: a steer that was given and ignored. Measuring it against S1+S2+S3
#: would be measuring it against the thing it escalates.
#:
#: A comma-joined name expresses that without a second CLI option, and it does NOT relax rule 1:
#: the diff is still asserted, it is now asserted to EQUAL THE WHOLE GROUP. Rule 1 forbids a second
#: *difference*, not a second *switch* — a group is one treatment, deliberately moved together, and
#: `assert_single_variable` still refuses a fourth key that differs AND a member left behind in the
#: control (a partially-applied group is a different treatment than the one pre-registered).
GROUP_SEP = ","

# The flags this harness was built for, plus the #711 group. `--flag` is not restricted to them, but
# naming them here keeps the manifest self-describing and gives self-test a real value to assert
# against. The group is spelled out in full so a reader of this tuple learns what "the companion"
# is; `flags_of` is the one place that knows a name may be plural.
COMPANION_FLAG_GROUP = GROUP_SEP.join(
    (
        "JACK_COMPANION",
        "JACK_COMPANION_MEMORY",
        "JACK_COMPANION_STEER",
        "JACK_COMPANION_INTERRUPT",
    )
)
KNOWN_FLAGS = ("JACK_DYN_MEM_SUFFICIENCY_GATE", "JACK_SAGE_REPLACES", COMPANION_FLAG_GROUP)


def flags_of(flag):
    """The switches one `--flag` value stands for: a group split, or the single name as itself.

    The ONLY place that knows a name may be plural. Everything else (`build_arm_envs`,
    `assert_single_variable`, the scrub loop, `score`'s re-verification) works on the list this
    returns, so a single-flag arm behaves exactly as it always did.
    """
    if not flag:
        raise SystemExit("flags_of: flag name is required")
    names = [n for n in (part.strip() for part in flag.split(GROUP_SEP)) if n]
    if not names:
        raise SystemExit(f"flags_of: {flag!r} names no switch")
    if len(set(names)) != len(names):
        raise SystemExit(f"flags_of: {flag!r} repeats a switch")
    return names

METRIC_TYPES = ("rate", "score", "latency")
SPLITS = ("calibration", "heldout")
TURN_KINDS = ("plant", "filler", "probe")

#: Values that mean "unset" for a flag. Arm A scrubs the flag to absent, which is the only form
#: the tree treats as off; writing `FLAG=0` would be a *different* env, and a weaker test.
FALSY_UNSET = ("", "0", "false", "no", "off")

#: Jack's own name for the config directory. It is also where Jack bootstraps its SAGE node, so it
#: is the store-location knob: an inherited value means both arms read one store.
CONFIG_DIR_ENV = "JACK_CONFIG_DIR"

#: The context window the dynamic-memory fixture is built for. `gen_fixtures.py:36` sizes the
#: filler so the fold engages at this window, and jack's `DEFAULT_BUDGET` is **half** the window,
#: so 24000 engages at ~12k tokens. Left unset, jack falls back to
#: `DEFAULT_CONTEXT_WINDOW = 200_000` (budget 100_000 tokens), which a ~57k-**character** fixture
#: never reaches: nothing folds, so `plan.engage` stays false, the sufficiency gate at
#: `crates/jack-core/src/agent.rs:5151` is never reached, and its witness can never appear in
#: EITHER arm. That is exactly how run ab549c burned 52 sessions to measure nothing. Pinned
#: identically in BOTH arms, so it is shared context rather than a treatment difference.
CONTEXT_WINDOW_ENV = "JACK_CONTEXT_WINDOW"
CONTEXT_WINDOW_PIN = "24000"

#: The line jack emits once per *committed* fold. The sufficiency gate runs only on a NEW fold, so
#: no fold means no gate and no witness — which makes "zero folds" a fixture/harness fault worth
#: catching after the first session, never a measured zero worth scoring.
FOLD_MARKER = "jack-fold: folded"

#: Flags whose effect is only reachable through a fold, so a run with zero folds measures nothing.
#: JACK_DYN_MEM_SUFFICIENCY_GATE is gated on `plan.engage` (agent.rs:5151); JACK_SAGE_REPLACES is
#: not fold-dependent, so the preflight stays out of its way rather than failing a valid run.
FOLD_DEPENDENT_FLAGS = ("JACK_DYN_MEM_SUFFICIENCY_GATE",)


# --------------------------------------------------------------------------- io helpers
def now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def read_jsonl(path):
    rows = []
    with open(path, "r", encoding="utf-8") as fh:
        for lineno, line in enumerate(fh, 1):
            line = line.strip()
            if not line:
                continue
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError as exc:
                raise SystemExit(f"{path}:{lineno}: invalid JSON: {exc}")
    return rows


def append_jsonl(path, obj):
    with open(path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj, sort_keys=True) + "\n")


def dump_json(path, obj):
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(obj, fh, indent=2, sort_keys=True)
        fh.write("\n")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def fixture_digest(path) -> str:
    """Digest of one fixture file: name, then the exact bytes.

    Path-relative so the digest does not move when the tree is copied to the Jetson.
    """
    name = os.path.basename(path)
    with open(path, "rb") as fh:
        return sha256_bytes(name.encode() + b"\0" + fh.read())


# --------------------------------------------------------------------------- the invariant
def build_arm_envs(base_env, flag, arm):
    """Return (env_a, env_b, diff) for one flag — or for one GROUP of flags.

    Arm A: every switch `flag` names is ABSENT from the environment, including any value inherited
    from the operator's shell. Arm B: the same environment plus each of them set to `"1"`.

    A single name is the one-element group, so the pre-#711 arms keep their exact behaviour. For a
    group the invariant's SHAPE is unchanged: exactly one *treatment* moves, and it either moves
    whole or not at all — `assert_single_variable` refuses a member left behind in the control, so a
    partially applied group can never be scored as if it were the pre-registered one.

    The diff is computed over the union of keys of both environments, so a key present on only one
    side counts as different. The caller asserts the diff; this function returns it rather than
    trusting the caller to notice.
    """
    if arm not in ("A", "B"):
        raise SystemExit(f"build_arm_envs: arm must be A or B, got {arm!r}")
    names = flags_of(flag)

    env_a = {k: v for k, v in base_env.items() if k not in names}
    env_b = dict(env_a)
    for name in names:
        env_b[name] = "1"

    keys = set(env_a) | set(env_b)
    diff = {k for k in keys if env_a.get(k) != env_b.get(k)}
    return env_a, env_b, diff


def assert_single_variable(env_a, env_b, flag):
    """The invariant, asserted. Raises SystemExit naming the violated clause.

    `flag` may be a group; `want` is then the set of every member and the diff must equal it
    exactly. The three clauses are the same three the single-flag version had — one treatment,
    absent in the control, `"1"` in the treatment — plus the group-only fourth: no member may be
    left behind in the control, because that measures a different treatment than the one the
    thresholds were pre-registered for.
    """
    names = flags_of(flag)
    want = set(names)
    keys = set(env_a) | set(env_b)
    diff = {k for k in keys if env_a.get(k) != env_b.get(k)}
    if diff != want:
        extra = sorted(diff - want)
        missing = sorted(want - diff)
        raise SystemExit(
            "ARM INVARIANT VIOLATED: expected exactly "
            f"{sorted(want)} to differ, got {sorted(diff)}"
            + (f"; unexpected differing keys: {extra}" if extra else "")
            + (f"; switches that did not differ at all: {missing}" if missing else "")
            + ". Two differences measure nothing, and neither does half a group."
        )
    carried = sorted(n for n in names if n in env_a)
    if carried:
        raise SystemExit(
            "ARM INVARIANT VIOLATED: control arm carries "
            + ", ".join(f"{n}={env_a[n]!r}" for n in carried)
            + "; the control must have every switch ABSENT, not falsy. "
            "A falsy value is a different environment, not the shipped default."
        )
    wrong = sorted(f"{n}={env_b.get(n)!r}" for n in names if env_b.get(n) != "1")
    if wrong:
        raise SystemExit(
            "ARM INVARIANT VIOLATED: treatment arm has " + ", ".join(wrong) + ", expected all '1'"
        )
    # Byte-identity of everything else, so an ordering or duplication bug also fails.
    a = sorted((k, v) for k, v in env_a.items())
    b = sorted((k, v) for k, v in env_b.items() if k not in want)
    if a != b:
        raise SystemExit("ARM INVARIANT VIOLATED: non-flag environment differs between arms")
    return True


# --------------------------------------------------------------------------- fixture schema
def verify_fixture_record(rec, where):
    """Validate one fixture record. Raises SystemExit; returns the derived boundary."""
    def bad(msg):
        raise SystemExit(f"{where}: {msg}")

    if not isinstance(rec, dict):
        bad("record is not an object")
    if rec.get("schema") != SCHEMA:
        bad(f"schema must be {SCHEMA!r}, got {rec.get('schema')!r}")

    session = rec.get("session")
    if not isinstance(session, str) or not session:
        bad("session must be a non-empty string")

    if rec.get("split") not in SPLITS:
        bad(f"split must be one of {SPLITS}, got {rec.get('split')!r}")

    metrics = rec.get("metrics")
    if not isinstance(metrics, list) or not metrics:
        bad("metrics must be a non-empty list")
    declared = {}
    for m in metrics:
        if not isinstance(m, dict) or not m.get("name"):
            bad("each metric needs a name")
        if m.get("type") not in METRIC_TYPES:
            bad(f"metric {m['name']!r}: type must be one of {METRIC_TYPES}, got {m.get('type')!r}")
        if m["name"] in declared:
            bad(f"metric {m['name']!r} declared twice")
        declared[m["name"]] = m["type"]

    turns = rec.get("turns")
    if not isinstance(turns, list) or not turns:
        bad("turns must be a non-empty list")
    seen = set()
    for want_i, turn in enumerate(turns):
        if not isinstance(turn, dict):
            bad(f"turn {want_i} is not an object")
        if turn.get("i") != want_i:
            bad(f"turn indices must be dense from 0: expected i={want_i}, got {turn.get('i')!r}")
        if turn.get("kind") not in TURN_KINDS:
            bad(f"turn {want_i}: kind must be one of {TURN_KINDS}, got {turn.get('kind')!r}")
        if not isinstance(turn.get("text"), str):
            bad(f"turn {want_i}: text must be a string")
        seen.add(want_i)

    boundary = rec.get("context_boundary")
    if not isinstance(boundary, dict):
        bad("context_boundary must be an object")
    for key in ("verbatim_tail", "recallable_first", "recallable_last", "tail_first"):
        if not isinstance(boundary.get(key), int):
            bad(f"context_boundary.{key} must be an int")

    n = len(turns)
    vt = boundary["verbatim_tail"]
    if vt <= 0 or vt >= n:
        bad(f"verbatim_tail={vt} must be in (0, {n})")
    if boundary["tail_first"] != n - vt:
        bad(
            f"context_boundary.tail_first={boundary['tail_first']} but len(turns)-verbatim_tail="
            f"{n - vt}; the boundary is derived, not declared"
        )
    if boundary["recallable_last"] >= boundary["tail_first"]:
        bad(
            f"recallable_last={boundary['recallable_last']} overlaps tail_first="
            f"{boundary['tail_first']}; a needle inside the verbatim tail is not a recall test"
        )
    if boundary["recallable_first"] < 0:
        bad("recallable_first must be >= 0")
    if boundary["recallable_first"] > boundary["recallable_last"]:
        bad("recallable_first exceeds recallable_last")

    for turn in turns:
        if turn["kind"] == "plant" and not (
            boundary["recallable_first"] <= turn["i"] <= boundary["recallable_last"]
        ):
            bad(
                f"plant turn {turn['i']} is outside the recallable window "
                f"[{boundary['recallable_first']}, {boundary['recallable_last']}]; "
                "it can never be recalled, so it cannot seed a probe"
            )

    truth = rec.get("truth")
    if not isinstance(truth, list):
        bad("truth must be a list")
    pairs = set()
    for t in truth:
        if not isinstance(t, dict):
            bad("each truth entry must be an object")
        if t.get("turn") not in seen:
            bad(f"truth references turn {t.get('turn')!r}, which does not exist")
        if t.get("metric") not in declared:
            bad(f"truth references metric {t.get('metric')!r}, which is not declared")
        key = (t["turn"], t["metric"])
        if key in pairs:
            bad(f"duplicate truth for turn={key[0]} metric={key[1]!r}")
        pairs.add(key)
        if t.get("kind") not in ("bool", "value", "measured"):
            bad(f"truth kind must be bool/value/measured, got {t.get('kind')!r}")
        if t["kind"] == "measured" and t.get("expect") is not None:
            bad("kind='measured' must have expect=null; it is collected, not right-or-wrong")

    return boundary


def load_fixture(path):
    records = read_jsonl(path)
    if not records:
        raise SystemExit(f"{path}: no records")
    sessions = set()
    for idx, rec in enumerate(records):
        verify_fixture_record(rec, f"{path}:record {idx + 1}")
        if rec["session"] in sessions:
            raise SystemExit(f"{path}: duplicate session {rec['session']!r}")
        sessions.add(rec["session"])
    return records


def fixture_dir_of(args):
    if args.fixtures:
        return args.fixtures
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures")


def resolve_fixture(args, name):
    """A fixture is `<dir>/<name>.jsonl`."""
    path = name
    if not os.path.isabs(path):
        if not path.endswith(".jsonl"):
            path = path + ".jsonl"
        path = os.path.join(fixture_dir_of(args), path)
    if not os.path.exists(path):
        raise SystemExit(f"no such fixture: {path}")
    return path


# --------------------------------------------------------------------------- statistics
def fisher_exact_two_sided(a, b, c, d):
    """Two-sided Fisher exact p for the 2x2 table [[a,b],[c,d]].

    Sums every table whose hypergeometric probability is <= the observed table's, which is the
    standard "as or more extreme" definition for the two-sided case.
    """
    n = a + b + c + d
    row1, row2 = a + b, c + d
    col1 = a + c
    if n == 0:
        return 1.0
    denom = math.comb(n, col1)

    def prob(x):
        return math.comb(row1, x) * math.comb(row2, col1 - x) / denom

    lo = max(0, col1 - row2)
    hi = min(row1, col1)
    p_obs = prob(a)
    total = 0.0
    for x in range(lo, hi + 1):
        p = prob(x)
        if p <= p_obs * (1 + 1e-9):
            total += p
    return min(1.0, total)


def mcnemar_exact(b, c):
    """Two-sided exact McNemar (sign test) on the discordant counts b and c."""
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(0, k + 1)) / (2 ** n)
    return min(1.0, 2 * tail)


def rankdata(values):
    """Average ranks, ties sharing the mean of their positions."""
    order = sorted(range(len(values)), key=lambda i: values[i])
    ranks = [0.0] * len(values)
    i = 0
    while i < len(values):
        j = i
        while j + 1 < len(values) and values[order[j + 1]] == values[order[i]]:
            j += 1
        avg = (i + 1 + j + 1) / 2.0
        for k in range(i, j + 1):
            ranks[order[k]] = avg
        i = j + 1
    return ranks


def mann_whitney_exact(a, b):
    """Exact two-sided Mann-Whitney U by enumerating labelings. n1+n2 <= 20 only."""
    n1, n2 = len(a), len(b)
    n = n1 + n2
    if n1 == 0 or n2 == 0:
        raise ValueError("mann_whitney_exact needs both samples non-empty")
    if n > 20:
        raise ValueError(f"exact enumeration is limited to n<=20, got {n}")

    ranks = rankdata(list(a) + list(b))

    def u_for(idx):
        return sum(ranks[i] for i in idx) - n1 * (n1 + 1) / 2.0

    u_obs = u_for(range(n1))
    total = math.comb(n, n1)
    hi = 0
    lo = 0
    for combo in itertools.combinations(range(n), n1):
        u = u_for(combo)
        if u >= u_obs - 1e-9:
            hi += 1
        if u <= u_obs + 1e-9:
            lo += 1
    p_hi = hi / total
    p_lo = lo / total
    return u_obs, p_lo, p_hi, min(1.0, 2 * min(p_lo, p_hi))


def bootstrap_ci(values, n_resamples=10000, seed=0, alpha=0.05):
    """Percentile bootstrap CI of the mean of `values`. Deterministic given `seed`."""
    if not values:
        raise ValueError("bootstrap_ci needs at least one value")
    rng = random.Random(seed)
    n = len(values)
    means = []
    for _ in range(n_resamples):
        s = 0.0
        for _ in range(n):
            s += values[rng.randrange(n)]
        means.append(s / n)
    means.sort()
    lo = means[int((alpha / 2) * n_resamples)]
    hi = means[min(n_resamples - 1, int((1 - alpha / 2) * n_resamples))]
    return lo, hi


def p95(values):
    if not values:
        return 0.0
    s = sorted(values)
    idx = min(len(s) - 1, int(math.ceil(0.95 * len(s))) - 1)
    return s[idx]


# --------------------------------------------------------------------------- verify-fixture
def cmd_verify_fixture(args):
    fdir = fixture_dir_of(args)
    if args.all:
        names = sorted(
            os.path.join(fdir, f) for f in os.listdir(fdir) if f.endswith(".jsonl")
        )
        if not names:
            raise SystemExit(f"{fdir}: no *.jsonl fixtures found")
    else:
        if not args.name:
            raise SystemExit("verify-fixture needs a fixture name, or --all")
        names = [resolve_fixture(args, args.name)]

    rc = 0
    for path in names:
        try:
            records = load_fixture(path)
        except SystemExit as exc:
            print(f"FAIL {path}: {exc}")
            rc = 1
            continue
        print(f"ok   {path}  ({len(records)} session(s), digest {fixture_digest(path)})")
    if rc:
        print("verify-fixture: FAIL")
    else:
        print("verify-fixture: PASS")
    return rc


# --------------------------------------------------------------------------- run one arm
def cmd_run(args):
    """Run one arm. Requires a built binary; never builds and never fetches a node itself."""
    fixture_path = resolve_fixture(args, args.fixture)
    records = load_fixture(fixture_path)

    jack = args.jack
    if not jack or not os.path.exists(jack):
        raise SystemExit(
            f"--jack: no binary at {jack!r}. The harness never builds; pass the path to a "
            "binary built elsewhere (the Jetson)."
        )
    if not os.access(jack, os.X_OK):
        raise SystemExit(f"--jack: {jack!r} is not executable")

    base_env = dict(os.environ)
    # Scrub any inherited value of the flag so the control is genuinely absent. The group is
    # flattened: a member left in the operator's shell would otherwise ride the CONTROL arm, and
    # `assert_single_variable` would refuse it a few lines later instead of it working.
    for name in flags_of(args.flag) + list(KNOWN_FLAGS):
        base_env.pop(name, None)
    # Pin the context window the dynmem fixture is sized for, IDENTICALLY in both arms, so the
    # fold that the gate under test hangs off is actually reachable. Shared context, not a
    # treatment difference: the arm invariant still asserts the flag is the only differing key.
    base_env[CONTEXT_WINDOW_ENV] = CONTEXT_WINDOW_PIN
    # Scrub the inherited config dir too. JACK_CONFIG_DIR decides where the SAGE store lives, so
    # inheriting one hands every arm and every session the SAME store — and a store that persists
    # across runs is a store that already holds the answers. Observed: a run read back a port that
    # appears in no fixture, and saw "two committed" copies of the same record, because earlier
    # runs had written there. The harness owns this path (env_with_store) and nothing inherits it.
    base_env.pop(CONFIG_DIR_ENV, None)

    env_a, env_b, diff = build_arm_envs(base_env, args.flag, args.arm)
    assert_single_variable(env_a, env_b, args.flag)
    env = env_a if args.arm == "A" else env_b

    out_root = args.out or os.environ.get("AB_FLAG_ROOT") or os.path.join(
        os.getcwd(), ".ab-runs"
    )
    run_tag = args.run_tag or time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    fixture_stem = os.path.splitext(os.path.basename(fixture_path))[0]
    run_dir = os.path.join(out_root, fixture_stem, args.arm, run_tag)
    os.makedirs(os.path.join(run_dir, "logs"), exist_ok=True)

    manifest = {
        "harness": SCHEMA,
        "arm": args.arm,
        "flag": args.flag,
        "flag_value": None if args.arm == "A" else "1",
        "fixture": fixture_stem,
        "fixture_digest": fixture_digest(fixture_path),
        "jack_binary": os.path.abspath(jack),
        "jack_sha256": sha256_file(jack),
        "seed": args.seed,
        "started": now(),
        "finished": None,
        "env_diff": sorted(diff),
        "env_a_sha256": sha256_bytes(
            json.dumps(sorted(env_a.items())).encode()
        ),
        "env_b_sha256": sha256_bytes(
            json.dumps(sorted(env_b.items())).encode()
        ),
        # Filled from the arm's own observable evidence. Empty means "not activated", which
        # score reports as INCONCLUSIVE rather than as a measured zero.
        "activation_witness": None,
    }
    dump_json(os.path.join(run_dir, "manifest.json"), manifest)
    dump_json(
        os.path.join(run_dir, "env-diff.json"),
        {"flag": args.flag, "diff": sorted(diff), "arm": args.arm},
    )

    log = open(os.path.join(run_dir, "logs", "runner.log"), "a", encoding="utf-8")

    def say(msg):
        line = f"[{now()}] {msg}"
        print(line)
        log.write(line + "\n")
        log.flush()

    say(f"arm {args.arm} flag={args.flag} fixture={fixture_stem}")
    say(f"jack={jack} sha256={manifest['jack_sha256'][:16]}…")
    say(f"run_dir={run_dir}")

    rng = random.Random(args.seed)
    order = list(records)
    rng.shuffle(order)
    say(f"seed={args.seed} session order: {[r['session'] for r in order]}")

    arm_mod = load_arm_module(args.arm_module)
    if arm_mod is not None:
        say(f"arm module: {os.path.abspath(args.arm_module)}")

    if args.dry_run:
        # Prove the plan — env invariant, fixture validity, run-dir layout — without a node.
        plan = os.path.join(run_dir, "plan.json")
        dump_json(
            plan,
            {
                "arm": args.arm,
                "flag": args.flag,
                "sessions": [r["session"] for r in order],
                "turns": sum(len(r["turns"]) for r in order),
                "env_diff": sorted(diff),
                "binary_sha256": manifest["jack_sha256"],
                "arm_module": None
                if arm_mod is None
                else os.path.abspath(args.arm_module),
            },
        )
        say(f"dry-run: wrote {plan} (no turn executed, no results recorded)")
        log.close()
        return 0

    rc = run_sessions(
        order=order,
        env=env,
        jack=os.path.abspath(jack),
        run_dir=run_dir,
        arm=args.arm,
        arm_mod=arm_mod,
        say=say,
        jack_args=args.jack_arg,
        flag=args.flag,
    )
    manifest["finished"] = now()
    dump_json(os.path.join(run_dir, "manifest.json"), manifest)
    log.close()
    return rc


#: The product's own request deadline (`DEFAULT_MODEL_TIMEOUT_SECS` in
#: `crates/jack-provider/src/live.rs`), in seconds. A turn may legitimately spend this long before
#: its first byte, so the harness must outlast it.
PRODUCT_MODEL_TIMEOUT_SECS = 600

#: How long the harness waits for a turn's terminal result. This MUST exceed the product's deadline
#: with margin. It used to be exactly 600 — equal to `PRODUCT_MODEL_TIMEOUT_SECS` — so a
#: legitimately slow turn could consume its whole product-side budget and then be killed by the
#: harness at the same instant, and recorded as a wedge. On the Jetson a Qwen3.8-27B turn takes
#: 70-430 s, which sits inside that race.
#:
#: Rule 2 of this harness says an observation that could not be taken is `scored: false` with a
#: reason, never a 0. A turn killed by the instrument's own clock is exactly that observation, so
#: the clock must never be the thing that ends a healthy turn.
RESULT_TIMEOUT_SECS = PRODUCT_MODEL_TIMEOUT_SECS * 2

#: Per-turn timeouts are marked unmeasured and the session CONTINUES by default. One slow turn used
#: to `break` out of the session entirely, discarding the other turns' observations with it — which
#: turns a single slow turn into a lost arm. Set this to stop at the first timeout instead.
STOP_ON_TURN_TIMEOUT = os.environ.get("JACK_AB_STOP_ON_TIMEOUT", "") not in ("", "0", "false")


def turn_line(text):
    return json.dumps(
        {"type": "user", "message": {"content": [{"type": "text", "text": text}]}}
    )


class HeldSession:
    """One jack process driven turn by turn (`--input-format stream-json`).

    A single HELD process is required, not merely convenient: some flags keep process-local
    state between a write turn and a later recall turn (JACK_SAGE_REPLACES keeps its realised
    pair map in process), so one process per turn would measure a different feature than the
    one that ships.
    """

    def __init__(self, jack, env, cwd, stderr_path, debug_path, jack_args=None):
        self.events = []
        self.debug_path = debug_path
        self._q = queue.Queue()
        self.proc = subprocess.Popen(
            # `--debug`/`--debug-file` is required, not optional: an arm's activation witness is
            # read from the debug stream (`jack-sage: replaces_arm=on`, `sufficiency: p=…`). Without
            # it neither arm can prove its flag took effect, and `score` would have to report
            # INCONCLUSIVE on every run.
            [
                jack,
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--debug",
                "--debug-file",
                debug_path,
                # `--jack-arg` passthrough (`--disallowed-tools …`): the shipped tool definitions
                # cost ~16k tokens, which forces the context window (and so the fold budget and the
                # fixture size) far above what these probes need. The SAME args are passed to both
                # arms, so the flag remains the only difference between them.
                *(jack_args or []),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=open(stderr_path, "wb"),
            cwd=cwd,
            env=env,
            text=True,
            bufsize=1,
        )
        self._thread = threading.Thread(target=self._reader, daemon=True)
        self._thread.start()

    def _reader(self):
        for line in self.proc.stdout:
            self._q.put(line)
        self._q.put(None)

    def send(self, text):
        self.proc.stdin.write(turn_line(text) + "\n")
        self.proc.stdin.flush()

    def wait_result(self, timeout=RESULT_TIMEOUT_SECS):
        """Read events until the turn's terminal `result` frame.

        A turn emits many frames (init, assistant deltas, tool calls); the terminal one is the
        only frame that means the turn is over. Returning the first line read would hand back
        the `init` frame and record the whole turn as a few milliseconds.
        """
        start = time.time()
        seen = []
        while True:
            remaining = timeout - (time.time() - start)
            if remaining <= 0:
                raise TimeoutError(f"no terminal result within {timeout}s")
            try:
                line = self._q.get(timeout=remaining)
            except queue.Empty:
                raise TimeoutError(f"no terminal result within {timeout}s") from None
            if line is None:
                raise RuntimeError("the session ended before a terminal result")
            line = line.strip()
            if not line:
                continue
            try:
                event = json.loads(line)
            except ValueError:
                continue
            seen.append(event)
            self.events.append(event)
            if event.get("type") == "result":
                return time.time() - start, event, seen

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        self._thread.join(timeout=5)
        return self.proc.returncode


def state_dir_for(run_dir, session):
    """Where one session's Jack state (and therefore its SAGE store) lives.

    Per **session**, not per arm and not per run. A store shared between sessions is a store in
    which session 1's writes are session 2's starting conditions; a fixture that replays several
    long sessions is only comparable if each one starts from nothing.
    """
    return os.path.join(run_dir, "state", session)


def env_with_store(env, run_dir, session):
    """`env` with a private, freshly-created config dir for this session.

    Jack bootstraps its own SAGE node inside whatever `JACK_CONFIG_DIR` names, so pointing it at a
    new directory is what gives the session an empty store. The directory is created but never
    emptied here: reusing a dir is the bug this exists to prevent, not a convenience.
    """
    out = dict(env)
    out[CONFIG_DIR_ENV] = state_dir_for(run_dir, session)
    os.makedirs(out[CONFIG_DIR_ENV], exist_ok=True)
    return out


def trust_workspace(jack, env, cwd):
    """Best-effort `--trust-workspace` in a fresh config dir.

    A new config dir trusts nothing, and Jack refuses to start a session in an untrusted
    directory. Best-effort because an already-trusted cwd exits non-zero without being an error.
    """
    try:
        subprocess.run(
            [jack, "--trust-workspace"],
            env=env,
            cwd=cwd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        pass


ROUND_MARKER = "jack-round: "


def count_rounds(debug_path):
    """How many model rounds one session issued, from its own debug log."""
    try:
        with open(debug_path, "r", encoding="utf-8", errors="replace") as fh:
            return sum(1 for line in fh if line.startswith(ROUND_MARKER))
    except OSError:
        return 0


def count_folds(debug_path):
    """How many times this session committed a fold, read from its own debug log.

    The witness the arm modules look for can only be emitted by a fold, so this is the cheapest
    independent way to tell "the flag did nothing" apart from "the fixture never reached the fold
    bar" — the second of which is a harness fault, not a measurement.
    """
    try:
        with open(debug_path, "r", encoding="utf-8", errors="replace") as fh:
            return sum(1 for line in fh if FOLD_MARKER in line)
    except OSError:
        return 0


def run_sessions(order, env, jack, run_dir, arm, arm_mod, say, jack_args=None, flag=None):
    results_path = os.path.join(run_dir, "results.jsonl")
    turns_path = os.path.join(run_dir, "turns.jsonl")
    open(results_path, "w").close()
    open(turns_path, "w").close()

    fold_preflight_done = flag not in FOLD_DEPENDENT_FLAGS
    folds_seen = 0
    rc = 0
    all_events = []
    for rec in order:
        session = rec["session"]
        stderr_path = os.path.join(run_dir, "logs", f"{session}.stderr")
        debug_path = os.path.join(run_dir, "logs", f"{session}.debug")
        # Each session gets its own empty SAGE store, so a later session never starts from an
        # earlier one's writes (#456's whole measurement is "what does recall return now").
        sess_env = env_with_store(env, run_dir, session)
        trust_workspace(jack, sess_env, os.getcwd())
        sess = HeldSession(jack, sess_env, os.getcwd(), stderr_path, debug_path, jack_args)
        outputs = {}
        unmeasured = 0
        try:
            for turn in rec["turns"]:
                try:
                    sess.send(turn["text"])
                    wall, result, _ = sess.wait_result()
                except (TimeoutError, RuntimeError, BrokenPipeError) as exc:
                    # A turn the instrument could not observe is UNMEASURED, not wrong: record it
                    # with its reason and keep whatever else the session gives us. The old code set
                    # `rc = 1` and broke here, so a single slow turn discarded the whole arm.
                    append_jsonl(
                        turns_path,
                        {
                            "session": session,
                            "i": turn["i"],
                            "kind": turn["kind"],
                            "wall_s": None,
                            "scored": False,
                            "unscored_reason": f"turn did not terminate: {exc}",
                            "error": str(exc),
                        },
                    )
                    say(f"{session}: turn {turn['i']} — UNMEASURED: {exc}")
                    unmeasured += 1
                    # A dead pipe/process cannot continue, whatever the policy says; a timeout on a
                    # still-live process can, and by default does.
                    if (
                        STOP_ON_TURN_TIMEOUT
                        or not isinstance(exc, TimeoutError)
                        or sess.proc.poll() is not None
                    ):
                        rc = 1
                        break
                    continue
                outputs[turn["i"]] = result
                append_jsonl(
                    turns_path,
                    {
                        "session": session,
                        "i": turn["i"],
                        "kind": turn["kind"],
                        "wall_s": round(wall, 4),
                        "result_subtype": result.get("subtype"),
                        "is_error": bool(result.get("is_error")),
                    },
                )
        finally:
            code = sess.close()
            all_events.extend(sess.events)
        if code not in (None, 0):
            say(f"{session}: jack exited {code}")
            rc = 1
        if unmeasured:
            # Visible, not silent: an arm that lost turns must not look like a clean arm.
            say(
                f"{session}: {unmeasured} turn(s) UNMEASURED (no terminal result in "
                f"{RESULT_TIMEOUT_SECS}s); they are scored:false, not failures"
            )

        # --- observe every truth entry this session declared
        #
        # The session-level facts a measured metric may need that no FRAME carries: the debug log
        # (where `jack-round` lines land) and how many turns were actually driven. Set BEFORE the
        # extract loop, not after it -- a per-session metric is extracted from inside the loop and
        # would otherwise always find the facts missing. One key, so a frame turn (an int) and these
        # can never collide.
        outputs["run"] = {"debug": debug_path, "turns": len(rec["turns"])}
        for t in rec["truth"]:
            mtype = next(
                (m["type"] for m in rec["metrics"] if m["name"] == t["metric"]), None
            )
            if t["metric"] in SESSION_METRICS and t["kind"] == "measured":
                # Already a per-task rate (see the arm's `_rounds`); the truth entry only names the
                # probe turn because the harness needs a turn for its own bookkeeping.
                pass
            if t["kind"] == "measured" and arm_mod is None:
                append_jsonl(
                    results_path,
                    {
                        "session": session,
                        "turn": t["turn"],
                        "metric": t["metric"],
                        "scored": False,
                        "unscored_reason": (
                            "kind=measured: collected, but no truth to compare against and no "
                            "arm module to extract the magnitude; supply --arm-module"
                        ),
                    },
                )
                continue
            if t["kind"] != "measured":
                append_jsonl(
                    results_path,
                    {
                        "session": session,
                        "turn": t["turn"],
                        "metric": t["metric"],
                        "scored": False,
                        "unscored_reason": (
                            "no arm module: the harness will not guess an outcome from the "
                            "transcript. Supply --arm-module to extract this metric."
                        ),
                    },
                )
                continue

            try:
                got = arm_mod.extract(rec, t, outputs)
            except Exception as exc:  # an arm bug is not a measurement
                append_jsonl(
                    results_path,
                    {
                        "session": session,
                        "turn": t["turn"],
                        "metric": t["metric"],
                        "scored": False,
                        "unscored_reason": f"arm extract raised: {exc}",
                    },
                )
                continue
            if got is None:
                append_jsonl(
                    results_path,
                    {
                        "session": session,
                        "turn": t["turn"],
                        "metric": t["metric"],
                        "scored": False,
                        "unscored_reason": "the arm module could not extract this observation",
                    },
                )
                continue
            append_jsonl(
                results_path,
                {
                    "session": session,
                    "turn": t["turn"],
                    "metric": t["metric"],
                    "type": mtype,
                    "scored": True,
                    "value": got.get("value"),
                    "evidence": got.get("evidence"),
                },
            )
        say(f"{session}: {len(rec['turns'])} turn(s) driven")

        # --- fold preflight: is the flag under test even reachable in this fixture?
        #
        # The sufficiency gate is entered only on a NEW fold, so if nothing ever folds then the
        # gate never runs, its witness can never be emitted, and the run measures nothing in
        # EITHER arm. That failure is silent — 26 sessions of real model turns, two clean exits,
        # and no number at the end (run ab549c). Catch it after the first session and say why.
        if not fold_preflight_done:
            folds_seen += count_folds(debug_path)
            fold_preflight_done = True
            if folds_seen == 0:
                say(
                    f"PREFLIGHT FAILED: session {session} committed ZERO folds "
                    f"({FOLD_MARKER!r} absent from its debug log)."
                )
                say(
                    f"  {flag} only takes effect on a NEW fold, so this fixture never reaches "
                    f"the code under test: the run would measure nothing. TWO preconditions are "
                    f"needed and both are the caller's job: {CONTEXT_WINDOW_ENV} pinned to "
                    f"{CONTEXT_WINDOW_PIN!r} (this harness does that), and a trimmed tool set "
                    "via `--jack-arg '--disallowed-tools …'` (gen_fixtures.py:36-40 — the full "
                    "tool set costs ~16k tokens of fixed overhead, which pushes the fold bar "
                    "out of a ~56k-char fixture's reach). Aborting now rather than spending "
                    f"the remaining {len(order) - 1} session(s) to reach the same empty result."
                )
                rc = 1
                break

    # --- the activation witness, from the arm's own observable evidence
    if arm_mod is not None:
        try:
            witness = arm_mod.witness(run_dir, all_events)
        except Exception as exc:
            witness = None
            say(f"arm module witness() raised: {exc}")
        if witness:
            say(f"activation witness: {witness}")
            manifest_path = os.path.join(run_dir, "manifest.json")
            with open(manifest_path, "r", encoding="utf-8") as fh:
                man = json.load(fh)
            man["activation_witness"] = witness
            dump_json(manifest_path, man)
        else:
            say(
                "NO activation witness: this run cannot be scored as a measured result. "
                "Fix the arm's witness before quoting any number from it."
            )
    return rc


def load_arm_module(path):
    """Load an arm module: a small python file supplying `extract` and `witness`.

    This is the extension point that lets an arm be expressed WITHOUT editing the harness. An
    arm module is not trusted to invent numbers; it turns recorded turn output into an
    observation, and returns None when it cannot read one.
    """
    if not path:
        return None
    if not os.path.exists(path):
        raise SystemExit(f"--arm-module: no such file {path!r}")
    spec = importlib.util.spec_from_file_location("ab_arm_mod", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    for fn in ("extract", "witness"):
        if not hasattr(mod, fn):
            raise SystemExit(f"--arm-module {path}: missing required function {fn}()")
    return mod


# --------------------------------------------------------------------------- score
def load_arm(run_dir):
    with open(os.path.join(run_dir, "manifest.json"), "r", encoding="utf-8") as fh:
        manifest = json.load(fh)
    envd = os.path.join(run_dir, "env-diff.json")
    env_diff = None
    if os.path.exists(envd):
        with open(envd, "r", encoding="utf-8") as fh:
            env_diff = json.load(fh)
    results = []
    rp = os.path.join(run_dir, "results.jsonl")
    if os.path.exists(rp):
        results = read_jsonl(rp)
    return manifest, env_diff, results


def index_results(results, metric):
    out = {}
    for r in results:
        if r.get("metric") != metric:
            continue
        key = (r.get("session"), r.get("turn"))
        out[key] = r
    return out


def metric_type_of(fixture_records, metric):
    for rec in fixture_records:
        for m in rec["metrics"]:
            if m["name"] == metric:
                return m["type"]
    return None


def _turns_of(run_dir):
    """The scored turn rows of one run — what "did this task pass" is judged from."""
    path = os.path.join(run_dir, "turns.jsonl")
    try:
        return [r for r in read_jsonl(path) if r.get("scored", True)]
    except OSError:
        return []


def _always_passed_pairs(a_dir, b_dir):
    """Session keys both arms ran to completion with no error or unmeasured turn.

    A pair is keyed by its position among the sorted run dirs, so the two arms line up the way the
    launcher paired them: run 3 of A against run 3 of B. A key past the end of EITHER arm's list is
    not a pair (an arm that ran fewer sessions has nothing to pair the extra ones with).
    """
    n = min(len(_pair_dirs(a_dir)), len(_pair_dirs(b_dir)))
    return [key for key in range(n) if _pair_passed(a_dir, b_dir, key)]


def _pair_dirs(root):
    """The run dirs of one arm, sorted; the pairing key is an index into this."""
    return sorted(d for d in os.listdir(root) if os.path.isdir(os.path.join(root, d))) if root else []


def _pair_passed(a_root, b_root, key):
    """Both arms' turn rows: non-empty, none unscored, none errored (and nothing left unmeasured)."""
    def one(root):
        d = _pair_dir(root, key)
        if d is None:
            return None
        rows = _turns_of(d)
        # `_turns_of` already drops the unscored rows, so an all-unmeasured session arrives empty.
        if not rows or any(r.get("is_error") for r in rows):
            return None
        return rows
    return one(a_root) is not None and one(b_root) is not None


def _pair_dir(root, key):
    dirs = _pair_dirs(root)
    return os.path.join(root, dirs[key]) if key < len(dirs) else None


def _pair_wall_s(root, key):
    """Seconds one session spent, summed over its turns; None when a turn was unmeasured."""
    d = _pair_dir(root, key)
    if d is None:
        return None
    rows = _turns_of(d)
    walls = [r.get("wall_s") for r in rows]
    if not rows or any(w is None for w in walls):
        return None
    return float(sum(walls))


def _pair_rounds(root, key):
    """Model rounds per task for one session, from its own debug log; None when unreadable."""
    d = _pair_dir(root, key)
    if d is None:
        return None
    turns = len(_turns_of(d))
    if not turns:
        return None
    n = 0
    logs = os.path.join(d, "logs")
    if not os.path.isdir(logs):
        return None
    for name in sorted(os.listdir(logs)):
        if name.endswith(".debug"):
            n += count_rounds(os.path.join(logs, name))
    return n / float(turns) if n else None


def _h2_row(metric, vals):
    """One descriptive H2 row. No CI: these are a subset's means, and `decide` never grades them."""
    if not vals:
        return {"metric": metric, "type": "score", "n_pairs": 0, "control_mean": None,
                "treatment_mean": None, "mean_diff": None, "relative_change": None,
                "ci95": None, "p_value": None, "test": "always-passed subset (descriptive)"}
    a, b = [v[0] for v in vals], [v[1] for v in vals]
    ma, mb = sum(a) / len(a), sum(b) / len(b)
    p = None
    try:
        _, _, _, p = mann_whitney_exact(a, b)
    except ValueError:
        pass
    return {
        "metric": metric, "type": "score", "n_pairs": len(vals),
        "control_mean": round(ma, 6), "treatment_mean": round(mb, 6),
        "mean_diff": round(mb - ma, 6),
        "relative_change": None if abs(ma) < 1e-12 else round((mb - ma) / ma, 6),
        "ci95": None, "p_value": p,
        "test": "always-passed subset (descriptive; H2 is secondary)",
    }


def cmd_score(args):
    root = args.root
    fixture_stem = args.fixture
    a_dirs = sorted(
        os.path.join(root, fixture_stem, "A", d)
        for d in os.listdir(os.path.join(root, fixture_stem, "A"))
        if os.path.isdir(os.path.join(root, fixture_stem, "A", d))
    ) if os.path.isdir(os.path.join(root, fixture_stem, "A")) else []
    b_dirs = sorted(
        os.path.join(root, fixture_stem, "B", d)
        for d in os.listdir(os.path.join(root, fixture_stem, "B"))
        if os.path.isdir(os.path.join(root, fixture_stem, "B", d))
    ) if os.path.isdir(os.path.join(root, fixture_stem, "B")) else []

    if not a_dirs or not b_dirs:
        raise SystemExit(
            f"score: need at least one run in {fixture_stem}/A and one in {fixture_stem}/B; "
            f"found {len(a_dirs)} and {len(b_dirs)}"
        )

    ma, ea, ra = load_arm(a_dirs[-1])
    mb, eb, rb = load_arm(b_dirs[-1])

    # The invariant is re-checked from disk, not trusted from run time.
    flag = ma.get("flag")
    if flag != mb.get("flag"):
        raise SystemExit(f"score: arms disagree on the flag: {flag!r} vs {mb.get('flag')!r}")
    for label, ed in (("A", ea), ("B", eb)):
        if ed is None:
            raise SystemExit(f"score: arm {label} has no env-diff.json; cannot re-verify the invariant")
        want = sorted(flags_of(flag))
        if ed.get("diff") != want:
            raise SystemExit(
                f"score: arm {label} env-diff was {ed.get('diff')!r}, expected {want!r}. "
                "Refusing to score a run whose arms differed by more than the flag."
            )

    if ma.get("jack_sha256") != mb.get("jack_sha256"):
        raise SystemExit(
            "score: the arms ran different binaries "
            f"({ma.get('jack_sha256')[:16]}… vs {mb.get('jack_sha256')[:16]}…). "
            "'The same binary twice' is part of the invariant."
        )

    # The fixture the runs were driven by must be the fixture being scored. A digest drift means
    # the numbers on screen are computed against turns that were never executed — run ab549c
    # recorded 39d855b7… but the file on disk hashed 7acd07f6…, so its results could not be
    # reproduced from the manifest at all. Compare before scoring, never after.
    current_digest = fixture_digest(resolve_fixture(args, fixture_stem))
    for label, man in (("A", ma), ("B", mb)):
        recorded = man.get("fixture_digest")
        if recorded != current_digest:
            raise SystemExit(
                f"score: arm {label} ran fixture digest {recorded}, but the fixture on disk "
                f"hashes {current_digest}. The run cannot be scored against a fixture it was "
                "not driven by; restore the recorded fixture or rerun."
            )

    # Rule 3: an arm that did not demonstrably activate is not a measured zero.
    witness = mb.get("activation_witness")
    if not witness:
        print("arm B activation witness: ABSENT")
        print()
        print("VERDICT: INCONCLUSIVE — arm B did not demonstrate activation.")
        print(
            "  The flag was set in the environment but nothing recorded that it took effect in\n"
            "  the process. This is NOT a measured zero: report it as 'not activated' and fix\n"
            "  the arm's witness before quoting any number."
        )
        return 3
    print(f"arm B activation witness: {witness}")

    fixture_path = resolve_fixture(args, fixture_stem)
    fixture_records = load_fixture(fixture_path)

    thresholds = None
    if args.thresholds:
        with open(args.thresholds, "r", encoding="utf-8") as fh:
            thresholds = json.load(fh)

    metrics = []
    seen = set()
    for rec in fixture_records:
        for m in rec["metrics"]:
            if m["name"] not in seen:
                seen.add(m["name"])
                metrics.append(m)

    unmeasured = []
    rows = []
    for m in metrics:
        name, mtype = m["name"], m["type"]
        ia = index_results(ra, name)
        ib = index_results(rb, name)
        keys = sorted(set(ia) & set(ib))
        missing = sorted((set(ia) | set(ib)) - set(keys))
        if missing:
            unmeasured.append((name, len(missing), "no paired observation"))

        vals_a, vals_b, diffs = [], [], []
        for key in keys:
            row_a, row_b = ia[key], ib[key]
            if not row_a.get("scored", True) or not row_b.get("scored", True):
                continue
            va, vb = row_a.get("value"), row_b.get("value")
            if va is None or vb is None:
                continue
            va, vb = float(va), float(vb)
            vals_a.append(va)
            vals_b.append(vb)
            diffs.append(vb - va)

        if not diffs:
            rows.append(
                {
                    "metric": name,
                    "type": mtype,
                    "n_pairs": 0,
                    "control_mean": None,
                    "treatment_mean": None,
                    "mean_diff": None,
                    "relative_change": None,
                    "ci95": None,
                    "p_value": None,
                    "note": "no scored pairs",
                }
            )
            continue

        mean_a = sum(vals_a) / len(vals_a)
        mean_b = sum(vals_b) / len(vals_b)
        mean_d = sum(diffs) / len(diffs)
        if abs(mean_a) < 1e-12:
            rel = None
            rel_note = "undefined (control mean 0)"
        else:
            rel = mean_d / mean_a
            rel_note = None
        lo, hi = bootstrap_ci(diffs, seed=args.seed)

        p_value = None
        test = None
        if mtype == "rate":
            # Paired binary outcomes: exact McNemar on the discordant cells.
            tb = sum(1 for i in diffs if i > 0)
            tc = sum(1 for i in diffs if i < 0)
            p_value = mcnemar_exact(tb, tc)
            test = f"exact McNemar (b={tb}, c={tc})"
            # Also report the unpaired contingency, which is what a reader will want to see.
            a_pos = sum(1 for v in vals_a if v > 0)
            b_pos = sum(1 for v in vals_b if v > 0)
            n = len(vals_a)
            fisher_p = fisher_exact_two_sided(a_pos, n - a_pos, b_pos, n - b_pos)
        elif mtype in ("score", "latency"):
            try:
                _, _, _, p_value = mann_whitney_exact(vals_a, vals_b)
                test = "exact Mann-Whitney U (two-sided)"
            except ValueError as exc:
                p_value = None
                test = f"undefined ({exc})"
            fisher_p = None
        else:
            fisher_p = None

        rows.append(
            {
                "metric": name,
                "type": mtype,
                "n_pairs": len(diffs),
                "control_mean": round(mean_a, 6),
                "treatment_mean": round(mean_b, 6),
                "mean_diff": round(mean_d, 6),
                "relative_change": None if rel is None else round(rel, 6),
                "relative_change_note": rel_note,
                "ci95": [round(lo, 6), round(hi, 6)],
                "p_value": None if p_value is None else round(p_value, 8),
                "fisher_p": None if fisher_p is None else round(fisher_p, 8),
                "test": test,
            }
        )

    print()
    print(f"fixture: {fixture_stem}   flag: {flag}")
    print(f"arm A: {os.path.basename(a_dirs[-1])}   arm B: {os.path.basename(b_dirs[-1])}")
    print()
    hdr = f"{'metric':<32} {'type':<8} {'n':>4} {'A':>10} {'B':>10} {'Δ':>10} {'95% CI':>20} {'p':>10}"
    print(hdr)
    print("-" * len(hdr))
    for r in rows:
        ci = (
            f"[{r['ci95'][0]:+.4f},{r['ci95'][1]:+.4f}]" if r["ci95"] else "—"
        )
        p = f"{r['p_value']:.4g}" if r["p_value"] is not None else "—"
        a = f"{r['control_mean']:.4f}" if r["control_mean"] is not None else "—"
        b = f"{r['treatment_mean']:.4f}" if r["treatment_mean"] is not None else "—"
        d = f"{r['mean_diff']:+.4f}" if r["mean_diff"] is not None else "—"
        print(f"{r['metric']:<32} {r['type']:<8} {r['n_pairs']:>4} {a:>10} {b:>10} {d:>10} {ci:>20} {p:>10}")

    # --- H2: time AND rounds on the always-passed subset, raw and with the top three excluded
    #
    # "Always-passed" is a property of a PAIR: a session both arms finished without an error turn
    # and without losing a turn. Only those pairs can say "the same outcome, at what cost" — on a
    # session one arm failed, a lower time or round count may just be less work done, so counting
    # it here is how H2 gets its name backwards.
    #
    # The top-three exclusion is the protocol's, not a post-hoc trim: three sessions dominate the
    # wall-clock distribution (ab549c: 60s against a 4s median), and a mean that carries them
    # measures those three rather than the stage.
    passed = _always_passed_pairs(a_dirs[-1], b_dirs[-1])
    for metric, per_arm in (("wall_s_on_passed", _pair_wall_s), ("rounds_on_passed", _pair_rounds)):
        vals = [(per_arm(a_dirs[-1], k), per_arm(b_dirs[-1], k)) for k in passed]
        vals = [(a, b) for a, b in vals if a is not None and b is not None]
        for label, kept in (
            ("", vals),
            ("_top3_excluded", sorted(vals, key=lambda ab: ab[0], reverse=True)[3:]),
        ):
            rows.append(_h2_row(metric + label, kept))

    summary = {"fixture": fixture_stem, "flag": flag, "metrics": rows}
    if args.json_out:
        dump_json(args.json_out, summary)

    if unmeasured:
        for name, n, reason in unmeasured:
            print(f"\nUNMEASURED: {name} — {n} observation(s) missing ({reason})")
        if thresholds:
            print("\nA metric named by the thresholds has unmeasured observations.")
            print("Refusing to emit a verdict: 'not measured' must never render as 'no effect'.")
            return 2

    if not thresholds:
        print("\n(no --thresholds supplied: effect size and significance reported, no verdict)")
        return 0

    verdict, why = decide(rows, thresholds)
    print(f"\nVERDICT: {verdict}")
    for line in why:
        print(f"  {line}")
    return 0


def decide(rows, thresholds):
    primary = thresholds.get("primary")
    if not primary:
        return "INCONCLUSIVE", ["thresholds file names no primary metric"]
    row = next((r for r in rows if r["metric"] == primary), None)
    if row is None:
        return "INCONCLUSIVE", [f"primary metric {primary!r} not among the measured rows"]
    if row["n_pairs"] == 0:
        return "INCONCLUSIVE", [f"primary metric {primary!r} has no scored pairs"]

    min_rel = thresholds.get("min_relative_change")
    min_n = thresholds.get("min_n", 1)
    guards = thresholds.get("guards") or {}
    improving = row["mean_diff"] > 0
    lo, hi = row["ci95"]
    ci_excludes_zero = lo > 0 or hi < 0
    ci_improves = improving and lo > 0

    why = [
        f"primary = {primary}: Δ={row['mean_diff']:+.4f} "
        f"(A {row['control_mean']:.4f} → B {row['treatment_mean']:.4f}), "
        f"95% CI [{lo:+.4f},{hi:+.4f}], p={row['p_value']}, n={row['n_pairs']}",
    ]
    if row["relative_change"] is None:
        why.append(f"relative change {row['relative_change_note']}; rule uses the absolute difference")

    if row["n_pairs"] < min_n:
        why.append(f"n={row['n_pairs']} is below the pre-registered minimum n={min_n}")
        return "INCONCLUSIVE", why

    guard_failures = []
    for name, need in guards.items():
        g = next((r for r in rows if r["metric"] == name), None)
        if g is None or g["treatment_mean"] is None:
            guard_failures.append(f"guard {name}: not measured")
            continue
        # A guard bounds the TREATMENT mean. A bare number is a LOWER bound, which is the right
        # shape for a higher-is-better metric. A lower-is-better metric needs an upper bound
        # instead, spelled {"max": N}: `stale_recall` guards the harm of arm B recalling a
        # superseded value, so the bound is "B must not exceed this". Comparing it against a
        # floor would enforce the inverse of that harm, and a floor of 0.0 can never fire.
        if isinstance(need, dict):
            cap = need.get("max")
            if cap is None:
                guard_failures.append(f"guard {name}: spec {need!r} names no bound")
            elif g["treatment_mean"] > cap:
                guard_failures.append(
                    f"guard {name}: B mean {g['treatment_mean']:.4f} > allowed max {cap}"
                )
        elif g["treatment_mean"] < need:
            guard_failures.append(
                f"guard {name}: B mean {g['treatment_mean']:.4f} < required {need}"
            )

    if ci_improves:
        rel_ok = True
        if min_rel is not None and row["relative_change"] is not None:
            rel_ok = row["relative_change"] >= min_rel
            if not rel_ok:
                why.append(
                    f"relative change {row['relative_change']:+.4f} < pre-registered "
                    f"minimum {min_rel}"
                )
        if rel_ok and not guard_failures:
            return "KEEP", why
        if guard_failures:
            why.extend(guard_failures)
            return "INCONCLUSIVE", why
        return "INCONCLUSIVE", why

    if not ci_excludes_zero:
        why.append("the CI includes 0, so the sample cannot separate the arms")
        return "INCONCLUSIVE", why

    # CI excludes 0 on the wrong side.
    why.append("the effect is significant but in the wrong direction")
    return "KILL", why


# --------------------------------------------------------------------------- smoke gate
#: The metric names the smoke gate totals, and the block each belongs to. A smoke run is not
#: scored: it asks one question, before any real block is spent, and the question is whether the
#: ON arm moved AT ALL and the OFF arm stayed still. #711 is the first arm whose whole claim is a
#: count (design §7 item 3), so "no action anywhere" is the exact failure that would otherwise be
#: reported as "no effect" — this gate refuses that reading in advance.
#: Every counter the gate prints, in the order a reader wants them.
SMOKE_ACTIONS = (
    "prefetches",
    "steers",
    "reread_steers",
    "repeat_steers",
    "interrupts",
    "advises",
    "hits",
    "invalidations",
)

#: The groups the gate REQUIRES non-zero in ON and zero in OFF. Named, not "any of the above":
#: "the gate reads any type" let a session that moved only `interrupts` pass while the memory duty
#: had never fired, which is exactly the partial activation this gate exists to catch. Each group
#: is one of the four switches and must be seen firing on its own.
#:
#: Each entry is `(all of these, any of these)`. The steer group is both because a T2 STEER is the
#: thing asked for, not merely its split: `steers` must move, AND it must land on a re-read or a
#: repeat. A bare `steers` would go green on T1's escalation with T2 never reached; a bare kind
#: would go green on a kind counter that had drifted from the action it splits.
SMOKE_REQUIRED = {
    "S2 prefetches": (("prefetches",), ("prefetches",)),
    "T2 steer (a re-read or a repeat)": (("steers",), ("reread_steers", "repeat_steers")),
    "S4 interrupts": (("interrupts",), ("interrupts",)),
}

#: Metrics that are a per-SESSION rate rather than a per-turn count.
SESSION_METRICS = ("rounds_per_task",)


def _newest_run_dir(root, fixture_stem, arm):
    base = os.path.join(root, fixture_stem, arm)
    if not os.path.isdir(base):
        return None
    dirs = sorted(d for d in os.listdir(base) if os.path.isdir(os.path.join(base, d)))
    return os.path.join(base, dirs[-1]) if dirs else None


def _counts_of(run_dir, metric):
    """(sum of scored values, number of unscored rows) for `metric` in one run."""
    total = 0.0
    unscored = 0
    for row in read_jsonl(os.path.join(run_dir, "results.jsonl")):
        if row.get("metric") != metric:
            continue
        if not row.get("scored", True) or row.get("value") is None:
            unscored += 1
            continue
        total += float(row["value"])
    return total, unscored


def cmd_smoke(args):
    """Pre-block check: the ON arm acts and the OFF arm does not.

    Deliberately NOT a score. It emits no effect size, no CI and no verdict — running it produces
    nothing that could be mistaken for an A/B result. Three outcomes, and only one of them lets a
    real block be spent:

      * ACTIVE   — at least one action type is non-zero in ON and every type is zero in OFF: exit 0.
      * INERT    — every type is zero in ON: the companion is wired but never fires. Exit 3.
      * LEAKING  — a type is non-zero in OFF: something acts with the switches absent, so the two
                   arms are not measuring what the diff says they are. Exit 3.

    INERT and LEAKING are both INCONCLUSIVE and both carry the counts that justify them, because
    the only thing worse than spending a block on an inert arm is reading it afterwards.
    """
    root, fixture_stem = args.root, args.fixture
    a_dir = _newest_run_dir(root, fixture_stem, "A")
    b_dir = _newest_run_dir(root, fixture_stem, "B")
    if not a_dir or not b_dir:
        raise SystemExit(
            f"smoke: need one run in {fixture_stem}/A and one in {fixture_stem}/B; "
            f"found {a_dir is not None} and {b_dir is not None}"
        )

    # Rule 3, cheaply: an ON arm with no witness was never armed, so its silence proves nothing.
    with open(os.path.join(b_dir, "manifest.json"), "r", encoding="utf-8") as fh:
        witness = json.load(fh).get("activation_witness")
    if not witness:
        print("arm B activation witness: ABSENT")
        print()
        print("SMOKE: INCONCLUSIVE — arm B did not demonstrate activation.")
        print("  The switches were set but nothing recorded them reaching the process; an inert")
        print("  reading here is as likely to be an unwired arm as an inert stage.")
        return 3
    print(f"arm B activation witness: {witness}")
    print()

    print(f"{'action':<14} {'OFF (A)':>10} {'ON (B)':>10} {'unscored':>10}")
    print("-" * 48)
    off_nonzero, on_nonzero = [], []
    unscored_total = 0
    for metric in SMOKE_ACTIONS:
        a_total, a_unscored = _counts_of(a_dir, metric)
        b_total, b_unscored = _counts_of(b_dir, metric)
        unscored_total += a_unscored + b_unscored
        if a_total:
            off_nonzero.append(metric)
        if b_total:
            on_nonzero.append(metric)
        print(f"{metric:<14} {a_total:>10.0f} {b_total:>10.0f} {a_unscored + b_unscored:>10}")

    # Rule 2: an all-unscored run is unmeasured, never a zero. Say it before judging.
    if unscored_total and not on_nonzero and not off_nonzero:
        print()
        print("SMOKE: INCONCLUSIVE — every count was unscored, so no arm produced a number.")
        print("  The frames carried no counter blocks. Check the binary predates the block, or")
        print("  that the arm module is the one being run.")
        return 3

    print()
    if off_nonzero:
        print(f"SMOKE: INCONCLUSIVE — the OFF arm acted ({', '.join(off_nonzero)} non-zero).")
        print("  With every switch absent nothing should move, so the arms differ by more than")
        print("  env-diff.json claims. Fix the wiring before spending a block.")
        return 3
    if not on_nonzero:
        print("SMOKE: INCONCLUSIVE — the ON arm was armed and never fired.")
        print("  Zero everywhere is a FINDING (§7 item 3), not a neutral result: either the")
        print("  fixture never gives the triggers their condition, or the stage is inert.")
        return 3

    # Rule 4: the REQUIRED groups, each on its own. "Some type moved" is too weak — a session that
    # only interrupted would pass it with the memory duty never firing, and the block would then be
    # spent on a stage that is only a quarter armed.
    print()
    print("required groups:")
    missing_groups = []
    for label, (must_all, must_any) in SMOKE_REQUIRED.items():
        have_all = [n for n in must_all if n in on_nonzero]
        have_any = [n for n in must_any if n in on_nonzero]
        off_fired = [n for n in dict.fromkeys((*must_all, *must_any)) if n in off_nonzero]
        unmet = [n for n in must_all if n not in on_nonzero]
        if not have_any:
            unmet.append(f"any of {'/'.join(must_any)}")
        mark = "yes" if not unmet else f"NO ({', '.join(unmet)})"
        if off_fired:
            mark = f"OFF TOO ({', '.join(off_fired)})"
        print(f"  {label:<34} {mark}")
        print(f"  {'':<34} saw {'/'.join(have_all) or 'none'}"
              f" + {'/'.join(have_any) or 'none'}")
        if unmet or off_fired:
            missing_groups.append(label)
    if missing_groups:
        print()
        print(f"SMOKE: INCONCLUSIVE — required group(s) unmet: {', '.join(missing_groups)}.")
        print("  Each group is one of the four switches. A group that never fires is that stage")
        print("  unwired or its fixture condition absent; one that fires OFF is a leak. Either way")
        print("  a block spent now measures less than the diff claims.")
        return 3

    print()
    print(f"SMOKE: ACTIVE — ON moved on {', '.join(on_nonzero)}; OFF stayed at zero everywhere,")
    print("  and every required group fired in ON.")
    print("  The companion acts. A real block may be spent. This is still NOT a result.")
    return 0


# --------------------------------------------------------------------------- self-test
class T:
    def __init__(self):
        self.failures = []

    def ok(self, name, cond, detail=""):
        if cond:
            print(f"ok    {name}")
        else:
            print(f"FAIL  {name}" + (f" — {detail}" if detail else ""))
            self.failures.append(name)

    def eq(self, name, got, want):
        self.ok(name, got == want, f"got {got!r}, want {want!r}")

    def close(self, name, got, want, tol=1e-9):
        self.ok(name, abs(got - want) <= tol, f"got {got!r}, want {want!r}")


def example_record():
    """A minimal arm-neutral fixture used by self-test. 20 turns, 6 kept verbatim."""
    turns = []
    for i in range(20):
        if i == 2:
            turns.append({"i": i, "role": "user", "text": "plant: the kiln holds 40 bricks", "kind": "plant"})
        elif i == 19:
            turns.append({"i": i, "role": "user", "text": "probe: how many bricks does the kiln hold?", "kind": "probe"})
        else:
            turns.append({"i": i, "role": "user", "text": f"filler turn {i}", "kind": "filler"})
    return {
        "schema": SCHEMA,
        "session": "selftest-0001",
        "split": "calibration",
        "notes": "harness self-test only; not a measurement fixture",
        "metrics": [
            {"name": "cue_answered", "type": "rate", "higher_is_better": True},
            {"name": "recall_precision", "type": "score", "higher_is_better": True},
            {"name": "turn_latency_s", "type": "latency", "higher_is_better": False},
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": 6,
            "recallable_first": 0,
            "recallable_last": 13,
            "tail_first": 14,
        },
        "truth": [
            {"turn": 19, "metric": "cue_answered", "expect": True, "kind": "bool"},
            {"turn": 19, "metric": "recall_precision", "expect": 1.0, "kind": "value"},
            {"turn": 19, "metric": "turn_latency_s", "expect": None, "kind": "measured"},
        ],
    }


def cmd_self_test(args):
    t = T()

    # --- fixture schema: positive and a negative control per violation class
    print("-- fixture schema")
    rec = example_record()
    try:
        verify_fixture_record(rec, "example")
        t.ok("valid example fixture is accepted", True)
    except SystemExit as exc:
        t.ok("valid example fixture is accepted", False, str(exc))

    def rejects(name, mutate):
        r = json.loads(json.dumps(rec))
        mutate(r)
        try:
            verify_fixture_record(r, "mutated")
        except SystemExit:
            t.ok(f"rejected: {name}", True)
        else:
            t.ok(f"rejected: {name}", False, "the checker did not fire")

    def break_boundary(r):
        r["context_boundary"]["tail_first"] = 10

    def plant_in_tail(r):
        r["turns"][15]["kind"] = "plant"

    def undeclared_metric(r):
        r["truth"][0]["metric"] = "not_declared"

    def duplicate_truth(r):
        r["truth"].append(dict(r["truth"][0]))

    def sparse_turns(r):
        r["turns"][3]["i"] = 99

    def measured_with_expect(r):
        r["truth"][2]["expect"] = 1.0

    rejects("boundary arithmetic broken", break_boundary)
    rejects("plant inside the verbatim tail", plant_in_tail)
    rejects("truth names an undeclared metric", undeclared_metric)
    rejects("duplicate (turn, metric) truth", duplicate_truth)
    rejects("non-dense turn indices", sparse_turns)
    rejects("kind=measured carrying an expectation", measured_with_expect)

    # --- the invariant
    print("-- the one-variable invariant")
    base = {"PATH": "/usr/bin", "HOME": "/tmp", "JACK_SAGE_REPLACES": "1"}
    env_a, env_b, diff = build_arm_envs(base, "JACK_DYN_MEM_SUFFICIENCY_GATE", "A")
    t.eq("flag scrubbed from the control even when inherited", "JACK_DYN_MEM_SUFFICIENCY_GATE" in env_a, False)
    t.eq("diff is exactly the flag", diff, {"JACK_DYN_MEM_SUFFICIENCY_GATE"})
    try:
        assert_single_variable(env_a, env_b, "JACK_DYN_MEM_SUFFICIENCY_GATE")
        t.ok("assert_single_variable accepts a clean pair", True)
    except SystemExit as exc:
        t.ok("assert_single_variable accepts a clean pair", False, str(exc))

    bad_a = dict(env_a)
    bad_b = dict(env_b)
    bad_b["HOME"] = "/other"
    try:
        assert_single_variable(bad_a, bad_b, "JACK_DYN_MEM_SUFFICIENCY_GATE")
    except SystemExit:
        t.ok("rejected: two variables differ", True)
    else:
        t.ok("rejected: two variables differ", False, "the checker did not fire")

    bad_a2 = dict(env_a)
    bad_a2["JACK_DYN_MEM_SUFFICIENCY_GATE"] = "0"
    try:
        assert_single_variable(bad_a2, env_b, "JACK_DYN_MEM_SUFFICIENCY_GATE")
    except SystemExit:
        t.ok("rejected: control carries the flag as falsy", True)
    else:
        t.ok("rejected: control carries the flag as falsy", False, "the checker did not fire")

    bad_b3 = dict(env_b)
    bad_b3["JACK_DYN_MEM_SUFFICIENCY_GATE"] = "true"
    try:
        assert_single_variable(env_a, bad_b3, "JACK_DYN_MEM_SUFFICIENCY_GATE")
    except SystemExit:
        t.ok("rejected: treatment value is not the literal '1'", True)
    else:
        t.ok("rejected: treatment value is not the literal '1'", False, "the checker did not fire")

    # --- #711: a GROUP is one treatment, and it must move whole
    #
    # The group is the first arm for which "one variable" means one *treatment* rather than one
    # env key. Both halves are asserted: the clean group is ACCEPTED (so the feature works at all),
    # and a half-applied group is REFUSED (so the acceptance is not simply weakened).
    print("-- the #711 four-switch group")
    t.eq("the group names exactly the four companion switches", flags_of(COMPANION_FLAG_GROUP),
         ["JACK_COMPANION", "JACK_COMPANION_MEMORY", "JACK_COMPANION_STEER",
          "JACK_COMPANION_INTERRUPT"])
    t.eq("a single name is a one-element group", flags_of("JACK_SAGE_REPLACES"),
         ["JACK_SAGE_REPLACES"])
    t.eq("the group is in KNOWN_FLAGS so it is scrubbed too", COMPANION_FLAG_GROUP in KNOWN_FLAGS, True)

    # Inherited members must be scrubbed from the control: the base carries all three, set falsy.
    gbase = {
        "PATH": "/usr/bin",
        "JACK_COMPANION": "1",
        "JACK_COMPANION_MEMORY": "1",
        "JACK_COMPANION_STEER": "1",
        "JACK_COMPANION_INTERRUPT": "1",
    }
    ga, gb, gdiff = build_arm_envs(gbase, COMPANION_FLAG_GROUP, "B")
    t.eq("every group member is scrubbed from the control", [k for k in ga if k.startswith("JACK_")], [])
    t.eq("diff is exactly the whole group", gdiff, set(flags_of(COMPANION_FLAG_GROUP)))
    try:
        assert_single_variable(ga, gb, COMPANION_FLAG_GROUP)
        t.ok("assert_single_variable accepts a whole group", True)
    except SystemExit as exc:
        t.ok("assert_single_variable accepts a whole group", False, str(exc))

    half_a = dict(ga)
    half_a["JACK_COMPANION_STEER"] = "1"
    try:
        assert_single_variable(half_a, gb, COMPANION_FLAG_GROUP)
    except SystemExit:
        t.ok("rejected: a member left behind in the control (half a group)", True)
    else:
        t.ok("rejected: a member left behind in the control (half a group)", False,
             "the checker did not fire")

    half_b = dict(gb)
    del half_b["JACK_COMPANION_MEMORY"]
    try:
        assert_single_variable(ga, half_b, COMPANION_FLAG_GROUP)
    except SystemExit:
        t.ok("rejected: a member missing from the treatment", True)
    else:
        t.ok("rejected: a member missing from the treatment", False, "the checker did not fire")

    fourth_a = dict(ga)
    fourth_b = dict(gb)
    fourth_b["HOME"] = "/other"
    try:
        assert_single_variable(fourth_a, fourth_b, COMPANION_FLAG_GROUP)
    except SystemExit:
        t.ok("rejected: a fourth key differs alongside the group", True)
    else:
        t.ok("rejected: a fourth key differs alongside the group", False, "the checker did not fire")

    # Whitespace around a member is cosmetic; a REPEATED member is not, because the diff is a set
    # and a duplicate would collapse silently while the reader counted two switches.
    t.eq("spaces around a member are trimmed", flags_of(" A , B "), ["A", "B"])
    try:
        flags_of(" A , A ")
    except SystemExit:
        t.ok("rejected: the group repeats a switch", True)
    else:
        t.ok("rejected: the group repeats a switch", False, "the checker did not fire")

    # --- #549: the fold-reachability preconditions
    #
    # The dynmem fixture only folds at the pinned window, and the gate under test is reached only
    # through a fold. Both are asserted here so a future edit cannot silently un-pin the window or
    # lose the fold preflight, which is exactly how run ab549c measured nothing in 52 sessions.
    print("-- #549 fold reachability")
    t.eq("context window is pinned, not inherited", CONTEXT_WINDOW_PIN, "24000")
    t.eq(
        "the dynmem gate is treated as fold-dependent",
        "JACK_DYN_MEM_SUFFICIENCY_GATE" in FOLD_DEPENDENT_FLAGS,
        True,
    )
    t.eq(
        "the non-fold flag is NOT gated on a fold",
        "JACK_SAGE_REPLACES" in FOLD_DEPENDENT_FLAGS,
        False,
    )

    # count_folds reads the real marker out of a debug log, and must not be fooled by a log that
    # merely mentions the phrase (the transcript-jsonl false positive that made me misdiagnose).
    with tempfile.TemporaryDirectory() as td:
        folded = os.path.join(td, "folded.debug")
        with open(folded, "w", encoding="utf-8") as fh:
            fh.write("noise\n[1] jack-fold: folded older=4 tail=16\n[2] jack-fold: folded older=2 tail=17\n")
        t.eq("count_folds counts committed folds", count_folds(folded), 2)

        empty = os.path.join(td, "empty.debug")
        with open(empty, "w", encoding="utf-8") as fh:
            fh.write("[1] jack-fold: ask-kept sid=x\n")
        t.eq("count_folds is 0 when nothing folded", count_folds(empty), 0)
        t.eq("count_folds of a missing log is 0, not an exception", count_folds(os.path.join(td, "nope")), 0)

    # --- statistics against hand-computed values
    print("-- statistics (hand-computed pins)")
    t.close("Fisher [[0,3],[3,0]] two-sided p = 0.1", fisher_exact_two_sided(0, 3, 3, 0), 0.1)
    t.close("Fisher [[2,2],[2,2]] two-sided p = 1.0", fisher_exact_two_sided(2, 2, 2, 2), 1.0)
    t.close("McNemar b=10,c=0 two-sided = 2/1024", mcnemar_exact(10, 0), 2 / 1024)
    t.close("McNemar b=3,c=3 two-sided = 1.0", mcnemar_exact(3, 3), 1.0)
    t.close("McNemar b=0,c=0 = 1.0", mcnemar_exact(0, 0), 1.0)

    u, p_lo, p_hi, p_two = mann_whitney_exact([1, 2, 3], [4, 5, 6])
    t.close("Mann-Whitney U for [1,2,3] vs [4,5,6] = 0", u, 0.0)
    t.close("Mann-Whitney one-sided = 1/20", p_lo, 0.05)
    t.close("Mann-Whitney two-sided = 0.1", p_two, 0.1)

    diffs = [5.0] * 10
    lo, hi = bootstrap_ci(diffs, n_resamples=200, seed=1)
    t.ok("bootstrap CI of a constant sample is that constant", lo == 5.0 and hi == 5.0, f"[{lo},{hi}]")
    diffs2 = [float(i) for i in range(20)]
    a = bootstrap_ci(diffs2, n_resamples=500, seed=7)
    b = bootstrap_ci(diffs2, n_resamples=500, seed=7)
    t.eq("bootstrap is deterministic for a fixed seed", a, b)

    # --- verdicts from those same tables
    print("-- verdict logic")
    rows = [
        {
            "metric": "primary",
            "type": "rate",
            "n_pairs": 26,
            "control_mean": 0.0,
            "treatment_mean": 1.0,
            "mean_diff": 1.0,
            "relative_change": None,
            "relative_change_note": "undefined (control mean 0)",
            "ci95": [1.0, 1.0],
            "p_value": 2 / 1024,
        }
    ]
    v, _ = decide(rows, {"primary": "primary", "min_n": 10, "guards": {}})
    t.eq("clean improving effect -> KEEP", v, "KEEP")

    rows_null = [dict(rows[0], mean_diff=0.0, ci95=[-0.3, 0.3], p_value=1.0)]
    v, _ = decide(rows_null, {"primary": "primary", "min_n": 10, "guards": {}})
    t.eq("CI includes 0 -> INCONCLUSIVE", v, "INCONCLUSIVE")

    rows_small = [dict(rows[0], n_pairs=3)]
    v, _ = decide(rows_small, {"primary": "primary", "min_n": 10, "guards": {}})
    t.eq("n below the pre-registered minimum -> INCONCLUSIVE", v, "INCONCLUSIVE")

    rows_neg = [dict(rows[0], mean_diff=-1.0, ci95=[-1.0, -1.0])]
    v, _ = decide(rows_neg, {"primary": "primary", "min_n": 10, "guards": {}})
    t.eq("significant wrong direction -> KILL", v, "KILL")

    rows_guard = [
        rows[0],
        {
            "metric": "guard",
            "type": "rate",
            "n_pairs": 26,
            "control_mean": 0.9,
            "treatment_mean": 0.2,
            "mean_diff": -0.7,
            "relative_change": None,
            "relative_change_note": None,
            "ci95": [-0.9, -0.5],
            "p_value": 0.001,
        },
    ]
    v, _ = decide(rows_guard, {"primary": "primary", "min_n": 10, "guards": {"guard": 0.8}})
    t.eq("guard failure -> INCONCLUSIVE, not KEEP", v, "INCONCLUSIVE")

    # --- determinism of the shipped example fixture
    print("-- determinism")
    with tempfile.TemporaryDirectory() as td:
        p = os.path.join(td, "selftest.jsonl")
        with open(p, "w", encoding="utf-8") as fh:
            fh.write(json.dumps(example_record()) + "\n")
        d1 = fixture_digest(p)
        d2 = fixture_digest(p)
        t.eq("fixture digest is stable", d1, d2)
        loaded = load_fixture(p)
        t.eq("example fixture loads", len(loaded), 1)

        # The shipped example under fixtures/ must validate too, when present.
        here = os.path.dirname(os.path.abspath(__file__))
        shipped = os.path.join(here, "fixtures", "example.jsonl")
        if os.path.exists(shipped):
            try:
                load_fixture(shipped)
                t.ok("shipped fixtures/example.jsonl validates", True)
            except SystemExit as exc:
                t.ok("shipped fixtures/example.jsonl validates", False, str(exc))
        else:
            t.ok("shipped fixtures/example.jsonl validates", False, "missing")

    print()
    if t.failures:
        print(f"self-test: FAIL ({len(t.failures)} check(s): {', '.join(t.failures)})")
        return 1
    print("self-test: PASS")
    return 0


# --------------------------------------------------------------------------- main
def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fixtures", default=None, help="fixture directory (default: ./fixtures)")
    sub = parser.add_subparsers(dest="mode", required=True)

    p_ver = sub.add_parser("verify-fixture", help="validate fixture schema and boundary arithmetic")
    p_ver.add_argument("name", nargs="?", default=None)
    p_ver.add_argument("--all", action="store_true")
    p_ver.set_defaults(func=cmd_verify_fixture)

    p_run = sub.add_parser("run", help="run one arm")
    p_run.add_argument("--arm", choices=["A", "B"], required=True,
                       help="A = flag absent, B = flag set to 1")
    p_run.add_argument("--flag", required=True, help="the environment variable under test")
    p_run.add_argument("--fixture", required=True)
    p_run.add_argument("--jack", default=None, help="path to a built jack binary (never built here)")
    p_run.add_argument("--arm-module", default=None,
                       help="python file supplying extract(rec, truth, outputs) and "
                            "witness(run_dir, events); this is how an arm is expressed without "
                            "editing the harness")
    p_run.add_argument("--out", default=None,
                       help="run-root (default: $AB_FLAG_ROOT, else ./.ab-runs)")
    p_run.add_argument("--run-tag", default=None)
    p_run.add_argument("--seed", type=int, default=0)
    p_run.add_argument("--jack-arg", action="append", default=[],
                       help="extra argv element passed to jack, verbatim and identically in BOTH "
                            "arms (e.g. --jack-arg=--allowed-tools --jack-arg=Bash). Repeatable. "
                            "Use it to trim the ~16k-token tool definitions, which otherwise force "
                            "the context window, fold budget and fixture size up together. Never "
                            "use it to pass the flag under test: that must reach the arms only "
                            "through the environment, or the invariant check can no longer see it.")
    p_run.add_argument("--dry-run", action="store_true",
                       help="write the plan and prove the invariant; execute no turn")
    p_run.set_defaults(func=cmd_run)

    p_score = sub.add_parser("score", help="compare arm A against arm B")
    p_score.add_argument("--root", required=True)
    p_score.add_argument("--fixture", required=True)
    p_score.add_argument("--thresholds", default=None,
                         help="pre-registered threshold file (primary, min_n, guards)")
    p_score.add_argument("--json-out", default=None)
    p_score.add_argument("--seed", type=int, default=0)
    p_score.set_defaults(func=cmd_score)

    p_smoke = sub.add_parser("smoke", help="pre-block check: the ON arm acts, the OFF arm does not")
    p_smoke.add_argument("--root", required=True)
    p_smoke.add_argument("--fixture", required=True)
    p_smoke.set_defaults(func=cmd_smoke)

    p_self = sub.add_parser("self-test", help="prove the instrument works, with no node or build")
    p_self.set_defaults(func=cmd_self_test)

    args = parser.parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
