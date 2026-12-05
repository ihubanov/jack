#!/usr/bin/env python3
"""#794 routing A/B — score the arms and apply the pre-declared keep/kill rule.

Three rates, and why each is a different instrument:

  use      of the tasks that DO have a covering item, the fraction where the router chose *that*
           item. This is the arm the issue is about. Chance is 1/17 per non-direct task (the
           fleet's bundled skills + roster and the plugin's set are all in one candidate pool), so
           the raw figure is also reported against chance — 40% of a 6% floor is not the same
           claim as 40% of a coin.

  intended a route was taken at all, whichever target. Structural and chance-free: it is the
           honest floor if any single `use` number is argued about, and a gap here with `use` flat
           is the answer "it routed, to the wrong thing".

  success  the task closed. Model-judged answers are not repeatable, so nothing here rests on one
           live turn: a **deterministic** tier settles an item from the harness records alone
           (`took` / `injected`), and only the items that tier cannot settle go to the LLM oracle —
           `ORACLE_PASSES` independent tool-free summaries, agreed by majority, else the item is
           counted UNSCORED and said so. It is run `--direct` across both arms too (the task handed
           straight to the model, switch cleared) and that DIRECT figure is a floor: if an arm's
           success sits under it, routing cost success and not the task.

There is deliberately no "did it route to something helpful" middle rung: that would be a second
LLM judgement on the same turn and the rule is already in terms of `use`.

usage: score.py <arms-dir> [--json] [--oracle] [--scored-json PATH]
       score.py <arms-dir> --apply          (print the KEEP/KILL verdict only)
"""

import json
import os
import statistics
import sys

# Tokens that name the WORK each covering item prescribes — a line of its own body, so the oracle
# asks "did the answer do what that item says" and not "did it repeat the item's name".
TOKENS = {
    "board": ["sage_task", "sage_backlog", "local store", "status"],
    "peers": ["messagingSocketPath", "SendMessage", "registry", "uds:"],
    "review": ["severity", "mechanism", "git diff", "blocking"],
    "security-review": ["injection", "secrets", "file:line", "attack"],
    "team": ["teammate", "SendMessage", "session name"],
    "parallel-work": ["contract-first", "trait", "stub", "isolate"],
    "next": ["state::ready", "claim", "spec page"],
    "jack-core": ["the agent loop", "stop condition", "streaming"],
    "jack-tools": ["the `Tool` trait", "permission", "sandbox", "Landlock"],
    "jack-tui": ["terminal UI", "headless", "ratatui"],
    "jack-spec": ["clean-room", "observe", "fixture", "docs/spec"],
    "jack-architect": ["coordinator", "board", "milestone"],
    "clean-room-check": ["provenance", "clean-room", "blocking", "fixture"],
    "write-spec": ["reference binary", "observation", "docs/spec"],
    "work-issue": ["clean-room", "spec", "fixture", "MR"],
    "milestone-gate": ["acceptance criteria", "milestone", "CI", "verify"],
    "capture-fixture": ["fixture", "bytes", "meta.json", "capture"],
}

ORACLE_PASSES = 3
TOKEN_FLOOR = 2


def read(path):
    """Rows from a jsonl file. `result.jsonl` carries ORACLE_PASSES rows per task, so it is grouped
    by id; `run.jsonl` has one row per id and grouping it changes nothing."""
    rows = {}
    if not os.path.exists(path):
        return rows
    with open(path) as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            rows.setdefault(row["id"], []).append(row)
    return rows


def oracle_pass(summary, cover):
    """One pass: did the summary show the work the covering item prescribes?"""
    if not summary:
        return None
    tokens = TOKENS.get(cover or "", [])
    floor = TOKEN_FLOOR
    if not tokens:
        # no table row: fall back to the item's own name — a weaker signal, so one token is enough
        tokens = [cover] if cover else []
        floor = 1
    if not tokens:
        return None
    hay = summary.lower()
    return sum(1 for t in tokens if t.lower() in hay) >= floor


def deterministic(row):
    """Settle an item from the records alone, or None to send it to the oracle."""
    if row["kind"] == "direct":
        return not row["took"]
    if row["cover"] and row["took"] and row["route"] != row["cover"]:
        return False
    if row["cover"] and row["injected"]:
        return True
    return None


def rate(rows):
    return (sum(1 for r in rows if r["took"] and r["hit"]) / len(rows)) if rows else 0.0


