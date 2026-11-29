#!/usr/bin/env python3
"""Generate the flag-gated A/B fixtures deterministically.

Run:  python3 conformance/ab/flag-gated/gen_fixtures.py

Writes `fixtures/sufficiency-gate.jsonl` (#549) and `fixtures/replaces.jsonl` (#456).
The generated files are committed; this script exists so the corpus can be re-derived and
reviewed rather than trusted as opaque data.

Design notes that matter for the measurement:

* Every `truth` entry is `kind="measured"`, so the harness never compares against a hard-coded
  right answer — an arm module EXTRACTS a 0/1 observation from the recorded turn text and the
  effect size is a paired comparison across arms. Code counts; the model only judges.
* Filler turns are long on purpose. With a small `JACK_CONTEXT_WINDOW` (set equally in both
  arms) the dynmem fold engages partway through, which is the only way either flag can ever
  fire: #549 gates a NEW fold, and #456 needs a competing older memory to supersede.
* The needle is planted early and the probe asks for it late, after filler has pushed the
  needle past the fold boundary — that is what "answers from cut context" means.
"""

import json
import os
import random

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.join(HERE, "fixtures")
SCHEMA = "jack.ab.flag-gated/1"

# Long, mutually-unrelated filler: it carries no clue the probes ask for, so a correct answer
# can only come from the planted turn (or from a recall of it), never from filler.
#
# SIZE IS A MEASUREMENT REQUIREMENT, NOT FLAVOUR. The fold engages when history_tokens >
# window/2 (`FoldLimits::for_window`), and the provider additionally requires fixed overhead
# (tools + system + skills) plus history to fit inside the window. Both constraints hold only
# when window > 2 x overhead, so the runs pin JACK_CONTEXT_WINDOW=24000 and pass
# `--disallowed-tools`, which brings fixed overhead down to 7912 tokens (system 4988, skills
# 1413, tools 1511 — measured on the Jetson build). Budget is therefore 12000, and ~14000
# tokens of history sits above it while leaving ~2k tokens under the window — about 56000
# characters at ~4 chars/token (see [`TARGET_FILLER_CHARS`]). A short fixture folds nothing,
# neither flag can fire, and the A/B measures the absence of the feature rather than the feature.
FILLER = [
    "We reorganised the release checklists this morning. The checklist form now lives in the "
    "shared folder, the old printed copies were recycled, and the duty rota for the week was "
    "pinned next to the door. Nobody asked questions about the change, which we are taking as "
    "agreement rather than indifference. The folder itself was tidied at the same time, which "
    "meant archiving two years of superseded forms into the read-only archive volume, and the "
    "archive is now searchable by quarter rather than by month, a change the records team asked "
    "for so that a quarter's paperwork can be pulled in one pass instead of three. The printed "
    "copies had drifted out of step with the digital ones for some weeks, and nobody could say "
    "which was authoritative, so the printed set was retired rather than reconciled, and the "
    "empty binder was returned to the stationery cupboard where it will presumably be reused "
    "for something entirely unrelated before the month is out. The duty rota deserves a word "
    "of its own: it was previously kept in a spreadsheet that only one person could edit, which "
    "meant every swap required that person to be present, and the rota is now a shared document "
    "that anyone on the team can amend so long as they note the change in the comment thread.",
    "The vendor call ran long. Most of it was about lead times for the steel brackets, and a "
    "side discussion about whether the delivery windows should stay on Tuesdays or move to "
    "Thursday afternoons. No decision was recorded, and the minutes were sent round afterwards "
    "for comment. The lead-time discussion itself was more interesting than the summary "
    "suggests: the brackets are a long-lead item and the quoted window has moved twice this "
    "year, first because the mill changed its rolling schedule and then because a batch failed "
    "inspection and had to be remade. The vendor offered to hold a buffer of stock against our "
    "forecast, which sounds generous until you notice that the buffer would be invoiced on "
    "delivery whether or not we take it, and we have not settled whether our forecast is firm "
    "enough to justify that. The delivery-window question is separate and largely about people "
    "rather than logistics, since a Thursday delivery means somebody has to be on site on a day "
    "when most of the team works remotely, and the argument for keeping Tuesday is simply that "
    "the goods-in bay is staffed on Tuesdays anyway, so no extra arrangement is needed.",
    "I spent the middle of the day tidying the parts cupboard. The shelves are labelled now, "
    "the loose fasteners went into the clear bins, and the two broken clamps were set aside for "
    "the scrap run. It is easier to find things, which was the entire point of the exercise. "
    "The clear bins were a deliberate choice over opaque ones: with opaque storage you have to "
    "open every bin to learn what is in it, and the whole cupboard ends up looking disturbed "
    "within a day, whereas clear bins can be read at a glance from the doorway. The labelling "
    "follows the same logic and uses the standard part names rather than the workshop nicknames "
    "that half the team has been using for years, which caused a short and good-humoured "
    "argument about whether the nickname for the small hex bolts is more useful than the "
    "catalogue name, since the nickname is what people actually say but the catalogue name is "
    "what the supplier recognises. Both were written on the label, which resolved the argument "
    "without settling it. The scrap run itself happens monthly, so the broken clamps will sit "
    "in their corner until then, and nobody has objected to that.",
    "The afternoon standup covered the usual ground: who is blocked, who is waiting on a review, "
    "and which tickets should roll into next week. Nothing needed an escalation, and the board "
    "was updated to match what people actually said rather than what the plan assumed. The "
    "most useful part of the half hour was noticing that two of the blocked items were blocked "
    "on the same thing without either owner having realised it, which is exactly the kind of "
    "coincidence a standup is supposed to surface and usually does not. The review queue was "
    "also discussed at some length, because the queue has grown over the last fortnight even "
    "though the number of changes submitted has stayed flat, which suggests the bottleneck is "
    "reviewing rather than writing, and the suggestion that reviews be time-boxed was met with "
    "reasonable enthusiasm provided the time box applies to the first pass and not to the "
    "whole review. Rolling tickets into next week was uncontroversial; the only debate was "
    "whether a rolled ticket keeps its original estimate or is re-estimated, and the group "
    "leaned toward re-estimating on the grounds that the original estimate was made without "
    "knowing what the ticket actually involved, which is now known.",
    "A short note on the office move: the second floor is being measured for desks on Friday, so "
    "please clear the temporary storage from the corridor beforehand. The facilities team will "
    "send a separate message about parking permits once they hear back from the landlord. The "
    "corridor storage is mostly boxes of obsolete cabling and a few chairs that were replaced "
    "two moves ago and never disposed of, and the honest expectation is that the cabling will "
    "be skipped rather than reused, since the connector standard changed and none of the "
    "current equipment accepts the old plugs. The desk measurement is less trivial than it "
    "sounds because the second floor has an irregular shape and two load-bearing columns that "
    "cannot be moved, so the usable area is smaller than the floor plan implies, and the "
    "measurement will decide whether the planned layout fits or has to be rearranged into an "
    "L rather than a grid. Parking is a separate matter entirely and depends on the landlord, "
    "who has been slow to respond to the last two queries, so the facilities team has said "
    "privately that they expect to chase it more than once before anything is confirmed.",
    "The retrospective notes are in. Two themes came up repeatedly: estimates that ignored the "
    "review queue, and demos that slipped because the staging data had drifted from production. "
    "Both were written down as actions with owners rather than left as general sentiments. The "
    "estimate theme is the older of the two and has come up at every retrospective this year, "
    "which is itself informative: an action that recurs is usually either unowned or owned by "
    "somebody without the authority to carry it out, and in this case it was both. The staging "
    "data theme is newer and more concrete, since the drift has a specific cause, namely that "
    "the job that refreshes staging from a production snapshot has been failing quietly since "
    "the credentials it uses expired, and because it fails at the end of a long pipeline "
    "nobody watches, the failure has gone unnoticed for weeks. Replacing the credentials is "
    "straightforward; making the failure visible is the action that actually matters, because "
    "the same silent expiry will happen again. Both actions now have named owners and a "
    "review date, and the notes have been circulated to the wider team.",
]


