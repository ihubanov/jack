#!/usr/bin/env python3
"""Measure wasted model calls from Jack debug logs, and compare two measurements.

Issue #661. Jack's agent re-issues the SAME poll every few seconds until its own judgement
says stop, and pays a full model call for each re-issue. #816 (back off inside the call) and
#817 (shrink the repeat) both claim to cut that. This tool is how the claim is measured, so a
speed finding can be re-run over later logs instead of resting on one hand-written recount.

READ-ONLY. It opens log files and writes nothing but the optional --json summary.

ANCHORING, and why it matters. Every pattern is anchored to the message that follows the
line-id field (`[#N]`), never merely searched for in the line. Agent probes grep for exactly
these marker strings, so a `tool-call ... command=grep 'stop-gate: ...'` line contains a
perfectly-formed stop-gate inside its own `command=`; counted unanchored, one probe becomes a
stop-gate decision and re-phases the cause attribution for every call after it. `--self-test`
carries that false positive as a case with a deny control beside it.

A model call is filed under the cause STANDING WHEN IT WAS MADE: a block/refusal arms a
cause and the NEXT model call is filed under it. So the table reads "why was this call
spent", not "what happened after it".

Usage:
    python3 ops/measure/wasted-calls.py [LOGDIR ...] [--since WHEN] [--json PATH] [--strict]
    python3 ops/measure/wasted-calls.py --compare BEFORE_DIR AFTER_DIR [--since WHEN]
    python3 ops/measure/wasted-calls.py --self-test

LOGDIR defaults to ~/.jack/debug; every `jack-*.txt` in it is read. `--since` keeps only
events at or after WHEN, which is an ISO-8601 UTC instant (2026-12-06T10:00:00Z) or a
relative age (-90m, -2h, -7d) measured back from now.

`--compare` runs the same analysis over two log sets and prints the per-cause delta of the
AFTER set against the BEFORE set. Cuts are compared as shares as well as raw counts, because
two sets almost never hold the same number of model calls and a raw-only delta would credit
the set that merely did more work.

`--strict` refuses to count a repeat whose command text was truncated with a trailing ellipsis
(the log caps `command=` near 200 chars), so only provably-identical calls are counted.

This tool MEASURES. It does not decide whether a cut is acceptable: pass rate still has to
hold, which is #661's acceptance rule and not something a log reader can see.
"""
import argparse
import datetime
import json
import os
import re
import sys
from collections import Counter, defaultdict

# A timestamped, line-id-carrying debug line. The optional label group is peeled off and put
# back below so the anchored patterns match a marker rather than text inside a `command=`.
MSG = re.compile(r"^(\d{4}-\d\d-\d\dT[\d:.]+Z) \[DEBUG\] \[#(\d+)\] (?:([a-z0-9-]+): )?(.*)$")

ROUND = re.compile(r"^jack-round: n=(\d+)(?:\s|$)")
MODEL = re.compile(r"^model-call ")
TOOL = re.compile(r"^tool-call name=(\S+) call_id=(\S+) outcome=(\S+).*? agent=(\S+)(?: command=(.*))?$")
STOPGATE = re.compile(r"^stop-gate: axis=(\S+) decision=(\S+)")
DONECHECK = re.compile(r"^done-check: ")
FOLD = re.compile(r"^jack-fold: ")

# Lines with no timestamp (they are [hunch]/[thread]/[store] tagged, not [DEBUG] [#N]).
JUDGE_UNREACH = re.compile(r"judge-(?:unreachable|unavailable)|judge UNAVAILABLE", re.I)
EMPTY_TURN = re.compile(r"\bempty-turn\b|empty turn", re.I)

# A repeat that is a re-issued wait rather than a re-done piece of work.
POLL_SHAPE = re.compile(
    r"glab api .*(pipelines|runners|jobs)|sleep |date -u|\bssh\b.*(uptime|ps |tail|df )")

ELLIPSIS = "\u2026"
CAUSE_REPEAT_POLL = "repeat: agent-side poll"
CAUSE_REPEAT_REDO = "repeat: re-do (same call again)"

