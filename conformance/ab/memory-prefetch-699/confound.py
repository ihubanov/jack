#!/usr/bin/env python3
"""#699 stage-1 confound gate — the two arm yamls must differ by EXACTLY three facts.

    python3 confound.py gate        # certify the pair (exit 0 = may launch, 1 = must not)
    python3 confound.py deltas      # print the normalised diff the gate reads
    python3 confound.py self-test   # positive controls: prove the gate CAN fail

Why this file exists rather than a `sed`/`diff` pair (block 4's approach): a textual
normaliser can only blank the spellings someone remembered to list. This one parses both
yamls with a YAML parser, walks the resulting documents, and compares *facts* — so a delta
introduced in a form nobody anticipated (a reordered block, a changed mount source, an extra
task, a different concurrency) is still a delta. Comments and blank lines are stripped by the
parser, which is deliberate: the two arms' PROSE may differ (each header argues its own
case); their FACTS may not.

Three facts are allowed to differ, and the gate says why each one is legitimate:

    job_name                              the arms must be nameable apart
    agents[0].env.JACK_MEMORY_PREFETCH    the stage switch: unset (control) vs truthy (treatment)
    agents[0].env.JACK_CONFIG_DIR         per-arm config home, so no arm sees the other's state
                                          and the node-load guard is per-arm attributable

Every other leaf must be identical, including the binary mount source, the task list, the
judge wiring, n_attempts and n_concurrent_trials. That last one is load-bearing under the
supervisor's correction: the arms run SIDE BY SIDE, so an unequal concurrency between arms
would put a different CPU load behind each arm and manufacture the very confound the
correction exists to remove. It is therefore a gate failure, not a note.

This gate validates the INSTRUMENT. It runs no arm, spends no trial, and its success line
says so — a green gate is never an A/B result.
"""

from __future__ import annotations

import argparse
import copy
import difflib
import json
import sys
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
CONTROL = HERE / "699-s1-control.yaml"
TREATMENT = HERE / "699-s1-prefetch.yaml"

STAGE_SWITCH = "JACK_MEMORY_PREFETCH"
CONFIG_DIR = "JACK_CONFIG_DIR"
ALLOWED_LEAVES = {"job_name", STAGE_SWITCH, CONFIG_DIR}

# The switch's own truthiness rule (crates/jack-config/src/lib.rs, bash_observe_enabled):
# only these four spellings enable it; unset, empty and every malformed value leave it off.
TRUTHY = {"1", "true", "yes", "on"}

# The pre-registered constants this gate pins against the yamls. Stated once so the yaml and
# the pre-registration cannot drift: 41 tasks x 2 attempts x 2 arms = 164 trials.
TASK_COUNT = 41
ATTEMPTS = 2
ARMS = 2
CONCURRENCY = 2
DERIVED_TRIALS = TASK_COUNT * ATTEMPTS * ARMS

ABSENT = "<absent>"


class GateError(Exception):
    """A confound, a schema drift, or a violated pre-registered constant."""


# --------------------------------------------------------------------------- loading


def load(path: Path) -> dict:
    with open(path, encoding="utf-8") as handle:
        doc = yaml.safe_load(handle)
    if not isinstance(doc, dict):
        raise GateError(f"{path.name}: not a YAML mapping")
    return doc


def canonical(doc: dict, *, drop=(), blank_job: bool = False) -> str:
    """A stable rendering of the FACTS in a yaml. Comments are already gone (parsed)."""
    clone = copy.deepcopy(doc)
    if blank_job:
        clone["job_name"] = "<job_name>"
    env = clone["agents"][0].get("env") or {}
    for key in drop:
        env.pop(key, None)
    return json.dumps(clone, sort_keys=True, indent=2, ensure_ascii=False) + "\n"


# --------------------------------------------------------------------------- delta walk


