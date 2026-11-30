"""The arm definitions shared by the #711 and #640 bench queues.

ONE place knows what each arm sets. The renderer, the smoke gate, the analysis and the
pre-flight check all import from here, so an arm cannot be rendered one way and judged another
-- which is the failure mode that let two earlier A/Bs run inert and still report numbers.

Three rules this file encodes, each with the measurement behind it:

1. **The control is ABSENT, not falsy.** `build_arm_envs` in the frozen instrument
   (`conformance/ab/flag-gated/run_ab.py`) already made this argument and enforced it: a switch
   set to `0` is a different environment from one that was never set, and only the absent form
   is the shipped default. So an OFF arm here carries none of the treatment keys at all.
2. **One treatment per pair.** Each pair differs by exactly the keys the pair is about, and
   :func:`treatment_diff` is asserted in the pre-flight check rather than assumed.
3. **A witness that differs between arms is not a witness.** The switch keys are the ONLY
   difference; everything else (verify, memory gate) is byte-identical across every arm of a
   set, so a reading is attributable to the switch and not to the base.

`JACK_VERIFY_DONE_CHECK` and `JACK_SAGE_MEMORY_GATE` are carried in every arm because the #592
control ran with both (`conformance/ab/graph-planner/592-ab611-split-queue.sh`), and a pair that
drops them differs by more than the flag under test.
"""

from __future__ import annotations

#: Every arm of every set carries these, identically. Anything that is not the treatment lives
#: here; if it moved per-arm it would be a second variable.
BASE_ENV: dict[str, str] = {
    "JACK_VERIFY_DONE_CHECK": "1",
    "JACK_SAGE_MEMORY_GATE": "1",
}

#: #711 S1-S4: the companion switches, as one group. The group is the treatment -- the frozen
#: instrument refuses a partially applied group (`assert_single_variable`), because a cell with
#: the memory duty armed and the steer desk not is measuring something other than "the
#: companion".
COMPANION_SWITCHES: tuple[str, ...] = (
    "JACK_COMPANION",
    "JACK_COMPANION_MEMORY",
    "JACK_COMPANION_STEER",
    "JACK_COMPANION_INTERRUPT",
)

#: #640: the switch that arms the reasoning agent at all
#: (crates/jack-core/src/reasoning.rs:103 `ENV_REASONING_AGENT`).
REASONING_AGENT_SWITCH = "JACK_REASONING_AGENT"

#: #721 phase 2: the kind-name fallback, off by default
#: (crates/jack-core/src/reasoning.rs:234 `ENV_REASONING_DIRECTIVE_NAME_MAP`). It runs only when
#: the letter parse found no label, so it can only ever move replies out of `malformed` into
#: `applied`; that is what makes `mapped > 0` and a lower `malformed` a meaningful check rather
#: than a restatement of `applied`.
NAME_MAP_SWITCH = "JACK_DIRECTIVE_NAME_MAP"

#: The arm sets, as the ordered pairs/triples the queue runs. The ORDER is the order the launcher
#: runs them in, and it is control-first on purpose: if a run has to be abandoned part-way, the
#: arm that was spent first is the one every later comparison needs.
ARMS: dict[str, dict[str, dict[str, str]]] = {
    # #711 companion A/B, per the frozen instrument (MR 1816): OFF vs the four switches ON.
    "711": {
        "off": {},
        "on": {name: "1" for name in COMPANION_SWITCHES},
    },
    # #640 reasoning-agent relaunch, three arms. `on` is the arm the earlier 9-trial A/B ran;
    # `on-map` adds #721's name mapping on top of it, so `on` vs `on-map` holds the window, the
    # consult and the pick fixed and changes only how a named reply is parsed.
    "640": {
        "off": {},
        "on": {REASONING_AGENT_SWITCH: "1"},
        "on-map": {REASONING_AGENT_SWITCH: "1", NAME_MAP_SWITCH: "1"},
    },
}

#: The pairs each set must be judged on, in the order the smoke gate reports them.
#:
#: #640's third arm is checked against `on`, not against `off`: `mapped` is a SUBSET of
#: `applied` (#721 phase 2 counts it that way), so comparing it to the control would say nothing
#: about the name map and everything about the window.
PAIRS: dict[str, tuple[tuple[str, str], ...]] = {
    "711": (("off", "on"),),
    "640": (("off", "on"), ("on", "on-map")),
}

#: Which counter blocks each set's smoke gate reads, and from WHERE. This is the fact that
#: decides whether a gate can read its own evidence at all, so it is stated rather than implied.
#:
#: * #711 -- `companion_steer`/`memory_duty` are attached to EVERY terminal `result` frame,
#:   zeros included (crates/jack-tui/src/stream_json.rs:643,652). The agent's teed stream
#:   (`agent/jack.txt`) carries them, so the gate reads the frame and needs nothing special.
#: * #640 -- `reasoning_directives` now rides the SAME terminal frame, built the same way
#:   (crates/jack-tui/src/stream_json.rs), so a scored trial reads it with no adapter flags --
#:   which is exactly what made it invisible before.
#:   The one asymmetry with #711 is deliberate: when the agent is ARMED the block is attached
#:   zeros-included; when it is OFF the key is ABSENT, because no directive call is ever made and
#:   five zeros would claim a measurement nobody took. So the OFF arm's reading is "no field",
#:   and that is zero action rather than an unmeasured trial.
#:
#: Both sets therefore read the frame, and nothing here needs `--debug`.
EVIDENCE: dict[str, str] = {
    "711": "frame",
    "640": "frame",
}


def arm_env(set_name: str, arm: str) -> dict[str, str]:
    """The full in-container env for one arm: the shared base plus that arm's treatment.

    Returned as a fresh dict so a caller cannot mutate the module's tables.
    """
    if set_name not in ARMS:
        raise SystemExit(f"arm_env: unknown set {set_name!r}; known: {sorted(ARMS)}")
    if arm not in ARMS[set_name]:
        raise SystemExit(
            f"arm_env: unknown arm {arm!r} in set {set_name!r}; known: {sorted(ARMS[set_name])}"
        )
    env = dict(BASE_ENV)
    env.update(ARMS[set_name][arm])
    return env


def treatment_diff(set_name: str, arm_a: str, arm_b: str) -> set[str]:
    """The keys on which two arms differ. The pre-flight check asserts this is what it meant.

    Computed over the union of keys, and over the FULL env (base included) so a base key that
    was accidentally made per-arm shows up here rather than in a results table three days later.
    """
    a = arm_env(set_name, arm_a)
    b = arm_env(set_name, arm_b)
    return {k for k in set(a) | set(b) if a.get(k) != b.get(k)}


def expected_diff(set_name: str, arm_a: str, arm_b: str) -> set[str]:
    """The keys two arms are ALLOWED to differ by: their treatment, and nothing else."""
    a = ARMS[set_name][arm_a]
    b = ARMS[set_name][arm_b]
    return {k for k in set(a) | set(b) if a.get(k) != b.get(k)}


def env_lines(env: dict[str, str], indent: str = "      ") -> list[str]:
    """The env block for a harbor job yaml, keys sorted so two renders are byte-identical."""
    return [f"{indent}{k}: \"{env[k]}\"" for k in sorted(env)]