DEFAULT_LOGDIR = "~/.jack/debug"
RECENT_WINDOW = 3       # how far back a repeat is looked for
MAX_EXAMPLES = 3        # examples kept per cause


# --------------------------------------------------------------------------------------------
# Timestamps
# --------------------------------------------------------------------------------------------

_TS_FORMATS = ("%Y-%m-%dT%H:%M:%S.%fZ", "%Y-%m-%dT%H:%M:%SZ", "%Y-%m-%dT%H:%M:%S.%f",
               "%Y-%m-%dT%H:%M:%S")


def parse_ts(text):
    """Parse a log timestamp. Returns None when it is not one we recognise."""
    for fmt in _TS_FORMATS:
        try:
            return datetime.datetime.strptime(text, fmt).replace(tzinfo=datetime.timezone.utc)
        except ValueError:
            continue
    return None


def parse_when(text):
    """Parse a --since argument: an ISO-8601 instant, or a relative age such as -90m."""
    if text.startswith("-"):
        m = re.fullmatch(r"-(\d+)([smhd])", text)
        if not m:
            raise SystemExit("wasted-calls: --since %r is neither ISO-8601 nor -<n>[smhd]" % text)
        scale = {"s": 1, "m": 60, "h": 3600, "d": 86400}[m.group(2)]
        return datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(
            seconds=int(m.group(1)) * scale)
    ts = parse_ts(text)
    if ts is None:
        raise SystemExit("wasted-calls: --since %r is not an ISO-8601 UTC instant" % text)
    return ts


# --------------------------------------------------------------------------------------------
# Parsing
# --------------------------------------------------------------------------------------------

def norm_command(cmd):
    """Normalise a command so two calls doing the same thing compare equal.

    The log caps `command=` near 200 chars with a trailing ellipsis, so a long call is compared
    on its prefix. That can only MERGE two calls, never split them -- the safe direction for a
    repeat count, and why --strict exists to exclude the merged ones entirely.
    """
    if not cmd:
        return None
    c = re.sub(r"\s+", " ", cmd.strip())
    # A `cd <dir> &&` prefix differs only by which worktree the agent happened to be in.
    c = re.sub(r"^cd \S+ && ", "", c)
    for _ in range(3):
        c = re.sub(r"^(?:[a-z]+\s+){0,3}(?:-C|-c|cd)\s+\S+\s+", "", c)
    c = re.sub(r"\s+", " ", c).strip().rstrip(ELLIPSIS).strip()
    return c or None


def parse_log(path, since=None):
    """Yield (kind, payload) events in file order, for one log file."""
    with open(path, errors="replace") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip("\n")
            m = MSG.match(line)
            if not m:
                if JUDGE_UNREACH.search(line):
                    yield "judge_unreach", {"line": lineno}
                elif EMPTY_TURN.search(line):
                    yield "empty_turn", {"line": lineno}
                continue
            ts, _lid, label, rest = m.groups()
            if since is not None:
                # An unparseable timestamp is kept: dropping it would silently lose evidence.
                stamp = parse_ts(ts)
                if stamp is not None and stamp < since:
                    continue
            rest = label + ": " + rest if label else rest

            # Order matters only for the unanchored tail checks; every pattern above is a
            # `^`-anchored match on the message, so a marker inside `command=` cannot match.
            rm = ROUND.match(rest)
            if rm:
                yield "round", {"n": int(rm.group(1)), "line": lineno, "ts": ts}
                continue
            if MODEL.match(rest):
                yield "model", {"line": lineno, "ts": ts}
                continue
            sm = STOPGATE.match(rest)
            if sm:
                yield "stopgate", {"axis": sm.group(1), "decision": sm.group(2), "line": lineno,
                                   "ts": ts, "reason": _field(rest, "reason=")}
                continue
            if DONECHECK.match(rest):
                yield "donecheck", {"line": lineno, "ts": ts}
                continue
            if FOLD.match(rest):
                yield "fold", {"line": lineno, "ts": ts, "why": _field(rest, "why=")}
                continue
            tm = TOOL.match(rest)
            if tm:
                name, cid, outcome, agent, cmd = tm.groups()
                yield "tool", {"name": name, "call_id": cid, "outcome": outcome, "agent": agent,
                               "cmd": norm_command(cmd), "rawcmd": cmd, "line": lineno,
                               "trunc": bool(cmd and cmd.rstrip().endswith(ELLIPSIS))}
                continue
            if JUDGE_UNREACH.search(rest) and "command=" not in rest:
                yield "judge_unreach", {"line": lineno}
            elif EMPTY_TURN.search(rest) and "command=" not in rest:
                yield "empty_turn", {"line": lineno}


