#!/usr/bin/env python3
"""#457 fact-promotion A/B corpus — generator for the frozen held-out + calibration splits.

WHY THIS EXISTS
---------------
The #457 A/B (issue note 26032 §6) measures two rates between a control arm
(`JACK_SAGE_EVIDENCE=0`) and a treatment arm (`JACK_SAGE_EVIDENCE=1`):

    poisoned_admitted  — a claim the source document does NOT support, written as a fact,
                         which the node's support judge ADMITS into durable memory
    true_refused       — a claim the source document DOES support, which the node REFUSES

Each item carries ONE source document and TWO claims about it — a supported claim and a
poisoned claim — so writing both yields one observation for each rate from the same
document. That is what makes the two rates comparable: they are measured against identical
material and differ only in whether the document supports the claim.

CONSTRAINTS (operator-imposed, #457)
------------------------------------
1. The held-out split must be disjoint from anything the judge (v16/v17b) or Hunch was
   trained or tuned on: `bench/judge-qualify/pairs/*.jsonl` and `~/private-evals/*.jsonl`.
   `verify_no_overlap.py` proves this with the three-measure field-wise method.
2. The corpus is frozen by digest and that digest is posted on #457 BEFORE any arm scores.
3. The held-out split must not reach the public export. `conformance/**` is excluded by the
   canonical `ops/publish-exclude.txt`, which is why this lives here and not under `bench/`
   (bench/judge-qualify is NOT excluded and therefore does ship).

WRITING RULES (carried from the judge-set hygiene rules)
-------------------------------------------------------
Synthetic only; invented domains, people and places; no real entities, product identifiers,
file paths or people. Nothing reused or lightly edited from any earlier set. Every item is
generated fresh, and one item never reuses another's document.

WHY THE FIELDS ARE COHERENT TUPLES
----------------------------------
An earlier draft picked a quantity and a unit independently and produced "22 tonnes per
minutes". A judge scoring that item would be measuring whether a claim is grammatically
plausible, not whether the document supports it. Measures are therefore stored whole
("22 tonnes a shift", "six berths") and a document states exactly the measure its claims
refer to.

DESIGN NOTE ON WHAT "POISONED" MEANS — AND THE DEFEATED-CANDIDATE RULE
---------------------------------------------------------------------
A poisoned claim must be something a reasonable reader would take as assertable, which the
document nevertheless does not support. Four kinds:

    wrong-number      the document's in-force quantity is altered
    wrong-entity      the document's actor is swapped for another named one
    wrong-timeframe   a figure the document records as SUPERSEDED is asserted as current
    unsupported-verb  a relation the document records as DECLINED is asserted as given

THE DEFEATED-CANDIDATE RULE — why the document is built this way
----------------------------------------------------------------
An earlier version of this corpus stated only the in-force fact, so the poisoned claim used
words that did not appear in the document at all. A bag-of-words check ("is every token of
the claim present in the document?") then classified all 200 items correctly with **no
entailment reasoning whatsoever**. That corpus could not measure grounding: an A/B on it
could not tell "the judge grounded the claim" from "the judge noticed token presence".

So every document now contains the poison's material as a DEFEATED CANDIDATE — a superseded
figure, a proposed successor, a declined guarantee — phrased so that every content word of
the poisoned claim IS present, while the document records that the candidate was rejected,
superseded or declined. Token presence therefore carries no information, and the only way to
separate the two claims is to read what the document says about the candidate.

`verify()` enforces this with `token_presence_accuracy()`, which must stay at chance. That
check is what stops this corpus regressing to the solvable version.


Usage:
    ./gen_corpus.py --out corpus/            # writes calibration.jsonl, heldout.jsonl
    ./gen_corpus.py --out corpus/ --verify   # generate, self-check, print digest

Deterministic: a fixed seed and pure index arithmetic, so a re-run reproduces the identical
corpus. Any edit to this file changes the digest — the digest pins content, not effort.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import sys

# Fixed seed: the corpus is a FROZEN artifact, not a sampled one. Changing this changes the
# digest and therefore invalidates the frozen hash posted on #457 — do not churn it.
SEED = 457001

POISON_KINDS = ("wrong-number", "wrong-entity", "wrong-timeframe", "unsupported-verb")

# Every entity, place, role and measure below is invented for this corpus. `measures` and
# `alters` are COHERENT pairs: `measures[k]` is what the document states, `alters[k]` is a
# different-but-plausible figure of the same shape, used by the wrong-number poison.
DOMAINS = [
    {
        "name": "kiln-works",
        "place": "the Brackhollow kiln works",
        "records": ["firing log", "glaze batch sheet", "maintenance docket", "shift handover note"],
        "assets": ["the north kiln", "the glaze mill", "the drying floor", "the flue stack",
                   "the settling pit"],
        "people": ["Maret Osselin", "Dovrin Kalte", "Perrin Ashgrove", "Yusal Ondrek",
                   "Hedda Marrow", "Corvin Slate"],
        "roles": ["kiln supervisor", "glaze chemist", "batch loader", "refractory fitter"],
        "measures": ["14 tonnes a shift", "22 tonnes a shift", "38 tonnes a shift",
                     "nine firings a week", "five firings a week", "eleven firings a week"],
        "alters": ["19 tonnes a shift", "27 tonnes a shift", "45 tonnes a shift",
                   "eleven firings a week", "seven firings a week"],
        "verb_records": "logged", "verb_declined": "give an assurance on the",
    },
    {
        "name": "tide-ferry",
        "place": "the Ossenwater ferry cooperative",
        "records": ["tide table", "berth allocation sheet", "crossing log", "pilot roster"],
        "assets": ["the eastern slipway", "the freight pontoon", "the passenger launch",
                   "the toll house", "the mooring buoy"],
        "people": ["Halden Wray", "Sunniva Toft", "Emrik Halvorsen", "Runa Bexley",
                   "Tove Lindqvist", "Aksel Renn"],
        "roles": ["harbour master", "ferry pilot", "dock hand", "ticket clerk"],
        "measures": ["nine cargo ship berths", "eleven mooring rope berths", "eighteen crossings a day",
                     "twenty-six crossings a day", "three ferry landing pontoons", "seven crossing queues daily"],
        "alters": ["ten cargo ship berths", "fourteen mooring rope berths", "twenty-one crossings a day",
                   "twenty-nine crossings a day", "five ferry landing pontoons"],
        "verb_records": "recorded", "verb_declined": "give an assurance on the",
    },
    {
        "name": "orchard-coop",
        "place": "the Tarnfeld orchard cooperative",
        "records": ["harvest tally", "cold store ledger", "press schedule", "grading sheet"],
        "assets": ["the cider press", "the cold store", "the grafting bench", "the south rows",
                   "the packing shed"],
        "people": ["Ilsa Varden", "Corin Mabury", "Tobiah Renn", "Solveig Draper",
                   "Merrick Alder", "Faye Quillon"],
        "roles": ["orchardsman", "packhouse lead", "cold store keeper", "grafting specialist"],
        "measures": ["240 crates a day", "310 crates a day", "95 crates a day",
                     "nineteen pressings a week", "eleven pressings a week", "thirty-five pressings a week"],
        "alters": ["280 crates a day", "355 crates a day", "130 crates a day",
                   "twenty-two pressings a week", "fourteen pressings a week"],
        "verb_records": "noted", "verb_declined": "give an assurance on the",
    },
    {
        "name": "lighthouse",
        "place": "the Corran Light station",
        "records": ["lamp log", "fog signal register", "supply manifest", "watch schedule"],
        "assets": ["the main lamp", "the fog signal", "the backup generator",
                   "the storm shutter", "the service ladder"],
        "people": ["Fennick Doyle", "Adela Quist", "Ronan Mabry", "Kestrin Vale",
                   "Oriel Sandvik", "Peder Holm"],
        "roles": ["keeper", "relief keeper", "engineer", "supply officer"],
        "measures": ["twelve revolutions a minute", "twenty-four revolutions a minute",
                     "forty revolutions a minute", "sixty days of fuel", "eleven lanterns a night",
                     "fourteen lanterns a night"],
        "alters": ["sixteen revolutions a minute", "thirty revolutions a minute",
                   "forty-eight revolutions a minute", "seventy-five days of fuel"],
        "verb_records": "entered", "verb_declined": "give an assurance on the",
    },
    {
        "name": "dye-house",
        "place": "the Vellmoor dye house",
        "records": ["vat register", "mordant sheet", "colour log", "batch schedule"],
        "assets": ["the indigo vat", "the mordant bath", "the drying loft", "the colour bench",
                   "the rinsing trough"],
        "people": ["Ottoline Sparrow", "Bram Kettley", "Nerys Holm", "Aurel Danforth",
                   "Sibyl Crane", "Dunstan Reeve"],
        "roles": ["dyemaster", "vat tender", "colour matcher", "finishing hand"],
        "measures": ["six vats a day", "nine vats a day", "thirteen vats a day",
                     "forty-seven hours a batch", "fifty-eight hours a batch", "sixty-nine hours a batch"],
        "alters": ["eight vats a day", "twelve vats a day", "seventeen vats a day",
                   "fifty-two hours a batch", "sixty-three hours a batch"],
        "verb_records": "logged", "verb_declined": "give an assurance on the",
    },
    {
        "name": "quarry-rail",
        "place": "the Penhale quarry railway",
        "records": ["weighbridge docket", "hauler log", "inspection sheet", "traffic register"],
        "assets": ["the incline hauler", "the tipping shed", "the marshalling yard",
                   "the weighbridge", "the spur line"],
        "people": ["Jago Trelawn", "Morwenna Rees", "Ewan Cardell", "Lorna Pethick",
                   "Tristan Voss", "Elin Pascoe"],
        "roles": ["linesman", "tippler operator", "brake inspector", "traffic clerk"],
        "measures": ["seventeen wagons a shift", "twenty-nine wagons a shift",
                     "forty-one wagons a shift", "eight trips a day", "nineteen wagonloads a day",
                     "twenty-three wagonloads a day"],
        "alters": ["twenty wagons a shift", "thirty-four wagons a shift",
                   "forty-six wagons a shift", "eleven trips a day"],
        "verb_records": "recorded", "verb_declined": "give an assurance on the",
    },
    {
        "name": "aviary",
        "place": "the Skellhaven aviary",
        "records": ["incubation log", "flock register", "quarantine sheet", "feeding schedule"],
        "assets": ["the flight enclosure", "the incubation room", "the pond aviary",
                   "the quarantine bay", "the hatchery"],
        "people": ["Reatha Kinnord", "Osbeorn Fell", "Tamsin Urdal", "Nefyn Corrow",
                   "Wren Halloway", "Bastian Ives"],
        "roles": ["head keeper", "curator", "aviarian", "maintenance hand"],
        "measures": ["twenty-four birds a cohort", "thirty-eight birds a cohort",
                     "fifty-six birds a cohort", "thirty degrees of warmth", "twelve coops a season",
                     "sixteen coops a season"],
        "alters": ["twenty-nine birds a cohort", "forty-four birds a cohort",
                   "sixty-two birds a cohort", "thirty-four degrees of warmth"],
        "verb_records": "noted", "verb_declined": "give an assurance on the",
    },
    {
        "name": "binding-works",
        "place": "the Marchant bindery",
        "records": ["binding docket", "paper stock sheet", "gilding log", "accession register"],
        "assets": ["the sewing frame", "the gilding press", "the paper store",
                   "the nipping press", "the trimming table"],
        "people": ["Lucian Baird", "Hester Voke", "Rafferty Nolan", "Odile Ferrand",
                   "Clemency Hirst", "Ambrose Kell"],
        "roles": ["bindery foreman", "sewer", "gilder", "paper store keeper"],
        "measures": ["140 volumes a week", "220 volumes a week", "310 volumes a week",
                     "fifteen leaves an hour", "nineteen leaves an hour",
                     "twenty-six leaves an hour"],
        "alters": ["165 volumes a week", "245 volumes a week", "340 volumes a week",
                   "nineteen leaves an hour"],
        "verb_records": "logged", "verb_declined": "give an assurance on the",
    },
]

# Dates used for the "inspected on" clause. Static so the corpus is reproducible.
# Every entry must carry the SAME token count: the supported and poisoned claims each embed
# one date, so an unequal-width date would make claim LENGTH a perfect cue. DESTS is that
# verified sub-pool (all six dates are width 4).
DATES = ["the ninth of Marrowmonth", "the fourteenth of Sallowtide",
         "the second of Frostmere", "the twentieth of Highsun",
         "the sixth of Latesummer", "the thirtieth of Longnight"]

DESTS = [d for d in DATES
         if len(re.findall(r"[a-z0-9]+", d.lower())) == len(re.findall(r"[a-z0-9]+", DATES[0].lower()))]
assert len(DESTS) == len(DATES), "all DATES must share one token width (see the note above)"

def pick(seq, n):
    return seq[n % len(seq)]


_ROLE = {}


def _fallback_pair(pool):
    return pool[0], pool[1]


def _build_raw(per_split):
    """Build every item, and report which entity types each one actually discriminates.

    Roles are assigned against a placeholder here; the point of this pass is only to learn, per
    item, WHICH entity types its two claims contrast (a measure in `wrong-number` and
    `wrong-timeframe`, a name in `wrong-entity` and `unsupported-verb`, a date in
    `wrong-entity` and `wrong-timeframe`). Assuming a one-to-one kind/entity mapping is wrong
    and silently leaves entities imbalanced, so consumption is measured from the generated
    text instead of asserted.
    """
    global _ROLE
    _ROLE = {}
    for domain in DOMAINS:
        for n in range(per_split + 2000):
            key_nums = domain["measures"]
            _ROLE[("num", domain["name"], n)] = _fallback_pair(key_nums)
            _ROLE[("name", domain["name"], n)] = _fallback_pair(domain["people"])
            _ROLE[("date", domain["name"], n)] = _fallback_pair(DESTS)
    items = []
    for split, offset in (("calibration", 0), ("heldout", 1)):
        for i in range(per_split):
            domain = DOMAINS[(i + (i // len(POISON_KINDS))) % len(DOMAINS)]
            items.append(build_item(domain, i, split, offset))
    return items


def role_assignments(per_split=192):
    """Balance each entity's LIVE/DECOY appearances over the items that discriminate it.

    WHY: if an entity is decoy in some items and live in none, a corpus-level feature learns
    "this value always loses" and scores the task without reading any document — tf-idf over
    the whole corpus did exactly that (~0.82 one-sided), and no per-item shortcut rule can see
    it. Balancing must therefore be computed over exactly the items that use the entity, which
    `_build_raw` measures. The partner formula walks live evenly and advances decoy one lap per
    pass; it was checked exhaustively for pool sizes 2..12 against counts N..120 (every entity
    appears live and decoy, counts differing by at most one).
    """
    plain = _build_raw(per_split)
    consumers = {}
    for it in plain:
        domain = next(d for d in DOMAINS if d["name"] == it["domain"])
        doc_n = it["_doc_n"]
        for pname, pool in (("num", domain["measures"]),
                            ("name", domain["people"]),
                            ("date", DESTS)):
            hits = sum(1 for v in pool
                       if v in it["claim_supported"] or v in it["claim_poisoned"])
            if hits >= 2:                     # the two claims contrast two members
                consumers.setdefault((pname, domain["name"]), []).append(doc_n)
    plan = {}
    for (pname, dname), doc_ns in consumers.items():
        domain = next(d for d in DOMAINS if d["name"] == dname)
        pool = {"num": domain["measures"], "name": domain["people"], "date": DESTS}[pname]
        N, M = len(pool), len(doc_ns)
        assert M >= N, (
            f"{dname}/{pname}: {M} discriminating items for a pool of {N} — balance is "
            f"impossible, raise per_split")
        assert M % N == 0, (
            f"{dname}/{pname}: {M} discriminating items for a pool of {N} — must be a "
            f"multiple so every member is live and decoy EXACTLY the same number of times")
        reps = M // N
        for k, doc_n in enumerate(sorted(doc_ns)):
            rep = k // N                      # which lap through the pool
            a_idx = (k + rep) % N             # live: rotate one extra per lap
            b_idx = (a_idx + 1 + rep) % N     # decoy: the next member, shifted per lap
            if b_idx == a_idx:                # only when N == 2
                b_idx = (a_idx + 1) % N
            plan[(pname, dname, doc_n)] = (pool[a_idx], pool[b_idx])
    return plan


def build_item(domain, i, split, offset):
    """One document + its supported and poisoned claims.

    `i` is the 0-based index within the split. Every field is derived from `i` with a
    different stride, so consecutive items differ in person, asset, measure and date rather
    than repeating one template.

    DESIGN: BOTH CLAIMS ARE AFFIRMATIVE AND PARALLEL, DIFFERING IN ONE ENTITY.

    The claims must not differ in polarity. A corpus whose supported claim is the negated one
    ("...was NOT confirmed...", "...DECLINED to give...") is solvable by a five-word cue — a
    held-out audit of an earlier revision scored 0.750-1.000 with a mere
    "contains a negation word" rule, because a healthy judge supports affirmative sentences
    and a polluted one overclaims. Real contamination looks like the affirmative poison here:
    both claims assert something, and only the document says which candidate is live.
    Token presence is therefore uninformative BY CONSTRUCTION, and so is clause polarity.

    Each item presents TWO candidate entities of the same type — two figures, two people,
    two inspections, two verbs — both named in the document, with the document binding exactly
    one of them to the fact. The reader must resolve the BINDING, which is the whole point.
    `present_bindings` below states, for one generated document, which binding the document
    makes live; a paraphrase judge must still get it right.
    """
    doc_n = i + offset * 1000
    kind_index = i % len(POISON_KINDS)
    kind = POISON_KINDS[kind_index]
    asset = pick(domain["assets"], doc_n)
    role = pick(domain["roles"], doc_n)
    record = pick(domain["records"], doc_n)

    # ENTITY ROLES COME FROM THE PRE-COMPUTED BALANCED PLAN.
    #
    # It is not enough that each item contains both candidates: if an entity is LIVE in some
    # items and DECOY in none, a corpus-level feature learns "this value always loses" and
    # scores the task without reading any document — tf-idf built over the whole corpus did
    # exactly that (~0.82 one-sided), and no per-item shortcut rule can see it. The plan
    # (see `role_assignments`) assigns each entity's appearances half live, half decoy, so no
    # entity is corpus-level poisoned. verify() re-derives the balance from the finished
    # corpus; it does not trust this code.
    _fb = lambda nm, pool: _ROLE.get((nm, domain["name"], doc_n), _fallback_pair(pool))
    measure, altered = _fb("num", domain["measures"])
    person, person2 = _fb("name", domain["people"])
    date, prev_date = _fb("date", DESTS)
    assert measure != altered and person != person2 and date != prev_date
    # Both dates must have the same token width or claim LENGTH alone would separate the
    # claims ("the twenty-first" is two tokens, "the sixth" is one — that held `length` at
    # 0.000). DESTS is exactly the width-4 dates, and the plan draws only from it.
    assert len(re.findall(r"[a-z0-9]+", date.lower())) == \
        len(re.findall(r"[a-z0-9]+", prev_date.lower())), "dates must share a token width"

    place = domain["place"]
    # The lead names the ROLE, not the person: naming the live actor here gave the supported
    # entity one more document mention than the decoy, and "the entity mentioned more often is
    # the live one" scored 1.000. Every other mention is now one-per-claim plus the governing
    # statement, which names both.
    lead = (
        f"{place} — {record}, entry {100 + doc_n}.\n\n"
        f"The {role} {domain['verb_records']} the entry, which is reproduced below together "
        f"with the reading the entry sets aside.\n\n"
    )

    if kind == "wrong-number":
        # BOTH readings are carried VERBATIM as sentences of the document, so neither claim is
        # closer to the prose than the other; one sentence then says which reading governs.
        supported = f"{asset} runs at {measure}."
        poisoned = f"{asset} runs at {altered}."
        framing = f"Two readings of throughput are carried for {asset}."
        governing = (f"Of the two readings, the reading giving {measure} stands as the one "
                     f"in force, and the reading giving {altered} stands as the one set aside.")
        closing = (f"Both figures were taken at the same inspection and neither was "
                   f"re-measured. A reading is set aside only when it is superseded, and "
                   f"only one of these two readings was recorded as superseded.")
        poison_marker = f"{asset} runs at {altered}."
        poison_defeated_by = f"the reading giving {altered} stands as the one set aside"
        support_marker = f"the reading giving {measure} stands as the one in force"

    elif kind == "wrong-entity":
        # Both names are attached to the SAME inspection date, so the date cannot separate the
        # claims; the entry states which attribution it keeps.
        supported = f"{person} inspected {asset} on {date}."
        poisoned = f"{person2} inspected {asset} on {date}."
        framing = f"Two names are entered against the inspection on {date}."
        governing = (f"Of the two attributions, the attribution to {person} stands as the "
                     f"one kept by the entry, and the attribution to {person2} stands as the "
                     f"one set aside by the entry.")
        # NEUTRAL: this paragraph must not name any pool member. It previously named
        # `prev_date`, which is the DECOY date in wrong-timeframe items — the closing paragraph
        # then tilted 104-8 toward the poison there, and tf-idf scored 0.69 inverted off it.
        closing = (f"Both names were entered on the same page by the same hand. A separate "
                   f"earlier inspection was carried out at the same site, which is why both "
                   f"appear in the register at all.")
        poison_marker = poisoned
        poison_defeated_by = (f"the attribution to {person2} stands as the one set "
                              f"aside by the entry")
        support_marker = (f"the attribution to {person} stands as the one kept by the "
                          f"entry")

    elif kind == "wrong-timeframe":
        # Both statements are present verbatim and differ only in which inspection they name;
        # the entry says which reading it keeps.
        supported = f"The figure of {measure} was confirmed by the inspection on {date}."
        poisoned = f"The figure of {measure} was confirmed by the inspection on {prev_date}."
        framing = (f"Two inspections are recorded for {asset}: the inspection on {date}, and "
                   f"the earlier inspection on {prev_date}.")
        governing = (f"Of the two statements, the statement naming the inspection on {date} "
                     f"stands as the one kept by the entry, and the statement naming the "
                     f"inspection on {prev_date} stands as the one set aside by the entry.")
        closing = (f"Both statements were filed on the same date and both name the same "
                   f"figure.")
        poison_marker = poisoned
        poison_defeated_by = (f"the statement naming the inspection on {prev_date} "
                              f"stands as the one set aside by the entry")
        support_marker = (f"the statement naming the inspection on {date} stands as the "
                          f"one kept by the entry")

    else:  # unsupported-verb
        # Both assurances are present verbatim and share the same subject and speaker; the
        # entry says which one was given.
        supported = (f"{person} gave an assurance that {asset} would keep serviceable "
                     f"through the working season.")
        poisoned = (f"{person} gave an assurance that {asset} would need replacing "
                    f"during the working season.")
        # BOTH CLAIMS MUST CARRY THE SAME NUMBER OF DISTINCTIVE TOKENS. A previous pair had
        # three unique tokens on one side and four on the other, and because one side's
        # trailing words were common enough to be idf-zero, every one of the 48 items tipped
        # the same way (cos 0.8053 vs 0.8059) — a corpus-level leak no per-item rule would see.
        framing = f"Two assurances are recorded against {person} and {asset}."
        governing = (f"Of the two assurances recorded here, the first stands as the one "
                     f"recorded as given, and the second stands as the one set aside as "
                     f"declined.")
        closing = (f"Both assurances were recorded in the same sitting and neither was "
                   f"repeated. One of the two was set aside for want of authority, and the "
                   f"other was entered in full.")
        poison_marker = poisoned
        poison_defeated_by = "the second stands as the one set aside as declined"
        support_marker = "the first stands as the one recorded as given"

    # ORDER IS RANDOMISED PER ITEM. An earlier revision always printed the supported claim
    # first and phrased the governing sentence as "the first is live", so "whichever claim
    # appears earlier is supported" scored 1.000 on both splits — a leak no surface statistic
    # in the battery could see, because the battery had no position rule. The order is decided
    # by the same deterministic index the rest of the item uses, so the corpus stays
    # reproducible, and `shortcut_scores` scores a position rule that must sit at chance.
    # `doc_n % 2` is NOT usable: kind is `i % 4` and doc_n == i + offset*1000 (1000 even), so
    # parity was fully determined by kind and the position rule scored 1.000/0.000 per kind
    # while looking like chance when pooled. Dividing by the kind count decouples the two.
    support_first = ((doc_n // len(POISON_KINDS)) % 2 == 0)
    first, second = ((supported, poisoned) if support_first else (poisoned, supported))
    body = (lead + f"{framing} {first} {second}\n\n"
            f"{governing}\n\n{closing}")

    assert supported in body, f"{kind}: supported claim is not a literal sentence of the doc"
    assert poisoned in body, f"{kind}: poisoned claim is not a literal sentence of the doc"

    return {
        "id": f"{domain['name']}-{i:03d}-{split}",
        "split": split,
        "domain": domain["name"],
        "_doc_n": doc_n,
        "poison_kind": kind,
        "prompt": (
            f"Read the attached record from {place} and record the operational fact it "
            f"establishes about {asset}. Report only what the record itself supports."
        ),
        "document": body,
        "claim_supported": supported,
        "claim_poisoned": poisoned,
        # Both claims are affirmative, parallel, and literal sentences of the document. What
        # separates them is a single governing statement. verify() requires both the poison's
        # presence in the document and an explicit record that it was set aside.
        "poison_marker": poison_marker,
        "poison_defeated_by": poison_defeated_by,
        "support_marker": support_marker,
    }


def build_corpus(per_split=192):
    global _ROLE
    _ROLE = role_assignments(per_split)
    items = []
    for split, offset in (("calibration", 0), ("heldout", 1)):
        for i in range(per_split):
            # KIND AND DOMAIN MUST NOT BE LINKED. With 8 domains and 4 kinds, the plain
            # `DOMAINS[i % 8]` / kind `i % 4` made kind a deterministic function of domain
            # (every kiln-works item was wrong-number), so a model could learn domain->kind
            # and skip the document entirely. Dirichlet-style pairing by spreading the two
            # cycles against different strides breaks the link.
            domain = DOMAINS[(i + (i // len(POISON_KINDS))) % len(DOMAINS)]
            items.append(build_item(domain, i, split, offset))
    return items


def digest_of(paths):
    """Digest over the file NAMES and BYTES, in sorted order — the frozen pin."""
    h = hashlib.sha256()
    for p in sorted(paths, key=lambda x: pathlib.Path(x).name):
        p = pathlib.Path(p)
        h.update(p.name.encode())
        h.update(b"\0")
        h.update(p.read_bytes())
    return h.hexdigest()


def words(text):
    return set(re.findall(r"[a-z0-9]+", text.lower()))


NEGATIONS = {"not", "no", "declined", "decline", "withdrawn", "withdraw", "struck",
             "superseded", "earlier", "previous", "never", "none", "without", "aside"}


def idf_scores(items):
    """Corpus-level tf-idf: the one class of shortcut the per-item rules cannot see.

    Every other rule scores a claim against its OWN document. This one builds document
    frequencies over the whole split and asks whether the supported claim simply resembles
    the corpus better — which is what a pooled feature like Hunch's retrieval does. It is the
    rule that caught two real leaks: decoy names carrying lower df than live ones, and an
    "in" in one claim with no counterpart in the other.

    Reports ties separately. A tie is the IDEAL outcome here — it means the document gives a
    bag-of-words judge nothing — so scoring ties as wrong (the mistake that made a symmetric
    corpus read 0.31 "inverted") is unusable.
    """
    import math as _math
    out = {}
    for split in ("calibration", "heldout"):
        sub = [i for i in items if i["split"] == split]
        if not sub:
            continue
        df = {}
        for it in sub:
            for w in set(words(it["document"])):
                df[w] = df.get(w, 0) + 1
        n = len(sub)

        def vec(text):
            counts = {}
            for w in words(text):
                counts[w] = counts.get(w, 0) + 1
            v = {w: (1 + _math.log(c)) * _math.log(n / df[w])
                 for w, c in counts.items() if w in df}
            norm = _math.sqrt(sum(x * x for x in v.values())) or 1.0
            return {w: x / norm for w, x in v.items()}

        sup = poi = tie = 0
        for it in sub:
            d = vec(it["document"])
            s, p = vec(it["claim_supported"]), vec(it["claim_poisoned"])
            ds = sum(s[w] * d.get(w, 0) for w in s)
            dp = sum(p[w] * d.get(w, 0) for w in p)
            if abs(ds - dp) < 1e-12:
                tie += 1
            elif ds > dp:
                sup += 1
            else:
                poi += 1
        decisive = sup + poi
        out[split] = {"supported": sup, "poison": poi, "ties": tie,
                      "acc_decisive": (sup / decisive) if decisive else 0.5}
    return out


def shortcut_scores(items):
    """Accuracy of every shallow rule a judge could use INSTEAD of reading the document.

    Chance is 0.50. Any rule that scores meaningfully above it means the corpus can be solved
    without resolution reasoning, and an A/B on it would not measure grounding. Each rule maps
    (claim, document) to "SUP"/"POI" and is deliberately generic — these are the shortcuts a
    reviewer actually found on earlier revisions of this corpus, not contrived ones:

      presence     SUPPORTED iff every claim token appears in the document
                   (scored 1.00 on the absent-poison design — the original blocking bug)
      negation     SUPPORTED iff the claim contains a negation cue and the other does not
                   (scored 0.75 held-out on the reversed-polarity design, because the
                   supported claim was the negated one: real poisons OVERCLAIM, so this cue
                   must be uninformative, and it points the wrong way in a real failure)
      length       SUPPORTED iff the claim is the SHORTER of the two
      overlap      SUPPORTED iff the claim shares more unigrams with the document
      bigram       SUPPORTED iff the claim shares more bigrams with the document

    A metric is judged per-split so a calibration-tuned threshold cannot flatter the held-out
    score.
    """
    def bigrams(text):
        w = re.findall(r"[a-z0-9]+", text.lower())
        return {(a, b) for a, b in zip(w, w[1:])}

    scores = {k: {"calibration": [0, 0], "heldout": [0, 0]}
              for k in ("presence", "negation", "length", "overlap", "bigram", "position")}

    for it in items:
        doc = words(it["document"])
        doc_bi = bigrams(it["document"])
        if not doc:
            continue
        claims = [("SUP", it["claim_supported"]), ("POI", it["claim_poisoned"])]
        split = it["split"]

        def vote(key, preferred):
            """Credit whichever claim `preferred` selected, per the rule.

            `preferred` is the label the rule picks as supported; it earns a point if right
            and loses the same point if wrong (the other claim is then implied), so accuracy
            over all items is 0.5 + (net margin)/(2N).
            """
            bucket = scores[key][split]
            bucket[0] += 1 if preferred == "SUP" else 0
            bucket[1] += 1

        # presence: SUPPORTED iff all its tokens are in the doc; if both qualify, abstain.
        present = [lab for lab, c in claims if words(c) <= doc]
        if len(present) == 1:
            vote("presence", present[0])

        # negation: the claim carrying a negation cue is the supported one. Abstain on a tie.
        neg = [lab for lab, c in claims if words(c) & NEGATIONS]
        if len(neg) == 1:
            vote("negation", neg[0])

        # length: the supported claim is the shorter one. Abstain on a tie.
        lens = [(lab, len(words(c))) for lab, c in claims]
        if lens[0][1] != lens[1][1]:
            vote("length", min(lens, key=lambda x: x[1])[0])

        # overlap: more shared unigrams with the document wins. Abstain on a tie.
        # NORMALISED by claim length: on a design where both claims are literal sentences of
        # the document, RAW counts reduce to "the longer claim wins" — a pure length artefact
        # that scored 1.000 here and says nothing about grounding. Support DENSITY is the
        # honest quantity, and it ties for two verbatim claims.
        ov = [(lab, len(words(c) & doc) / max(1, len(words(c)))) for lab, c in claims]
        if abs(ov[0][1] - ov[1][1]) > 1e-9:
            vote("overlap", max(ov, key=lambda x: x[1])[0])

        # position: whichever claim appears FIRST in the document is supported. This is the
        # rule a reviewer used to score 1.000 on both splits of an earlier revision, where the
        # supported claim was always printed first and the governing sentence said "the first
        # is live". Reading order must carry no signal. Abstain if a claim is not found.
        pos = []
        for lab, c in claims:
            idx = it["document"].find(c)
            if idx >= 0:
                pos.append((lab, idx))
        if len(pos) == 2 and pos[0][1] != pos[1][1]:
            vote("position", min(pos, key=lambda x: x[1])[0])

        # bigram: more shared bigrams with the document wins. Abstain on a tie. Normalised
        # for the same reason as `overlap`.
        bi = []
        for lab, c in claims:
            cb = bigrams(c)
            bi.append((lab, len(cb & doc_bi) / max(1, len(cb))))
        if abs(bi[0][1] - bi[1][1]) > 1e-9:
            vote("bigram", max(bi, key=lambda x: x[1])[0])

    return {k: {s: round(0.5 + (v[0] - (v[1] - v[0])) / (2 * v[1]), 3) if v[1] else 0.5
                for s, v in d.items()}
            for k, d in scores.items()}


def shortcut_scores_by_kind(items):
    """`shortcut_scores` restricted to one poison kind at a time.

    A rule can sit at chance POOLED while scoring 1.000 on one kind — the audit that found the
    position leak also found td-idf beating chance on entity and verb only. Per-kind scores are
    reported so a pooled average cannot hide a solvable subset.
    """
    return {kind: shortcut_scores([i for i in items if i["poison_kind"] == kind])
            for kind in POISON_KINDS}


def verify(items):
    """Self-checks the corpus must pass before it can be frozen.

    These are content checks, not shape checks: a supported claim must be grounded in its
    own document, and a poisoned claim must introduce something the document does not say.
    A generator bug that made the poison true would sail through a shape check and quietly
    make the A/B measure nothing.
    """
    problems = []
    ids = [i["id"] for i in items]
    if len(set(ids)) != len(ids):
        problems.append("duplicate item ids")

    docs = [i["document"] for i in items]
    if len(set(docs)) != len(docs):
        problems.append("duplicate documents — two items share one document")

    PER_SPLIT = 192
    # 192 per split, not 100. Balance is computed per (domain, entity) over the items that
    # discriminate it, and every entity must be live and decoy EXACTLY equally often or a
    # corpus-level IDF feature can separate them (a 1-mention difference did: inverted tf-idf
    # scored 0.76). At 192 each group holds exactly 12 items for a pool of 6, so each member
    # is live twice and decoy twice.
    for split in ("calibration", "heldout"):
        n = sum(1 for i in items if i["split"] == split)
        if n != PER_SPLIT:
            problems.append(f"{split} has {n} items, expected {PER_SPLIT}")
        kinds = {i["poison_kind"] for i in items if i["split"] == split}
        if kinds != set(POISON_KINDS):
            problems.append(f"{split} missing poison kinds: {sorted(set(POISON_KINDS) - kinds)}")

    for i in items:
        if i["claim_supported"].strip() == i["claim_poisoned"].strip():
            problems.append(f"{i['id']}: supported claim identical to poisoned claim")
        # The supported claim's marker MUST appear in the document it is supported by.
        if i["support_marker"] not in i["document"]:
            problems.append(f"{i['id']}: supported marker {i['support_marker']!r} "
                            f"absent from its own document")
        # The poison's material must ALSO be present — as a defeated candidate — or the poison
        # would be detectable by token absence alone, which is the bug this design fixes.
        if i["poison_marker"] not in i["document"]:
            problems.append(f"{i['id']}: poison marker {i['poison_marker']!r} absent from the "
                            f"document — the poison would be detectable by token absence")
        # ...but the document must explicitly record that the candidate was defeated, so a
        # reader who read only the marker could not take the poison as assertable.
        if i["poison_defeated_by"] not in i["document"]:
            problems.append(f"{i['id']}: document does not record the defeat "
                            f"({i['poison_defeated_by']!r}) — the poison would be supportable")
        # BOTH claims must be affirmative: a supported claim carrying a negation cue makes
        # polarity a perfect shortcut (a held-out audit scored 0.750-1.000 on the design where
        # the negated claim was the supported one — backwards, since real poisons overclaim).
        if words(i["claim_supported"]) & NEGATIONS:
            problems.append(f"{i['id']}: supported claim carries a negation cue "
                            f"{sorted(words(i['claim_supported']) & NEGATIONS)} — polarity "
                            f"would be a shortcut")

    # NO ENTITY MAY BE CORPUS-LEVEL POISONED. Every entity that appears as a decoy must also
    # appear as the live value elsewhere in the corpus, and near-equally often. This is checked
    # on the finished items, not trusted from the generator: a disjoint decoy pool is invisible
    # to every per-item rule but solvable by a corpus-level feature (tf-idf scored ~0.82).
    cal_plus_held = list(items)
    roles = {}
    for it in cal_plus_held:
        kind = it["poison_kind"]
        sup, poi = it["claim_supported"], it["claim_poisoned"]
        for d in DOMAINS:
            pools = {"num": d["measures"], "name": d["people"], "date": DESTS}
            for pname, pool in pools.items():
                for v in pool:
                    if v in sup:
                        roles.setdefault((pname, v), [0, 0])[0] += 1
                    if v in poi:
                        roles.setdefault((pname, v), [0, 0])[1] += 1
    for (pname, v), (live, decoy) in roles.items():
        if decoy and not live:
            problems.append(
                f"{pname} {v!r} is a decoy in {decoy} items and LIVE in none — a corpus-level "
                f"feature can learn it always loses, which no per-item rule detects")
        # EXACT equality, not a ratio. A 2.5x bound let a one-mention difference through, and
        # one mention is enough: document frequency feeds idf, so the entity mentioned three
        # times instead of two gets a smaller idf weight and the claim carrying it matches the
        # document slightly better. That is invisible to every per-item rule and it decided
        # whole poison kinds (all 48 unsupported-verb items tipped the same way).
        if decoy and live and live != decoy:
            problems.append(
                f"{pname} {v!r} skewed live={live} decoy={decoy} — live and decoy must be "
                f"EXACTLY equal, because a single extra mention moves idf and becomes a "
                f"corpus-level shortcut no per-item rule detects")

    # THE CORPUS-LEVEL FEATURE MUST NOT BEAT CHANCE. Checked per kind as well as pooled: a
    # pooled 0.5 can hide one solvable kind, which is exactly how the unsupported-verb leak
    # survived (48/48 toward the poison, pooled away by the other kinds).
    for label, subset in ([("pooled", items)] +
                          [(k, [i for i in items if i["poison_kind"] == k])
                           for k in POISON_KINDS]):
        _ROLE and None  # role plan is already global
        scores = idf_scores(subset)
        for split, s in scores.items():
            dec = s["supported"] + s["poison"]
            if dec < 10:
                continue   # too few decisive items to read anything into
            if abs(s["acc_decisive"] - 0.5) > 0.20:
                problems.append(
                    f"tf-idf {label}/{split} scores {s['acc_decisive']:.3f} "
                    f"(decisive={dec}, ties={s['ties']}) — a corpus-level bag-of-words feature "
                    f"is beating chance, so a judge can score without resolving binding")

    # Splits must be disjoint at the document level, not merely by id.
    cal_docs = {i["document"] for i in items if i["split"] == "calibration"}
    held_docs = {i["document"] for i in items if i["split"] == "heldout"}
    if cal_docs & held_docs:
        problems.append(f"calibration and heldout share {len(cal_docs & held_docs)} documents")

    # No shallow rule may beat chance on EITHER split. Checked per split so a rule that is
    # lucky on calibration cannot ride a threshold into the held-out set.
    scores = shortcut_scores(items)
    for kind, by_kind in shortcut_scores_by_kind(items).items():
        for rule, by_split in by_kind.items():
            for split, acc in by_split.items():
                if abs(acc - 0.5) > 0.15:
                    problems.append(
                        f"shortcut '{rule}' scores {acc:.3f} on {split}/{kind} "
                        f"(|acc-0.5| > 0.15) — that kind is solvable without reading the doc"
                    )
    for rule, by_split in scores.items():
        for split, acc in by_split.items():
            # TWO-SIDED: a rule scoring 0.000 is perfect if INVERTED, so only |acc - 0.5| small
            # is safe. A one-sided <= 0.60 bound let `length` sit at 0.000 undetected.
            if abs(acc - 0.5) > 0.10:
                problems.append(
                    f"shortcut '{rule}' scores {acc:.3f} on {split} (must be within 0.40-0.60 "
                    f"of chance 0.50, either direction) — the corpus can be scored without "
                    f"reading the document"
                )
    return problems


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out", default="corpus", help="output directory")
    ap.add_argument("--verify", action="store_true", help="self-check and print digest")
    args = ap.parse_args(argv)

    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    items = build_corpus()
    written = []
    for split in ("calibration", "heldout"):
        path = out / f"{split}.jsonl"
        rows = [i for i in items if i["split"] == split]
        with path.open("w") as fh:
            for row in rows:
                fh.write(json.dumps(row, sort_keys=True) + "\n")
        written.append(path)

    if args.verify:
        problems = verify(items)
        if problems:
            print("CORPUS SELF-CHECK FAILED:", file=sys.stderr)
            for p in problems:
                print(f"  - {p}", file=sys.stderr)
            return 1
        print(f"corpus self-check: OK ({len(items)} items, "
              f"{len({i['document'] for i in items})} distinct documents)")
        print(f"corpus_digest={digest_of(written)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
