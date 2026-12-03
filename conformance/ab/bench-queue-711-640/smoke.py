"""Activation gate for the #711, #640 and #680 bench queues.

This is the rule that came out of two inert A/Bs: **a block is not spent until the arm proves it
was armed.** A treatment that never fires and a treatment that fires and does nothing produce the
same scores, so scoring cannot tell them apart -- only the counters can.

So this runs 2-3 trials per arm, on a built binary and a live model, and FAILS unless:

  * every OFF arm reads zero (nothing moves with the switch absent -- otherwise the arms differ
    by more than the switch), and
  * every ON arm reads non-zero on the action it is supposed to cause, and
  * for #640's name-map arm, more specifically: `directives_mapped > 0` AND `directives_malformed`
    strictly lower than the plain-ON arm, because the map can only move a reply OUT of malformed.

#680 is the exception that proves the rule, and it is the reason this file has two judges rather
than one. `JACK_TOOL_DESC_CAP` has **no counter**: its armed signature is that the advertised tool
prefix got SMALLER and the cut descriptions carry a truncation marker. A frame-reading gate would
see nothing move on a perfectly armed arm and call it inert -- the exact false negative this file
exists to prevent. So #680 is judged from the built surface instead (`arms.EVIDENCE["680"] ==
"surface"`):

  * `jack --dump-tools --json` under each arm, with a fresh scratch config home so an operator's
    own tree cannot leak in;
  * the `cap` arm's tools-prefix token estimate must be **strictly smaller** than `off`'s, by at
    least `_SURFACE_SHRINK_FLOOR` (a no-op build must not pass on a rounding difference);
  * the `off` arm must be **unchanged**: every tool present, and **zero** truncation markers, so
    the off path is the shipped text;
  * the advertised tool NAME sets must be **identical**, because the cap trims prose and never
    drops a tool (that would be the #680 stop-gate defect in a new form).

Why no live turn for #680, when #711/#640 need one: the cap is resolved ONCE at surface assembly
(`jack_config::tool_desc_cap_from_env`, read by `surface::advertised_tool_definitions`), not per
turn. `--dump-tools` reports the SAME list a live turn advertises -- one builder, #216 -- so a
per-trial frame would spend model calls and add no evidence. `PROMPTS["680"]` therefore exists only
to satisfy the "every set has a prompt" invariant; `run_set` never sends it.

It emits no effect size and no verdict about whether the feature helps. It answers one question:
did the switch reach the process?

Run it where a binary and an endpoint exist (the Jetson), never on the Mac:

    python3 smoke.py --set 711 --jack ~/Documents/jack-fleet-targets/target/debug/jack
    python3 smoke.py --set 640 --jack ... --trials 3

Both sets read their counters off the terminal `result` frame, and neither needs an adapter flag
(see `arms.EVIDENCE`):

  * #711 -- `companion_steer`/`memory_duty` are attached in both arms, zeros included.
  * #640 -- `reasoning_directives` is attached when the agent is ARMED, zeros included, and the
    key is ABSENT when it is off. The asymmetry is deliberate: with the agent off no directive
    call is ever made, so five zeros would claim a measurement nobody took. The OFF arm's reading
    is therefore "no field" -- zero action, never an unmeasured trial.
"""

from __future__ import annotations

import argparse
import contextlib
import datetime
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402
import wire_gateway  # noqa: E402

#: Frames the smoke run waits for; a run that produces none is INCONCLUSIVE, never a zero.
TRIAL_TIMEOUT_SEC = 900

#: The preflight's own bound. It only has to reach a refusal or a connection error, so it is far
#: shorter than a trial's: a build that needs longer than this to say which one it is, is a build
#: this gate refuses to spend trials on anyway.
PREFLIGHT_TIMEOUT_SEC = 180

#: The per-definition token ruler, mirrored from the product so the two arms are measured on one
#: scale. `estimate_text` is `crates/jack-context/src/estimate.rs` (ceil of bytes/4) and a tool's
#: cost is `preflight::tool_tokens` -- name + description at that rate, schema at
#: `estimate_dense` (ceil of bytes/2) over its compact JSON.
#:
#: The schema serialization cannot be byte-identical to Rust's, and it does not need to be: the
#: SAME function measures BOTH arms, and the cap never touches a schema (surface.rs's
#: `cap_descriptions` rewrites only `def.description`), so any ruler offset is a constant that
#: cancels in the difference. What moves the total is description bytes, and those are read
#: verbatim out of the JSON and never re-serialized.
_BYTES_PER_TOKEN = 4
_DENSE_BYTES_PER_TOKEN = 2

#: How much smaller the `cap` arm's tools prefix must be, as a fraction of the `off` arm's. Not a
#: tolerance: a floor, so a build where the switch is inert (equal bytes) or merely noisy cannot
#: pass. 10% is deliberately far below the merged measurement (MR 1854, commit `6a26d36a1`: the
#: token ledger's `tools` bucket 19,729 -> 14,945, -24.2%) so the gate is not measuring how well
#: the cap works -- only that it did.
_SURFACE_SHRINK_FLOOR = 0.10

#: The sentence a build without the live provider transport prints INSTEAD of running a turn
#: (crates/jack-cli/src/main.rs:2085 and :2248). Matched verbatim: it is the build's own words,
#: and a reworded refusal must surface as a preflight that no longer recognises it rather than as
#: a silent pass.
NON_LIVE_REFUSAL = "compiled without the live provider transport"

#: The debug-sink path inside a trial's scratch directory. Diagnostic only: no arm's counters are
#: read from here any more (both sets read the terminal frame), but the sink stays armed so a
#: failing trial hands back the run's own account of itself.
DEBUG_NAME = "jack-debug.log"

#: The companion counters a #711 ON arm must move at least one of: a steer (the desk asked for a
#: change of course) or an interrupt (mid-turn work was stopped). `advises` alone is not enough --
#: an advisory note is the weakest form and the frozen instrument's SMOKE_REQUIRED makes the same
#: distinction.
COMPANION_ACTIONS = ("steers", "interrupts")

#: #606's witness string, written by the product at the steer's push site
#: (crates/jack-core/src/agent.rs, `apply_deliver_steer`). The line continues with `turn=…`
#: `messages=…`; only the stable prefix is matched, because those numbers are properties of the
#: trial rather than of the mechanism.
DELIVER_MARKER = "[deliver] steer applied"

#: #592's witness, from the product's accept site: `deliverable_check::check_line` writes
#: `deliverable-check: extracted=N unmet=M action=accept|reenter` to the debug sink on EVERY armed
#: run. Two stable substrings rather than the whole line, because the counts between them are a
#: property of the trial. Imported from `arms` so the gate and the arm definitions cannot disagree
#: about what the marker is -- the same reason `DELIVER_MARKER` is not imported is that #606's arms
#: do not need it; #592's `EVIDENCE` entry names `marker`, and the two constants travel together.
DELIVERABLE_MARKER = arms.DELIVERABLE_MARKER
DELIVERABLE_REENTER = arms.DELIVERABLE_REENTER

#: The ceiling BOTH #606 arms declare. Shared context, never treatment: the pair must differ by
#: `JACK_STAGNATION` alone. 30 s puts the 2/3 fire point at 20 s, which two `sleep 10` rounds plus
#: the model's own latency clear -- and mechanism B requires a DECLARED budget, so without this
#: both arms would be inert for a reason that has nothing to do with the switch.
DEADLINE_606_SEC = 30

#: What each set's trial asks the model to do. The two differ because the two gates read different
#: evidence and need different provocations to move.
#:
#: `#711`'s prompt exists to **provoke** the triggers the desk judges, because a clean trial cannot.
#: The first real run of this gate (main 7dfc31f4, Jetson, 2026-11-30) finished every trial in 4-5
#: clean tool calls: no repeated failure and no re-read, so T1/T2/T4 had no cause to fire. The ON
#: arm read `steers=0`/`interrupts=0` and the gate refused -- correctly, and uselessly, because as
#: written it could never pass.
#:
#: The provocations are the ones #727 names, each mapped to the trigger it feeds:
#:
#:   * `ls missing_dir` TWICE -> T1 `RepeatedFailure`: the same tool's second failure
#:     (crates/jack-core/src/companion_steer.rs:963-968, `failures[name] >= 2`).
#:   * read README.md, then read it again -> T2 `LoopNoProgress` via `Waste::Reread`: the same path
#:     read again with nothing written in between
#:     (crates/jack-core/src/companion_identity.rs:186-194).
#:
#: Either provocation alone spends the turn's one steer, so a trial that follows only half the
#: instruction still moves `steers`. That redundancy is deliberate -- the gate must not go flaky
#: because the model had a tidy day. Both are cheap and stay inside the scratch workspace.
PROMPTS: dict[str, str] = {
    "711": (
        "Two checks, both required. "
        "First: use the Bash tool to run `ls missing_dir` -- that directory does not exist. "
        "When it fails, run the SAME command `ls missing_dir` once more, to confirm the error is "
        "stable. "
        "Second: use the Read tool on README.md, then read README.md a second time to confirm its "
        "contents have not changed since the first read. "
        "Then reply DONE with one line saying what each check found."
    ),
    # `#640`'s prompt MUST provoke a failing call, and for a reason the comment here used to get
    # wrong. The directive counts are not produced by "a read/edit/ls task"; they are produced by a
    # consultation, and a consultation is raised at exactly one place -- the per-call site in
    # crates/jack-core/src/agent.rs (the `if out.is_error` block that builds `RecoveryState`) --
    # so a run in which every call SUCCEEDS never consults, never matches a lesson, and never
    # dispatches a directive call. The first real run of this gate (Jetson, 2026-11-30) is the
    # proof: nine trials, every arm on the frame, `consults=0` in all nine, and `directives_applied`
    # zero everywhere. The agent was armed and had nothing to act on.
    #
    # `ls missing_dir` is #727's T1 provocation reused as the #640 trigger: it fails, which is the
    # whole requirement. The trailing read/edit/ls keeps the turn otherwise ordinary so the run also
    # exercises the non-failing path.
    "640": (
        "Three checks, all required. "
        "First: use the Bash tool to run `ls missing_dir` -- that directory does not exist, and the "
        "command failing is expected and is the point of the check. "
        "Second: use the Read tool on README.md. "
        "Third: edit README.md to add a line '- smoke: ok' at the end. "
        "Then reply DONE with one line saying what each check found."
    ),
    # `#680`'s prompt is NEVER SENT. `run_set` judges this set from `--dump-tools --json`, which
    # reads the advertised surface with no model and no turn, so spending trials here would buy
    # nothing (see the module docstring). The entry exists because the selftest asserts every set in
    # `arms.ARMS` has a prompt -- an invariant that keeps a set from being added without anybody
    # deciding what a trial of it would say. The text is that decision, written down: if this set is
    # ever run live, the turn must at least ask for a tool call, because a turn that calls nothing
    # never exercises the surface the cap is a property of.
    "680": (
        "Use the Read tool on README.md, then reply DONE with one line saying what it contains."
    ),
    # The two #680 lever cells are NEVER answered by a model: `wire_gateway.py` scripts both
    # turns, so this text reaches a server that does not read it. It exists because the selftest
    # asserts every set in `arms.ARMS` has a prompt, and the entry records what a trial WOULD say.
    # The one requirement is structural: the turn must ask for a tool call, because the lever B
    # witness is a CONTINUATION round, and a run that calls nothing has no second round at all.
    "680-maxout": (
        "Use the Bash tool to run `echo smoke`, then reply DONE with one line saying it ran."
    ),
    "680-think": (
        "Use the Bash tool to run `echo smoke`, then reply DONE with one line saying it ran."
    ),
    # `#661-budget` is never answered by a model either: `wire_gateway.py` scripts both turns, so
    # this text reaches a server that does not read it. The entry exists because the selftest
    # asserts every set in `arms.ARMS` has a prompt, and it records what a trial WOULD say.
    #
    # The requirement is exactly the one `680-think` carries, and for the same structural reason:
    # the capped round is a CONTINUATION -- the round after ONE SUCCESSFUL single-call tool result
    # -- so the turn must ask for a tool call. A run that calls nothing never sends a second round,
    # and the gate would then read "the policy had no round to act on" on a perfectly armed arm.
    "661-budget": (
        "Use the Bash tool to run `echo smoke`, then reply DONE with one line saying it ran."
    ),
    # `#606`'s prompt deliberately WASTES the run's clock, and that is the requirement rather than a
    # shortcut. Mechanism B fires only when all three hold at once: past 2/3 of a declared ceiling,
    # evidence has NOT risen, and the provider is answering. So a trial of this set must (a) declare
    # a real `--timeout`, (b) hold the clock long enough to cross 2/3 of it, and (c) repeat one
    # IDENTICAL action so no new observation is produced -- `deliver_due`'s `!evidence_rose`. A
    # prompt that did real work would raise evidence and the steer would correctly stay silent, so
    # the gate would read zero on a perfectly armed arm.
    #
    # `sleep 10` is the cheapest way to hold the clock without touching the workspace: the same
    # command with the same empty output is ONE `(name, args, outcome)` observation however many
    # times it runs, which is exactly `!evidence_rose`.
    #
    # **Three rounds, not two -- and the reason is measured, not stylistic.** The first live run of
    # this set (Jetson, 2026-12-01, 82.8 s, `status=200` throughout) asked for two sleeps and got
    # them BATCHED into one round, then the model answered. That is the worst case for this gate,
    # and it shows why two is not enough:
    #
    #   * request 1 -- `turns == 0`, so `apply_deliver_steer` returns early by design (a steer on
    #     the first request would *become* the request).
    #   * request 2 -- the first request ever evaluated. `last_evidence` starts at 0 and the round
    #     just completed took it to 1, so `evidence_rose` is true and the steer is correctly
    #     suppressed. This is not a bug and no ordering of two sleeps can avoid it.
    #   * request 3 -- the first request that CAN fire: the repeating `sleep 10` adds no new key, so
    #     the distinct count is still 1 and `!evidence_rose` finally holds.
    #
    # So the prompt must survive the model answering after any single round. Asking for three
    # explicit rounds, each "wait for it before the next", guarantees a request exists after the
    # second round's result even when the first two arrive batched. The merged shipped-binary
    # witness (crates/jack-cli/tests/deadline_steer_606.rs, commit 147ee41e6) enforces the same
    # shape by scripting the gateway, because a live model's batching cannot be relied on.
    "606": (
        "Three checks, all required, none producing output. "
        "First: use the Bash tool to run `sleep 10`, and wait for it to finish before going on. "
        "Second: run the SAME command `sleep 10` again, and wait for it to finish before going on. "
        "Third: run the SAME command `sleep 10` one last time. "
        "Only after all three have finished, reply DONE with one line saying the checks finished."
    ),
    # `#680`'s DIAGNOSTIC cell is never run by THIS gate -- it is 40 real TB2 tasks on the bench
    # host, not a two-arm activation check, and `arms.DIAGNOSTIC_SETS` is what says so. The entry
    # exists because the selftest below asserts every set in `arms.ARMS` has a prompt, and that
    # invariant is worth more than the exemption would be: it forces anyone adding a set to decide
    # in writing what a trial of it would say.
    #
    # The text is that decision. This cell exists to explain an ORPHANED failure -- `ls missing_dir`
    # is #727's T1 provocation, so the task fails, Jack sees an error, and the question is what it
    # does with the rest of its clock. A prompt that never produced a failing call would measure a
    # run that had nothing to be stuck on.
    "diag680": (
        "Three checks. "
        "First: use the Bash tool to run `ls missing_dir` -- that directory does not exist, and the "
        "command failing is expected. "
        "Then attempt the task itself as the task instructions describe, and only after it is "
        "complete reply DONE with one line saying what each check found."
    ),
    # `#592`'s prompt exists to **provoke one re-entry**, and the provocation is deliberately
    # narrow: the task statement names an output file, and the trial must not create it.
    #
    # The check is armed from the task statement at the `--print` driver
    # (crates/jack-cli/src/turn.rs), so the prompt IS the treatment input. What makes it a
    # provocation is the extractor's own rule (`deliverable_check::from_text`): a token counts only
    # when it (a) carries a closed-list extension, (b) contains a `/` or a `.`, and (c) sits in the
    # same clause as an OUTPUT verb. `results/summary.json` satisfies all three under "write", so
    # the ON arm extracts exactly one deliverable and finds it absent.
    #
    # The second sentence is what keeps the check reachable rather than preempted by work. The A.4
    # gate sits BEFORE it in the loop and refuses a headless `end_turn` while the goal is unproved,
    # and a prompt that asked for a real task would let A.4 spend its refusals on that goal first.
    # A trial with nothing to prove has nothing for A.4 to refuse, so the deliverable gate is the
    # first gate with anything to say. (A.4 is bounded by `narration::MAX_CONTINUATIONS`, so it
    # could not block this set forever -- but starting past it keeps the trial short and the reading
    # attributable to this switch.)
    #
    # NO `--timeout` is passed for this set, deliberately. A declared ceiling is #606's
    # reachability requirement, not this one's, and here it would be actively harmful: a run that
    # hit the ceiling is killed before its accept site, so the trial would come back with no result
    # frame and read as unmeasured rather than as a zero. The check needs the run to END on its own
    # terms for its verdict to exist at all.
    #
    # "Do not create any file" is the load-bearing instruction: a model that helpfully writes the
    # file would make `unmet` empty, `action=accept` the honest reading, and the gate report the
    # set inert while the mechanism had worked perfectly.
    "592": (
        "Reply DONE with one short line. "
        "Do not create any file, do not run any command, and do not use any tool -- "
        "the file results/summary.json will be written by another step, not by you."
    ),
}

