"""The arm definitions shared by the #711, #640 and #680 bench queues.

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

The base env is the **#698 r2 base env**, not the #592 graph-planner control's two keys. #728's
acceptance is that a rendered OFF yaml differs from the #698 r2 yaml only by job name, jobs dir
and prefix path; a pair carrying a different base would differ from #698 by more than the
treatment, and the comparison would be against a different system.

That distinction is not cosmetic. The #592 control set `JACK_SAGE_MEMORY_GATE=1` and provisioned
no judge; #698 set the gate `off` and provisioned the **library judge**
(`JACK_JUDGE_MODE=library` plus its child and managed-config paths). Rendering only the two #592
keys produced a yaml whose container has no library judge at all -- half of what #728 was filed
about.

A fourth case, #680, is in this queue because it breaks the frame rule rather than rule 1: its
switch has **no counter at all**. `JACK_TOOL_DESC_CAP` caps how many bytes of prose each
advertised tool description may carry (crates/jack-cli/src/surface.rs, `cap_description`), so
what proves it reached the process is not a number going up -- it is the tool prefix getting
SMALLER, with the truncation marker on every text that was cut. A counter-based gate would read
zero on a perfectly armed arm and call it inert, which is the failure this whole directory
exists to prevent. #680's evidence is therefore the built surface itself
(`jack --dump-tools --json`), compared between its two arms, and its gate lives in `smoke.py`'s
680 branch instead of in the frame reader.
"""

from __future__ import annotations