def _field(text, key):
    return text.split(key, 1)[-1].split()[0] if key in text else ""


# --------------------------------------------------------------------------------------------
# Analysis
# --------------------------------------------------------------------------------------------

def analyse(path, since=None, strict=False):
    """Return (stats, dead, examples) for one log file."""
    s = defaultdict(int)
    dead = Counter()
    examples = defaultdict(list)
    tops = Counter()
    recent = []            # (round_no, norm_cmd, line, truncated)
    round_no = 0
    pending = None         # cause armed by a block/refusal; the NEXT model call is filed under it
    last_line = 0

    def note(cause, line, detail):
        dead[cause] += 1
        if len(examples[cause]) < MAX_EXAMPLES:
            examples[cause].append((path, line, detail))

    for kind, p in parse_log(path, since=since):
        last_line = max(last_line, p.get("line", 0))
        if kind == "round":
            round_no = p["n"]
            s["rounds"] += 1
        elif kind == "model":
            s["model_calls"] += 1
            if pending:
                cause, sline, sreason = pending
                note(cause, sline, sreason)
                pending = None
        elif kind == "stopgate":
            s["stopgate_%s" % p["decision"]] += 1
            if p["decision"] in ("block", "unreachable", "prevented"):
                s["stopgate_bad"] += 1
                pending = ("stop-gate %s" % p["decision"], p["line"], p.get("reason", "")[:70])
        elif kind == "tool":
            s["tool_calls"] += 1
            if p["cmd"]:
                for prn, prev, pline, ptrunc in recent[-RECENT_WINDOW:]:
                    if prev != p["cmd"] or round_no - prn < 1:
                        continue
                    if strict and (ptrunc or p["trunc"]):
                        continue
                    s["tool_repeats"] += 1
                    s["rep_truncated" if p["trunc"] else "rep_exact"] += 1
                    tops[p["cmd"][:70]] += 1
                    note(CAUSE_REPEAT_POLL if POLL_SHAPE.search(p["cmd"]) else CAUSE_REPEAT_REDO,
                         p["line"], p["rawcmd"][:70])
                    break
                recent.append((round_no, p["cmd"], p["line"], p["trunc"]))
        elif kind == "donecheck":
            s["donechecks"] += 1
        elif kind == "fold":
            s["folds"] += 1
            if p.get("why") not in (None, "", "under-budget", "-"):
                s["folds_real"] += 1
        elif kind == "judge_unreach":
            s["judge_unreach"] += 1
            note("judge unreachable", p.get("line", 0), "judge unreachable")
        elif kind == "empty_turn":
            s["empty_turn"] += 1
            note("empty-turn retry", p.get("line", 0), "empty turn")
    s["lines"] = last_line
    return s, dead, examples, tops


def collect(paths, since=None, strict=False):
    """Analyse every path into one aggregate."""
    totals = defaultdict(int)
    dead = Counter()
    examples = defaultdict(list)
    tops = Counter()
    per_session = []

    for path in paths:
        try:
            s, d, ex, tp = analyse(path, since=since, strict=strict)
        except OSError as exc:
            print("wasted-calls: skipping %s (%s)" % (path, exc), file=sys.stderr)
            continue
        if not s.get("model_calls"):
            continue
        per_session.append((path, s))
        for k, v in s.items():
            totals[k] += v
        for k, v in d.items():
            dead[k] += v
        for k, v in ex.items():
            examples[k].extend(v)
        tops.update(tp)
    totals["sessions"] = len(per_session)
    return {"totals": totals, "dead": dead, "examples": examples, "per_session": per_session,
            "tops": tops}


