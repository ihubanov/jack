#!/usr/bin/env python3
"""Turn-end memory receipt gate (#494). Stdlib only; no Cargo, no network.

The measured failure: one turn-end pass logged
`jack-memory: verified=true wrote=true committed=2 held=0` and told the model
"memory: stored 2 fact(s)", while `sage-write-audit.jsonl` recorded
`readback.confirmation:"held", new_held:true, ran:true` for both writes — the node
was holding them `proposed`, pending review. The receipt counted a **submit-accepted**
write as durable and ignored the read-back that #487 added.

This gate pins the four invariants that together make that impossible:

  counts     the turn-end `committed`/`held` come from the read-back `Confirmation`;
             `held` is never derived from the review queue's length.
  receipt    `TurnCommit::receipt` tests `held > 0` BEFORE `committed > 0`, and the
             held branch says "pending consensus at read-back" (a time-scoped observation),
             uses no review-queue vocabulary, and never says "stored".
  evidence   the behavioural test that pins the held case exists and is named.
  surface    the turn-end debug line spells `held=`, so `held=N committed=0` is
             observable in a session log at all.

The counts mapping itself is behaviour, and behaviour is proven by `cargo test` in
CI — #412 forbids building here. So this gate pins the STRUCTURE and requires the
behavioural test to exist rather than pretending a source scan is an execution.
`--self-test` perturbs exactly what each check compares against and requires RED,
so no check is ever "only ever seen to pass".

  check.py --self-test              # prove every check goes RED when it should
  check.py                          # run every check against this worktree

Exit: 0 clean; 1 a violation (or a self-test failure).
"""
import argparse
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))

WIRE = "crates/jack-sage/src/wire.rs"
SAGE = "crates/jack-cli/src/sage.rs"
MEMORY = "crates/jack-core/src/memory.rs"
AGENT = "crates/jack-core/src/agent.rs"

# The behavioural test that pins the held case end to end (read-back says `proposed`,
# review queue is empty, receipt must say held). CI's `test` job runs it.
BEHAVIOUR_TEST = "a_readback_hold_is_held_even_when_the_review_queue_is_silent"


# ---------------------------------------------------------------------------------
# checks
# ---------------------------------------------------------------------------------
def check_counts(wire_text, sage_text):
    """The counts must be the read-back's. Violations are the pre-fix shapes verbatim."""
    v = []

    # wire.rs: `commit_staged` must hand the caller the two counts, not a bare number.
    if "fn commit_staged(&self) -> Result<crate::client::StagedCommit, SageError>" not in wire_text:
        v.append(
            "wire.rs: `commit_staged` does not return `StagedCommit` — a bare count cannot "
            "distinguish a committed record from one the gate is holding"
        )
    if not re.search(r"Confirmation::Held\s*=>\s*counts\.held\s*\+=", wire_text):
        v.append(
            "wire.rs: no `Confirmation::Held => counts.held += 1` — a read-back that saw the "
            "record `proposed` is not being counted as held"
        )
    if not re.search(r"counts\.committed\s*\+=", wire_text):
        v.append("wire.rs: nothing increments `counts.committed`")

    # sage.rs: the sink forwards those counts; it must not re-derive `held` itself.
    if "let held = counts.held;" not in sage_text:
        v.append(
            "sage.rs: the sink does not take `held` from the read-back counts (`counts.held`)"
        )
    if "committed: counts.committed" not in sage_text:
        v.append("sage.rs: the sink does not report `committed: counts.committed`")
    if re.search(r"let held = held_verdicts\.len\(\)", sage_text) or re.search(
        r"held_verdicts\.len\(\)\.min\(", sage_text
    ):
        v.append(
            "sage.rs: the sink derives `held` from `held_verdicts.len()` — a bounded, "
            "content-matched review-queue read. A hold the queue does not list is then "
            "counted as a commit, which is exactly #494"
        )
    if "committed: committed - held" in sage_text:
        v.append(
            "sage.rs: `committed: committed - held` subtracts a queue-derived hold count from "
            "the submit total — the pre-fix shape"
        )

    # The verdict TEXT may still come from the node, but only as many verdicts as the
    # read-back says are held.
    if not re.search(r"held_verdicts\.truncate\(held\)", sage_text):
        v.append(
            "sage.rs: `held_verdicts` is not truncated to the read-back's held count — a "
            "verdict is a claim about one held record"
        )
    return v


def _receipt_region(text):
    """The body of `TurnCommit::receipt` — up to the next top-level `pub fn`."""
    start = text.find("pub fn receipt")
    if start < 0:
        return None
    nxt = text.find("\n    pub fn ", start)
    end = nxt if nxt > 0 else text.find("\n}\n", start)
    return text[start : end if end > 0 else len(text)]


def receipt_branches(text):
    """The receipt's decision branches, in SOURCE ORDER, as far as they are recognisable.

    Returns (order, regions): `order` is the branch names in the order the code tests
    them; `regions` maps a name to that branch's source slice (marker to next marker),
    which is where its user-visible sentence lives.
    """
    body = _receipt_region(text)
    if body is None:
        return None, {}
    marks = [("held", "self.held > 0"), ("committed", "self.committed > 0")]
    found = sorted((body.find(mark), name) for name, mark in marks if body.find(mark) >= 0)
    regions = {}
    for idx, (pos, name) in enumerate(found):
        end = found[idx + 1][0] if idx + 1 < len(found) else len(body)
        regions[name] = body[pos:end]
    return [name for _, name in found], regions