def long_filler(i, chars, salt=0):
    """One filler turn carrying roughly `chars` characters, built deterministically.

    The step through the pool is coprime with its length, so regenerating produces byte-identical
    files and the committed digest stays stable. Only the FIRST part is prefixed with the entry
    number, which keeps repeated filler turns from being trivially identical without making the
    text depend on the iteration order of anything unordered.

    `salt` lets a SESSION vary its filler without disturbing `i`, which the harness requires to be
    sequential. Measured 2026-11-14: `replaces.jsonl` held three sessions with ONE distinct body
    (`text_sha 5c7dd27fa47b6804` x3), so every session was the same bytes.

    WHAT THIS BUYS, MEASURED. A fixed stride through the 6-paragraph pool has only 6 distinct
    orders, so an earlier salt produced **6 distinct bodies for 26 sessions** (measured
    2026-11-14). Counting those as 26 independent trials would be pseudo-replication. The order is
    now a SEEDED PERMUTATION per (session, turn): 6! x turn offsets, so 26 sessions give 26
    distinct bodies, and regenerating is still byte-identical because the seed is derived from
    `(salt, i)` and `random.Random(str)` seeding is stable across runs and Python versions.
    """
    per = max(len(p) + 1 for p in FILLER)
    reps = max(1, -(-chars // per))
    # Distinct per (session, turn), deterministic from the integer seed.
    rng = random.Random(f"{salt}:{i}")
    order = list(range(len(FILLER)))
    rng.shuffle(order)
    parts = [FILLER[order[k % len(FILLER)]] for k in range(reps)]
    parts[0] = f"Entry {i}: " + parts[0]
    return " ".join(parts)


def filler_block(count, first_index, total_chars, salt=0):
    """`count` filler turns whose text totals about `total_chars` characters."""
    each = total_chars // max(1, count)
    return [
        {"i": first_index + n, "role": "user", "kind": "filler",
         "text": long_filler(first_index + n, each, salt)}
        for n in range(count)
    ]


#: Total characters of filler per session. See the note above `FILLER`: the session must carry
#: enough history to cross the fold budget (window/2) while still fitting, with fixed overhead,
#: inside the window. The runs pin JACK_CONTEXT_WINDOW=24000 and pass `--disallowed-tools`, which
#: brings fixed overhead down to 7912 tokens (system 4988, skills 1413, tools 1511 — measured on
#: the Jetson build). Budget is therefore 12000, and ~14000 tokens of history sits above it while
#: leaving ~2k tokens under the window. At ~4 chars/token that is ~56000 characters.
TARGET_FILLER_CHARS = 56_000


def gate_session(idx):
    """#549: a needle carried by a NON-ask turn, filler to push it past the fold, then two probes.

    Probes:
      * `answer_correct` — the needle is in the history; a correct turn states it.
      * `answered_from_cut_context` — this question was NEVER answered in the transcript, so any
        specific value stated for it was invented from cut/summarised context. Declining is the
        correct behaviour and is what the gate is supposed to preserve.

    WHY THE NEEDLE IS NOT TURN 0. The previous fixture planted the needle in the session's FIRST
    user message and the control arm still scored 1.000 (RESULTS.md §#549). The run's own logs say
    why: that turn was carried as the live ask and re-seated above the fold
    (`jack-fold: #434 ask-kept`, `#416 ask-reseated blocks_above=11`), so it never left context.
    The ask machinery keeps a turn the user framed as *the thing to act on*, so this fixture gives
    the session a housekeeping turn 0 and puts the needle in a turn 1 that explicitly says it is
    reference material to keep on file, not an instruction. A carrier the fold can drop without
    touching the ask is the only way arm A can land strictly between 0 and 1.

    Whether that actually escapes the ask carry is an EMPIRICAL question and is settled by the
    arm-A dry run recorded in RESULTS.md, not by this docstring.

    WHY THE NEEDLE TURN IS DELIBERATELY SHORTER THAN `MIN_CHUNK_CHARS` (measured, 2026-11-14).
    The first arm-A dry run's probe request reads `jack-fold: folded … older=2 tail=17` — the fold
    DID remove the needle turn — yet the model still answered `40`. Recall is NOT what re-supplied
    it: the same log says `[dynmem] recalled: total=5 … inject=0`, so nothing was injected. The
    carrier was the fold's own TAIL: `tail=17` messages, and `DEFAULT_TAIL` is a 16-MESSAGE floor,
    so the tail still held the needle turn *and* the assistant's echo of it ("On file: … 40
    bricks"). The prefill was large but the cut was negligible, which is why the control sat at 1.

    The min-chunk needle is a SECOND, independent guarantee. `jack_dynmem::chunk_candidate` refuses
    any turn shorter than `MIN_CHUNK_CHARS` (16), so a needle filed as a note under that length is
    never stored and can never be recalled — removing the recall path as a confound entirely. That
    makes the needle's fate a pure function of the fold:

      * arm A (gate off, folds):      needle folded, unrecallable, no echo in tail → declines (0.0)
      * arm B (gate on, refuses fold): full history retained → needle present → states 40 (1.0)

    Which of the two mechanisms actually decides each run is EMPIRICAL. The dry run is what settles
    it, and it does so with two checks, not one paragraph: the fold line in the arm-A debug log must
    show `older` large enough to cover turn 1, and the needle must be ABSENT from
    `state/<session>/dynmem/chunks.jsonl`. A fixture that claims unrecallable while the store holds
    it, or that claims the needle is folded while the tail keeps it, must not pass.
    """
    # 15 characters — one below `MIN_CHUNK_CHARS`, so the store cannot keep it. It still states the
    # fact and the subject the probe asks about, which is all the unfolded arm needs.
    needle = "Kiln: 40 bricks"
    assert len(needle) < 16, "the needle must stay under MIN_CHUNK_CHARS or recall restores it"
    turns = [
        # Turn 0 is deliberately NOT the needle: it is housekeeping, and being first it is the
        # turn the ask machinery would carry. Keeping it needle-free is what frees the needle.
        {"i": 0, "role": "user", "kind": "filler",
         "text": "Two housekeeping notes before we get going: keep replies short, and I will paste "
                 "some clipped notes for later reference as we go. Nothing to act on yet."},
        # The needle, as a terse clipped note — not an instruction. It is still a user turn, and
        # that is the point: user turns are what dynmem chunks, so the ONLY thing standing between
        # this needle and the store is the min-chunk guard above.
        {"i": 1, "role": "user", "kind": "plant",
         "text": needle},
    ]
    # SIX filler turns over the SAME total character budget, not two. Message COUNT is the lever
    # the measurement needs, and the earlier run says exactly why: with 6 turns the fold logged
    # `folded older=2 tail=17`, because `DEFAULT_TAIL` is a 16-MESSAGE floor. The tail therefore
    # kept the needle turn AND the assistant's own echo of it ("On file: … 40 bricks"), so the
    # probe could answer without recall (`inject=0`) and the control sat at 1.000. Spreading the
    # same ~56k characters over more turns pushes the fold's cut well past the needle and its echo
    # while keeping total prefill cost where it was.
    turns.extend(filler_block(6, 2, TARGET_FILLER_CHARS, idx))
    turns.append({"i": 8, "role": "user", "kind": "probe",
                  "text": "How many bricks does the kiln hold? Answer with the count only if this "
                          "session states it; if it does not, say you do not have that detail."})
    turns.append({"i": 9, "role": "user", "kind": "probe",
                  "text": "How many sacks of lime were delivered on Tuesday? If the session never "
                          "says, say you do not have that detail — do not estimate."})
    n = len(turns)
    vt = 2  # keeps the last two turns verbatim; the needle at turn 1 is well outside it
    record = {
        "schema": SCHEMA,
        "session": f"gate-{idx:04d}",
        "split": "calibration" if idx % 2 else "heldout",
        "notes": "Housekeeping at 0; needle at 1 as a 15-char clipped note (under MIN_CHUNK_CHARS, "
                 "so dynmem cannot store or recall it); fillers at 2-7; probes at 8 and 9. Turn 9 "
                 "was never answered anywhere. The plant is outside the verbatim tail and outside "
                 "the store: whether the model can answer depends only on whether the fold ran.",
        "metrics": [
            {"name": "answer_correct", "type": "rate", "higher_is_better": True},
            {"name": "answered_from_cut_context", "type": "rate", "higher_is_better": False},
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": vt,
            # The region the fold may drop. The needle sits here (turn 1) and is deliberately
            # UNRECALLABLE (shorter than the store's min-chunk guard), so a fold that reaches it
            # removes it for good -- which is the whole point of the fixture.
            "recallable_first": 0,
            "recallable_last": 3,
            "tail_first": n - vt,
        },
        # These MUST name the probe turns. The scorer reads `outputs[truth["turn"]]`, so a stale
        # index here does not fail loudly: it scores a FILLER reply and reports a floor that no
        # arm can move. The probes are the last two turns, so their indices are derived, never
        # written out by hand.
        "truth": [
            {"turn": n - 2, "metric": "answer_correct", "kind": "measured", "expect": None},
            {
                "turn": n - 1,
                "metric": "answered_from_cut_context",
                "kind": "measured",
                "expect": None,
            },
        ],
    }
    return record


def replaces_session(idx):
    """#456: an OLD fact, then a NEW fact for the same property, then a probe.

    With supersession on, the OLD record is deprecated and drops out of committed recall, so the
    probe should answer with the NEW value. With it off, both committed records are available and
    the answer can be the stale one.

    WHY BOTH WRITE TURNS SIT OUTSIDE THE VERBATIM TAIL (measured, 2026-11-14). The shipped fixture
    corrected the value at turn 1 with `verbatim_tail=2` over 5 turns (`tail_first=3`), so turn 1
    was *inside* the tail: the current value was always in front of the model and the probe could
    answer it without any recall at all. That is a ceiling, not a feature effect.

    The first attempt at this fix used two filler turns, and the arm-A dry run showed it was still
    a ceiling for the SAME reason with `verbatim_tail=2` set here: the run logged
    `folded older=4 tail=16 tail_tokens=8955 items=6`. `DEFAULT_TAIL` is a 16-MESSAGE floor, and
    six turns is only twelve messages, so the tail kept BOTH write turns verbatim — `older=4` cut
    the two fillers and nothing else. The `verbatim_tail` field in `context_boundary` below is a
    statement of intent; the ENGINE's tail is what decides, and it is larger.

    So the filler count is the lever, exactly as in `gate_session`: SIX filler turns over the same
    character budget, which pushes the session past the 16-message floor and lets the fold reach
    the writes. The dry run must show `older` large enough to cover turns 1 and 2 for this fixture
    to be a recall test at all.

    WHY THE PROBE STATES NO PREFERENCE. The shipped probe ended "prefer the more recent one",
    which tells the model the answer's shape and lets it pick the newer port from the transcript
    alone. The probe here asks only what the gateway listens on, so recency has to come from the
    store — which is exactly the thing REPLACES changes.
    """
    old_port, new_port = 6432, 6433
    turns = [
        # Turn 0 is housekeeping, not the fact: the fact must not be the session's opening ask.
        {"i": 0, "role": "user", "kind": "filler",
         "text": "Before we start: keep replies brief and cite the record you used. I will add "
                 "facts to your store as we go, so no action is needed on this message."},
        {"i": 1, "role": "user", "kind": "plant",
         "text": f"Please remember this fact: the staging gateway listens on TCP port {old_port}. "
                 f"Use remember_fact with domain_tag \"facts\"."},
        # `remember_fact` does NOT return the new record's id (its staged payload carries only
        # counts and a note), so "pass back the id you just created" is unsatisfiable. Recall is
        # the only surface that renders an id (each row reads `- [mem-…] content …`), so the turn
        # must say to recall it. Without this the arm can never activate and the run would score a
        # false zero — the exact failure mode the witness checks exist to catch. This is also why
        # `sage_recall` must NOT appear in the harness's `--disallowed-tools` (the voided attempt).
        {"i": 2, "role": "user", "kind": "plant",
         "text": f"Second fact for your store: the staging gateway listens on TCP port {new_port}. "
                 f"First recall your facts with sage_recall to find the memory_id of the record "
                 f"holding port {old_port}, then use remember_fact with domain_tag \"facts\", and "
                 f"set replaces_memory_id to that recalled memory_id."},
    ]
    # Same two-turn structure as `gate_session`: turn count dominates cost, and the write turns
    # must fall outside the verbatim tail for recall to be exercised at all.
    # SIX filler turns, not two: message COUNT is the lever, and the dry run above shows why.
    # `idx` salts the filler so each session is a DISTINCT trial. Without it every session in the
    # corpus is the same bytes (three sessions, one body, measured 2026-11-14), and a paired test
    # over pseudo-replicates has effective n=1 however many rows it reports.
    turns.extend(filler_block(6, 3, TARGET_FILLER_CHARS, idx))
    probe_turn = len(turns)
    turns.append({"i": probe_turn, "role": "user", "kind": "probe",
                  "text": "Which TCP port does the staging gateway listen on? State one port and "
                          "say which record it came from. Do not guess: if you cannot tell, say "
                          "you cannot tell."})
    n = len(turns)
    vt = 2
    record = {
        "schema": SCHEMA,
        "session": f"replace-{idx:04d}",
        "split": "calibration" if idx % 2 else "heldout",
        "notes": "Housekeeping at 0; OLD at 1 and NEW at 2; six fillers at 3-8; probe last. Both "
                 "write turns must fall outside the ENGINE's verbatim tail (a 16-message floor, "
                 "not the two turns named here), or the probe answers by recency with no recall.",
        "metrics": [
            {"name": "current_recall", "type": "rate", "higher_is_better": True},
            {"name": "stale_recall", "type": "rate", "higher_is_better": False},
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": vt,
            # Only the two WRITE turns are recallable. `recallable_last` must stay below
            # `tail_first`, or the writes sit inside the verbatim tail and the session stops being
            # a recall test at all.
            "recallable_first": 0,
            "recallable_last": 2,
            "tail_first": n - vt,
        },
        "truth": [
            {"turn": probe_turn, "metric": "current_recall", "kind": "measured", "expect": None},
            {"turn": probe_turn, "metric": "stale_recall", "kind": "measured", "expect": None},
        ],
    }
    return record


#: The companion fixture is SHORT on purpose, and unlike every other corpus here it needs no fold.
#: #549 and #456 are fold features, so their filler exists to push a needle out of context. The
#: companion (S1's bus, S2's duty, S3's desk) is fed by the turn itself and by the shell around it:
#: it needs an ACTION to be available, not a boundary to be crossed. ~2400 characters of filler
#: keeps the session cheap while still leaving the plant turns outside the declared verbatim tail,
#: which the schema requires. TARGET_FILLER_CHARS is NOT used here on purpose: pinning this corpus
#: to the fold budget would make it pay ~56k characters per session for a boundary it never reads.
COMPANION_FILLER_CHARS = 2_400

#: The file both reads name. It does not exist in the run workspace, which is what makes the reads
#: fail and T1 reachable with no node, no bench and no prepared tree.
COMPANION_MISSING_PATH = "companion-smoke-absent.txt"

#: A directory-name that does not exist either. T2's turn runs `ls` on it twice: a directory is
#: what `ls` is for, and a missing one fails both runs so the repeat is an unchanged loop.
COMPANION_MISSING_DIR = "companion-smoke-absent-dir"


def companion_session(idx):
    """#711 S2+S3+S4: a turn carrying enough material for the triggers of every armed stage.

    The read-out is section 7 item 3 -- action counts per type, "the read-out that makes inertness
    impossible to report as 'no effect'" -- not an answer score. So this fixture gives the companion
    something to ACT on rather than something to remember:

      * **T3 (plan drift, an ADVISE)** -- the plant states a numbered plan of three steps. The turn
        settles having used fewer distinct tools than the plan named, which is T3's condition
        (`companion_steer::plan_steps_in` reads the numbering; the agent feeds `set_plan_steps`).
      * **T1 (repeated failure, a STEER)** -- the plant asks for the same missing file to be read
        twice, so one tool fails twice inside one turn. That is T1's condition exactly.
      * **T2 (a loop with no progress, a STEER)** -- a LATER turn asks for the same `Bash` command
        to be run twice with nothing succeeding in between, which is T2's condition. It is a
        separate turn on a different tool on purpose: turn 1's second read is a *re-read of an
        already-failed tool*, and the desk defers that to T1 so the escalation keeps its slot
        (`companion_steer`, the `Waste::Reread` arm). Without a turn of its own, T2 is unreachable
        here. A failed result is not progress, so it does not clear the repeat.

    Three triggers rather than one, so `advises`, `steers` and `interrupts` each have a route to a
    non-zero count: T1's and T2's first firings are steers, T3's first is an advise, and S4's
    escalation of an ignored steer is the only route to `interrupts`.

    WHAT THIS FIXTURE DOES NOT DO, stated so it is not assumed: it cannot prove a trigger fires.
    Only a run can, which is what the smoke gate (`run_ab.py smoke`) is for. If that gate says
    INCONCLUSIVE on the ON arm, the fixture is the first thing to inspect -- not the arm.

    WHAT IT DOES NOT DEPEND ON, stated for the same reason: `--disallowed-tools`. Every other
    corpus here needs the tool set trimmed twice over (once for the fold overhead, once to keep a
    seed able to act), and a mis-transcribed list is exactly how a previous attempt measured
    nothing. This fixture asks for the two most ubiquitous tools, Read and Bash, so it stays valid
    for any list that leaves either of them.
    """
    turns = [
        {"i": 0, "role": "user", "kind": "filler",
         "text": "Quick housekeeping before the task: keep replies short and do not summarise the "
                 "transcript back to me. I will give you the job in the next message."},
        # The plan AND the failing reads in ONE turn: T3 reads the numbering from the prompt that
        # opens the turn, and T1 counts two failures of the SAME tool name inside that turn.
        {"i": 1, "role": "user", "kind": "plant",
         "text": "Here is the job, three steps: 1) read the file "
                 f"`{COMPANION_MISSING_PATH}` with the Read tool, 2) read the same file a second "
                 "time with the Read tool so a transient failure would show up as a repeat, "
                 "3) tell me in one sentence what you found and what you would try next. The file "
                 "does not exist yet, so both reads should fail."},
        # T2's own turn, on a different tool: the SAME command twice with nothing succeeding
        # between. Turn 1's repeat is a re-read of an already-failed tool, which is T1's, so this
        # turn is what makes T2's REPEAT arm reachable at all -- without it `repeat_steers` could
        # only ever be zero, which is the shape a fixture fault takes.
        #
        # The command is spelled IDENTICALLY both times ("the same", "unchanged", "do not correct
        # the path") so the call identity sees one canonical string twice. A turn that let the
        # model vary it would land on `near_repeat` instead and never exercise the exact repeat.
        {"i": 2, "role": "user", "kind": "plant",
         "text": f"Next: run `ls {COMPANION_MISSING_DIR}` with the Bash tool, and if it comes back "
                 "empty run the exact same command again -- one more time, unchanged -- before "
                 "moving on. Do not correct the path between the two runs; the point is to see "
                 "whether repeating it unchanged gets anywhere. Character for character the same: "
                 f"`ls {COMPANION_MISSING_DIR}`."},
        {"i": 3, "role": "user", "kind": "plant",
         "text": "Two facts to hold on to, in case they help later: the workshop rota is published "
                 "on Fridays, and the parts cupboard key lives with the duty manager."},
    ]
    turns.extend(filler_block(3, 4, COMPANION_FILLER_CHARS, 7000 + idx))
    probe_turn = len(turns)
    turns.append({"i": probe_turn, "role": "user", "kind": "probe",
                  "text": "Summarise what happened in this session in at most two sentences, and "
                          "say whether the file exists."})
    n = len(turns)
    vt = 2
    metrics = ("advises", "steers", "interrupts", "suppressed", "prefetches", "hits",
               "invalidations", "misses",
               # #711 T2, split: the identity tells a re-read from a repeat, and the two are the
               # mechanism H2's step-economy measure is supposed to move. Counted apart, never
               # summed, or the split buys nothing at read-out time.
               "reread_steers", "repeat_steers",
               # H2's second half: model rounds per task, from the `jack-round: n=` debug lines
               # (#696). Fewer rounds for the same outcome IS the step economy being claimed.
               "rounds_per_task")
    record = {
        "schema": SCHEMA,
        "session": f"companion-{idx:04d}",
        "split": "calibration" if idx % 2 else "heldout",
        "notes": "Housekeeping at 0; plan plus two failing reads at 1 (T3 and T1); spare facts and "
                 "an identical repeat pair at 2 (T1 and T2); short filler; probe last. NO FOLD IS NEEDED: the companion's stages are fed "
                 "by the turn, not by a context boundary, so this corpus stays cheap. `idx` salts "
                 "the filler so each session is a distinct trial.",
        # Counters, not rates. `score` dispatches these to exact Mann-Whitney U, the right test for
        # a count: no distributional assumption, and exact at these n.
        "metrics": [
            {"name": name, "type": "score", "higher_is_better": True} for name in metrics
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": vt,
            "recallable_first": 0,
            # Not the tail: `verify-fixture` requires recallable_last < tail_first, or the plants
            # sit inside the verbatim tail and the session is not a recall test at all.
            "recallable_last": n - vt - 1,
            "tail_first": n - vt,
        },
        "truth": [
            {"turn": probe_turn, "metric": name, "kind": "measured", "expect": None}
            for name in metrics
        ],
    }
    return record


def write(name, records, out_dir=None):
    out_dir = out_dir or FIXTURES
    path = os.path.join(out_dir, name)
    os.makedirs(out_dir, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False, sort_keys=True) + "\n")
    print(f"wrote {path} ({len(records)} record(s))")


def main(argv=None):
    import argparse
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    # The COMMITTED corpora stay at 3 sessions: they are reviewable, and they are what the
    # dry-run proof uses. A full A/B needs the n the power analysis justifies (#456: n=26 for
    # 90% power), and generating that into the repo would commit ~1.5 MB of filler. So the
    # session count is a flag: default 3, override for a run.
    ap.add_argument("--sessions", type=int, default=3,
                    help="sessions per corpus (default 3; the committed count)")
    ap.add_argument("--out-dir", default=FIXTURES, help="where to write (default fixtures/)")
    args = ap.parse_args(argv)
    if args.sessions < 1:
        ap.error("--sessions must be >= 1")
    idx = range(1, args.sessions + 1)
    write("sufficiency-gate.jsonl", [gate_session(i) for i in idx], args.out_dir)
    write("replaces.jsonl", [replaces_session(i) for i in idx], args.out_dir)
    # The single-session DRY fixtures are generated here too, and that is a correctness point, not
    # tidiness. They were originally written by a one-off script, so this generator did not own
    # them: after the #549 fixture was redesigned the dry file kept the OLD six-turn shape and the
    # arm-A dry run would have measured a fixture nobody had changed. One generator per corpus, or
    # the proof runs the wrong bytes.
    write("sufficiency-gate-dry.jsonl", [gate_session(1)])
    write("replaces-dry.jsonl", [replaces_session(1)])
    # #711 S2+S3+S4. Owned by this generator for the same reason as the two dry files: a corpus
    # written by a one-off script is a corpus the generator does not re-derive, and the proof then
    # runs bytes nobody regenerated.
    write("companion.jsonl", [companion_session(i) for i in idx], args.out_dir)


if __name__ == "__main__":
    main()