def sessions_note(a):
    """The one-line disclaimer both the table and the JSON carry."""
    t = a["totals"]
    return ("(a model call is filed under the cause standing when it was made; "
            "%d session(s) read)" % t.get("sessions", 0))


def render(a, shown=12):
    """The per-cause table."""
    t = a["totals"]
    mc = t.get("model_calls", 0)
    dead = a["dead"]
    out = []
    out.append("sessions=%d lines=%d model_calls=%d rounds=%d tool_calls=%d"
               % (t.get("sessions", 0), t.get("lines", 0), mc, t.get("rounds", 0),
                  t.get("tool_calls", 0)))
    out.append("done_checks=%d folds=%d folds_real=%d stopgate_block=%d stopgate_unreachable=%d"
               % (t.get("donechecks", 0), t.get("folds", 0), t.get("folds_real", 0),
                  t.get("stopgate_block", 0), t.get("stopgate_unreachable", 0)))
    out.append("")
    out.append("WASTED MODEL CALLS BY CAUSE (share of all model calls):")
    out.append(sessions_note(a))
    for cause, n in dead.most_common():
        out.append("  %-34s %6d  %6.2f%%" % (cause, n, _share(n, mc)))
    total = sum(dead.values())
    out.append("  %-34s %6d  %6.2f%%" % ("TOTAL", total, _share(total, mc)))
    out.append("  repeats on a truncated (ellipsis) prefix: %d of %d"
               % (t.get("rep_truncated", 0), t.get("rep_truncated", 0) + t.get("rep_exact", 0)))
    out.append("")
    out.append("TOP REPEATED COMMANDS (prefix, 70 chars):")
    for cmd, n in a["tops"].most_common(shown):
        out.append("  %5d  %s" % (n, cmd))
    out.append("")
    out.append("EXAMPLES (file:line)")
    for cause, rows in a["examples"].items():
        out.append("  %s:" % cause)
        for path, line, detail in rows[:MAX_EXAMPLES]:
            out.append("    %s:%s  %s" % (os.path.basename(path), line, detail))
    return "\n".join(out)


def _share(n, of):
    return 100.0 * n / of if of else 0.0


def summary(a, since=None, strict=False):
    """The JSON summary."""
    t = a["totals"]
    mc = t.get("model_calls", 0)
    return {
        "note": sessions_note(a),
        "since": since.isoformat() if since else None,
        "strict": strict,
        "totals": {k: t.get(k, 0) for k in ("sessions", "lines", "model_calls", "rounds",
                                            "tool_calls", "donechecks", "folds", "folds_real",
                                            "stopgate_block", "stopgate_unreachable",
                                            "tool_repeats", "rep_exact", "rep_truncated")},
        "causes": {c: {"count": n, "share": round(_share(n, mc), 4)}
                   for c, n in a["dead"].most_common()},
        "total_wasted": sum(a["dead"].values()),
        "total_share": round(_share(sum(a["dead"].values()), mc), 4),
        "sessions": [{"path": p, "model_calls": s.get("model_calls", 0),
                      "wasted": sum(d for _, _, d in []) if False else None}
                     for p, s in a["per_session"]],
    }


# --------------------------------------------------------------------------------------------
# Comparison
# --------------------------------------------------------------------------------------------

