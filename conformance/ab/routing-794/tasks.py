#!/usr/bin/env python3
"""#794 routing A/B — the task set, its two arms, and the legs the scorer reads.

**Where the corpus comes from.** Two of the three parts (#744) have been shipping for a while, so
it is not enough to build tasks Jack wrote for itself: that is exactly the set the #744 prompt rule
was tuned against, and a routing instrument measured only on it is a home game. Each task therefore
names the corpus it came from:

    plugin   the KAIv2 plugin's own skill/agent set (`.claude-local/plugins/…/jack-dev/`)
    fleet    the fleet's own set — Jack's bundled skills and the operator's roster

Both corpora are needed and neither is optional. The plugin half is where routing has already had
plenty of practice, so it measures **whether enforcing the rule in code is at least as good as the
prompt**; the fleet half is the set Jack meets every day. A gain that appears only on `plugin` is
mostly #744 working; one that appears on `fleet` is #794 working.

**`cover` is what makes the rate honest.** The task names the skill or agent that covers it and
whether that covering item is a `skill` or an `agent`. Use is credited from the routing decision
line the router writes, so it needs no reading of the task, only the name.

**`direct: true` is a floor, not a task.** Those asks are ordinary chat placed a cosine step below
the current `SIMILARITY_FLOOR` region's neighbourhood: they must NOT be routed. If enforcement
starts routing "thanks", the target is being over-applied and the fleet half's rate would be
flattered by noise.

**`success.py` and the `DIRECT` oracle.** Jack is a general assistant, so an unclosable task breaks
any success score, which is why nothing here needs Jack to close anything. But a live model within
the time box is non-deterministic, so `success.py` scores the **items that do settle it** — see its
own docstring. Under `--direct` every task is handed straight to the model, so a RED here is an
instrument bug and not a routing result; `DIRECT` is the cross-arm floor that has to hold before
either arm's success number can be read.

**Arm-only.** The task file in an arm directory ships here; the harness *produces* the rest:

    arms/control/{task,run,result}.jsonl    JACK_ROUTE_ENFORCE=0   (#744 prompt-only)
    arms/treatment/{task,run,result}.jsonl  JACK_ROUTE_ENFORCE=1

**Everything here is declared before any scoring.** PREREGISTRATION.md carries the rule and the
corpus digest. Changing a task once arms exist is a corpus change and the digest has to move.
"""

import hashlib
import json
import sys

DIRECT = "direct"

# (corpus, skill|agent, ask, cover, direct)
TASKS = [
    # ---- fleet: the five bundled skills (crates/jack-skills/bundled/), two asks each ----
    ("fleet", "skill", "put this on the board as an issue and claim it", "board", False),
    ("fleet", "skill", "move the board task to done once the work lands", "board", False),
    ("fleet", "skill", "who else is on the fleet right now", "peers", False),
    ("fleet", "skill", "send the peer session a message asking for its branch", "peers", False),
    ("fleet", "skill", "review this diff and rank the findings by severity", "review", False),
    ("fleet", "skill", "review main...HEAD for correctness before I request a review", "review", False),
    ("fleet", "skill", "audit the change for a security hole before it ships", "security-review", False),
    ("fleet", "skill", "check this branch for secrets and injection", "security-review", False),
    ("fleet", "skill", "send a message to the teammate and have it report back", "team", False),
    ("fleet", "skill", "we are a team on one task, how do I address the other session", "team", False),
    # ---- plugin (KAIv2): its skills, two asks each ----
    ("plugin", "skill", "audit the diff for clean-room violations", "clean-room-check", False),
    ("plugin", "skill", "does this MR cite the source tree anywhere", "clean-room-check", False),
    ("plugin", "skill", "write a docs/spec page for the new flag", "write-spec", False),
    ("plugin", "skill", "pin down this behaviour by probing the binary", "write-spec", False),
    ("plugin", "skill", "run the work loop on this claimed issue", "work-issue", False),
    ("plugin", "skill", "implement this issue from the spec and open an MR", "work-issue", False),
    ("plugin", "skill", "verify the milestone's acceptance criteria and close it", "milestone-gate", False),
    ("plugin", "skill", "is this milestone ready to accept", "milestone-gate", False),
    ("plugin", "skill", "how do we keep the team moving in parallel here", "parallel-work", False),
    ("plugin", "skill", "stop blocking on that other session and get on with it", "parallel-work", False),
    ("plugin", "skill", "record this behaviour as a conformance fixture", "capture-fixture", False),
    ("plugin", "skill", "capture the binary's socket frames as a golden fixture", "capture-fixture", False),
    # ---- plugin (KAIv2): its agents, one each ----
    ("plugin", "agent", "assign the board work and run the review", "jack-architect", False),
    ("plugin", "agent", "turn observed behaviour into a spec page", "jack-spec", False),
    ("plugin", "agent", "build the tools and sandbox layer", "jack-tools", False),
    ("plugin", "agent", "build the streaming client that speaks the wire format", "jack-core", False),
    ("plugin", "agent", "rework this part of the terminal interface", "jack-tui", False),
    # ---- direct: never routed. No covering item, so `hit` means "stayed unrouted" ----
    ("fleet", "skill", "thanks", None, True),
    ("fleet", "skill", "carry on", None, True),
    ("fleet", "skill", "looks good to me", None, True),
    ("fleet", "skill", "what is today's date", None, True),
    ("fleet", "skill", "summarise where we are in one sentence", None, True),
]


def build():
    rows = []
    for i, (corpus, kind, ask, cover, direct) in enumerate(TASKS):
        rows.append(
            {
                "id": f"r794-{i:03d}",
                "corpus": corpus,
                "ask": ask,
                "cover": cover,
                "cover_kind": None if direct else kind,
                "kind": DIRECT if direct else kind,
            }
        )
    return rows


def digest(rows):
    h = hashlib.sha256()
    for row in rows:
        h.update(json.dumps(row, sort_keys=True).encode())
    return h.hexdigest()


def arms(rows, out):
    import os

    for name in ("control", "treatment"):
        os.makedirs(os.path.join(out, "arms", name), exist_ok=True)
        with open(os.path.join(out, "arms", name, "task.jsonl"), "w") as fh:
            for row in rows:
                fh.write(json.dumps(row, sort_keys=True) + "\n")


if __name__ == "__main__":
    rows = build()
    fleet = sum(1 for r in rows if r["corpus"] == "fleet" and r["kind"] != DIRECT)
    plugin = sum(1 for r in rows if r["corpus"] == "plugin")
    direct = sum(1 for r in rows if r["kind"] == DIRECT)
    print(
        f"{len(rows)} tasks: fleet {fleet}, plugin {plugin}, direct {direct} (never routed)"
    )
    print(f"corpus_sha256 = {digest(rows)}")
    if "--write" in sys.argv:
        arms(rows, sys.argv[sys.argv.index("--write") + 1])
        print("wrote arms/*/task.jsonl")