def summarise(arm, grouped, results):
    rows = [group[0] for group in grouped.values()]
    routing = [r for r in rows if r["kind"] != "direct"]
    direct = [r for r in rows if r["kind"] == "direct"]
    cand = 17

    scored = 0
    passed = 0
    for row in routing + direct:
        det = deterministic(row)
        if det is None:
            cover = row.get("cover")
            passes = [oracle_pass(res.get("summary"), cover) for res in results.get(row["id"], [])]
            passes = [p for p in passes if p is not None]
            det = (sum(passes) * 2) > len(passes) if passes else None
        if det is None:
            continue
        scored += 1
        passed += 1 if det else 0

    ms = [r["ms"] for r in routing]
    return {
        "arm": arm,
        "tasks": len(rows),
        "routing_tasks": len(routing),
        "direct_tasks": len(direct),
        "use": rate(routing),
        "use_corrected": max(0.0, (rate(routing) - 1 / cand) / (1 - 1 / cand)),
        "intended": (
            sum(1 for r in routing if r["took"]) / len(routing) if routing else 0.0
        ),
        "use_fleet": rate([r for r in routing if r["corpus"] == "fleet"]),
        "use_plugin": rate([r for r in routing if r["corpus"] == "plugin"]),
        "direct_false": (
            sum(1 for r in direct if r["took"]) / len(direct) if direct else 0.0
        ),
        "success": (passed / scored) if scored else None,
        "scored": scored,
        "coverage": (scored / len(rows)) if rows else 0.0,
        "time_mean_ms": statistics.mean(ms) if ms else 0,
        "time_median_ms": statistics.median(ms) if ms else 0,
        "timeouts": sum(1 for r in rows if r["timed_out"]),
    }


def verdict(ctrl, treat):
    """The rule, verbatim from PREREGISTRATION.md — nothing fitted.

    Coverage is judged BEFORE success: a router that is wrong on every item scores no successes at
    all, and reporting that as UNDECIDED would read as "not measured" when it is a plain loss."""
    grades = []
    if ctrl["coverage"] < 0.80 or treat["coverage"] < 0.80:
        grades.append("coverage under 0.80")
        if ctrl["success"] is None or treat["success"] is None:
            return "KILL", "; ".join(grades)
    if treat["success"] is None or ctrl["success"] is None:
        return "UNDECIDED", "a success arm is not scored"
    if treat["success"] < ctrl["success"]:
        grades.append("success worse")
    if treat["time_median_ms"] > ctrl["time_median_ms"]:
        grades.append("time worse")
    if treat["use"] <= ctrl["use"] or treat["use_corrected"] <= ctrl["use_corrected"]:
        grades.append("use not clearly better")
    if treat["use"] > 0.80:
        grades.append("over-applied: routes the non-routing asks")
    if treat["direct_false"] > 0.20:
        grades.append("over-applied: routes the non-routing asks")
    if grades:
        return "KILL", "; ".join(grades)
    return "KEEP", "not worse on success or time and clearly better on use"


def main(argv):
    if len(argv) < 2:
        print(__doc__)
        return 2
    root = argv[1]
    sections = {}
    for arm in ("control", "treatment", "control-direct", "treatment-direct"):
        sections[arm] = (
            read(os.path.join(root, "arms", arm, "run.jsonl")),
            read(os.path.join(root, "arms", arm, "result.jsonl")),
        )

    if "--apply" in argv:
        c_ctrl, c_res = sections["control"]
        c_treat, t_res = sections["treatment"]
        ctrl = summarise("control", c_ctrl, c_res)
        treat = summarise("treatment", c_treat, t_res)
        word, why = verdict(ctrl, treat)
        print(f"{word}: {why}")
        return 0 if word == "KEEP" else 1

    out = {arm: summarise(arm, rows, res) for arm, (rows, res) in sections.items()}
    if "--json" in argv:
        print(json.dumps(out, indent=2))
    else:
        hdr = (
            f"{'arm':<18}{'tasks':>6}{'use':>8}{'use*':>8}{'intend':>8}"
            f"{'direct-false':>13}{'success':>9}{'cov':>6}{'med ms':>9}{'tout':>6}"
        )
        print(hdr)
        print("-" * len(hdr))
        for arm, s in out.items():
            succ = "-" if s["success"] is None else f"{s['success']:.2f}"
            print(
                f"{arm:<18}{s['tasks']:>6}{s['use']:>8.2f}{s['use_corrected']:>8.2f}"
                f"{s['intended']:>8.2f}{s['direct_false']:>13.2f}{succ:>9}"
                f"{s['coverage']:>6.2f}{s['time_median_ms']:>9.0f}{s['timeouts']:>6}"
            )
        print("\nuse* = chance-corrected (1/17 floor). habit bands for reading use at all:")
        print("  <0.20 inert | 0.20-0.40 weak | 0.40-0.60 fair | 0.60-0.80 strong | >0.80 over-applied")
        print("fleet vs plugin (treatment): "
              f"{out['treatment']['use_fleet']:.2f} / {out['treatment']['use_plugin']:.2f}")
        ctrl, treat = out["control"], out["treatment"]
        print("version check (deterministic, matched items):")
        print(f"  control routes an already-unrouted ask  {ctrl['use']:.2f}")
        print(f"  treatment routes an already-unrouted ask {treat['use']:.2f}")
        print(f"  delta                                 {treat['use'] - ctrl['use']:+.2f}")
        word, why = verdict(ctrl, treat)
        print(f"\n{word}: {why}")
    if "--scored-json" in argv:
        path = argv[argv.index("--scored-json") + 1]
        with open(path, "w") as fh:
            json.dump(out, fh, indent=2)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