#: Every arm of every set carries these, identically. Anything that is not the treatment lives
#: here; if it moved per-arm it would be a second variable.
#:
#: Copied key-for-key from `ab698b-r2-off.yaml` / `-on.yaml`, the reference yamls for the one
#: #698 run that produced a valid result. Each entry is there for a reason #698 recorded:
#:
#:   * `JACK_VERIFY_STOP_GATE_RELAY=0` -- the #661(B) stop-gate relay pinned OFF, leaving the
#:     done-check as the only verify gate. Absent, the product default decides; "the default
#:     happened to match" is a weaker statement than "it was pinned".
#:   * `JACK_VERIFY_DONE_CHECK=1` -- the done-check on, as in both #698 arms.
#:   * `JACK_JUDGE_MODE=library`, `JACK_JUDGE_CHILD`, `JACK_JUDGE_MANAGED_CONFIG` -- the
#:     library judge reading the hunch child and its managed config from the `/opt/jack-judge`
#:     and `/opt/jack-config` mounts the renderer emits. Without those mounts these paths do
#:     not exist and the judge silently resolves to the HTTP one -- the "no judge" failure #728
#:     is about. The managed config is not optional: env-only library configuration degrades to
#:     a low-accuracy single-token mode without saying so (crates/jack-dynmem/src/judge.rs,
#:     the #224 trap).
#:   * `JACK_REASONING_AGENT=off` -- held off across #698. The #640 ON arms override it to "1",
#:     so that pair still differs by exactly that one key.
#:   * `JACK_SAGE_MEMORY_GATE=off` -- **off, not "1"**. The #592 control set it to 1, but #698
#:     did not: the gate is not the memory tier switch (`JACK_SAGE_MEMORY_TIER` is), and
#:     leaving it on makes the managed local judge download a sidecar before the first turn.
#:     #698 turned it off for exactly that reason.
#:
#: Deliberately NOT here: `JACK_TRANSCRIPT_DENSE` and `JACK_CONFIG_DIR` / the `/opt/jack-store`
#: mount, which were #698's own memory-tier treatment rather than part of the constant base.
BASE_ENV: dict[str, str] = {
    "JACK_VERIFY_STOP_GATE_RELAY": "0",
    "JACK_VERIFY_DONE_CHECK": "1",
    "JACK_JUDGE_MODE": "library",
    "JACK_JUDGE_CHILD": "/opt/jack-judge/bin/jack-hunch",
    "JACK_JUDGE_MANAGED_CONFIG": "/opt/jack-config/judge-managed.json",
    "JACK_REASONING_AGENT": "off",
    "JACK_SAGE_MEMORY_GATE": "off",
    # The two reasoning ceilings, raised from their shipped defaults for THIS deployment.
    #
    # These are base keys, not treatment: both arms of a pair get them, so the pair still differs
    # by exactly its treatment. They belong here because latency is a property of the deployment
    # and not of the domain -- docs/spec/dynmem/reasoning-agent.md:920 says exactly that, and makes
    # both per-run overridable for this reason.
    #
    # The shipped defaults abort every directive call on this hardware, which is not a quality
    # claim but an unreachability one. Measured on jetson-agx-orin, Qwen3.6-35B-A3B on :8080:
    # `model-call ttfb_ms=2417 total_ms=6206`, i.e. the first token alone arrives three times after
    # JACK_DIRECTIVE_TIMEOUT_MS (800). The symptom is not a slow arm, it is a dead one: every
    # consult reads `reason=directive-unanswered`, which the product correctly reports and which
    # reads in the A/B as "the agent did nothing". Raising the ceiling is what turned that into an
    # answered call in the smoke (`reason=nothing-relevant`, `matched=1 calls=1`).
    #
    # Precedent: JACK_DECISION_TIMEOUT_MS carries the same story in its own doc comment
    # (crates/jack-core/src/reasoning.rs:432) -- raised 400 -> 1 500 after a run in which "every
    # decision call failed" at 565-600 ms of endpoint latency. 8 000 clears the measured 6.2 s
    # worst case with margin; the whole-choice budget self-widens to
    # max(3 000, directive + decision) so the guard stays above the sum.
    "JACK_REASONING_DIRECTIVE_MS": "8000",
    "JACK_REASONING_DECISION_MS": "8000",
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

#: #680 step 2: the tool-description byte budget, off by default
#: (crates/jack-config/src/lib.rs:605 `TOOL_DESC_CAP_KEYS`, :612 `tool_desc_cap`).
#:
#: The value is a BYTE budget, and only a positive integer arms it: unset, empty, `0`, negative and
#: every malformed value all parse to "off" (that function, and its test
#: `tool_desc_cap_is_off_unless_positive_integer`). So the OFF arm is `{}` -- absent, per rule 1 --
#: and the treatment is this one key.
#:
#: `800` is not a number chosen here: it is the budget the merged measurement (MR 1854, commit
#: `6a26d36a1`, "Relates to #680: cap the tool-description prose behind a default-off switch")
#: actually ran, and the budget `crates/jack-cli/tests/tool_desc_cap_680.rs` pins as
#: `CAP: usize = 800`. That measurement went through the real wire on one task (two fresh `-p`
#: runs, one scripted gateway, three model calls each): tool description bytes 48,412 -> 16,140
#: (-66.7%), whole request body 96,441 -> 69,784 (-27.6%), and the token ledger's own `tools`
#: bucket 19,729 -> 14,945 -- 4,784 tokens off EVERY request, with history, recall and the tool
#: list unchanged. A different number here would make this queue measure a budget nobody has
#: measured, and its result would be attributable to the budget rather than to the switch.
TOOL_DESC_CAP_SWITCH = "JACK_TOOL_DESC_CAP"
TOOL_DESC_CAP_BUDGET = "800"

#: The marker `cap_description` appends to a shortened text. Its PRESENCE is the direct witness
#: that the cap fired (crates/jack-cli/src/surface.rs:120 `TRUNCATION_MARKER`), and its ABSENCE in
#: the off arm is the proof the off path is byte-identical. Quoted verbatim, trailing space
#: included, so a reworded marker in the product shows up here as a gate that stops recognising it
#: rather than as one that silently passes.
TOOL_DESC_MARKER = "[description truncated at "

#: #721 phase 2: the kind-name fallback, off by default
#: (crates/jack-core/src/reasoning.rs:234 `ENV_REASONING_DIRECTIVE_NAME_MAP`). It runs only when
#: the letter parse found no label, so it can only ever move replies out of `malformed` into
#: `applied`; that is what makes `mapped > 0` and a lower `malformed` a meaningful check rather
#: than a restatement of `applied`.
NAME_MAP_SWITCH = "JACK_DIRECTIVE_NAME_MAP"

#: #606: the operator switch that lets a spent budget reach a decision at all
#: (crates/jack-core/src/planner.rs, `STAGNATION_SWITCH`). Its own contract says what OFF means:
#: "no forced re-plan, no budget steer". It is the ONE switch for both of #606's behaviours, so
#: `PlanGate::take_deliver` consults it first and a run with it off cannot be steered.
#:
#: This set differs from every other in one way that has to be stated rather than assumed: the
#: treatment is not only this key. `budget_pressure` needs a **declared** ceiling, and the only
#: caller that declares one is `--timeout` (crates/jack-cli/src/turn.rs, `run_budget`). So BOTH
#: arms of this set are run with a `--timeout`, and the pair still differs by exactly one key.
#: Without the ceiling the ON arm is inert for a second, independent reason and the run would
#: measure nothing -- the "armed but never reachable" failure this directory exists to prevent.
STAGNATION_SWITCH = "JACK_STAGNATION"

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
    # #680 step 2, two arms. The capped arm is named `cap`, not `on`, on purpose: in #711 and #640
    # `on` means "the companion / reasoning treatment is armed", and this switch is a byte budget
    # rather than an arming. The smoke's OFF/ON split is "is the treatment dict empty", so any
    # non-empty name works and `cap` says what it is.
    "680": {
        "off": {},
        "cap": {TOOL_DESC_CAP_SWITCH: TOOL_DESC_CAP_BUDGET},
    },
    # #606: the budget steer, OFF vs armed. Both arms carry the injected `--timeout` (see
    # `STAGNATION_SWITCH`), so the pair's ONLY difference is the switch, exactly as rule 2
    # requires -- the ceiling is shared context, not treatment.
    "606": {
        "off": {},
        "on": {STAGNATION_SWITCH: "1"},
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
    # #680 is one pair and that pair is the whole set: the capped surface against the shipped one.
    # No third arm -- a second budget would answer "which budget", a different question from "did
    # the switch reach the surface", and this queue answers only the second.
    "680": (("off", "cap"),),
    # #606 is one pair: the budget steer against the shipped behaviour. Both arms declare the
    # same ceiling, so the pair is the switch and nothing else.
    "606": (("off", "on"),),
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
#: * #680 -- **not a frame, and no counter either.** The cap's armed signature is a SMALLER tool
#:   prefix plus a truncation marker in the cut descriptions, so the gate reads the advertised
#:   surface (`jack --dump-tools --json`) and compares the two arms on it. That report is the same
#:   builder a live turn publishes (`surface::advertised_tool_definitions`, #216), and the cap is
#:   resolved once at surface assembly (`tool_desc_cap_from_env`), not per turn -- so a live frame
#:   would cost a model call and add no evidence. `"surface"` is the value that says "judged
#:   without a turn".
#: * #606 -- **neither a frame counter nor a surface.** The steer is a meta `User` row appended to
#:   the transcript: it never becomes a tool call, so no frame counter can see it, and it is not a
#:   property of the advertised surface. What proves it fired is the debug sink's own
#:   `[deliver] steer applied` line, written at the push site (crates/jack-core/src/agent.rs,
#:   `apply_deliver_steer`). `"marker"` is the value that says "judged from the debug sink, and the
#:   trial must be run with `--debug`".
EVIDENCE: dict[str, str] = {
    "711": "frame",
    "640": "frame",
    "680": "surface",
    "606": "marker",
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