def leaves(value, path="") -> dict[str, object]:
    """Flatten a document to {path: leaf}. Lists keep their indices so a reorder is a delta."""
    found: dict[str, object] = {}
    if isinstance(value, dict):
        if not value:
            found[path or "<root>"] = "{}"
        for key, item in value.items():
            found.update(leaves(item, f"{path}.{key}" if path else str(key)))
    elif isinstance(value, list):
        if not value:
            found[path or "<root>"] = "[]"
        for index, item in enumerate(value):
            found.update(leaves(item, f"{path}[{index}]"))
    else:
        found[path] = value
    return found


def raw_delta(control: dict, treatment: dict) -> dict[str, tuple[object, object]]:
    """Every leaf that differs, keyed by its dotted path. Missing leaves count as a delta."""
    a, b = leaves(control), leaves(treatment)
    delta: dict[str, tuple[object, object]] = {}
    for path in sorted(set(a) | set(b)):
        av, bv = a.get(path, ABSENT), b.get(path, ABSENT)
        if av != bv:
            delta[path] = (av, bv)
    return delta


def short(path: str) -> str:
    """The bare fact name, so the allowed-set comparison is not fooled by nesting."""
    return path.rsplit(".", 1)[-1]


# --------------------------------------------------------------------------- schema


def check_shape(doc: dict, label: str) -> None:
    """The keys this gate understands must all be the ones the fleet's real yamls actually use."""
    def need(cond: bool, message: str) -> None:
        if not cond:
            raise GateError(f"{label}: {message}")

    need(isinstance(doc.get("job_name"), str) and doc["job_name"], "job_name missing")
    need(isinstance(doc.get("jobs_dir"), str) and doc["jobs_dir"], "jobs_dir missing")
    agents = doc.get("agents")
    need(isinstance(agents, list) and len(agents) == 1, "agents must be a one-entry list")
    agent = agents[0]
    need(agent.get("import_path") == "jack_agent:JackAgent", "import_path drifted")
    need(isinstance(agent.get("env"), dict), "agents[0].env missing")
    datasets = doc.get("datasets")
    need(isinstance(datasets, list) and len(datasets) == 1, "datasets must be a one-entry list")
    need(isinstance(datasets[0].get("task_names"), list), "datasets[0].task_names missing")
    need(doc.get("environment", {}).get("type") == "docker", "environment.type must be docker")
    need(isinstance(doc.get("environment", {}).get("mounts"), list), "environment.mounts missing")
    for mount in doc["environment"]["mounts"]:
        need(mount.get("type") == "bind", "every mount must be a bind mount")
        need(isinstance(mount.get("source"), str) and mount["source"], "mount source missing")
        need(isinstance(mount.get("target"), str) and mount["target"], "mount target missing")
    need(isinstance(doc.get("n_attempts"), int), "n_attempts must be an int")
    need(isinstance(doc.get("n_concurrent_trials"), int), "n_concurrent_trials must be an int")


def check_constants(control: dict, treatment: dict) -> None:
    """The pre-registered constants, asserted against the files rather than assumed of them."""
    for label, doc in (("control", control), ("treatment", treatment)):
        tasks = doc["datasets"][0]["task_names"]
        if len(tasks) != TASK_COUNT:
            raise GateError(
                f"{label}: {len(tasks)} tasks, pre-registered {TASK_COUNT}")
        if len(set(tasks)) != len(tasks):
            raise GateError(f"{label}: duplicate task names in the cell")
        if doc["n_attempts"] != ATTEMPTS:
            raise GateError(f"{label}: n_attempts={doc['n_attempts']}, pre-registered {ATTEMPTS}")
        if doc["n_concurrent_trials"] != CONCURRENCY:
            raise GateError(
                f"{label}: n_concurrent_trials={doc['n_concurrent_trials']}, "
                f"pre-registered {CONCURRENCY} per arm (side by side at EQUAL concurrency)")