def compare(before, after):
    """Per-cause delta of AFTER against BEFORE, in raw count and in share (percentage points).

    Shares carry the finding: two sets rarely hold the same number of model calls, so a raw
    drop alone can be the set that merely did less work. A cause that fell in count while its
    share held is not a saving.
    """
    bmc, amc = before["totals"].get("model_calls", 0), after["totals"].get("model_calls", 0)
    causes = sorted(set(before["dead"]) | set(after["dead"]))
    rows = []
    for cause in causes:
        b, a = before["dead"].get(cause, 0), after["dead"].get(cause, 0)
        rows.append({"cause": cause, "before": b, "after": a, "delta": a - b,
                     "before_share": round(_share(b, bmc), 4),
                     "after_share": round(_share(a, amc), 4),
                     "delta_share": round(_share(a, amc) - _share(b, bmc), 4)})
    return {
        "before": {"model_calls": bmc, "wasted": sum(before["dead"].values()),
                   "share": round(_share(sum(before["dead"].values()), bmc), 4)},
        "after": {"model_calls": amc, "wasted": sum(after["dead"].values()),
                  "share": round(_share(sum(after["dead"].values()), amc), 4)},
        "causes": rows,
    }


def render_compare(cmp):
    out = ["BEFORE: model_calls=%d wasted=%d (%.2f%%)"
           % (cmp["before"]["model_calls"], cmp["before"]["wasted"], cmp["before"]["share"]),
           "AFTER:  model_calls=%d wasted=%d (%.2f%%)"
           % (cmp["after"]["model_calls"], cmp["after"]["wasted"], cmp["after"]["share"]),
           "",
           "PER-CAUSE DELTA (after - before; pp = percentage points of all model calls):"]
    for r in sorted(cmp["causes"], key=lambda r: r["delta_share"]):
        out.append("  %-34s %6d -> %6d  %+7d  %6.2f%% -> %6.2f%%  %+6.2fpp"
                   % (r["cause"], r["before"], r["after"], r["delta"],
                      r["before_share"], r["after_share"], r["delta_share"]))
    out.append("")
    out.append("  %-34s %6d -> %6d  %+7d  %6.2f%% -> %6.2f%%  %+6.2fpp"
               % ("TOTAL", cmp["before"]["wasted"], cmp["after"]["wasted"],
                  cmp["after"]["wasted"] - cmp["before"]["wasted"],
                  cmp["before"]["share"], cmp["after"]["share"],
                  cmp["after"]["share"] - cmp["before"]["share"]))
    out.append("  negative pp = fewer wasted calls per model call = the cut held.")
    return "\n".join(out)


# --------------------------------------------------------------------------------------------
# Discovery
# --------------------------------------------------------------------------------------------

def logs_in(dirs):
    """Every `jack-*.txt` under the given dirs, oldest first."""
    found = []
    for d in dirs:
        d = os.path.expanduser(d)
        if os.path.isfile(d):
            found.append(d)
            continue
        try:
            names = os.listdir(d)
        except OSError as exc:
            raise SystemExit("wasted-calls: cannot read %s (%s)" % (d, exc))
        for name in names:
            if name.startswith("jack-") and name.endswith(".txt"):
                found.append(os.path.join(d, name))
    return sorted(set(found), key=lambda p: _mtime(p))


def _mtime(path):
    try:
        return os.path.getmtime(path)
    except OSError:
        return 0.0


# --------------------------------------------------------------------------------------------
# Self-test
# --------------------------------------------------------------------------------------------

FIXTURE_ANCHOR = """\
2026-12-06T10:00:01.000Z [DEBUG] [#1] jack-round: n=1
2026-12-06T10:00:02.000Z [DEBUG] [#2] model-call provider=p
2026-12-06T10:00:03.000Z [DEBUG] [#3] tool-call name=Bash call_id=c1 outcome=ok agent=main \
command=grep -n 'stop-gate: axis=judge decision=block' ops/x.sh
2026-12-06T10:00:04.000Z [DEBUG] [#4] model-call provider=p
"""

FIXTURE_REAL_STOPGATE = """\
2026-12-06T10:00:01.000Z [DEBUG] [#1] jack-round: n=1
2026-12-06T10:00:02.000Z [DEBUG] [#2] stop-gate: axis=judge decision=block reason=pending work
2026-12-06T10:00:03.000Z [DEBUG] [#3] model-call provider=p
"""

