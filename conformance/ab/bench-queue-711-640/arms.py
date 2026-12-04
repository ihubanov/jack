"""The arm definitions shared by the #711, #640, #680 and #661 bench queues.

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

#: #680 lever A: the provider output-token cap, off by default
#: (`MAX_OUTPUT_TOKENS_KEYS` in crates/jack-config/src/lib.rs, read into `call_max_tokens` in
#: crates/jack-core/src/agent.rs).
#:
#: Unset, empty, unparsable and `0` all keep `AgentConfig::DEFAULT_MAX_TOKENS` (`32_000`), so the
#: OFF arm is `{}` -- absent, per rule 1. The witness is the REQUEST BODY and nothing else: the
#: terminal frame carries no `max_tokens`, `--dump-tools` opens no transport, and the debug sink
#: prints the cap only on the empty-capped RETRY line, never on an ordinary call. `wire_gateway.py`
#: is the scripted server that records the bodies; `EVIDENCE["680-maxout"] == "wire"` says so.
#:
#: `28672` is not a number chosen here: it is the value the merged MR (!1883) derived from
#: b2-control's USEFUL calls -- p99.9 24,622, maximum 27,188 tokens -- so every productive call
#: fits under it and each runaway's first call is clipped. A different number would make this cell
#: measure a budget nobody measured, and its result would be attributable to the budget rather than
#: to the switch.
MAX_OUTPUT_TOKENS_SWITCH = "JACK_MAX_OUTPUT_TOKENS"
MAX_OUTPUT_TOKENS_CAP = "28672"

#: The shipped default, restated so the OFF arm's reading is ASSERTED rather than assumed.
#: `AgentConfig::DEFAULT_MAX_TOKENS` (crates/jack-core/src/agent.rs): the `32_000` the pinned
#: gateway capture records. A default that drifts reds this gate by name instead of quietly
#: comparing two arms that both moved.
SHIPPED_MAX_TOKENS = 32_000

#: #680 lever B: the per-round thinking policy, off by default
#: (crates/jack-core/src/think_policy.rs, `THINK_POLICY_MODES` -- `adaptive` is the only value).
#:
#: Unset, empty or unrecognised resolves to `ThinkPolicy::Off`, which states NO per-round mode, so
#: the OFF arm is `{}` and its requests carry no `thinking` field at all. The witness is again the
#: request body: `adaptive` switches thinking OFF for a plain continuation round, and the wire
#: states that as `thinking: {"type": "disabled"}` (crates/jack-provider/src/wire.rs).
THINK_POLICY_SWITCH = "JACK_THINK_POLICY"
THINK_POLICY_MODE = "adaptive"

#: The exact object `adaptive` puts on a plain continuation round. Compared as a VALUE, not a
#: substring: the policy can only ever emit this one disabled shape, and a rewording in the product
#: must surface as a gate that stops recognising it rather than one that silently passes.
THINKING_DISABLED = {"type": "disabled"}

#: #661: the per-step **reasoning budget**, a NEW MODE on the SAME switch rather than a new key.
#: `JACK_THINK_POLICY=budget` keeps the #680 lever B policy shape -- the same round classifier, the
#: same "only a routine continuation is touched" rule -- and spends a capped per-call effort on it
#: instead of switching thinking off. So the OFF arm is `{}` again: an absent `JACK_THINK_POLICY`
#: resolves to `ThinkPolicy::Off`, states no per-call effort at all, and every request is the
#: shipped body byte for byte.
#:
#: `budget` IS a listed mode: it is in `THINK_POLICY_MODES`
#: (crates/jack-core/src/think_policy.rs, which now reads `["adaptive", "budget"]`), so
#: `ThinkPolicy::resolve` answers `ThinkPolicy::Budget` with no warning. This set was written
#: before the product half landed, when `budget` was still UNRECOGNISED and failed open to `Off`
#: with a warning -- which is why the activation gate, not this constant, is what says whether a
#: given build actually resolves the mode. A binary older than the product half resolves `budget`
#: to `Off`, sends the shipped body, and the gate reads that as an unarmed treatment rather than
#: a policy that did nothing.
THINK_POLICY_BUDGET_MODE = "budget"

#: The capped effort level the treatment puts on a ROUTINE continuation round -- the round after
#: ONE SUCCESSFUL single-call tool result, the same class `wants_thinking` classifies.
#:
#: `low` is not a label chosen here, it is the measured key into the numeric hint this endpoint's
#: chat template reads: `effort_hint` in crates/jack-provider/src/openai.rs maps `"low" => Some(25)`
#: because the template takes a NUMBER (`Reasoning Effort: N`) and **`low` is 25**. Measured on the
#: gateway with a real rewrite-shaped prompt at temperature 0, that numeric hint cut completion
#: tokens **496 -> 355** (openai.rs, the #640 comment above the `chat_template_kwargs` insert). The
#: TOP-LEVEL `reasoning_effort` is a different field and must never be used here: it was measured to
#: RAISE output tokens (548 vs 372 median) instead of lowering them (#597).
ROUTINE_EFFORT_CAP = "low"

#: The exact object `budget` puts on a routine continuation round, on the **Messages** wire:
#: `output_config: {"effort": "low"}` (crates/jack-provider/src/wire.rs -- a per-call effort rides
#: `output_config.effort` and WINS over the session's `request.effort`, so the one capped round is
#: the only one that says `low`). Compared as a VALUE, not a substring, exactly as
#: `THINKING_DISABLED` is: the mode can only ever emit this one capped shape, and a reworded marker
#: in the product must surface as a gate that stops recognising it rather than one that silently
#: passes.
CAPPED_OUTPUT_CONFIG = {"effort": ROUTINE_EFFORT_CAP}

#: #721 phase 2: the kind-name fallback, off by default
#: (crates/jack-core/src/reasoning.rs:234 `ENV_REASONING_DIRECTIVE_NAME_MAP`). It runs only when
#: the letter parse found no label, so it can only ever move replies out of `malformed` into
#: `applied`; that is what makes `mapped > 0` and a lower `malformed` a meaningful check rather
#: than a restatement of `applied`.
NAME_MAP_SWITCH = "JACK_DIRECTIVE_NAME_MAP"

#: #752 candidate 1: the outcome-grounded lesson rewrite, off by default
#: (crates/jack-core/src/reasoning.rs:247 `ENV_REASONING_REWRITE_OUTCOME_GROUNDED`).
#:
#: This is NOT a set of its own, and the reason is structural rather than stylistic. The rewrite is
#: reached only from `record_task_end`, which returns `Skipped(GateOff)` unless the reasoning window
#: is on (crates/jack-core/src/reasoning.rs:1831; `is_on()` is `gate` alone, :386-388), and the
#: driver builds the evidence block behind the same gate (crates/jack-cli/src/turn.rs:2994, :3008).
#: `BASE_ENV` pins `JACK_REASONING_AGENT=off`, so a standalone `off`/`on` pair differing by this key
#: ALONE would be inert in BOTH arms -- the "armed but never reachable" failure this directory
#: exists to prevent, and the one that made two earlier A/Bs measure nothing.
#:
#: So it varies on top of the armed agent, exactly as #721's name map does, and its pair is
#: `on` vs `on-og`. That also gives the brief's "same task set and attempts as the #640 arms" by
#: construction rather than by a second table that could drift: it IS the #640 cell, so the task
#: list, the repeat count and the endpoint are shared rather than restated.
#:
#: What witnesses it, and what does NOT. `"frame"` cannot read this switch: the evidence block is
#: rendered into the REWRITE MESSAGE and sent to the model (reasoning.rs:11081), never written to
#: the debug sink, so no counter and no sink line names it. The activation proof for the rewrite
#: itself is the merged shipped-binary test
#: (crates/jack-cli/tests/reasoning_task_end_write_640.rs:345 armed, :383 off), which asserts the
#: message gains the block when the switch is set and is byte-identical when it is not. The smoke
#: gate still earns its place for this arm by a different claim: it proves the SHARED agent arm is
#: live (`directives_applied > 0`) on BOTH sides, which is exactly the confound that would make
#: this pair inert twice over.
OUTCOME_GROUNDED_SWITCH = "JACK_REASONING_REWRITE_OUTCOME_GROUNDED"

#: #752 candidate 2: the code-side count fill, off by default
#: (crates/jack-core/src/reasoning.rs:266 `ENV_REASONING_REWRITE_COUNT_FILL`).
#:
#: It varies on top of the armed agent for the SAME structural reason
#: `OUTCOME_GROUNDED_SWITCH` does, and its pair is `on` vs `on-cf`: the fill is applied inside
#: `record_task_lessons` to a set the writer has already had accepted, and that function returns
#: `Skipped(GateOff)` unless the reasoning window is on. With `BASE_ENV` pinning
#: `JACK_REASONING_AGENT=off`, a standalone `off`/`on` pair differing by this key ALONE would be
#: inert in BOTH arms -- the "armed but never reachable" failure this directory exists to prevent.
#:
#: What witnesses it, and what does NOT. The fill's own debug-sink line is the witness: on,
#: `apply_count_fill` writes `#752 count fill: <kind>=taken:..,blocked:..,worked:..,rate:../..,
#: next_failed:.. ... filled=<kinds>|none` (crates/jack-core/src/reasoning.rs, the
#: `jack_provider::debug::log` at the end of `apply_count_fill`); off, that function is never
#: reached, so no such line can appear. The adapter already passes
#: `--debug-file /logs/agent/jack-debug.log` on EVERY arm, so the queue collects it with no extra
#: flag. A terminal-frame counter cannot see this switch: the fill changes what is STORED, and the
#: frame counts directives as they are consulted in the same run that writes them.
#:
#: The activation proof that the switch reaches the fill in a real process is the shipped-binary
#: test `crates/jack-cli/tests/reasoning_count_fill_752.rs` (armed: the line appears; off: it does
#: not). The smoke gate earns its place for this arm by the same different claim as `on-og`'s: it
#: proves the SHARED agent arm is live (`directives_applied > 0`) on both sides.
COUNT_FILL_SWITCH = "JACK_REASONING_REWRITE_COUNT_FILL"

#: #752 candidate 3: training-time exploration, off by default
#: (crates/jack-core/src/reasoning.rs, `ENV_REASONING_EXPLORE`).
#:
#: It varies on top of the armed agent for the same reachability reason the two switches above do:
#: exploration is forced inside `consult`, and `consult` is only reached through an armed window.
#: With `BASE_ENV` pinning `JACK_REASONING_AGENT=off`, a standalone `off`/`on` pair differing by
#: this key alone would be inert in BOTH arms.
#:
#: The treatment arm carries exploration AND the fill, because the peer measured that the fill alone
#: does nothing: a set with no lesson about a kind never learns the kind works, since the agent never
#: takes it and the fill only counts kinds already taken. Exploration supplies the takes the fill
#: counts, so the two are one treatment and the pair is `on` vs `on-exf`. Splitting them would
#: reproduce the peer's null result rather than test the finding.
#:
#: The witness is the sink line `#752 explore: forced=<label> kind=<kind> situation=<match_text>`,
#: written at the forcing site in `consult`; off, `exploration_pick` returns early, so no such line
#: can appear.
EXPLORE_SWITCH = "JACK_REASONING_EXPLORE"

#: #788: exploration runs ONLY in a training run. The run kind's default is `Interactive` now, which
#: still writes lessons but is never steered, so the treatment arm below has to say training or it
#: would force nothing and measure an inert null. Never carries exploration by itself.
TRAINING_SWITCH = "JACK_REASONING_TRAINING"

#: #592: the deliverable check -- before the final answer, compare the task's EXPLICIT deliverables
#: against the workspace and re-enter the loop ONCE naming what is missing
#: (crates/jack-core/src/deliverable_check.rs, `DELIVERABLE_CHECK_ENV`; armed in
#: crates/jack-cli/src/turn.rs at the `--print` driver).
#:
#: Its value is a truthiness rule, not a number: `1`/`true`/`yes`/`on` (case-insensitive) enable it
#: and **unset, empty or any other value leaves it off** (`DeliverableCheckSetting::from_value`).
#: So the OFF arm is `{}` -- absent, per rule 1 -- and the treatment is this one key assigned the
#: same truthy literal every other arming switch in this file uses.
DELIVERABLE_CHECK_SWITCH = "JACK_DELIVERABLE_CHECK"

#: #592's witness, and the one string that makes this set gateable at all.
#:
#: The check's only outward effect is (a) a debug-sink line written at the accept site on EVERY
#: armed run -- `deliverable-check: extracted=N unmet=M action=accept|reenter`
#: (`deliverable_check::check_line`) -- and (b) a meta `User` row appended to the transcript when it
#: re-enters. That row never becomes a tool call, so no frame counter and no advertised surface can
#: see it, exactly as with #606's steer. The sink's line is therefore the witness, and it carries
#: the distinction the gate needs: `action=accept` means the check RAN and found everything,
#: `action=reenter` means it ran and refused. Counting only `reenter` is what proves the mechanism
#: fired rather than merely being armed.
#:
#: Matched as two stable substrings rather than one whole line: the numbers between them are a
#: property of the trial, not of the mechanism. Quoted verbatim so a reworded marker in the product
#: surfaces here as a gate that stops recognising it instead of one that silently passes.
DELIVERABLE_MARKER = "deliverable-check:"
DELIVERABLE_REENTER = "action=reenter"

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
    # #640 reasoning-agent relaunch, four arms. `on` is the arm the earlier 9-trial A/B ran;
    # `on-map` adds #721's name mapping on top of it, so `on` vs `on-map` holds the window, the
    # consult and the pick fixed and changes only how a named reply is parsed.
    #
    # `on-og` adds #752 candidate 1's outcome-grounded rewrite on top of the SAME plain ON arm, so
    # `on` vs `on-og` holds the window, the consult, the pick and the agent fixed and changes only
    # what the lesson writer is shown. It is a fourth arm of THIS set rather than a set of its own
    # for the reachability reason on `OUTCOME_GROUNDED_SWITCH`: with the agent off this switch is
    # unreachable, so a standalone pair would be inert in both arms.
    #
    # `on-cf` adds #752 candidate 2's code-side count fill on top of the SAME plain ON arm, so
    # `on` vs `on-cf` holds the window, the consult, the pick, the agent AND the writer's own view
    # fixed and changes only whether code appends a `PREFER` after the writer's accepted set. That
    # is a different question from `on-og`'s and the two are deliberately NOT folded into one arm:
    # `on-og` changes what the writer is SHOWN, `on-cf` changes what is STORED afterwards, and an
    # arm carrying both could not say which produced a movement. It is a fifth arm of this set for
    # the same reachability reason.
    "640": {
        "off": {},
        "on": {REASONING_AGENT_SWITCH: "1"},
        "on-map": {REASONING_AGENT_SWITCH: "1", NAME_MAP_SWITCH: "1"},
        "on-og": {REASONING_AGENT_SWITCH: "1", OUTCOME_GROUNDED_SWITCH: "1"},
        "on-cf": {REASONING_AGENT_SWITCH: "1", COUNT_FILL_SWITCH: "1"},
        # #752 candidates 2+3 together, and the reason they are one arm: the peer measured that the
        # fill ALONE does nothing (a kind no lesson mentions is never taken, so the fill has nothing
        # to count) while exploration PLUS fill moved DS tools 56 -> 78 and recovery 85 -> 102. The
        # pair is therefore `on` vs `on-exf`, whose treatment differs from the shipped writer by both
        # switches; `on-cf` stays in the set so the fill-on-its-own null can still be read here.
        # `TRAINING_SWITCH` is not a third mechanism (#788): it only opens the run kind exploration
        # is gated on, so the arm still measures `fill + explore` with it armed.
        "on-exf": {
            REASONING_AGENT_SWITCH: "1",
            COUNT_FILL_SWITCH: "1",
            EXPLORE_SWITCH: "1",
            TRAINING_SWITCH: "1",
        },
    },
    # #680 step 2, two arms. The capped arm is named `cap`, not `on`, on purpose: in #711 and #640
    # `on` means "the companion / reasoning treatment is armed", and this switch is a byte budget
    # rather than an arming. The smoke's OFF/ON split is "is the treatment dict empty", so any
    # non-empty name works and `cap` says what it is.
    "680": {
        "off": {},
        "cap": {TOOL_DESC_CAP_SWITCH: TOOL_DESC_CAP_BUDGET},
    },
    # #680 lever A (MR !1883, merged): the provider output-token cap. Two arms, one key. The
    # capped arm is named `cap` for the same reason #680's is: this is a BUDGET, not an arming, and
    # the OFF arm is the shipped `DEFAULT_MAX_TOKENS` because the key is absent.
    #
    # This set spends ONE real `-p` turn per arm, against `wire_gateway.py`'s scripted server --
    # no model tokens, but a real binary, a real transport and a real request body, which is the
    # only place `max_tokens` is legible at all. See `EVIDENCE`.
    "680-maxout": {
        "off": {},
        "cap": {MAX_OUTPUT_TOKENS_SWITCH: MAX_OUTPUT_TOKENS_CAP},
    },
    # #680 lever B (MR !1884, merged): the per-round thinking policy. Two arms, one key.
    #
    # `adaptive` is the only accepted value, and its arming signature is a NEGATIVE one -- a
    # continuation round whose request body says `thinking: {"type": "disabled"}` -- so the scripted
    # gateway's first turn is a single tool call and its second closes the run, which guarantees the
    # continuation shape `wants_thinking` switches thinking off for.
    "680-think": {
        "off": {},
        "on": {THINK_POLICY_SWITCH: THINK_POLICY_MODE},
    },
    # #661: the per-step reasoning budget. Two arms, one key -- the SAME key #680 lever B uses,
    # carrying a different mode. That is why the pair can be read as "budget against shipped" and
    # not as "budget against adaptive": the control states no policy at all, so it is today's
    # behaviour, and the one difference is the mode name.
    #
    # Named `budget` rather than `on` because the mode is the thing, and it is a CAP rather than an
    # arming (the same reason #680's capped arms are `cap`): the treatment does not switch a
    # subsystem on, it lowers the effort hint on the one round class that has nothing to reason
    # about. Both arms spend ONE real `-p` turn against `wire_gateway.py`'s scripted server, so the
    # cost is a process and a transport but no model token -- see `EVIDENCE`.
    "661-budget": {
        "off": {},
        "budget": {THINK_POLICY_SWITCH: THINK_POLICY_BUDGET_MODE},
    },
    # #606: the budget steer, OFF vs armed. Both arms carry the injected `--timeout` (see
    # `STAGNATION_SWITCH`), so the pair's ONLY difference is the switch, exactly as rule 2
    # requires -- the ceiling is shared context, not treatment.
    "606": {
        "off": {},
        "on": {STAGNATION_SWITCH: "1"},
    },
    # #592: the deliverable check, OFF vs armed. One pair, one key. The treatment is the switch
    # alone; everything the check reads (the task statement) comes from the prompt every arm is
    # given, so there is no second variable to hold fixed.
    "592": {
        "off": {},
        "on": {DELIVERABLE_CHECK_SWITCH: "1"},
    },
    # #680's DIAGNOSTIC cell: ONE arm, at the shipped defaults. It is not an A/B and rule 2 does not
    # apply to it -- there is no treatment to vary. Its question is not "did a switch help" but
    # "where did the last ten minutes of a timed-out run go", and only a run of the current build
    # can answer that. The arm is named `main`, not `off`, so nothing reads it as the control of a
    # pair it does not have.
    #
    # `--debug-file` is ON and is deliberately NOT a key here. It is not a switch an arm can set:
    # the adapter passes `--debug-file /logs/agent/jack-debug.log` unconditionally on EVERY arm of
    # EVERY set (bench/tbench2-adapter/jack_agent.py, `DEBUG_LOG_PATH`), because harbor copies
    # /logs/agent back to the jobs dir and a sink written anywhere else is a file the operator never
    # gets to read. So "debug ON" is already a property of the adapter; inventing a key here would
    # name an env var the product does not read at all (`--debug-file` is CLI-only,
    # crates/jack-cli/src/main.rs:385 -- there is no `JACK_DEBUG_FILE`).
    "diag680": {
        "main": {},
    },
}

#: The sets that are a DIAGNOSTIC CELL rather than an A/B: one arm, shipped defaults, no pair.
#:
#: Declared rather than inferred, because every rule in `gate.sh` is an A/B rule and a set that
#: satisfied them by accident would be one whose lone arm reads as somebody's control. The gate
#: asserts each name here has exactly one arm, an EMPTY treatment, and no `PAIRS` entry -- so a
#: second arm or a switch key added later reds the gate instead of quietly becoming an A/B.
DIAGNOSTIC_SETS: frozenset[str] = frozenset({"diag680"})

#: The number of tasks the `diag680` cell runs, pinned so the list and this count cannot drift:
#: 29 timed out at reward 0.0 with no b2-control trial + 11 that scored 1.0 AFTER the kill. The
#: five hopeless trials are excluded at the list itself, and `gate.sh` checks the arithmetic rather
#: than trusting the comment that states it.
EXPECTED_DIAG_TASKS = 40

#: The `diag680` task list, beside this module. It is a SEPARATE list from
#: `bench/tbench2-holdout/tasks.txt` on purpose: the holdout is a stratified SAMPLE of TB2 chosen
#: for coverage, while this list is DERIVED from one run's failures -- every trial flash-full ran
#: out of clock on, minus the five that failed at any limit. Sampling the holdout would answer a
#: different question with fifteen fewer tasks.
DIAG_TASKS_FILE = "diag680-tasks.txt"

#: A diagnostic cell runs ONE trial per task. Stated rather than defaulted at the renderer: two
#: repeats is the A/B rule (#699 -- one repeat cannot tell a flake from a break) and this cell makes
#: no A/B claim; it reads each trial's own timeline. A second repeat would double the wall clock of
#: a cell whose deliverable is 40 timelines, not a pass rate.
DIAG_REPEATS = 1

#: The per-set task list and repeat count. A set absent here uses the hold-out list and the A/B
#: repeat count, which is every set but the diagnostic cell -- so its difference is stated once
#: rather than threaded through every call site that renders or analyses a queue.
SET_TASKS: dict[str, str] = {name: DIAG_TASKS_FILE for name in DIAGNOSTIC_SETS}
SET_REPEATS: dict[str, int] = {name: DIAG_REPEATS for name in DIAGNOSTIC_SETS}

#: The pairs each set must be judged on, in the order the smoke gate reports them.
#:
#: #640's third arm is checked against `on`, not against `off`: `mapped` is a SUBSET of
#: `applied` (#721 phase 2 counts it that way), so comparing it to the control would say nothing
#: about the name map and everything about the window.
PAIRS: dict[str, tuple[tuple[str, str], ...]] = {
    "711": (("off", "on"),),
    # `on-og` is checked against `on`, not against `off`, for the same reason `on-map` is: the
    # rewrite is a treatment ON TOP OF the agent, so comparing it to the control would say nothing
    # about the rewrite and everything about the window. `on` is the base it must be judged against.
    #
    # `on-cf` is checked against `on` for the same reason, and NOT against `on-og`: the fill runs
    # after the writer's accepted set, so `on` is the arm it must be read against (the shipped
    # writer, no fill). Comparing the two #752 candidates to each other would measure which
    # mechanism is stronger, a different question from whether either beats the shipped writer.
    "640": (
        ("off", "on"),
        ("on", "on-map"),
        ("on", "on-og"),
        ("on", "on-cf"),
        # #752 candidate 3: exploration plus fill against the shipped writer. Read against `on` for
        # the same reason `on-cf` is: `on` is the arm whose writer is the shipped one.
        ("on", "on-exf"),
    ),
    # #680 is one pair and that pair is the whole set: the capped surface against the shipped one.
    # No third arm -- a second budget would answer "which budget", a different question from "did
    # the switch reach the surface", and this queue answers only the second.
    "680": (("off", "cap"),),
    # #680 lever A: one pair, the capped provider budget against the shipped one.
    "680-maxout": (("off", "cap"),),
    # #680 lever B: one pair, the adaptive per-round policy against the shipped one.
    "680-think": (("off", "on"),),
    # #661: one pair, the capped per-step budget against the shipped one. Judged here rather than
    # across modes: `off` vs `budget` answers "did the cap reach the wire", and `adaptive` vs
    # `budget` would answer a question nobody asked and would silently assume lever B had fired.
    "661-budget": (("off", "budget"),),
    # #606 is one pair: the budget steer against the shipped behaviour. Both arms declare the
    # same ceiling, so the pair is the switch and nothing else.
    "606": (("off", "on"),),
    # #592 is one pair: the deliverable check against the shipped accept site.
    "592": (("off", "on"),),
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
#: * #592 -- **also a marker, and for the same structural reason.** Its re-entry is a meta `User`
#:   row, invisible to every frame counter and to the advertised surface. But the witness is a
#:   better one than #606's: `check_line` writes a line on EVERY armed run, so `action=accept`
#:   distinguishes "the check ran and cleared the run" from "the check never ran", and the gate
#:   reads the ratio rather than only the presence.
#: * `diag680` -- **neither a frame counter nor a surface nor a marker.** A diagnostic cell has no
#:   treatment to prove armed, so there is nothing for an activation gate to fire on. Its evidence
#:   is the debug sink's own TIMELINE: when each model call and tool call happened, from which
#:   `analysis.py` reconstructs the last ten minutes. `"diagnostic"` is the value that says "this
#:   set is not gated for activation at all -- it is read after the fact".
EVIDENCE: dict[str, str] = {
    "711": "frame",
    "640": "frame",
    "680": "surface",
    # The two #680 lever cells are the ONLY sets whose switch is legible nowhere but the request
    # body: `max_tokens` is a body field, and the per-round thinking mode is one too. The terminal
    # frame carries neither, `--dump-tools` opens no transport, and the debug sink prints the cap
    # only on the empty-capped RETRY line and never the round's thinking mode. `"wire"` is the value
    # that says "judged from the bodies a scripted gateway recorded" (`wire_gateway.py`).
    "680-maxout": "wire",
    "680-think": "wire",
    # #661 is the third such cell, and for the identical structural reason rather than by analogy:
    # the budget's whole effect is the `output_config.effort` field of a REQUEST (a per-call value
    # on the Messages wire, crates/jack-provider/src/wire.rs). Nothing on the terminal frame reports
    # it -- the frame has no per-round effort block, `--dump-tools` opens no transport at all, and
    # the sink logs `output_tokens` after the fact rather than the hint that was asked for. So the
    # witness is the recorded body, and the gate needs the same scripted gateway the two levers use.
    "661-budget": "wire",
    "606": "marker",
    "592": "marker",
    "diag680": "diagnostic",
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