def check_receipt(memory_text):
    """The held branch comes first, names the read-back state, and never says "stored".

    #488: the branch must describe a TIME-SCOPED observation ("pending consensus at read-back"),
    not a human review queue, and must not borrow queue vocabulary. The phrase is the contract
    the model reads; the invariants (held-first, distinguishable from durable, never "stored")
    are unchanged from #494.
    """
    order, regions = receipt_branches(memory_text)
    if order is None:
        return ["memory.rs: `TurnCommit::receipt` not found"]
    v = []
    if not order:
        return ["memory.rs: `TurnCommit::receipt` tests neither `held` nor `committed`"]
    if order[0] != "held":
        v.append(
            "memory.rs: the receipt tests `committed` before `held` (order: %s) — a turn whose "
            "writes were all held would print the durable 'stored N fact(s)' sentence"
            % " -> ".join(order)
        )
    held = regions.get("held")
    if held is None:
        v.append("memory.rs: the receipt has no `held > 0` branch at all")
    else:
        if "pending consensus at read-back" not in held:
            v.append(
                "memory.rs: the held branch does not say 'pending consensus at read-back' — "
                "the read-back is one snapshot and the model cannot tell a pending write from "
                "a durable one"
            )
        if "held for review" in held.lower():
            v.append(
                "memory.rs: the held branch uses review-queue vocabulary ('held for review') — "
                "the read-back is a time-scoped observation, not a human action item"
            )
        if "stored" in held.lower():
            v.append(
                "memory.rs: the held branch contains the word 'stored' — a held write must "
                "never be reported as stored"
            )
    return v


def check_evidence(sage_text):
    """The behaviour has to be pinned by a test CI runs, not only by source shape."""
    if BEHAVIOUR_TEST not in sage_text:
        return [
            "sage.rs: the behavioural test `%s` is missing — the held case would rest on a "
            "source scan alone" % BEHAVIOUR_TEST
        ]
    return []


def check_surface(agent_text):
    """The VERIFIED turn-end line must spell `held=`, or held=N is unobservable.

    The unverified drop line (`blocked verified=false committed=... staged_dropped=...`) is a
    different statement: that turn committed nothing, so it has no held count to report and is
    deliberately left alone.
    """
    lines = [
        l
        for l in agent_text.splitlines()
        if "jack-memory:" in l and "committed=" in l and "verified=false" not in l
    ]
    if not lines:
        return ["agent.rs: no verified `jack-memory:` line reports `committed=`"]
    v = []
    for line in lines:
        if "held=" not in line:
            v.append(
                "agent.rs: the verified turn-end memory line spells `committed=` without `held=` "
                "— a turn whose writes were held cannot be told from one that stored them"
            )
    return v


def check_fixture(rows_text, memory_text):
    """The measured audit rows must land on the held receipt.

    The expectation comes FROM the fixture; the branch that would answer it comes FROM
    the receipt source. Neither half alone proves anything, which is why the self-test
    perturbs each in turn.
    """
    try:
        rows = json.loads(rows_text)
    except ValueError as err:
        return ["fixtures/held-turn.json is not JSON: %s" % err]
    if not isinstance(rows, list) or not rows:
        return ["fixtures/held-turn.json must be a non-empty array of audit rows"]

    held = sum(1 for r in rows if (r.get("readback") or {}).get("confirmation") == "held")
    committed = len(rows) - held
    order, regions = receipt_branches(memory_text)

    v = []
    if order is None:
        return ["memory.rs: `TurnCommit::receipt` not found"]
    if held == 0:
        return [
            "fixtures/held-turn.json records no `held` read-back — the fixture has drifted "
            "away from the case it exists to pin"
        ]
    # Which branch the receipt actually takes for these counts.
    taken = None
    for name in order:
        if (name == "held" and held > 0) or (name == "committed" and committed > 0):
            taken = name
            break
    if taken != "held":
        v.append(
            "memory.rs: for this turn (held=%d, committed=%d) the receipt takes the %r branch, "
            "not 'held'" % (held, committed, taken)
        )
    return v


# ---------------------------------------------------------------------------------
# self-test: make every RED above reachable
# ---------------------------------------------------------------------------------
PRE_FIX_SAGE = """
    fn finish(&self) -> TurnCommit {
        let submitted = self.surface.staged_contents();
        self.surface.commit_staged().map(|committed| {
            let mut held_verdicts = self.surface.held_verdicts(&submitted, gate_active);
            let held = held_verdicts.len().min(committed);
            TurnCommit { committed: committed - held, dropped: 0, held, held_verdicts }
        })
    }
"""

PRE_FIX_WIRE = """
    fn commit_staged(&self) -> Result<usize, SageError> {
        let pending = self.take_staged();
        let mut landed = 0;
        for request in &pending { self.commit_now(request)?; landed += 1; }
        Ok(landed)
    }
"""