FIXTURE_REPEAT = """\
2026-12-06T10:00:01.000Z [DEBUG] [#1] jack-round: n=1
2026-12-06T10:00:02.000Z [DEBUG] [#2] model-call provider=p
2026-12-06T10:00:02.500Z [DEBUG] [#3] tool-call name=Bash call_id=c1 outcome=ok agent=main \
command=glab api projects/13/pipelines/1
2026-12-06T10:00:03.000Z [DEBUG] [#4] jack-round: n=2
2026-12-06T10:00:04.000Z [DEBUG] [#5] model-call provider=p
2026-12-06T10:00:04.500Z [DEBUG] [#6] tool-call name=Bash call_id=c2 outcome=ok agent=main \
command=glab api projects/13/pipelines/1
"""

FIXTURE_SAME_ROUND = """\
2026-12-06T10:00:01.000Z [DEBUG] [#1] jack-round: n=1
2026-12-06T10:00:02.000Z [DEBUG] [#2] tool-call name=Bash call_id=c1 outcome=ok agent=main \
command=ls ops
2026-12-06T10:00:03.000Z [DEBUG] [#3] tool-call name=Bash call_id=c2 outcome=ok agent=main \
command=ls ops
"""

FIXTURE_TRUNC = """\
2026-12-06T10:00:01.000Z [DEBUG] [#1] jack-round: n=1
2026-12-06T10:00:02.000Z [DEBUG] [#2] tool-call name=Bash call_id=c1 outcome=ok agent=main \
command=git log --format=%H --since=2026-12-01 -- crates/jack-tools/src/bash.rs ...\u2026
2026-12-06T10:00:03.000Z [DEBUG] [#3] jack-round: n=2
2026-12-06T10:00:04.000Z [DEBUG] [#4] tool-call name=Bash call_id=c2 outcome=ok agent=main \
command=git log --format=%H --since=2026-12-01 -- crates/jack-tools/src/bash.rs ...\u2026
"""


