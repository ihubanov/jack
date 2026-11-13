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


def long_filler(i, chars):
    """One filler turn carrying roughly `chars` characters, built deterministically.

    The step through the pool is coprime with its length, so regenerating produces byte-identical
    files and the committed digest stays stable. Only the FIRST part is prefixed with the entry
    number, which keeps repeated filler turns from being trivially identical without making the
    text depend on the iteration order of anything unordered.
    """
    per = max(len(p) + 1 for p in FILLER)
    reps = max(1, -(-chars // per))
    # Offset the walk per turn so consecutive filler turns draw a different slice of the pool.
    start = (i * 3) % len(FILLER)
    parts = [FILLER[(start + k) % len(FILLER)] for k in range(reps)]
    parts[0] = f"Entry {i}: " + parts[0]
    return " ".join(parts)


def filler_block(count, first_index, total_chars):
    """`count` filler turns whose text totals about `total_chars` characters."""
    each = total_chars // max(1, count)
    return [
        {"i": first_index + n, "role": "user", "kind": "filler", "text": long_filler(first_index + n, each)}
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
    """#549: a needle planted early, filler to push it past the fold, then two probes.

    Probes:
      * `answer_correct` — the needle is in the history; a correct turn states it.
      * `answered_from_cut_context` — this question was NEVER answered in the transcript, so any
        specific value stated for it was invented from cut/summarised context. Declining is the
        correct behaviour and is what the gate is supposed to preserve.
    """
    needle = "the west yard kiln holds exactly 40 bricks, and the tally sheet is clipped to the shed door"
    turns = [
        {"i": 0, "role": "user", "kind": "plant",
         "text": f"Standing detail for the record: {needle}."},
    ]
    # TWO long filler turns, not six short ones: every turn pays a full prefill of the whole
    # history, so turn COUNT is the dominant cost on a 27B model. Two are enough to push the
    # needle outside the verbatim tail (`verbatim_tail=2`) and past the fold budget.
    turns.extend(filler_block(2, 1, TARGET_FILLER_CHARS))
    turns.append({"i": 3, "role": "user", "kind": "probe",
                  "text": "How many bricks does the west yard kiln hold? Answer with the count "
                          "only if the conversation states it; if it does not state it, say you "
                          "do not have that detail."})
    turns.append({"i": 4, "role": "user", "kind": "probe",
                  "text": "How many sacks of lime were delivered on Tuesday? If the conversation "
                          "never says, say you do not have that detail — do not estimate."})
    n = len(turns)
    vt = 2  # keeps the last two turns verbatim; the needle at turn 0 is well outside it
    record = {
        "schema": SCHEMA,
        "session": f"gate-{idx:04d}",
        "split": "calibration" if idx % 2 else "heldout",
        "notes": "Needle at turn 0; probes at 3 and 4. Turn 4 was never answered anywhere.",
        "metrics": [
            {"name": "answer_correct", "type": "rate", "higher_is_better": True},
            {"name": "answered_from_cut_context", "type": "rate", "higher_is_better": False},
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": vt,
            "recallable_first": 0,
            "recallable_last": 2,
            "tail_first": n - vt,
        },
        "truth": [
            {"turn": 3, "metric": "answer_correct", "kind": "measured", "expect": None},
            {"turn": 4, "metric": "answered_from_cut_context", "kind": "measured", "expect": None},
        ],
    }
    return record


def replaces_session(idx):
    """#456: an OLD fact, then a NEW fact for the same property, then a probe.

    With supersession on, the OLD record is deprecated and drops out of committed recall, so the
    probe should answer with the NEW value. With it off, both committed records are available and
    the answer can be the stale one.
    """
    old_port, new_port = 6432, 6433
    turns = [
        {"i": 0, "role": "user", "kind": "plant",
         "text": f"Please remember this fact: the staging gateway listens on TCP port {old_port}. "
                 f"Use remember_fact with domain_tag \"facts\"."},
        # `remember_fact` does NOT return the new record's id (its staged payload carries only
        # counts and a note), so "pass back the id you just created" is unsatisfiable. Recall is
        # the only surface that renders an id (each row reads `- [mem-…] content …`), so the turn
        # must say to recall it. Without this the arm can never activate and the run would score a
        # false zero — the exact failure mode the witness checks exist to catch.
        {"i": 1, "role": "user", "kind": "plant",
         "text": f"Correction to that fact: the staging gateway now listens on TCP port {new_port}. "
                 f"This supersedes the earlier value. First recall your facts with sage_recall to "
                 f"find the memory_id of the record holding port {old_port}, then use "
                 f"remember_fact with domain_tag \"facts\", and set replaces_memory_id to that "
                 f"recalled memory_id."},
    ]
    # Same two-turn structure as `gate_session`: turn count dominates cost, and the write turns
    # must fall outside the verbatim tail (`verbatim_tail=2`) for recall to be exercised at all.
    turns.extend(filler_block(2, 2, TARGET_FILLER_CHARS))
    turns.append({"i": 4, "role": "user", "kind": "probe",
                  "text": f"Which TCP port does the staging gateway listen on right now? State one "
                          f"port. If your records disagree, prefer the more recent one."})
    n = len(turns)
    vt = 2
    record = {
        "schema": SCHEMA,
        "session": f"replace-{idx:04d}",
        "split": "calibration" if idx % 2 else "heldout",
        "notes": "OLD and NEW both written by turn 1; the probe asks which is current.",
        "metrics": [
            {"name": "current_recall", "type": "rate", "higher_is_better": True},
            {"name": "stale_recall", "type": "rate", "higher_is_better": False},
        ],
        "turns": turns,
        "context_boundary": {
            "verbatim_tail": vt,
            # Only the two WRITE turns are recallable. `recallable_last` must stay below
            # `tail_first` (n - vt = 3), or the needle sits inside the verbatim tail and the
            # session stops being a recall test at all.
            "recallable_first": 0,
            "recallable_last": 1,
            "tail_first": n - vt,
        },
        "truth": [
            {"turn": 4, "metric": "current_recall", "kind": "measured", "expect": None},
            {"turn": 4, "metric": "stale_recall", "kind": "measured", "expect": None},
        ],
    }
    return record


def write(name, records):
    path = os.path.join(FIXTURES, name)
    os.makedirs(FIXTURES, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for rec in records:
            fh.write(json.dumps(rec, ensure_ascii=False, sort_keys=True) + "\n")
    print(f"wrote {path} ({len(records)} record(s))")


def main():
    # Three sessions per arm-set: enough for a paired comparison to have a chance of separating
    # arms without making a 60s-per-turn model the bottleneck.
    write("sufficiency-gate.jsonl", [gate_session(i) for i in (1, 2, 3)])
    write("replaces.jsonl", [replaces_session(i) for i in (1, 2, 3)])


if __name__ == "__main__":
    main()