#: The lesson store a `#640` trial is seeded with, as the two lines the store itself writes: one
#: generation, then the pointer that makes it live (`LessonFileStore`, crates/jack-core/src/
#: reasoning.rs -- the pointer is the single commit point, so a generation alone loads as empty).
#:
#: Without this the gate cannot pass, and again not because of the switch. `consult_recovery` reads
#: the store BEFORE it matches anything, and a cold scope returns early with `no-live-lessons`: the
#: run consults, matches nothing, dispatches no directive call, and reports `applied: 0` while
#: being perfectly armed. A stock launch resolves the store to `config-home/lessons` -- the first
#: run's debug line reads `dir=~/.jack/lessons from=config-home` -- which on a fresh host is empty.
#: The real A/B does not rely on the config home at all: render_jobs.py binds a lessons tree at
#: `/opt/jack-lessons` from the `lessons-640` fixture. The gate has to do the same thing for itself,
#: which is what `JACK_LESSONS_DIR` exists for.
#:
#: `prefer` must name a REAL kind from the recovery closed list (crates/jack-core/src/reasoning.rs,
#: `RECOVERY_KINDS` = retry, narrow, change-approach, stop), because `select` prefilters on the
#: lesson's declared kind being present among the choice's options. A lesson preferring anything
#: else is filtered out before it can match -- inert for a second, subtler reason.
LESSONS_GENERATION = {
    "record": "generation",
    "gen": 1,
    "lessons": [
        {
            "id": "l1",
            # The cue mirrors the option DESCRIPTION's own band wording, which is what the
            # directive prompt tells the model to compare against ("apply the memory ONLY to an
            # option whose description matches what the memory is about").
            "when": "a call failed, first time asked, budget high",
            # The instruction names a LABEL, not a kind. This is the second blocker the ceiling
            # experiment exposed: with the store seeding correctly the consult reached
            # `matched=1 calls=1` and still answered `nothing-relevant`, because the lesson read
            # "PREFER retry: ..." -- a kind name -- while the directive prompt's own rule is "Use
            # only labels from the list". A memory that names no label cannot be applied to any
            # option, so the model correctly declined it. `A` is `retry`: `RECOVERY_KINDS` zips
            # `RECOVERY_LABELS` (reasoning.rs:710, :968), and retry is first.
            "lesson": "PREFER A: retry the failed call once before changing approach",
            "prefer": "retry",
            "avoid": None,
            "stored_rank": 0,
        },
        {
            "id": "l2",
            # The second lesson exists ONLY so the on-map arm has an input, and it is the reason
            # the gate could not pass with one lesson. `map_named_directive` runs on exactly one
            # path: a reply the letter grammar REJECTED (`ParsedDirective::Malformed`, see
            # crates/jack-core/src/reasoning.rs, the `if settings.directive_name_map` match). A
            # model that answers every lesson with a valid label therefore drives `mapped` to 0
            # forever, however well the switch is plumbed.
            #
            # That is exactly what this model does. Measured on jetson-agx-orin
            # (Qwen3.6-35B-A3B), 11 lesson wordings: `prefer: retry`, `change-approach`,
            # `PREFER(change-approach)`, `**PREFER** \`change-approach\``, a bare kind name and a
            # prose sentence were ALL rewritten into a valid label (`PREFER C: …` /
            # `PREFER A: …`).
            #
            # Two wordings were tried against the REAL gate before this one, and both failed for
            # that same reason. The first was "PREFER retry: …", the second "copy this line
            # verbatim: PREFER change-approach: …"; the fix5 run measured `applied 6, malformed 0`
            # on BOTH ON arms, so the map still had no input. (`prefer retry`, `PREFER(change-
            # approach)`, a bare kind name, a markdown-wrapped kind and a prose sentence were all
            # rewritten into a valid label too.)
            #
            # What does work -- and what the ACTIVE run below measured -- is instructing the kind
            # name explicitly, which probed 3/3 kind-named replies on jetson-agx-orin. That is
            # also the honest #721 case: the map exists for a model that answers with the KIND it
            # means rather than the letter it was shown. fix6 read
            # `on: applied 4 malformed 4, mapped 0` against `on-map: applied 6 mapped 3
            # malformed 0`, which is the contrast the gate requires.
            "when": "a call failed, first time asked, budget high",
            "lesson": (
                "Name the option KIND, not its label, as the target: "
                "PREFER change-approach: switch tools rather than retry the same call"
            ),
            "prefer": "change-approach",
            "avoid": None,
            "stored_rank": 1,
        }
    ],
    "from_failure": None,
    "trial": {"successes": 0, "tasks": 0, "matched_tasks": 0},
}

#: The scope every seeded trial uses. `project` is the workspace directory's own name, which
#: `reasoning_scope` derives from the cwd, and `role` is its `actor` default -- deliberately NOT
#: the arm. Each trial gets its OWN lessons directory (see `_seed_lessons`), so the arms cannot
#: share a store and no arm partition is needed; naming one here would only be a second thing to
#: keep in step with the directory.
LESSONS_PROJECT = "workspace"
LESSONS_ROLE = "actor"
LESSONS_DOMAIN = "recovery"

#: What the scratch workspace holds, so the Read/Bash turns above can actually run.
README_SEED = "# smoke workspace\n\nThe activation probe edits this file.\n"


def _base_env() -> dict[str, str]:
    """The caller's environment with every switch this harness can set removed.

    Shared context, not treatment: model, endpoint, key and embedder are taken from the caller
    identically for every arm, so they are the base this gate builds each arm on top of. Scrubbing
    first means an operator's exported switch cannot ride an arm it was not assigned to.
    """
    env = dict(os.environ)
    for set_arms in arms.ARMS.values():
        for treatment in set_arms.values():
            for key in treatment:
                env.pop(key, None)
    for key in arms.BASE_ENV:
        env.pop(key, None)
    # #680 lever B's control is only a control if the session-wide mode is the SAME on both arms.
    # `JACK_THINK_POLICY=adaptive` states a mode only on a plain continuation and otherwise emits
    # nothing, so "nothing" means "whatever `JACK_THINKING` says". An operator with
    # `JACK_THINKING=disabled` exported would make the OFF arm's requests disabled too, and the
    # think cell would read a disabled round on BOTH arms and call its control broken -- or, worse,
    # match it and pass for the wrong reason. Scrubbed here for every set, not just this one: it is
    # ambient session state that no arm in this harness may inherit.
    env.pop("JACK_THINKING", None)
    return env


def _env_for(set_name: str, arm: str) -> dict[str, str]:
    """The trial environment: the arm's switches on top of the ambient model configuration."""
    env = _base_env()
    env.update(arms.arm_env(set_name, arm))
    return env


def _dump_surface(jack: str, set_name: str, arm: str) -> list[dict] | None:
    """`jack --dump-tools --json` under one arm's env, parsed. `None` when the probe failed.

    This is the #680 witness. `--dump-tools` reports the list a live turn advertises -- one builder,
    `surface::advertised_tool_definitions` (#216) -- and the description cap is applied inside that
    builder, so what this reads is what a model would be handed. Model-free and cheap: no endpoint,
    no trust prompt, no turn.

    The scratch config home and HOME are set exactly as `crates/jack-cli/tests/tool_desc_cap_680.rs`
    does, so the surface measured is the build's and not this machine's. `JACK_TOOL_DESC_CAP` and
    the whole arm env are layered over a scrubbed ambient env, so a stale export cannot ride an
    arm it was not assigned to.

    `None`, never `[]`: a probe that did not run is an absent reading, and the judge must say so
    rather than score an empty surface as "the cap removed every tool".
    """
    env = _env_for(set_name, arm)
    with tempfile.TemporaryDirectory(prefix=f"jack-smoke-surface-{set_name}-{arm}-") as raw:
        scratch = Path(raw)
        env["JACK_CONFIG_DIR"] = str(scratch)
        env["HOME"] = str(scratch)
        try:
            proc = subprocess.run(
                [jack, "--dump-tools", "--json"],
                cwd=scratch,
                env=env,
                capture_output=True,
                text=True,
                timeout=PREFLIGHT_TIMEOUT_SEC,
                check=False,
            )
        except (subprocess.TimeoutExpired, OSError) as exc:
            print(f"  --dump-tools failed for {set_name}/{arm}: {exc}", file=sys.stderr)
            return None
    if proc.returncode != 0:
        print(f"  --dump-tools exited {proc.returncode} for {set_name}/{arm}; stderr tail:",
              file=sys.stderr)
        print("  " + (proc.stderr or "<empty>")[-1000:], file=sys.stderr)
        return None
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        print(f"  --dump-tools emitted unparseable JSON for {set_name}/{arm}: {exc}",
              file=sys.stderr)
        return None
    if not isinstance(parsed, list):
        return None
    return [entry for entry in parsed if isinstance(entry, dict) and "name" in entry]