def check_switch_semantics(control: dict, treatment: dict) -> None:
    """The allowed delta must be the RIGHT delta, in the right direction."""
    c_env = control["agents"][0]["env"]
    t_env = treatment["agents"][0]["env"]

    if STAGE_SWITCH in c_env:
        raise GateError(
            f"control sets {STAGE_SWITCH}={c_env[STAGE_SWITCH]!r}; the control is that switch "
            f"UNSET (unset is the shipped default and the byte-identical pre-stage path)")
    if STAGE_SWITCH not in t_env:
        raise GateError(f"treatment does not set {STAGE_SWITCH}; the arm would be the control")
    value = str(t_env[STAGE_SWITCH]).strip().lower()
    if value not in TRUTHY:
        raise GateError(
            f"treatment {STAGE_SWITCH}={t_env[STAGE_SWITCH]!r} is not truthy under the "
            f"product's rule (1/true/yes/on); the arm would silently be inert")

    extra = set(t_env) - set(c_env) - {STAGE_SWITCH}
    if extra:
        raise GateError(f"treatment adds env beyond the stage switch: {sorted(extra)}")
    dropped = set(c_env) - set(t_env)
    if dropped:
        raise GateError(f"treatment drops env the control sets: {sorted(dropped)}")

    c_dir, t_dir = c_env.get(CONFIG_DIR, ""), t_env.get(CONFIG_DIR, "")
    if not c_dir or not t_dir:
        raise GateError(f"both arms must set {CONFIG_DIR} (per-arm config home)")
    if c_dir == t_dir:
        raise GateError(
            f"both arms share {CONFIG_DIR}={c_dir!r}: they would see each other's sessions and "
            f"node state, and the node-load guard would not be per-arm attributable")


# --------------------------------------------------------------------------- the gate


def run_gate(control: dict, treatment: dict, *, verbose: bool = True) -> str:
    """Raise GateError on any confound; return the certifying summary on success."""
    check_shape(control, "control")
    check_shape(treatment, "treatment")
    check_constants(control, treatment)
    check_switch_semantics(control, treatment)

    # 1. The delta set must be EXACTLY the three allowed facts — no more, and no fewer.
    delta = raw_delta(control, treatment)
    names = {short(path) for path in delta}
    unexpected = names - ALLOWED_LEAVES
    if unexpected:
        raise GateError(
            f"yamls differ by more than the arm: unexpected delta(s) {sorted(unexpected)}\n"
            + "\n".join(f"  {p}: {v[0]!r} -> {v[1]!r}" for p, v in delta.items()
                        if short(p) in unexpected))
    missing = ALLOWED_LEAVES - names
    if missing:
        raise GateError(
            f"the pair does not differ where it must: {sorted(missing)} — an arm that sets "
            f"nothing is the #604 inert-arm failure mode")

    # 2. Normalise the three away; the two documents must then be identical.
    left = canonical(control, drop=(STAGE_SWITCH, CONFIG_DIR), blank_job=True)
    right = canonical(treatment, drop=(STAGE_SWITCH, CONFIG_DIR), blank_job=True)
    if left != right:
        raise GateError(
            "after normalising the three allowed facts the yamls STILL differ:\n"
            + "".join(difflib.unified_diff(
                left.splitlines(keepends=True), right.splitlines(keepends=True),
                fromfile="control(normalised)", tofile="treatment(normalised)")))

    if verbose:
        print(render_deltas(control, treatment))
        print(f"ok   delta set is exactly {sorted(ALLOWED_LEAVES)}")
        print(f"ok   fully normalised pair is identical (drop {STAGE_SWITCH}, {CONFIG_DIR};"
              f" blank job_name)")
        print(f"ok   {TASK_COUNT} tasks x {ATTEMPTS} attempts x {ARMS} arms"
              f" = {DERIVED_TRIALS} trials, {CONCURRENCY} concurrent per arm")
    return "confound gate PASS"


def render_deltas(control: dict, treatment: dict) -> str:
    """The human-legible artifact: a unified diff of the two parsed documents."""
    left = canonical(control)
    right = canonical(treatment)
    return "".join(difflib.unified_diff(
        left.splitlines(keepends=True), right.splitlines(keepends=True),
        fromfile=CONTROL.name, tofile=TREATMENT.name))


# --------------------------------------------------------------------------- positive controls