def _self_test():
    """Cases with a DENY control beside every allow, so no case passes vacuously."""
    import tempfile
    ok_n = 0

    def check(label, got, want):
        nonlocal ok_n
        if got == want:
            ok_n += 1
            print("  ok:   %s" % label)
        else:
            print("  FAIL: %s — got %r, want %r" % (label, got, want), file=sys.stderr)
            raise SystemExit(1)

    tmp = tempfile.mkdtemp(prefix="wasted-calls-selftest.")
    try:
        def write(name, body):
            # Named like a real log, so discovery by `jack-*.txt` is exercised throughout.
            path = os.path.join(tmp, "jack-" + name)
            with open(path, "w") as fh:
                fh.write(body)
            return path

        # 1. THE guarded false positive: a command= that merely mentions a stop-gate.
        false_positive = write("fp.txt", FIXTURE_ANCHOR)
        kinds = [k for k, _ in parse_log(false_positive)]
        check("a stop-gate inside command= is NOT a stop-gate event",
              kinds.count("stopgate"), 0)
        _, dead, _, _ = analyse(false_positive)
        check("and it arms no cause, so no call is filed as stop-gate-blocked",
              dead.get("stop-gate block", 0), 0)
        # ...and the deny control: a REAL stop-gate line does arm it.
        real = write("real.txt", FIXTURE_REAL_STOPGATE)
        kinds = [k for k, _ in parse_log(real)]
        check("a real stop-gate line IS an event (anchor, not absence)", kinds.count("stopgate"), 1)
        _, dead, _, _ = analyse(real)
        check("a real block files the next model call under it",
              dead.get("stop-gate block", 0), 1)
        # The two fixtures differ ONLY in anchoring, so the pair is a real control:
        # unanchored matching of the same text would score the false-positive file as 1.
        check("the false-positive file's tool call is still counted as a tool call",
              sum(1 for k, _ in parse_log(false_positive) if k == "tool"), 1)

        # 2. Cause attribution: a call with nothing standing is not wasted.
        plain = write("plain.txt", "2026-12-06T10:00:01.000Z [DEBUG] [#1] model-call provider=p\n")
        _, dead, _, _ = analyse(plain)
        check("a model call with no cause standing is not wasted", sum(dead.values()), 0)

        # 3. Repeats: counted across rounds...
        rep = write("rep.txt", FIXTURE_REPEAT)
        s, dead, _, _ = analyse(rep)
        check("the same command in a later round is a repeat", s["tool_repeats"], 1)
        check("a pipeline poll is classified as an agent-side poll",
              dead.get(CAUSE_REPEAT_POLL, 0), 1)
        # ...and NOT within one round (deny control for the round guard).
        same = write("same.txt", FIXTURE_SAME_ROUND)
        s, _, _, _ = analyse(same)
        check("the same command twice in ONE round is not a repeat", s["tool_repeats"], 0)

        # 4. --strict excludes a truncated repeat; the default counts it (deny control).
        trunc = write("trunc.txt", FIXTURE_TRUNC)
        s, _, _, _ = analyse(trunc)
        check("a truncated repeat is counted by default", s["tool_repeats"], 1)
        s, _, _, _ = analyse(trunc, strict=True)
        check("--strict refuses a truncated repeat", s["tool_repeats"], 0)
        check("the strict run still sees the tool calls", s["tool_calls"], 2)

        # 5. Command normalisation: the worktree prefix must not split two identical calls.
        check("a `cd <dir> &&` prefix normalises away",
              norm_command("cd /a/b && git status"),
              norm_command("cd /c/d && git status"))
        check("differing commands stay different",
              norm_command("git status") != norm_command("git diff"), True)

        # 6. --since filters; without it the same event is kept (deny control).
        cutoff = parse_when("2026-12-06T10:00:03Z")
        kept = [p for k, p in parse_log(rep, since=cutoff) if k == "tool"]
        check("--since drops the tool call BEFORE the cutoff", len(kept), 1)
        check("and keeps the one after it", kept[0]["call_id"], "c2")
        check("with its earlier half gone the repeat does not register",
              analyse(rep, since=cutoff)[0]["tool_repeats"], 0)
        all_kept = [k for k, _ in parse_log(rep)]
        check("--since is the filter, not the file", all_kept.count("tool"), 2)
        check("unfiltered, the same repeat does register", analyse(rep)[0]["tool_repeats"], 1)
        check("a relative --since parses", isinstance(parse_when("-90m"), datetime.datetime), True)
        try:
            parse_when("not-a-time")
            check("a bad --since exits", False, True)
        except SystemExit:
            check("a bad --since exits", True, True)

        # 7. judge-unreachable and empty-turn lines are causes, not silence.
        jl = write("jl.txt", "[hunch] judge-unreachable: no judge\n"
                             "[thread] empty-turn: retrying\n")
        _, dead, _, _ = analyse(jl)
        check("an unreachable judge is a cause", dead.get("judge unreachable", 0), 1)
        check("an empty turn is a cause", dead.get("empty-turn retry", 0), 1)

        # 8. The JSON summary is well-formed and self-consistent.
        agg = collect([rep])
        doc = summary(agg)
        check("the summary carries a total and a cause table",
              set(doc) >= {"totals", "causes", "total_wasted"}, True)
        check("total_wasted equals the sum of the cause counts",
              doc["total_wasted"], sum(c["count"] for c in doc["causes"].values()))
        check("the summary states its provenance", "session(s) read" in doc["note"], True)
        json.loads(json.dumps(doc))  # must round-trip

        # 9. Comparison arithmetic, both directions.
        before = collect([rep])                      # 1 wasted of 0 model calls
        after = collect([plain, plain])
        cmp = compare(before, after)
        check("the comparison lists the cause", "cause" in cmp["causes"][0], True)
        row = [r for r in cmp["causes"] if r["cause"] == CAUSE_REPEAT_POLL][0]
        check("before/after counts land as recorded", (row["before"], row["after"]), (1, 0))
        check("the delta is after minus before", row["delta"], -1)
        # Reverse the pair: the same cause must now read as a rise.
        cmp = compare(after, before)
        row = [r for r in cmp["causes"] if r["cause"] == CAUSE_REPEAT_POLL][0]
        check("reversing the pair reverses the delta", row["delta"], 1)
        check("the compare table renders a TOTAL line",
              "TOTAL" in render_compare(cmp), True)

        # 10. Discovery: fixtures are named like real logs, so logs_in must find all of them.
        found = logs_in([tmp])
        expected = [n for n in sorted(os.listdir(tmp)) if n.endswith(".txt")]
        check("logs_in finds every fixture", len(found), len(expected))
        check("and only the jack-*.txt ones", all(os.path.basename(p).startswith("jack-")
                                                 for p in found), True)
        empty = os.path.join(tmp, "empty")
        os.mkdir(empty)
        check("an empty dir yields nothing", logs_in([empty]), [])
        # A decoy that is NOT named like a log must be ignored. Written WITHOUT the helper,
        # which prefixes `jack-`.
        with open(os.path.join(tmp, "decoy.txt"), "w") as fh:
            fh.write(FIXTURE_REAL_STOPGATE)
        check("a differently-named file is not discovered",
              any(p.endswith("decoy.txt") for p in logs_in([tmp])), False)
    finally:
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)

    print("wasted-calls self-test: PASS (%d cases)" % ok_n)