PRE_FIX_MEMORY = """
    pub fn receipt(&self, verified: bool, failure: Option<&str>) -> Option<String> {
        if self.committed > 0 {
            return Some(format!("memory: stored {} fact(s) on the node.", self.committed));
        }
        if self.held > 0 {
            return Some(format!("memory: {} fact(s) are HELD FOR REVIEW.", self.held));
        }
        None
    }
"""


def _read(path):
    with open(os.path.join(ROOT, path), encoding="utf-8") as fh:
        return fh.read()


def _self_test():
    failed = False

    def expect(label, got, want_red):
        nonlocal failed
        red = bool(got)
        ok = red == want_red
        print(("  %-4s %s" % ("ok" if ok else "FAIL", label)))
        if not ok:
            print("        expected %s, got %d: %s" % ("RED" if want_red else "clean", len(got), got))
            failed = True

    print("self-test: counts (read-back, not the review queue)")

    # (a) the pre-fix pair — a queue-derived hold over a submit total — must RED.
    expect("pre-fix counts -> RED", check_counts(PRE_FIX_WIRE, PRE_FIX_SAGE), True)

    # (b) the current tree must be clean, against the same predicate as (a).
    wire, sage = _read(WIRE), _read(SAGE)
    expect("current counts -> clean", check_counts(wire, sage), False)

    # (c) perturb ONE thing the check reads: a Held read-back counted as committed.
    perturbed = wire.replace("Confirmation::Held => counts.held += 1", "Confirmation::Held => {}")
    expect("Held counted as committed -> RED", check_counts(perturbed, sage), True)

    print("self-test: receipt direction")
    expect("committed-before-held -> RED", check_receipt(PRE_FIX_MEMORY), True)
    memory = _read(MEMORY)
    expect("current receipt -> clean", check_receipt(memory), False)

    # Perturb only the sentence: the order still holds, the wording lies.
    expect(
        "held branch saying 'stored' -> RED",
        check_receipt(memory.replace("pending consensus at read-back", "stored for review")),
        True,
    )
    # #488: drift back to the human-queue vocabulary must also go RED.
    expect(
        "held branch using review-queue vocabulary -> RED",
        check_receipt(memory.replace("pending consensus at read-back", "held for review")),
        True,
    )
    # Perturb only the order: same sentences, committed tested first.
    swapped = memory.replace("if self.held > 0", "if self.__tmp > 0").replace(
        "if self.committed > 0", "if self.held > 0"
    ).replace("if self.__tmp > 0", "if self.committed > 0")
    expect("branches swapping order -> RED", check_receipt(swapped), True)

    print("self-test: evidence and surface")
    expect("behavioural test removed -> RED", check_evidence(PRE_FIX_SAGE), True)
    expect("current evidence -> clean", check_evidence(sage), False)

    agent = _read(AGENT)
    expect("current debug line -> clean", check_surface(agent), False)
    expect(
        "debug line without held= -> RED",
        check_surface(agent.replace("committed={} held={}", "committed={}", 1)),
        True,
    )

    print("self-test: fixture vs receipt source")
    fixture = _read("conformance/gates/memory-receipt/fixtures/held-turn.json")
    expect("held fixture -> clean", check_fixture(fixture, memory), False)
    expect("fixture with no held row -> RED", check_fixture('[{"readback": {"confirmation": "committed"}}]', memory), True)

    # Branch ORDER only decides a turn that BOTH held and committed something: an all-held turn
    # falls through `committed > 0` whatever the order, so the all-held fixture cannot distinguish
    # it. A mixed turn does — and that is the case where telling the model "stored" would hide a
    # held write behind a durable one.
    mixed = json.dumps(
        [{"readback": {"confirmation": "held"}}, {"readback": {"confirmation": "committed"}}]
    )
    expect("mixed turn -> clean", check_fixture(mixed, memory), False)
    expect("mixed turn vs committed-first receipt -> RED", check_fixture(mixed, PRE_FIX_MEMORY), True)

    print("self-test: %s" % ("GREEN" if not failed else "RED"))
    return 1 if failed else 0


def main():
    ap = argparse.ArgumentParser(description="Turn-end memory receipt gate (#494)")
    ap.add_argument("--self-test", action="store_true", help="prove every check goes RED when it should")
    args = ap.parse_args()
    if args.self_test:
        return _self_test()

    violations = []
    violations += check_counts(_read(WIRE), _read(SAGE))
    violations += check_receipt(_read(MEMORY))
    violations += check_evidence(_read(SAGE))
    violations += check_surface(_read(AGENT))
    violations += check_fixture(
        _read("conformance/gates/memory-receipt/fixtures/held-turn.json"), _read(MEMORY)
    )

    if violations:
        print("FAIL: the turn-end memory receipt can disagree with the read-back (#494):", file=sys.stderr)
        for v in violations:
            print("  - " + v, file=sys.stderr)
        return 1
    print("memory-receipt: the receipt's counts come from the read-back; a held turn says so")
    return 0


if __name__ == "__main__":
    sys.exit(main())