def mutate(doc: dict, path: str, value) -> dict:
    """Deep-copied document with one leaf set — the injection the gate must catch."""
    clone = copy.deepcopy(doc)
    node = clone
    parts = path.split(".")
    for part in parts[:-1]:
        node = node[int(part)] if part.isdigit() else node[part]
    key = parts[-1]
    if value is ABSENT:
        if isinstance(node, list):
            raise SystemExit("mutate: list deletion is not used")
        node.pop(key, None)
    else:
        node[key] = value
    return clone


def self_test(control: dict, treatment: dict) -> None:
    """Every injection below MUST make the gate fail. A gate that cannot fail is not a gate.

    The first is the one §3 names: a stray variable. The rest are the deltas most likely to
    appear by accident in a pair like this one, each chosen because it would change the
    comparison rather than the prose.
    """
    dropped_task = copy.deepcopy(treatment)
    dropped_task["datasets"][0]["task_names"] = dropped_task["datasets"][0]["task_names"][:-1]

    # (description, mutated-control, mutated-treatment) — whichever side was not mutated
    # stays as the real file, so each case is exactly one injected difference.
    cases = [
        ("a stray env variable on the treatment (JACK_THINKING)",
         control, mutate(treatment, "agents.0.env.JACK_THINKING", "disabled")),
        ("a stray env variable on the control (JACK_JUDGE_MODE)",
         mutate(control, "agents.0.env.JACK_JUDGE_MODE", "child"), treatment),
        ("unequal concurrency between arms (n_concurrent_trials)",
         control, mutate(treatment, "n_concurrent_trials", 1)),
        ("a differing binary mount source",
         control, mutate(treatment, "environment.mounts.0.source",
                         "/Users/sniffski/Documents/jack592/binaries/jack-SOME-OTHER-BUILD")),
        ("a dropped task from the cell", control, dropped_task),
        ("attempts changed", control, mutate(treatment, "n_attempts", 3)),
        ("the control also setting the stage switch (both arms armed)",
         mutate(control, f"agents.0.env.{STAGE_SWITCH}", "1"), treatment),
        ("the treatment set to a non-truthy value (an inert arm)",
         control, mutate(treatment, f"agents.0.env.{STAGE_SWITCH}", "off")),
        ("both arms sharing one config home",
         control, mutate(treatment, f"agents.0.env.{CONFIG_DIR}",
                         control["agents"][0]["env"][CONFIG_DIR])),
        ("the stage switch missing from the treatment",
         control, mutate(treatment, f"agents.0.env.{STAGE_SWITCH}", ABSENT)),
    ]
    failures = 0
    for description, ctl, trt in cases:
        try:
            run_gate(ctl, trt, verbose=False)
        except GateError as err:
            print(f"ok   caught: {description}")
            print(f"       {str(err).splitlines()[0]}")
        else:
            failures += 1
            print(f"FAIL not caught: {description} — the gate is blind to this delta")

    # And the unmutated pair must still pass, or the gate is simply rejecting everything.
    try:
        run_gate(control, treatment, verbose=False)
    except GateError as err:
        failures += 1
        print(f"FAIL the unmutated pair was rejected: {err}")
    else:
        print("ok   the unmutated pair still passes (the gate is not rejecting everything)")

    if failures:
        raise SystemExit(f"gate self-test FAILED: {failures} case(s)")
    print(f"gate self-test PASS: {len(cases)} injections all caught, clean pair still accepted")


# --------------------------------------------------------------------------- main


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="#699 stage-1 confound gate")
    parser.add_argument("command", choices=("gate", "deltas", "self-test"))
    args = parser.parse_args(argv)

    control, treatment = load(CONTROL), load(TREATMENT)

    if args.command == "deltas":
        sys.stdout.write(render_deltas(control, treatment))
        return 0
    if args.command == "self-test":
        self_test(control, treatment)
        return 0

    try:
        verdict = run_gate(control, treatment)
    except GateError as err:
        print(f"GATE FAIL: {err}", file=sys.stderr)
        return 1
    print(f"GATE PASS: {verdict}.")
    print("NO ARM WAS RUN — this certifies the pair, not a result.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