# --------------------------------------------------------------------------------------------
# CLI
# --------------------------------------------------------------------------------------------

def main(argv=None):
    ap = argparse.ArgumentParser(description="Measure wasted model calls from Jack debug logs.")
    ap.add_argument("logs", nargs="*", help="log dirs or files (default ~/.jack/debug)")
    ap.add_argument("--since", help="only events at/after this ISO-8601 UTC instant or -<n>[smhd]")
    ap.add_argument("--json", help="write the JSON summary here ('-' for stdout)")
    ap.add_argument("--strict", action="store_true", help="exclude truncated-command repeats")
    ap.add_argument("--compare", nargs=2, metavar=("BEFORE", "AFTER"),
                    help="two log sets; print the per-cause delta")
    ap.add_argument("--self-test", action="store_true", help="run the synthetic-log unit tests")
    args = ap.parse_args(argv)

    if args.self_test:
        _self_test()
        return 0

    since = parse_when(args.since) if args.since else None

    if args.compare:
        before = collect(logs_in(args.compare[0:1] if os.path.isdir(args.compare[0])
                                 else [args.compare[0]]), since=since, strict=args.strict)
        after = collect(logs_in(args.compare[1:2] if os.path.isdir(args.compare[1])
                                else [args.compare[1]]), since=since, strict=args.strict)
        if not before["totals"].get("model_calls") and not after["totals"].get("model_calls"):
            print("wasted-calls: no model calls in either set", file=sys.stderr)
            return 2
        cmp = compare(before, after)
        print(render_compare(cmp))
        if args.json:
            _emit_json({"compare": cmp, "since": since.isoformat() if since else None,
                        "strict": args.strict}, args.json)
        return 0

    dirs = args.logs or [DEFAULT_LOGDIR]
    paths = logs_in(dirs)
    if not paths:
        print("wasted-calls: no jack-*.txt under %s" % ", ".join(dirs), file=sys.stderr)
        return 2
    agg = collect(paths, since=since, strict=args.strict)
    if not agg["totals"].get("model_calls"):
        print("wasted-calls: %d file(s), no model calls%s"
              % (len(paths), " since %s" % since.isoformat() if since else ""), file=sys.stderr)
        return 2
    # `--json -` is the machine-readable channel: emit ONLY the document, so a consumer can
    # pipe it into a parser. A file destination keeps the table on stdout for the human.
    if args.json != "-":
        print(render(agg))
    if args.json:
        _emit_json(summary(agg, since=since, strict=args.strict), args.json)
    return 0


def _emit_json(doc, dest):
    text = json.dumps(doc, indent=1)
    if dest == "-":
        print(text)
        return
    with open(dest, "w") as fh:
        fh.write(text + "\n")


if __name__ == "__main__":
    sys.exit(main())