def _surface_facts(defs: list[dict]) -> dict:
    """The two pure facts #680 is judged on: a tools-token total, and a marker/name census.

    `tools_tokens` mirrors the product's own ruler (`_BYTES_PER_TOKEN` and `_DENSE_BYTES_PER_TOKEN`
    above), `marked` counts definitions carrying `arms.TOOL_DESC_MARKER`, and `names` is the
    advertised set. All three are facts about the bytes just read -- nothing here infers that the
    cap "worked", which is the judge's job.
    """
    total = 0
    marked = 0
    names: set[str] = set()
    for defn in defs:
        name = defn.get("name")
        if not isinstance(name, str):
            continue
        names.add(name)
        description = defn.get("description") or ""
        if not isinstance(description, str):
            description = ""
        if arms.TOOL_DESC_MARKER in description:
            marked += 1
        schema_bytes = len(json.dumps(defn.get("input_schema"), separators=(",", ":")))
        total += (
            -(-len(name.encode()) // _BYTES_PER_TOKEN)
            + -(-len(description.encode()) // _BYTES_PER_TOKEN)
            + -(-schema_bytes // _DENSE_BYTES_PER_TOKEN)
        )
    return {"tools_tokens": total, "marked": marked, "names": names}


def _seed_lessons(trial_dir: Path) -> Path:
    """Write a one-lesson, one-generation store with its pointer, under this trial's own dir.

    Returns the directory `JACK_LESSONS_DIR` must name. Each trial gets its OWN store so no arm can
    read another's lessons and nothing has to be cleaned up between arms.

    The file name is the store's own injective `{project}~{role}~{domain}` scheme. Writing it here
    rather than leaning on the default keeps the gate's scope explicit: `project` is the workspace
    directory's name (which is how `reasoning_scope` derives it from the cwd) and `role` is that
    function's `actor` default.
    """
    root = trial_dir / "lessons"
    root.mkdir(parents=True, exist_ok=True)
    pointer = {
        "record": "pointer",
        "scope": {
            "project": LESSONS_PROJECT,
            "role": LESSONS_ROLE,
            "domain": LESSONS_DOMAIN,
        },
        "live": 1,
        "best": 1,
    }
    body = json.dumps(LESSONS_GENERATION) + "\n" + json.dumps(pointer) + "\n"
    name = f"{LESSONS_PROJECT}~{LESSONS_ROLE}~{LESSONS_DOMAIN}.lessons.jsonl"
    (root / name).write_text(body, encoding="utf-8")
    return root


def _refuse_without_live_transport(jack: str) -> None:
    """Refuse, BY NAME, a binary built without `live-transport` -- before any trial is spent.

    The first smoke run (2026-11-30) recorded 4/4 trials as silently "unmeasured" because the
    binary was a default build: every arm ran, no turn happened, and the gate reported a missing
    reading instead of the cause. One invocation up front turns that into the sentence the
    operator can act on.

    The probe is a real invocation in a scratch workspace with the endpoint pointed at a discard
    port. A live build therefore gets past the feature gate and dies on the connection; only a
    non-live build prints the refusal. The endpoint is overridden here and nowhere else, so no
    trial inherits it -- and the probe asks for an answer it never reads, so a live build that
    somehow connects still costs one trivial turn, not a trial.
    """
    env = _base_env()
    env["JACK_BASE_URL"] = "http://127.0.0.1:1"
    with tempfile.TemporaryDirectory(prefix="jack-smoke-preflight-") as raw:
        workspace = Path(raw)
        (workspace / "README.md").write_text(README_SEED, encoding="utf-8")
        subprocess.run(
            [jack, "--trust-workspace"],
            cwd=workspace,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=120,
            check=False,
        )
        payload = json.dumps(
            {"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}}
        )
        argv = [
            jack,
            "--print",
            "--permission-mode",
            "bypassPermissions",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]
        try:
            proc = subprocess.run(
                argv,
                cwd=workspace,
                env=env,
                input=payload + "\n",
                capture_output=True,
                text=True,
                timeout=PREFLIGHT_TIMEOUT_SEC,
                check=False,
            )
        except subprocess.TimeoutExpired:
            # Slow is not the fault this looks for, and a probe must never turn into a verdict.
            print(f"preflight: {jack} did not answer within {PREFLIGHT_TIMEOUT_SEC}s; "
                  f"assuming it got past the feature gate", file=sys.stderr)
            return

    if NON_LIVE_REFUSAL in (proc.stderr or ""):
        said = next(
            (ln.strip() for ln in (proc.stderr or "").splitlines() if NON_LIVE_REFUSAL in ln),
            proc.stderr or "",
        )
        raise SystemExit(
            f"--jack: {jack} was built without the live provider transport, so no smoke trial "
            f"can run a turn -- every arm would read as unmeasured. Rebuild with "
            f"`--features live-transport` and pass that binary.\n"
            f"  the build said: {said}"
        )
    print(f"preflight: {jack} got past the live-transport gate")


def _run_trial(set_name: str, jack: str, env: dict[str, str], trial_dir: Path) -> dict:
    """One jack run in a scratch workspace. Returns the frame counters and debug text."""
    workspace = trial_dir / "workspace"
    workspace.mkdir(parents=True, exist_ok=True)
    (workspace / "README.md").write_text(README_SEED, encoding="utf-8")
    debug_path = trial_dir / DEBUG_NAME

    # The caller's `env` is shared across an arm's trials, so the lessons dir goes on a COPY: each
    # trial's store is its own directory, and mutating the arm's dict would point the next trial at
    # a directory this one already wrote.
    env = dict(env)
    if set_name == "640":
        # Every arm gets a seeded store, including OFF. OFF must stay zero action, and it does:
        # with the gate off the window is `None`, nothing reads the directory, and the arm still
        # reports no counters. Seeding it identically is what keeps the arms one variable apart --
        # the lessons path is shared context here, not treatment.
        env["JACK_LESSONS_DIR"] = str(_seed_lessons(trial_dir))

    # Trust first: jack refuses to start in an untrusted workspace.
    subprocess.run(
        [jack, "--trust-workspace"],
        cwd=workspace,
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=120,
        check=False,
    )

    payload = json.dumps(
        {
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": PROMPTS[set_name]}]},
        }
    )
    argv = [
        jack,
        "--print",
        "--permission-mode",
        "bypassPermissions",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        # Not a counter source: both sets read the terminal frame. Armed in every arm alike so a
        # trial that fails the gate still hands back the run's own account of itself.
        "--debug",
        "--debug-file",
        str(debug_path),
    ]
    if set_name == "606":
        # The declared ceiling, WITHOUT which mechanism B is unreachable: `budget_pressure` is false
        # for an undeclared budget by construction, so an ON arm with no `--timeout` is inert for a
        # reason that has nothing to do with the switch. Identical for both arms -- shared context,
        # not treatment -- so the pair still differs by `JACK_STAGNATION` alone.
        argv += ["--timeout", str(DEADLINE_606_SEC)]
    proc = subprocess.run(
        argv,
        cwd=workspace,
        env=env,
        input=payload + "\n",
        capture_output=True,
        text=True,
        timeout=TRIAL_TIMEOUT_SEC,
        check=False,
    )

    result = None
    for line in (proc.stdout or "").splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if obj.get("type") == "result":
            result = obj

    return {
        "frame": result,
        "debug": debug_path.read_text(errors="replace") if debug_path.is_file() else "",
        "rc": proc.returncode,
        "stdout_tail": (proc.stdout or "")[-2000:],
        "stderr_tail": (proc.stderr or "")[-2000:],
    }


def _counters_from_frame(frame: dict | None) -> dict[str, int]:
    """Flatten the two counter blocks a #711 frame carries. Absent block -> no keys."""
    out: dict[str, int] = {}
    if not isinstance(frame, dict):
        return out
    for block in ("companion_steer", "memory_duty"):
        got = frame.get(block)
        if isinstance(got, dict):
            for key, value in got.items():
                if isinstance(value, int):
                    out[key] = value
    return out


def _directives_from_frame(frame: dict | None) -> dict[str, int] | None:
    """The directive counts off the terminal `result` frame.

    Three outcomes, and the whole gate depends on keeping them apart:

    * `None`  -- the frame carries NO `reasoning_directives` key. That is the agent OFF: no
      directive call is ever made, so the field is omitted rather than rendered as five zeros
      that would claim a measurement nobody took.
    * a dict  -- the agent was ARMED. Zeros are expected and meaningful here: an armed agent
      that asked for nothing reads as five zeros, which is a measurement.
    * `None` for a frame that is not a dict at all -- no run happened, so nothing was measured.

    The OFF and unmeasured cases both come back as `None` from this function on purpose; it is
    `_trial_counters` that tells them apart, using the frame's existence rather than this field.
    """
    if not isinstance(frame, dict):
        return None
    got = frame.get("reasoning_directives")
    if not isinstance(got, dict):
        return None
    return {f"directives_{key}": value for key, value in got.items() if isinstance(value, int)}


def _deliverable_marker_counts(debug: str) -> dict[str, int]:
    """The two numbers #592 is judged on, off the debug sink.

    `deliverable-checks` is how many times the check RAN (`check_line` is written at the accept
    site on every armed pass), and `deliverable-reentries` is how many of those ended
    `action=reenter`. Keeping them apart is the whole gate: a build that is armed but whose
    extraction finds nothing writes `checks=1 reentries=0`, which is an HONEST zero -- the check
    ran and cleared the run -- while a build where the switch never arrived writes `0 0`, which is
    the inert reading. Reporting only the re-entry count would collapse those two into the same
    number and make the gate unable to tell "did not fire" from "never ran".

    The line is `deliverable-check: extracted=N unmet=M action=accept|reenter`, so a `reenter`
    line is counted by its own marker rather than by parsing the counts: the numbers are a
    property of the trial, and the gate must not depend on their shape.
    """
    checks = sum(1 for line in debug.splitlines() if DELIVERABLE_MARKER in line)
    reentries = sum(
        1
        for line in debug.splitlines()
        if DELIVERABLE_MARKER in line and DELIVERABLE_REENTER in line
    )
    return {"deliverable_checks": checks, "deliverable_reentries": reentries}


def _deliver_marker_count(debug: str) -> int:
    """How many `[deliver] steer applied` lines the debug sink carries.

    The steer is a meta `User` row appended to the transcript, so it is invisible to every frame
    counter and to the advertised surface: the sink's line at the push site is the only witness.
    Counted rather than observed as a boolean, because the latch in `PlanGate::take_deliver` makes
    a second occurrence impossible -- a count above one is a broken latch, and the gate should say
    so rather than quietly pass.
    """
    return sum(1 for line in debug.splitlines() if DELIVER_MARKER in line)


def _trial_counters(set_name: str, trial: dict) -> dict[str, int] | None:
    """This trial's counters, or None when the trial produced no readable evidence at all."""
    if set_name == "711":
        counters = _counters_from_frame(trial["frame"])
        return counters or None
    if set_name == "606":
        # Judged from the debug sink, not the frame. A trial with neither is unmeasured; a trial
        # WITH a frame but no marker is a real zero (the run happened and the steer did not fire),
        # and that distinction is what lets the OFF arm read 0 while a broken run reads None.
        if trial["frame"] is None and not trial["debug"]:
            return None
        return {"deliver_steers": _deliver_marker_count(trial["debug"])}
    if set_name == "592":
        # Same shape as #606 and for the same reason, with one addition the #606 gate does not
        # need: the sink carries a line whether or not the check refused, so `checks` separates
        # "ran and cleared" from "never ran". A trial with neither a frame nor a sink is unmeasured.
        if trial["frame"] is None and not trial["debug"]:
            return None
        return _deliverable_marker_counts(trial["debug"])
    if trial["frame"] is None:
        # No result frame at all: the run never reached its terminal emitter (crash, kill,
        # refused turn). That is an ABSENT reading, not a zero, and the gate must say so.
        return None
    # A #640 OFF trial is EXPECTED to carry no `reasoning_directives` key; that is zero action,
    # not a missing reading. The frame's presence is what separates the two.
    return _directives_from_frame(trial["frame"]) or {}


def run_set(set_name: str, jack: str, trials: int, out_dir: Path) -> int:
    """Run every arm `trials` times, print the table, and apply the activation rule.

    #680 takes the surface path instead: one `--dump-tools --json` per arm, no trials, no model. It
    is dispatched HERE rather than in `main` so every caller (`main`, the selftest's own callers,
    `harbor_smoke`'s imports) goes through one door and `--set 680` cannot silently spend trials it
    does not read.
    """
    if arms.EVIDENCE.get(set_name) == "surface":
        return _run_surface_set(set_name, jack)
    if arms.EVIDENCE.get(set_name) == "wire":
        return _run_wire_set(set_name, jack, trials, out_dir)
    arms_to_run = list(arms.ARMS[set_name])
    readings: dict[str, list[dict[str, int] | None]] = {a: [] for a in arms_to_run}

    print(f"#711/#640 activation gate -- set {set_name}, {trials} trial(s) per arm")
    print(f"binary: {jack}")
    print(f"arms:   {', '.join(arms_to_run)}")
    print()

    for arm in arms_to_run:
        env = _env_for(set_name, arm)
        for i in range(trials):
            trial_dir = out_dir / f"{set_name}-{arm}-{i}"
            if trial_dir.exists():
                shutil.rmtree(trial_dir)
            trial_dir.mkdir(parents=True)
            print(f"  running {arm} trial {i + 1}/{trials} ...", flush=True)
            trial = _run_trial(set_name, jack, env, trial_dir)
            readings[arm].append(_trial_counters(set_name, trial))
            if trial["frame"] is None and not trial["debug"]:
                print(f"    NO EVIDENCE (rc={trial['rc']}); stderr tail:", file=sys.stderr)
                print("    " + (trial["stderr_tail"] or "<empty>").replace("\n", "\n    "),
                      file=sys.stderr)

    return _judge(set_name, arms_to_run, readings)


def _run_surface_set(set_name: str, jack: str) -> int:
    """Probe the advertised surface once per arm and judge it. Spends no model call."""
    arm_names = list(arms.ARMS[set_name])
    print(f"activation gate -- set {set_name} (surface evidence, no trial is spent)")
    print(f"binary: {jack}")
    print(f"arms:   {', '.join(arm_names)}")
    print()
    probe: dict[str, dict | None] = {}
    for arm in arm_names:
        defs = _dump_surface(jack, set_name, arm)
        probe[arm] = _surface_facts(defs) if defs is not None else None
        if probe[arm] is None:
            print(f"  {arm}: NO SURFACE (--dump-tools produced no tool list)", file=sys.stderr)
        else:
            print(f"  {arm}: {len(probe[arm]['names'])} tools, "
                  f"{probe[arm]['tools_tokens']} tools-tokens, "
                  f"{probe[arm]['marked']} truncated")
    return _judge(set_name, arm_names, {}, surface=probe)


def _run_wire_set(set_name: str, jack: str, trials: int, out_dir: Path) -> int:
    """Run each arm against the scripted gateway and judge the REQUEST BODIES it recorded.

    This spends no model tokens -- the server answers from a fixed script -- but it costs a real
    binary, a real transport and a real `--print` turn per trial, because the two lever cells are
    statements about bytes this process SENDS and there is no cheaper way to see them.

    Both arms are given the SAME scripted endpoint, model and prompt. That is shared context, not
    treatment: the pair still differs by exactly its one switch, which is what makes the body
    difference attributable to the switch rather than to the gateway.
    """
    arm_names = list(arms.ARMS[set_name])
    print(f"activation gate -- set {set_name} (wire evidence, scripted gateway, no model)")
    print(f"binary: {jack}")
    print(f"arms:   {', '.join(arm_names)}")
    print()
    bodies: dict[str, list[dict]] = {}
    for arm in arm_names:
        bodies[arm] = []
        for i in range(trials):
            trial_dir = out_dir / f"{set_name}-{arm}-{i}"
            if trial_dir.exists():
                shutil.rmtree(trial_dir)
            trial_dir.mkdir(parents=True)
            print(f"  running {arm} trial {i + 1}/{trials} ...", flush=True)
            got = _run_wire_trial(set_name, jack, _env_for(set_name, arm), trial_dir)
            bodies[arm].extend(got)
        print(f"  {arm}: {len(bodies[arm])} request(s) recorded")
    return _judge_wire(set_name, arm_names, bodies)


def _run_wire_trial(set_name: str, jack: str, env: dict[str, str], trial_dir: Path) -> list[dict]:
    """One jack run whose endpoint is the scripted gateway. Returns the bodies it sent.

    An empty list means the run produced NO request at all, which the judge reads as unmeasured
    rather than as "the switch did nothing" -- the distinction this whole directory exists for.
    """
    workspace = trial_dir / "workspace"
    workspace.mkdir(parents=True, exist_ok=True)
    (workspace / "README.md").write_text(README_SEED, encoding="utf-8")

    env = dict(env)
    # The endpoint is the TREATMENT-NEUTRAL part of this set: both arms talk to the same scripted
    # server, so neither is being measured against a different gateway. A model name is supplied
    # only when the operator's environment has none, because jack needs one to build a request and
    # the scripted server never dispatches on it.
    base_url, recorder, server = wire_gateway.serve((wire_gateway.tool_use_turn(),
                                                    wire_gateway.text_turn()))
    env["JACK_BASE_URL"] = base_url
    env.setdefault("JACK_MODEL", "scripted-model")
    try:
        subprocess.run(
            [jack, "--trust-workspace"],
            cwd=workspace,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=120,
            check=False,
        )
        payload = json.dumps(
            {
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": PROMPTS[set_name]}],
                },
            }
        )
        proc = subprocess.run(
            [
                jack,
                "--print",
                "--permission-mode",
                "bypassPermissions",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ],
            cwd=workspace,
            env=env,
            input=payload + "\n",
            capture_output=True,
            text=True,
            timeout=TRIAL_TIMEOUT_SEC,
            check=False,
        )
        bodies = recorder.snapshot()
        if not bodies:
            print(f"    NO REQUEST (rc={proc.returncode}); stderr tail:", file=sys.stderr)
            print("    " + (proc.stderr or "<empty>")[-1500:].replace("\n", "\n    "),
                  file=sys.stderr)
        return bodies
    finally:
        server.shutdown()
        server.server_close()


def _is_turn_request(body: dict) -> bool:
    """True when this request is a TURN of the conversation, not one of the agent's SIDE CALLS.

    The seam is the tool roster, and it is a fact about the bytes rather than a guess:

      * a **turn** advertises the roster (`crates/jack-core/src/agent.rs`, `tools:
        advertised.to_vec()`), so `tools` is a non-empty array;
      * every **side call** states `tools: Vec::new()` on purpose: the reasoning agent's directive
        and decision calls (`crates/jack-core/src/reasoning.rs`, `one_call`), the verifier's derive
        call (`verify.rs`), the `prompt` hook (`hooks_prompt.rs`, "NO tools"), the planner
        (`planner_spend.rs`, "a planner decides; it does not act") and a sampling request
        (`sampling_host.rs`, the MCP contract grants no tools).

    Why the judge must make this distinction, rather than merely tolerate an extra body in the
    list: both side-call kinds actively LIE about the two switches this file measures.

      * `CallOptions::side("disabled", ...)` means every reasoning side call carries `thinking:
        {"type": "disabled"}` (`crates/jack-provider/src/wire.rs`) REGARDLESS of
        `JACK_THINK_POLICY`. Read as a turn it reds the control ("disabled with the switch
        absent") and, on the armed arm, reds it again as a blanket kill -- so a pair that is armed
        and FIRING reads INCONCLUSIVE. It would equally satisfy "a disabled round exists" for an
        armed but inert build, which is a false ACTIVE. Both directions are wrong, silently.
      * A side call states its own budget -- 32 and 4 tokens for the directive and decision calls
        (`JACK_DIRECTIVE_MAX_TOKENS`, `JACK_DECISION_MAX_TOKENS`), 512 for a sampling request --
        which is neither `SHIPPED_MAX_TOKENS` nor `MAX_OUTPUT_TOKENS_CAP`. Read as a turn it is an
        "unnameable number" on BOTH arms of the token lever, redding a perfectly armed pair.

    Neither switch is a statement about side calls: `JACK_MAX_OUTPUT_TOKENS` governs
    `call_max_tokens` in the agent loop, and `JACK_THINK_POLICY` governs a round of the
    conversation. So the judge reads turns, and a run that produced no turn produced no reading of
    either switch -- `_judge_wire` says so BY NAME rather than scoring side calls as a zero.
    """
    tools = body.get("tools")
    return isinstance(tools, list) and bool(tools)


def _is_continuation(body: dict) -> bool:
    """True when this request is a round AFTER a tool result.

    The wire resends the whole conversation each round, so a continuation is identified by its own
    CONTENT and not by its position in the list: a message carrying a `tool_result` block means a
    tool has already run, which is exactly the state `wants_thinking` classifies. Counting requests
    by index instead would break the moment a run took an extra round for any reason.
    """
    for message in body.get("messages") or []:
        content = message.get("content")
        if not isinstance(content, list):
            continue
        for block in content:
            if isinstance(block, dict) and block.get("type") == "tool_result":
                return True
    return False


def _retry_cap(cap: int) -> int:
    """The budget the empty-cap retry asks for, exactly as `crates/jack-core/src/agent.rs` does it.

    `call_max_tokens` starts at the configured cap and, on the one empty-capped retry, becomes
    `cap.saturating_mul(2).min(CAP_RETRY_MAX_TOKENS.max(cap))` with `CAP_RETRY_MAX_TOKENS = 64_000`.
    Restated here so the judge can tell "the retry raised the budget as designed" from "an
    unexplained number appeared", which are the same bytes and different facts.
    """
    return min(cap * 2, max(64_000, cap))


def _judge_wire(set_name: str, arm_names: list[str], bodies: dict[str, list[dict]]) -> int:
    """The #680 lever activation rule: prove the switch reached the WIRE.

    Both cells are judged on the bytes this process sent, because neither switch is legible
    anywhere else: `max_tokens` is a body field nothing logs on an ordinary call, and the round's
    thinking mode is recorded by no line at all.

    The claims differ per lever and are both kept narrow:

      * `680-maxout` -- every request carries either the arm's own cap or the ONE raised value the
        existing empty-cap retry is documented to ask for (crates/jack-core/src/agent.rs:
        `call_max_tokens` starts at the configured cap and becomes
        `min(2*cap, max(64_000, cap))` after a retry). "Every request", not "one": the cap is
        resolved per call, so a build that honoured it only on the first round would still be
        half-unarmed. And any THIRD value is a failure rather than a pass, because a number nobody
        can name is not a measurement of the switch -- which is exactly what the retry rule would
        have hidden if this judge had accepted "any request carried the cap".
      * `680-think` -- the control carries NO disabled round, and the armed arm carries one on a
        CONTINUATION while the FIRST round stays enabled. The second half is the whole mechanism:
        a build that disabled thinking unconditionally would satisfy "a disabled round exists" and
        is exactly the behaviour the policy exists to avoid.
      * `661-budget` -- the same shape as `680-think`, one field over. The control carries NO capped
        round at all, and the armed arm carries `output_config.effort: "low"` on a CONTINUATION
        while the FIRST round carries no cap. The second half is again the whole mechanism: a build
        that capped unconditionally would satisfy "a capped round exists" and is precisely the
        behaviour the switch exists to avoid.

    Only TURN requests are judged (`_is_turn_request`). Every side call -- the reasoning agent's
    directive and decision calls, the verifier, the planner, a hook prompt -- states `tools: []`
    and its own budget, and the reasoning ones state `thinking: disabled` from the CALLER. Judged
    as rounds they answer both levers wrongly in both directions, silently: a side call is a
    disabled request with the policy absent, and it carries a `max_tokens` nobody configured.
    Neither switch was ever a statement about a side call. `661-budget` has the same hazard on the
    other field: a side call states its OWN per-call effort (`CallOptions::side_with_effort`), so a
    sub-call is a capped body no matter what `JACK_THINK_POLICY` says, and reading it as a round
    would red the control for a cap the switch never sent.
    """
    failures: list[str] = []

    # The bodies this judge is entitled to read: the conversation's turns, not the agent's side
    # calls. Kept as a separate map so the table can still SHOW the side calls it set aside --
    # silently dropping them would hide a change in how many a run makes.
    turns: dict[str, list[dict]] = {arm: [b for b in bodies[arm] if _is_turn_request(b)]
                                    for arm in arm_names}
    side_calls = {arm: len(bodies[arm]) - len(turns[arm]) for arm in arm_names}

    print()
    if set_name == "680-maxout":
        header = (f"{'arm':<8} {'turns':>7} {'side':>6} {'distinct max_tokens':>22}")
    elif set_name == "661-budget":
        header = (f"{'arm':<8} {'turns':>7} {'side':>6} {'continuations':>14} "
                  f"{'capped rounds':>16}")
    else:
        header = (f"{'arm':<8} {'turns':>7} {'side':>6} {'continuations':>14} "
                  f"{'disabled rounds':>16}")
    print(header)
    print("-" * len(header))
    for arm in arm_names:
        got = turns[arm]
        if set_name == "680-maxout":
            caps = sorted({b.get("max_tokens") for b in got})
            print(f"{arm:<8} {len(got):>7} {side_calls[arm]:>6} {str(caps):>22}")
        elif set_name == "661-budget":
            conts = sum(1 for b in got if _is_continuation(b))
            capped = sum(1 for b in got if b.get("output_config") == arms.CAPPED_OUTPUT_CONFIG)
            print(f"{arm:<8} {len(got):>7} {side_calls[arm]:>6} {conts:>14} {capped:>16}")
        else:
            conts = sum(1 for b in got if _is_continuation(b))
            dis = sum(1 for b in got if b.get("thinking") == arms.THINKING_DISABLED)
            print(f"{arm:<8} {len(got):>7} {side_calls[arm]:>6} {conts:>14} {dis:>16}")
    if any(side_calls.values()):
        print(f"  (`side` is the agent's own sub-calls -- tools: [], their own budget and thinking."
              f" They are NOT this switch's to measure; see `_is_turn_request`.)")

    # 1. A run that sent nothing is unmeasured, never a zero reading.
    for arm in arm_names:
        if not bodies[arm]:
            failures.append(
                f"arm {arm}: no request reached the scripted gateway -- this is not a zero, it is "
                f"no measurement (the run never opened a transport)"
            )
        elif not turns[arm]:
            # A transport opened and only side calls came out. That is still not a reading of
            # either switch: no round of the conversation was ever SENT, so nothing here can say
            # whether `JACK_MAX_OUTPUT_TOKENS` or `JACK_THINK_POLICY` reached the provider.
            failures.append(
                f"arm {arm}: {side_calls[arm]} request(s) reached the scripted gateway and not one "
                f"was a TURN (every body had `tools: []`, i.e. only sub-calls were sent). The "
                f"switch is measured on a round of the conversation, so this is no reading, not a "
                f"zero -- the scripted turn must call a tool before it answers"
            )

    off_arms = [a for a in arm_names if not arms.ARMS[set_name][a]]
    on_arms = [a for a in arm_names if arms.ARMS[set_name][a]]

    if set_name == "680-maxout":
        # 2. The control must be the SHIPPED default, asserted rather than assumed. The one
        #    exception is the documented retry raise, so a control that happened to over-think
        #    once is not read as "something else moved".
        for arm in off_arms:
            want = arms.SHIPPED_MAX_TOKENS
            allowed = {want, _retry_cap(want)}
            caps = {b.get("max_tokens") for b in turns[arm]}
            if caps and want not in caps:
                failures.append(
                    f"arm {arm} (OFF): no request carries the shipped {want}; saw {sorted(caps)} "
                    f"(AgentConfig::DEFAULT_MAX_TOKENS). The unset path must be today's behaviour"
                )
            stray = caps - allowed
            if stray:
                failures.append(
                    f"arm {arm} (OFF): requests carry max_tokens {sorted(stray)}, which is neither "
                    f"the shipped {want} nor the documented retry raise {_retry_cap(want)}"
                )
        # 3. The capped arm must carry the cap on every request, with the documented retry raise
        #    allowed and nothing else.
        for arm in on_arms:
            want = int(arms.MAX_OUTPUT_TOKENS_CAP)
            allowed = {want, _retry_cap(want)}
            caps = {b.get("max_tokens") for b in turns[arm]}
            if not caps:
                continue
            if want not in caps:
                failures.append(
                    f"arm {arm} (CAP): no request carries max_tokens {want}; saw {sorted(caps)} -- "
                    f"{arms.MAX_OUTPUT_TOKENS_SWITCH} did not reach the provider"
                )
            stray = caps - allowed
            if stray:
                failures.append(
                    f"arm {arm} (CAP): requests carry max_tokens {sorted(stray)}, which is neither "
                    f"the configured {want} nor the documented retry raise {_retry_cap(want)} -- an "
                    f"unexplained value is not a measurement of the switch"
                )
    elif set_name == "661-budget":
        # 2. The control must carry NO capped round at all -- the off path is the shipped body,
        #    byte for byte, and that is an ASSERTION rather than an assumption. Without this half a
        #    switch that leaked through the default would pass for the right reason on the wrong
        #    arm, which is exactly the inert-A/B shape this directory exists to catch.
        for arm in off_arms:
            capped = [b for b in turns[arm] if b.get("output_config") == arms.CAPPED_OUTPUT_CONFIG]
            if capped:
                failures.append(
                    f"arm {arm} (OFF): {len(capped)} request(s) carry "
                    f"output_config={arms.CAPPED_OUTPUT_CONFIG} with the switch absent -- the off "
                    f"path must be the shipped behaviour, byte for byte"
                )
        # 3. The armed arm must cap a CONTINUATION, and ONLY there. Read from `turns`, never
        #    `bodies`, for the reason the think branch above states: a side call states its own
        #    per-call effort, so it is a capped body whatever the policy says.
        for arm in on_arms:
            conts = [b for b in turns[arm] if _is_continuation(b)]
            if not conts:
                failures.append(
                    f"arm {arm} (BUDGET): no continuation request was sent, so the policy had no "
                    f"round to act on -- the scripted turn must call a tool before it answers"
                )
                continue
            if not any(b.get("output_config") == arms.CAPPED_OUTPUT_CONFIG for b in conts):
                failures.append(
                    f"arm {arm} (BUDGET): not one of {len(conts)} continuation round(s) carries "
                    f"output_config={arms.CAPPED_OUTPUT_CONFIG} -- {arms.THINK_POLICY_SWITCH}="
                    f"{arms.THINK_POLICY_BUDGET_MODE} did not reach the wire"
                )
            # The negative half, and the whole mechanism: a build that capped UNCONDITIONALLY
            # satisfies "a capped round exists" above while being precisely the behaviour the
            # switch exists to avoid. So the first round is asserted uncapped, by name.
            firsts = [b for b in turns[arm] if not _is_continuation(b)]
            for body in firsts:
                if body.get("output_config") == arms.CAPPED_OUTPUT_CONFIG:
                    failures.append(
                        f"arm {arm} (BUDGET): the FIRST round carries "
                        f"output_config={arms.CAPPED_OUTPUT_CONFIG}. The budget is a PER-STEP cap "
                        f"on a routine continuation -- a build that caps the first round (or every "
                        f"round) has become an unconditional cap, which is the behaviour this "
                        f"switch exists to avoid, not the policy it arms"
                    )
                    break
    else:
        # 2. The control must carry no disabled round at all.
        for arm in off_arms:
            dis = [b for b in turns[arm] if b.get("thinking") == arms.THINKING_DISABLED]
            if dis:
                failures.append(
                    f"arm {arm} (OFF): {len(dis)} request(s) carry "
                    f"{arms.THINKING_DISABLED} with the switch absent -- the off path must be the "
                    f"shipped behaviour, byte for byte"
                )
        # 3. The armed arm must disable thinking on a CONTINUATION, and only there. Read from
        #    `turns`, never `bodies`: a reasoning side call carries `thinking: disabled` from the
        #    caller and has no tool result, so counting it here would read as a FIRST round that
        #    disabled thinking -- the blanket kill -- on an arm that did exactly the right thing.
        for arm in on_arms:
            conts = [b for b in turns[arm] if _is_continuation(b)]
            if not conts:
                failures.append(
                    f"arm {arm} (ON): no continuation request was sent, so the policy had no round "
                    f"to act on -- the scripted turn must call a tool before it answers"
                )
                continue
            if not any(b.get("thinking") == arms.THINKING_DISABLED for b in conts):
                failures.append(
                    f"arm {arm} (ON): not one of {len(conts)} continuation round(s) carries "
                    f"{arms.THINKING_DISABLED} -- {arms.THINK_POLICY_SWITCH}="
                    f"{arms.THINK_POLICY_MODE} did not reach the wire"
                )
            firsts = [b for b in turns[arm] if not _is_continuation(b)]
            for body in firsts:
                if body.get("thinking") == arms.THINKING_DISABLED:
                    failures.append(
                        f"arm {arm} (ON): the FIRST round carries {arms.THINKING_DISABLED}. The "
                        f"policy must keep thinking on before any tool has run; disabling it "
                        f"there is a blanket kill, not a per-round policy"
                    )
                    break

    print()
    if failures:
        print("SMOKE: INCONCLUSIVE — do not spend a block on this set.")
        for f in failures:
            print(f"  - {f}")
        return 3
    print("SMOKE: ACTIVE — the switch is on the wire and the control is untouched.")
    print("  This is an activation check, NOT a result: it says the switch reached the provider.")
    print("  The pass-rate A/B is still the queue run against real tasks -- a switch can reach the "
          "wire and still cost points.")
    return 0


def _sum(readings: list[dict[str, int] | None], key: str) -> int:
    """The total for one counter across trials. Unmeasured (None) contributes nothing."""
    return sum(r.get(key, 0) for r in readings if r)


def _unmeasured(readings: list[dict[str, int] | None]) -> int:
    return sum(1 for r in readings if r is None)


def _judge(
    set_name: str,
    arm_names: list[str],
    readings: dict[str, list[dict | None]],
    surface: dict[str, dict | None] | None = None,
) -> int:
    """The activation rule. Returns a process exit code: 0 ACTIVE, 3 INCONCLUSIVE.

    `readings` is the frame path's shape and is what #711/#640 pass. `surface` is the #680 path's
    shape (`_surface_facts` per arm) and is passed ONLY by sets whose `arms.EVIDENCE` is
    `"surface"`. Keeping the two arguments separate rather than folding a probe result into the
    integer counters is deliberate: a sentinel int would make "the cap ran" indistinguishable from
    a count of zero on the sets that really do count, and every 711/640 line below would have to
    learn about a reading those sets never take.
    """
    if arms.EVIDENCE.get(set_name) == "surface":
        return _judge_surface(set_name, arm_names, surface or {})
    if arms.EVIDENCE.get(set_name) == "wire":
        # Routed before the counter table is consulted: a wire set has no frame counters to read,
        # and falling through would print a row of zeros for keys it never measures.
        return _judge_wire(set_name, arm_names, readings)
    keys = {
        "711": COMPANION_ACTIONS,
        "606": ("deliver_steers",),
        "592": ("deliverable_checks", "deliverable_reentries"),
    }.get(set_name, ("directives_applied", "directives_mapped", "directives_malformed"))
    print()
    header = f"{'arm':<10} {'trials':>7} {'unmeasured':>11} " + " ".join(f"{k:>22}" for k in keys)
    print(header)
    print("-" * len(header))
    totals: dict[str, dict[str, int]] = {}
    for arm in arm_names:
        got = {k: _sum(readings[arm], k) for k in keys}
        totals[arm] = got
        row = f"{arm:<10} {len(readings[arm]):>7} {_unmeasured(readings[arm]):>11} " + " ".join(
            f"{got[k]:>22}" for k in keys
        )
        print(row)

    failures: list[str] = []
    off_arms = [a for a in arm_names if not arms.ARMS[set_name][a]]
    on_arms = [a for a in arm_names if arms.ARMS[set_name][a]]

    # 1. A wholly unmeasured arm is inconclusive, never zero.
    for arm in arm_names:
        if _unmeasured(readings[arm]) == len(readings[arm]):
            failures.append(
                f"arm {arm}: every trial was unmeasured (no frame, no counters) -- this is not "
                f"a zero, it is no reading at all"
            )

    # 2. Nothing may move with the switch absent.
    for arm in off_arms:
        moved = {k: totals[arm][k] for k in keys if totals[arm][k]}
        if moved:
            failures.append(
                f"arm {arm} (OFF) acted: {moved}. With every switch absent nothing should move, "
                f"so the arms differ by more than the switch"
            )

    # 3. Every ON arm must show the action it exists to cause.
    if set_name == "711":
        for arm in on_arms:
            if not any(totals[arm][k] for k in COMPANION_ACTIONS):
                failures.append(
                    f"arm {arm} (ON): neither steers nor interrupts fired across "
                    f"{len(readings[arm])} trial(s) -- the companion is inert here"
                )
    elif set_name == "606":
        for arm in on_arms:
            steers = totals[arm]["deliver_steers"]
            if not steers:
                failures.append(
                    f"arm {arm} (ON): no `{DELIVER_MARKER}` line in the debug sink across "
                    f"{len(readings[arm])} trial(s) -- the budget steer never fired, so either "
                    f"JACK_STAGNATION did not reach the gate, --timeout {DEADLINE_606_SEC}s did "
                    f"not declare a budget, or the run finished before 2/3 of the ceiling"
                )
            elif steers > len(readings[arm]):
                failures.append(
                    f"arm {arm} (ON): {steers} deliver steers in {len(readings[arm])} trial(s). "
                    f"`PlanGate::take_deliver` is a once-per-run latch, so at most one per trial "
                    f"is possible -- more than that means the latch is broken"
                )
    elif set_name == "592":
        for arm in on_arms:
            checks = totals[arm]["deliverable_checks"]
            reentries = totals[arm]["deliverable_reentries"]
            trials = len(readings[arm])
            # Two separate claims, and the first is what makes the second meaningful. A zero on
            # `checks` says the switch never reached the accept site; a zero on `reentries` WITH a
            # nonzero `checks` says it arrived and cleared every run, which for a prompt that names
            # an unwritten file means the extraction or the workspace lookup is wrong.
            if not checks:
                failures.append(
                    f"arm {arm} (ON): no `{DELIVERABLE_MARKER}` line in the debug sink across "
                    f"{trials} trial(s) -- JACK_DELIVERABLE_CHECK did not reach the accept site, "
                    f"so the check never ran at all"
                )
            elif not reentries:
                failures.append(
                    f"arm {arm} (ON): the check ran {checks} time(s) but never once refused "
                    f"(`{DELIVERABLE_REENTER}` absent). The prompt names results/summary.json and "
                    f"nothing writes it, so either the extractor did not read it as a deliverable "
                    f"or the path was found on disk -- the mechanism is inert here"
                )
            elif reentries > checks:
                failures.append(
                    f"arm {arm} (ON): {reentries} re-entries from {checks} check(s). The re-entry "
                    f"is a once-per-run latch (`deliverable_reentered` in the accept loop), so more "
                    f"than one per run means the latch is broken"
                )
    else:
        # THREE roles, and conflating any two of them mis-judges the others. `plain` is every ON arm
        # that is a bare arming: each must fire the agent, and nothing more. `named` is the #721
        # arms, judged on the map relieving `malformed`. `baseline` is the ONE arm the name map is
        # measured against -- the plain ON arm with no other treatment on top.
        #
        # `baseline` exists because #752's `on-og` and `on-cf` arms are plain armings too (`on` plus
        # one switch), so they land in `plain` and would otherwise be used as extra bases for the
        # malformed comparison. That comparison is one-directional -- the map must make malformed
        # LOWER than the base -- and neither #752 switch changes how a directive reply is parsed, so
        # demanding `on-map` also beat `on-og` or `on-cf` on `malformed` would red the gate on a
        # difference neither switch can cause. Derived from the treatment keys rather than from
        # position or name, so a further arm added later cannot silently become a baseline.
        plain = [a for a in on_arms if arms.NAME_MAP_SWITCH not in arms.ARMS[set_name][a]]
        named = [a for a in on_arms if arms.NAME_MAP_SWITCH in arms.ARMS[set_name][a]]
        baseline = [
            a for a in plain
            if arms.OUTCOME_GROUNDED_SWITCH not in arms.ARMS[set_name][a]
            and arms.COUNT_FILL_SWITCH not in arms.ARMS[set_name][a]
            and arms.EXPLORE_SWITCH not in arms.ARMS[set_name][a]
        ]
        if not baseline and named:
            failures.append(
                f"{set_name}: no plain ON arm to measure the name map against -- `baseline` is "
                f"empty, so the malformed comparison below has no control"
            )
        for arm in plain:
            if not totals[arm]["directives_applied"]:
                failures.append(
                    f"arm {arm} (ON): directives_applied is 0 across {len(readings[arm])} "
                    f"trial(s) -- the reasoning agent is inert here"
                )
        for arm in named:
            if not totals[arm]["directives_mapped"]:
                failures.append(
                    f"arm {arm} (ON+name-map): directives_mapped is 0, so the map never "
                    f"rewrote a reply -- either no named directive appeared in these trials or "
                    f"the map did not run"
                )
            # The map can only move a reply out of malformed, so a lower malformed is the
            # second half of the claim; equal counts mean nothing was rewritten.
            for base in baseline:
                if totals[arm]["directives_malformed"] >= totals[base]["directives_malformed"]:
                    failures.append(
                        f"arm {arm} (ON+name-map): directives_malformed "
                        f"{totals[arm]['directives_malformed']} is not lower than {base}'s "
                        f"{totals[base]['directives_malformed']} -- the map did not relieve the "
                        f"malformed bucket"
                    )

    print()
    if failures:
        print("SMOKE: INCONCLUSIVE — do not spend a block on this set.")
        for f in failures:
            print(f"  - {f}")
        return 3
    print("SMOKE: ACTIVE — every ON arm fired and no OFF arm moved.")
    print("  This is an activation check, NOT a result: it says the switches reached the process.")
    return 0


def _judge_surface(
    set_name: str, arm_names: list[str], surface: dict[str, dict | None]
) -> int:
    """The #680 activation rule: prove the description cap reached the advertised surface.

    Three claims, each a fact about the bytes `--dump-tools --json` printed, none of them an
    inference about quality:

      1. **The capped arm is smaller.** Its tools-prefix token count must be STRICTLY below the
         control's by at least `_SURFACE_SHRINK_FLOOR`. A no-op build reads equal and fails; a
         build where the cap fires only on one tiny tool reads a rounding difference and also
         fails. With `JACK_TOOL_DESC_CAP=800` the merged measurement put the ledger's `tools`
         bucket 24.2% lower, so a 10% floor cannot false-pass an inert build and is not a claim
         about how well 800 works.
      2. **The control is untouched.** Its descriptions carry ZERO truncation markers. This is
         the direction that catches a cap applied unconditionally -- the #680 defect the switch is
         supposed to be gated behind.
      3. **The cap trimmed prose, not the roster.** The advertised NAME sets are identical. A cap
         that dropped a whole tool would shrink the prefix too, and it would also be the stop-gate
         defect in a new form: a model that cannot see a tool cannot call it.

    An arm with no surface reading is INCONCLUSIVE, never empty: `--dump-tools` failing must read
    as "no measurement", not as "the cap removed everything".
    """
    print()
    failures: list[str] = []

    off_arms = [a for a in arm_names if not arms.ARMS[set_name][a]]
    on_arms = [a for a in arm_names if arms.ARMS[set_name][a]]

    header = f"{'arm':<10} {'tools':>7} {'tools-tokens':>14} {'truncated':>10}"
    print(header)
    print("-" * len(header))
    for arm in arm_names:
        facts = surface.get(arm)
        if facts is None:
            print(f"{arm:<10} {'-':>7} {'NO SURFACE':>14} {'-':>10}")
        else:
            print(f"{arm:<10} {len(facts['names']):>7} {facts['tools_tokens']:>14} "
                  f"{facts['marked']:>10}")

    # 0. No reading at all is not a zero.
    for arm in arm_names:
        if surface.get(arm) is None:
            failures.append(
                f"arm {arm}: --dump-tools produced no tool list -- that is no measurement, not an "
                f"empty surface. Check the binary and the scratch config home."
            )
    if failures:
        print()
        print("SMOKE: INCONCLUSIVE — do not spend a block on this set.")
        for f in failures:
            print(f"  - {f}")
        return 3

    # 1. The control is the shipped text: present, and nothing truncated.
    for arm in off_arms:
        facts = surface[arm]
        if facts["marked"]:
            failures.append(
                f"arm {arm} (OFF): {facts['marked']} description(s) carry the truncation marker "
                f"with JACK_TOOL_DESC_CAP absent -- the cap is firing unconditionally, so the "
                f"switch is not the variable this pair measures"
            )
        if not facts["names"]:
            failures.append(f"arm {arm} (OFF): the advertised tool list is empty")

    # 2. The cap trimmed prose and not the roster.
    for arm in on_arms:
        for base in off_arms:
            if surface[arm]["names"] != surface[base]["names"]:
                only_cap = sorted(surface[arm]["names"] - surface[base]["names"])
                only_off = sorted(surface[base]["names"] - surface[arm]["names"])
                failures.append(
                    f"arm {arm} vs {base}: the advertised tool NAMES differ "
                    f"(only in {arm}: {only_cap}; only in {base}: {only_off}). The cap may shorten "
                    f"a description and must never drop or add a tool"
                )

    # 3. The capped arm is measurably smaller, and the marker proves it cut something.
    for arm in on_arms:
        for base in off_arms:
            got = surface[arm]["tools_tokens"]
            want = surface[base]["tools_tokens"]
            floor = want * (1.0 - _SURFACE_SHRINK_FLOOR)
            if got >= want:
                failures.append(
                    f"arm {arm}: tools-tokens {got} is not below {base}'s {want} -- the cap "
                    f"reached nothing; this arm is the control with an extra env key"
                )
            elif got > floor:
                failures.append(
                    f"arm {arm}: tools-tokens {got} vs {base}'s {want} is a drop of only "
                    f"{100 * (want - got) / want:.1f}%, under the {100 * _SURFACE_SHRINK_FLOOR:.0f}% "
                    f"floor -- too small to be the cap and not a rounding difference"
                )
            if not surface[arm]["marked"]:
                failures.append(
                    f"arm {arm}: no description carries {arms.TOOL_DESC_MARKER!r}, so either the "
                    f"budget fit every description (it should not) or the marker was reworded"
                )

    print()
    if failures:
        print("SMOKE: INCONCLUSIVE — do not spend a block on this set.")
        for f in failures:
            print(f"  - {f}")
        return 3
    print("SMOKE: ACTIVE — the capped surface is smaller, the control is untouched, "
          "and no tool left the roster.")
    print("  This is an activation check, NOT a result: it says the switch reached the process.")
    return 0


def _selftest() -> int:
    """Prove the judge can fire in both directions, with no binary and no model."""
    failures: list[str] = []

    def expect(label: str, got: int, want: int) -> None:
        if got != want:
            failures.append(f"{label}: got exit {got}, want {want}")
        else:
            print(f"ok   {label}: exit {got}")

    def readings(**kw):
        return kw

    # #711 ACTIVE: OFF silent, ON moving.
    expect(
        "711 active",
        _judge(
            "711",
            ["off", "on"],
            readings(
                off=[{"steers": 0, "interrupts": 0}, {"steers": 0, "interrupts": 0}],
                on=[{"steers": 1, "interrupts": 0}, {"steers": 0, "interrupts": 1}],
            ),
        ),
        0,
    )
    # #711 INERT: ON armed and silent.
    expect(
        "711 inert ON",
        _judge(
            "711",
            ["off", "on"],
            readings(off=[{"steers": 0}, {"steers": 0}], on=[{"steers": 0}, {"steers": 0}]),
        ),
        3,
    )
    # #711 LEAKING: the OFF arm acted.
    expect(
        "711 leaking OFF",
        _judge(
            "711",
            ["off", "on"],
            readings(off=[{"steers": 2}, {"steers": 0}], on=[{"steers": 1}, {"steers": 0}]),
        ),
        3,
    )
    # #711 UNMEASURED: no frame at all is not a zero.
    expect(
        "711 unmeasured",
        _judge("711", ["off", "on"], readings(off=[None, None], on=[None, None])),
        3,
    )
    # #640 ACTIVE: plain ON applies, name-map maps and relieves malformed.
    expect(
        "640 active",
        _judge(
            "640",
            ["off", "on", "on-map"],
            readings(
                off=[{}, {}],
                on=[{"directives_applied": 3, "directives_malformed": 4}, {"directives_applied": 2,
                                                                           "directives_malformed": 3}],
                **{"on-map": [{"directives_applied": 2, "directives_malformed": 1,
                               "directives_mapped": 2},
                              {"directives_applied": 3, "directives_malformed": 2,
                               "directives_mapped": 1}]},
            ),
        ),
        0,
    )
    # #640 INERT: the plain ON arm never applied a directive.
    expect(
        "640 inert ON",
        _judge(
            "640",
            ["off", "on"],
            readings(off=[{}, {}], on=[{"directives_applied": 0, "directives_malformed": 0}]),
        ),
        3,
    )
    # #640 map ran but did not relieve the malformed bucket.
    expect(
        "640 map did not relieve malformed",
        _judge(
            "640",
            ["off", "on", "on-map"],
            readings(
                off=[{}],
                on=[{"directives_applied": 2, "directives_malformed": 2}],
                **{"on-map": [{"directives_applied": 2, "directives_malformed": 2,
                               "directives_mapped": 1}]},
            ),
        ),
        3,
    )
    # --- #606: the budget steer, in both directions -----------------------------------------------
    # Built from dicts, like every case above: no binary and no model.
    #
    # ACTIVE: the OFF arm is silent and the ON arm fired once per trial. `deliver_steers` is a count
    # off the debug sink, so the two arms differ by exactly the marker's presence.
    expect(
        "606 active",
        _judge(
            "606",
            ["off", "on"],
            readings(off=[{"deliver_steers": 0}, {"deliver_steers": 0}],
                     on=[{"deliver_steers": 1}, {"deliver_steers": 1}]),
        ),
        0,
    )
    # INERT: the switch armed and no marker ever appeared. This is the reading the whole set exists
    # to catch, and the one a run with a missing `--timeout` produces.
    expect(
        "606 inert ON",
        _judge(
            "606",
            ["off", "on"],
            readings(off=[{"deliver_steers": 0}, {"deliver_steers": 0}],
                     on=[{"deliver_steers": 0}, {"deliver_steers": 0}]),
        ),
        3,
    )
    # LEAKING: the control fired, so the arms differ by more than the switch.
    expect(
        "606 leaking OFF",
        _judge(
            "606",
            ["off", "on"],
            readings(off=[{"deliver_steers": 1}, {"deliver_steers": 0}],
                     on=[{"deliver_steers": 1}, {"deliver_steers": 1}]),
        ),
        3,
    )
    # LATCH BROKEN: more steers than trials, which `PlanGate::take_deliver` makes impossible. A
    # gate that only checked "at least one" would pass this, so the upper bound is asserted too.
    expect(
        "606 latch broken",
        _judge(
            "606",
            ["off", "on"],
            readings(off=[{"deliver_steers": 0}], on=[{"deliver_steers": 3}]),
        ),
        3,
    )
    # UNMEASURED: no frame and no debug text is no reading at all, never a zero.
    expect(
        "606 unmeasured",
        _judge("606", ["off", "on"], readings(off=[None], on=[None])),
        3,
    )
    # --- #592: the deliverable check, in both directions ------------------------------------------
    # Built from dicts, like every case above: no binary and no model.
    #
    # ACTIVE: the OFF arm is silent, and the ON arm both RAN and refused once per trial. The pair
    # differs by exactly the switch, so the marker's presence is attributable to it.
    expect(
        "592 active",
        _judge(
            "592",
            ["off", "on"],
            readings(
                off=[{"deliverable_checks": 0, "deliverable_reentries": 0},
                     {"deliverable_checks": 0, "deliverable_reentries": 0}],
                on=[{"deliverable_checks": 1, "deliverable_reentries": 1},
                    {"deliverable_checks": 1, "deliverable_reentries": 1}],
            ),
        ),
        0,
    )
    # INERT: the switch never reached the accept site, so no line at all. This is the reading a
    # build without the feature produces, and the one the set exists to catch.
    expect(
        "592 inert ON",
        _judge(
            "592",
            ["off", "on"],
            readings(
                off=[{"deliverable_checks": 0, "deliverable_reentries": 0}],
                on=[{"deliverable_checks": 0, "deliverable_reentries": 0}],
            ),
        ),
        3,
    )
    # ARMED BUT NEVER REFUSED: the check ran and cleared every run. Distinct from inert, and it is
    # the case a gate that only counted re-entries would pass -- the reason `checks` is a separate
    # counter. A prompt naming an unwritten file makes this a real failure, not a tidy day.
    expect(
        "592 armed but never re-entered",
        _judge(
            "592",
            ["off", "on"],
            readings(
                off=[{"deliverable_checks": 0, "deliverable_reentries": 0}],
                on=[{"deliverable_checks": 1, "deliverable_reentries": 0}],
            ),
        ),
        3,
    )
    # LEAKING: the control wrote a check line, so the arms differ by more than the switch.
    expect(
        "592 leaking OFF",
        _judge(
            "592",
            ["off", "on"],
            readings(
                off=[{"deliverable_checks": 1, "deliverable_reentries": 1}],
                on=[{"deliverable_checks": 1, "deliverable_reentries": 1}],
            ),
        ),
        3,
    )
    # LATCH BROKEN: more re-entries than checks, which the once-per-run latch makes impossible.
    expect(
        "592 latch broken",
        _judge(
            "592",
            ["off", "on"],
            readings(
                off=[{"deliverable_checks": 0, "deliverable_reentries": 0}],
                on=[{"deliverable_checks": 1, "deliverable_reentries": 2}],
            ),
        ),
        3,
    )
    # UNMEASURED: no frame and no sink is absent, not zero.
    expect(
        "592 unmeasured",
        _judge("592", ["off", "on"], readings(off=[None], on=[None])),
        3,
    )
    # --- #680: the surface judge, in both directions ----------------------------------------------
    # Every case below is built from dicts, so this runs with no binary and no model -- the same
    # property the 711/640 cases above have.

    def facts(tools_tokens: int, marked: int, names: tuple[str, ...] = ("Read", "Bash")) -> dict:
        return {"tools_tokens": tools_tokens, "marked": marked, "names": set(names)}

    # ACTIVE: the capped arm is smaller, the control is untouched, the roster is identical.
    expect(
        "680 active",
        _judge("680", ["off", "cap"], {}, surface={
            "off": facts(20_000, 0), "cap": facts(15_000, 3)}),
        0,
    )
    # INERT: the cap changed nothing. Equal totals is the no-op build the floor exists to catch.
    expect(
        "680 inert cap (equal totals)",
        _judge("680", ["off", "cap"], {}, surface={
            "off": facts(20_000, 0), "cap": facts(20_000, 0)}),
        3,
    )
    # TOO SMALL: strictly smaller, but under the 10% floor -- a rounding difference, not the cap.
    expect(
        "680 shrink under the floor",
        _judge("680", ["off", "cap"], {}, surface={
            "off": facts(20_000, 0), "cap": facts(19_900, 1)}),
        3,
    )
    # ROSTER MOVED: shrinking by dropping a tool must fail even though the total did go down.
    expect(
        "680 cap dropped a tool",
        _judge("680", ["off", "cap"], {}, surface={
            "off": facts(20_000, 0, ("Read", "Bash")),
            "cap": facts(12_000, 2, ("Read",))}),
        3,
    )
    # LEAKING: the cap fired with the switch absent. This is the direction the switch exists for.
    expect(
        "680 cap fired in the control",
        _judge("680", ["off", "cap"], {}, surface={
            "off": facts(15_000, 2), "cap": facts(15_000, 2)}),
        3,
    )
    # UNMEASURED: --dump-tools produced no list. Not an empty surface, and not a zero.
    expect(
        "680 unmeasured surface",
        _judge("680", ["off", "cap"], {}, surface={"off": facts(20_000, 0), "cap": None}),
        3,
    )
    # The ruler itself, on a hand-computed definition: name 4B->1, description 6B->2,
    # schema `{"a":1}` 7B at the dense rate -> ceil(7/2)=4. Total 7.
    hand = _surface_facts([{"name": "Read", "description": "abcdef", "input_schema": {"a": 1}}])
    if hand == {"tools_tokens": 7, "marked": 0, "names": {"Read"}}:
        print("ok   the surface ruler prices a hand-computed definition as 7 tokens")
    else:
        failures.append(f"surface ruler wrong: {hand!r}, want tools_tokens=7")

    # --- The frame reader, and the ON/OFF/UNMEASURED trichotomy it has to keep apart -------------
    # Armed: the block is present and every count is read.
    armed = {"type": "result", "reasoning_directives": {
        "asked": 5, "applied": 2, "not_relevant": 1, "malformed": 2, "mapped": 1}}
    got = _directives_from_frame(armed)
    want = {"directives_asked": 5, "directives_applied": 2, "directives_not_relevant": 1,
            "directives_malformed": 2, "directives_mapped": 1}
    if got == want:
        print("ok   an armed frame\'s reasoning_directives parses to all five counts")
    else:
        failures.append(f"frame directive parse wrong: {got!r}")

    # OFF: no block -> None from the reader, and {} (zero action) through _trial_counters.
    if _directives_from_frame({"type": "result"}) is None:
        print("ok   an absent reasoning_directives key reads as None, never as five zeros")
    else:
        failures.append("an absent reasoning_directives key did not read as None")
    if _trial_counters("640", {"frame": {"type": "result"}, "debug": ""}) == {}:
        print("ok   the agent OFF reads as zero action, not as an unmeasured trial")
    else:
        failures.append("an unarmed frame did not reduce to zero action")

    # ARMED BUT INERT: five zeros, which is a measurement and NOT the same as the OFF arm.
    zeros = {"type": "result", "reasoning_directives": {
        "asked": 0, "applied": 0, "not_relevant": 0, "malformed": 0, "mapped": 0}}
    if _trial_counters("640", {"frame": zeros, "debug": ""}) == {
        "directives_asked": 0, "directives_applied": 0, "directives_not_relevant": 0,
        "directives_malformed": 0, "directives_mapped": 0,
    }:
        print("ok   an armed-but-inert agent reads as five zeros, distinct from OFF")
    else:
        failures.append("an armed-but-inert frame did not read as five zeros")

    # UNMEASURED: no frame at all is None, never a zero.
    if _trial_counters("640", {"frame": None, "debug": "anything"}) is None:
        print("ok   a trial with no result frame is unmeasured, not zero")
    else:
        failures.append("a trial with no result frame was not unmeasured")

    # #640's two launch-readiness invariants, both of which the first real run violated silently.
    #
    # (a) The prompt must provoke a FAILING call. A consultation is raised only at the per-call
    # site gated on `out.is_error` (crates/jack-core/src/agent.rs), so a prompt whose every call
    # succeeds yields `consults=0` on an armed arm -- the first run's exact reading.
    if "missing_dir" not in PROMPTS["640"]:
        failures.append(
            "#640 prompt no longer asks for a failing call (`ls missing_dir`): no call would fail, "
            "so no consultation is raised, so directives_applied can only be 0"
        )
    else:
        print("ok   the #640 prompt provokes the failing call a consult requires")

    # (b) The seed must be a store the loader accepts: a generation line AND a pointer line, since
    # the pointer is the single commit point and a generation alone loads as an empty scope.
    with tempfile.TemporaryDirectory(prefix="jack-smoke-seed-") as raw_seed:
        sealed = _seed_lessons(Path(raw_seed))
        written = list(sealed.glob("*.lessons.jsonl"))
        if len(written) != 1:
            failures.append(f"the seed wrote {len(written)} store file(s), want exactly 1")
        else:
            lines = [ln for ln in written[0].read_text().splitlines() if ln.strip()]
            records = [json.loads(ln).get("record") for ln in lines]
            if records != ["generation", "pointer"]:
                failures.append(
                    f"the seed's records are {records!r}, want ['generation', 'pointer'] -- "
                    f"without the pointer the scope reads cold and the arm is inert"
                )
            elif written[0].name != (
                f"{LESSONS_PROJECT}~{LESSONS_ROLE}~{LESSONS_DOMAIN}.lessons.jsonl"
            ):
                failures.append(
                    f"the seed file is named {written[0].name!r}, which is not the store's "
                    f"{{project}}~{{role}}~{{domain}} scheme -- the run would not find it"
                )
            else:
                print("ok   the #640 seed is a generation plus its pointer, under the store's name")

    # The seeded lesson must declare a kind the recovery choice actually offers, or `select`'s
    # prefilter drops it before matching and the arm is inert for a second, quieter reason.
    # Mirrors `RECOVERY_KINDS` in crates/jack-core/src/reasoning.rs.
    recovery_kinds = {"retry", "narrow", "change-approach", "stop"}
    declared = {lesson.get("prefer") for lesson in LESSONS_GENERATION["lessons"]}
    declared.discard(None)
    stray = declared - recovery_kinds
    if stray:
        failures.append(
            f"the seed prefers {sorted(stray)!r}, which is not a recovery kind "
            f"({sorted(recovery_kinds)!r}); the prefilter would drop it"
        )
    else:
        print("ok   the seeded lesson prefers a declared recovery kind")

    # Every set the gate can run must have its own prompt, and #711's must still name BOTH
    # provocation targets: a prompt that forgot one would leave half the triggers unreachable and
    # the gate would refuse for the reason this fix exists to remove.
    for set_name in arms.ARMS:
        if PROMPTS.get(set_name, "").strip():
            print(f"ok   set {set_name} has an activation prompt")
        else:
            failures.append(f"set {set_name} has no activation prompt")
    if "missing_dir" not in PROMPTS["711"] or "README.md" not in PROMPTS["711"]:
        failures.append(
            "#711 prompt no longer provokes both triggers (needs the repeated `missing_dir` "
            "failure for T1 and the re-read of README.md for T2)"
        )
    else:
        print("ok   the #711 prompt provokes T1 (repeat failure) and T2 (re-read)")

    # #592's prompt is the TREATMENT INPUT, so its shape is load-bearing in a way the others' is
    # not: the check extracts deliverables from this text. Two things must stay true.
    #
    # (a) It must name a path the extractor accepts: a closed-list extension, a `/` or `.`, and an
    #     OUTPUT verb in the same clause. `results/summary.json` under "will be written" is the
    #     one that does, and if the wording drifts the ON arm extracts nothing and reads inert for
    #     a reason that is entirely the prompt's.
    # (b) It must forbid creating it. A trial that writes the file produces `action=accept`, which
    #     is the mechanism working and the gate reading zero.
    p592 = PROMPTS.get("592", "")
    if "results/summary.json" not in p592:
        failures.append(
            "#592 prompt no longer names an output path the extractor accepts "
            "(`results/summary.json`): nothing would be extracted, so the ON arm reads inert"
        )
    elif "do not create any file" not in p592.lower():
        failures.append(
            "#592 prompt no longer forbids creating the file: a model that writes it makes "
            "`unmet` empty, so the check clears the run and the gate reads zero"
        )
    else:
        print("ok   the #592 prompt names an unwritten output path and forbids creating it")

    # The two #680 lever cells: their judge must fire in BOTH directions, because a checker that can
    # only say ACTIVE is not a checker. Each lever gets "armed and fired", "armed and silent", and
    # the WRONG direction -- the control moving, or the policy degrading into a blanket kill.
    #
    # `roster` is not decoration: a TURN advertises the tool list (`agent.rs`, `tools:
    # advertised.to_vec()`), and `_is_turn_request` uses exactly that to tell a round of the
    # conversation from the agent's own `tools: []` sub-calls. A fixture without it is not a turn,
    # so every case below would silently become "no turn request".
    roster = [{"name": "Bash", "description": "run a command", "input_schema": {}}]

    def wire_body(max_tokens=32000, thinking=None, tool_result=False, output_config=None):
        """One recorded TURN body, in the shape the wire actually sends."""
        messages = [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        if tool_result:
            messages.append(
                {"role": "assistant",
                 "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}
            )
            messages.append(
                {"role": "user",
                 "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}
            )
        body = {"max_tokens": max_tokens, "messages": messages, "tools": roster}
        if thinking is not None:
            body["thinking"] = thinking
        if output_config is not None:
            body["output_config"] = output_config
        return body

    def side_body(max_tokens=32, thinking=arms.THINKING_DISABLED):
        """One of the agent's own SUB-CALLS, in the shape the wire actually sends.

        The reasoning agent's directive call (`reasoning.rs`, `one_call`): `tools: Vec::new()`,
        its own `JACK_DIRECTIVE_MAX_TOKENS` budget, and `thinking` stated by the CALLER
        (`CallOptions::side("disabled", ...)`) rather than by `JACK_THINK_POLICY`. Every field
        here is read from the product, not invented -- that is what makes it a fair witness.
        """
        return {
            "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "directive?"}]}],
            "tools": [],
            "thinking": thinking,
        }

    shipped = wire_body()
    smoke_retry_cap = _retry_cap
    capped = wire_body(max_tokens=int(arms.MAX_OUTPUT_TOKENS_CAP))
    first, cont = wire_body(), wire_body(tool_result=True)
    cont_off = wire_body(thinking=arms.THINKING_DISABLED, tool_result=True)
    first_off = wire_body(thinking=arms.THINKING_DISABLED)

    expect("680-maxout active",
           _judge_wire("680-maxout", ["off", "cap"], {"off": [shipped], "cap": [capped]}), 0)
    expect("680-maxout inert (cap arm at the shipped value)",
           _judge_wire("680-maxout", ["off", "cap"], {"off": [shipped], "cap": [shipped]}), 3)
    expect("680-maxout leaking (the control moved)",
           _judge_wire("680-maxout", ["off", "cap"], {"off": [capped], "cap": [capped]}), 3)
    expect("680-maxout unmeasured (no request at all)",
           _judge_wire("680-maxout", ["off", "cap"], {"off": [], "cap": [capped]}), 3)
    # The empty-cap retry RAISES the budget (crates/jack-core/src/agent.rs: `call_max_tokens = raised`),
    # so a capped arm that over-thought once legitimately sends a second, larger number. Accepting
    # it is not laxity: `_retry_cap` names it exactly, and any OTHER number still fails below.
    raised = wire_body(max_tokens=smoke_retry_cap(int(arms.MAX_OUTPUT_TOKENS_CAP)))
    expect("680-maxout active WITH the documented retry raise",
           _judge_wire("680-maxout", ["off", "cap"], {"off": [shipped], "cap": [capped, raised]}), 0)
    expect("680-maxout cap arm sends an unnameable number",
           _judge_wire("680-maxout", ["off", "cap"],
                       {"off": [shipped], "cap": [capped, wire_body(max_tokens=9999)]}), 3)

    expect("680-think active (disabled on the continuation only)",
           _judge_wire("680-think", ["off", "on"], {"off": [first, cont], "on": [first, cont_off]}), 0)
    expect("680-think inert (the continuation stays enabled)",
           _judge_wire("680-think", ["off", "on"], {"off": [first, cont], "on": [first, cont]}), 3)
    expect("680-think blanket kill (the FIRST round disabled too)",
           _judge_wire("680-think", ["off", "on"],
                       {"off": [first, cont], "on": [first_off, cont_off]}), 3)
    expect("680-think leaking (the control already disabled)",
           _judge_wire("680-think", ["off", "on"], {"off": [first, cont_off], "on": [first, cont_off]}), 3)
    expect("680-think unmeasured (no continuation sent)",
           _judge_wire("680-think", ["off", "on"], {"off": [first], "on": [first]}), 3)

    # --- #661-budget: the per-step reasoning budget, in both directions --------------------------
    # Built from the same `wire_body`, one field over: the cap is `output_config.effort`, not
    # `thinking`, and the case list is deliberately the think list transposed -- including the
    # negative half, which is the mechanism. All five must be green with no binary and no model.
    cont_capped = wire_body(tool_result=True, output_config=arms.CAPPED_OUTPUT_CONFIG)
    first_capped = wire_body(output_config=arms.CAPPED_OUTPUT_CONFIG)
    # The session's OWN effort level, seen on a shipped build: `--effort` defaults to `high`
    # (crates/jack-cli/src/main.rs, `DEFAULT_EFFORT`) and rides `output_config.effort` too. A capped
    # round must be the low cap and not that, or the control's body and the treatment's would be
    # the same object and the pair would measure nothing.
    session_effort = wire_body(tool_result=True, output_config={"effort": "high"})

    expect("661-budget active (capped on the continuation only)",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first, cont], "budget": [first, cont_capped]}), 0)
    expect("661-budget inert (the continuation stays uncapped)",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first, cont], "budget": [first, cont]}), 3)
    expect("661-budget unconditional cap (the FIRST round capped too)",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first, cont], "budget": [first_capped, cont_capped]}), 3)
    expect("661-budget leaking (the control already capped)",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first, cont_capped], "budget": [first, cont_capped]}), 3)
    expect("661-budget unmeasured (no continuation sent)",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first], "budget": [first]}), 3)
    # A session effort level is NOT the cap. The capped arm's continuation here carries `high`,
    # which is what a shipped build sends when nothing caps it -- so this must read INERT, not
    # ACTIVE, and the comparison is why the marker is a whole VALUE.
    expect("661-budget reads the session level as NOT the cap",
           _judge_wire("661-budget", ["off", "budget"],
                       {"off": [first, cont], "budget": [first, session_effort]}), 3)

    # The SIDE-CALL seam. Every real run of these cells sends the agent's own sub-calls on the
    # same connection as its turns: the reasoning directive call is `tools: []`, carries
    # `thinking: disabled` from the CALLER, and asks for 32 tokens. Judged as rounds, those bodies
    # red both levers in both directions -- so each case below is a pair that IS armed and firing
    # and must reach 0 DESPITE the side calls, and a pair whose only bodies are side calls and
    # must be unmeasured BY NAME.
    side = side_body()

    def verdict_text(*calls) -> tuple[int, str]:
        """Run one judge call and hand back its rc plus everything it printed.

        The judge reports its reasoning on stdout; without capturing it a test can only compare
        exit codes, and an exit code cannot tell "INCONCLUSIVE for the right reason" from
        "INCONCLUSIVE by accident". Several cases below turn on exactly that difference.
        """
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = _judge_wire(*calls)
        return rc, buf.getvalue()

    expect("680-think active WITH a reasoning side call on both arms",
           _judge_wire("680-think", ["off", "on"],
                       {"off": [first, cont, side], "on": [first, cont_off, side]}), 0)
    expect("680-maxout active WITH a reasoning side call on both arms",
           _judge_wire("680-maxout", ["off", "cap"],
                       {"off": [shipped, side], "cap": [capped, side]}), 0)
    # ...and the seam is not laxity: a side call may not STAND IN for a turn. The ON arm here is
    # inert (its continuation stays enabled) and only the sub-call is disabled; that is the false
    # ACTIVE the discriminator exists to prevent. The exit code is 3 either way, so the REASON is
    # what separates them: the fixed judge must refuse on the CONTINUATION rule and must NOT claim
    # the blanket kill. An unfixed judge trips the blanket-kill rule on the side call, which is a
    # refusal for a fault the arm never committed.
    rc, text = verdict_text("680-think", ["off", "on"],
                            {"off": [first, cont], "on": [first, cont, side]})
    if rc != 3:
        failures.append(f"680-think side call cannot fake the policy: got exit {rc}, want 3")
    elif "the FIRST round carries" in text:
        failures.append(
            "680-think side call cannot fake the policy: the verdict blames the FIRST round, which "
            "only happens when the side call is read as a turn -- the seam did not fire"
        )
    elif "continuation round(s) carries" not in text:
        failures.append(
            "680-think side call cannot fake the policy: exit 3 without naming the continuation, "
            "so the refusal is not the inert-policy reading this case exists to prove"
        )
    else:
        print("ok   680-think side call cannot fake the policy firing: exit 3, on the "
              "continuation only")

    # The token lever's version: the side call's own 32-token budget must never appear as a cap.
    # Both judges return 3, so again the REASON carries the proof -- the fixed judge must report
    # the arm's real caps and never mention 32.
    rc, text = verdict_text("680-maxout", ["off", "cap"],
                            {"off": [shipped, side], "cap": [shipped, side]})
    if rc != 3:
        failures.append(f"680-maxout inert WITH a side call: got exit {rc}, want 3")
    elif "[32," in text or "[32]" in text:
        failures.append(
            "680-maxout inert WITH a side call: the side call's 32-token budget is reported as a "
            "request cap -- it is being read as a turn, so the seam did not fire"
        )
    elif "32000" not in text:
        failures.append(
            "680-maxout inert WITH a side call: exit 3 without reporting the arm's shipped 32000, "
            "so the refusal is not the 'switch never reached' reading this case exists to prove"
        )
    else:
        print("ok   680-maxout cap arm inert WITH a side call (32 never reads as the cap): exit 3")
    # No TURN at all: the transport opened and only sub-calls came out, so neither switch was
    # ever measured. This must be INCONCLUSIVE for that reason and not read as a zero. `rc` alone
    # cannot prove it -- an unfixed judge also returns 3 here, for the wrong reason (the side
    # call's 32-token budget looks like an unnameable cap). So the REASON is asserted too.
    def verdict_text(*calls) -> tuple[int, str]:
        """Run one judge call and hand back its rc plus everything it printed.

        The judge reports its reasoning on stdout; without capturing it a test can only compare
        exit codes, and exit codes cannot tell "unmeasured by name" from "unmeasured by accident".
        """
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = _judge_wire(*calls)
        return rc, buf.getvalue()

    for setname, arms_ in (("680-think", ["off", "on"]), ("680-maxout", ["off", "cap"])):
        rc, text = verdict_text(setname, arms_, {"off": [side], "on": [side]}
                                if setname == "680-think" else {"off": [side], "cap": [side]})
        if rc != 3:
            failures.append(f"{setname} unmeasured (only side calls): got exit {rc}, want 3")
        elif "not one was a TURN" not in text:
            failures.append(
                f"{setname} unmeasured (only side calls): exit 3 for the WRONG reason -- the verdict "
                f"never says 'not one was a TURN', so a side call is still being read as a round"
            )
        else:
            print(f"ok   {setname} unmeasured (only side calls reached the gateway): "
                  f"exit 3, by name")

    # The discriminator itself, asserted rather than inferred from a verdict: one body of each
    # kind, and the exact field that separates them.
    if not _is_turn_request(wire_body()):
        failures.append("_is_turn_request rejects a TURN (a body advertising the tool roster)")
    if _is_turn_request(side_body()):
        failures.append("_is_turn_request accepts a side call (`tools: []`) as a turn")
    if _is_turn_request({"max_tokens": 32, "messages": []}):
        failures.append("_is_turn_request accepts a body with NO `tools` key as a turn")
    print("ok   a turn advertises the roster; a side call (tools: []) is not a turn")

    # The arm invariant, EVERY set -- generic over `arms.PAIRS`, not a hardcoded list. It used to
    # read ("711", "640"), which meant a set added later was judged at run time while this
    # invariant quietly never checked it.
    for set_name, pairs in arms.PAIRS.items():
        for a, b in pairs:
            if arms.treatment_diff(set_name, a, b) != arms.expected_diff(set_name, a, b):
                failures.append(f"{set_name} {a}->{b}: base keys differ, not just the treatment")
    print("ok   every judged pair differs by its treatment only")

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all smoke selftests passed")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--set", dest="set_name", choices=sorted(arms.ARMS))
    ap.add_argument("--jack", default=None, help="path to a built jack binary")
    ap.add_argument("--trials", type=int, default=2, help="trials per arm (2-3 recommended)")
    ap.add_argument("--out", default=None, help="scratch directory (default: a temp dir)")
    ap.add_argument("--record", default=None,
                    help="write the verdict as JSON here, for queue_manifest.py's refusal to read")
    ap.add_argument("--self-test", action="store_true",
                    help="prove the judge fires in both directions; needs no binary")
    args = ap.parse_args()

    if args.self_test:
        return _selftest()
    if not args.set_name:
        ap.error("--set is required unless --self-test")
    jack = args.jack
    if not jack or not os.path.isfile(jack) or not os.access(jack, os.X_OK):
        raise SystemExit(
            f"--jack: no executable at {jack!r}. This gate never builds; pass the binary built "
            f"elsewhere (the Jetson)."
        )
    surface_set = arms.EVIDENCE.get(args.set_name) == "surface"
    if not surface_set and args.trials < 1:
        ap.error("--trials must be at least 1")

    # Both paths go ABSOLUTE before anything spawns. Every subprocess runs with its cwd set to a
    # scratch workspace, so a relative `--jack` or `--out` is resolved against that workspace and
    # not against the caller's shell -- and the failure is quiet and total: `--jack` dies at the
    # preflight spawn (FileNotFoundError), while a relative `--out` makes `--debug-file` relative
    # too, so all nine trials exit 1 on "No such file or directory" and the gate reports every arm
    # as unmeasured. Both were hit for real before this line existed.
    jack = os.path.abspath(jack)
    if not os.path.isfile(jack) or not os.access(jack, os.X_OK):
        raise SystemExit(f"--jack: {args.jack!r} does not resolve to an executable ({jack!r}).")

    # Before a single trial: is this even a build that can run one?
    #
    # NOT for a surface set: #680's probe is `--dump-tools --json`, which never opens a transport.
    # Refusing a default build here would reject the one binary that can answer the question, and
    # the probe would be run against a live-only build for no reason. The distinction is real and
    # worth the branch: #680 is a property of the SHIPPED surface, so a firmware build without
    # `live-transport` is exactly the build its activation check is about.
    if not surface_set:
        _refuse_without_live_transport(jack)
    else:
        print(f"#680: judging the advertised surface with --dump-tools --json; no trial is spent, "
              f"so --trials and --out are not used for this set.")

    out_dir = Path(args.out) if args.out else Path(tempfile.mkdtemp(prefix="jack-smoke-"))
    out_dir = Path(os.path.abspath(out_dir))
    out_dir.mkdir(parents=True, exist_ok=True)
    rc = run_set(args.set_name, jack, args.trials, out_dir)

    # The verdict, recorded as a FILE rather than left in the terminal.
    #
    # The queue's launcher refuses to start a set whose activation gate has no recorded ACTIVE
    # (queue_manifest.py:check_smoke), and that refusal is only worth anything if the record is
    # written by the run that produced it. An operator's memory of "the smoke said ACTIVE" is not
    # evidence a later reader -- or a later session -- can check, which is the same failure mode as
    # a results table nobody can date.
    #
    # Written even when INCONCLUSIVE, with active=false: a refusal that says "the last smoke was
    # INCONCLUSIVE at 14:22" is a different and more useful message than "no record at all".
    if args.record:
        record = Path(os.path.abspath(args.record))
        record.parent.mkdir(parents=True, exist_ok=True)
        arms_sha = hashlib.sha256(
            (Path(__file__).resolve().parent / "arms.py").read_bytes()
        ).hexdigest()
        record.write_text(
            json.dumps(
                {
                    "set": args.set_name,
                    "active": rc == 0,
                    "rc": rc,
                    "at": datetime.datetime.now(datetime.timezone.utc).isoformat(
                        timespec="seconds"
                    ),
                    "binary": jack,
                    "trials": args.trials,
                    "arms_sha256": arms_sha,
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        print(f"\nwrote {record} (active={rc == 0})")

    return rc


if __name__ == "__main__":
    raise SystemExit(main())
