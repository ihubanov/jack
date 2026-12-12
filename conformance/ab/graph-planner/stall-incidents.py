#!/usr/bin/env python3
"""Count the three planner/graph stall incidents of issue #120 criterion 2 over a log window.

Criterion 2 is "no stalls: every incident is counted, zero unexplained, each with a test". That
is a claim about a COUNT, so it needs a tool that survives the recount: the 2026-12-11 count was
done by an ad-hoc script that was never committed, so nothing could re-derive it. This is that
script, made durable. READ-ONLY: it opens log files and writes nothing but the optional --json.

The three shapes, and what "explained" means for each — the evidence, not a regex:

  1. a subtask CLAIMED AND NEVER FINISHED — a runtime `subagent-bg-start` naming a
     `graph subtask <id>`, with no `subagent-bg-end` for its `spawn_id` and no `subagent-end`
     for its label. Explained when the log ends while the session is live (the child had not
     joined yet because nothing had time to) — a log with a trailing `jack-exit` is NOT.

  2. a parent IDLING ON A DEAD CHILD — `jack-subtask-escalate`, and a runtime `jack-planner:`
     line reporting `stalled>0`. For an escalation, explained when every start in that log has
     an end by the escalation line, or ends LATER in the log (a slow child the parent stopped
     waiting on, not a dead one). For a stalled line, explained when the turn then resolves it:
     a `decomposition … serial chain` (declined, left to the main thread) or an escalation.
     `ready=0 stalled=0` is NOT counted at all — see the false positives below.

  3. a LOST LEASE — a runtime pool line with `lost>0` or `swept>0`. `lost>0` is the loss itself
     and is unexplained by construction; `swept>0` is a reclaim of an expired lease and is only
     a lost lease if the row's holder was alive, so it is printed for a human. Also reported,
     because #131 added them as the signal for exactly this: rounds that were all-refused
     (`already_claimed>0`) and rounds that swept and then claimed nothing (`swept>0 claimed=0`).

TWO KNOWN FALSE POSITIVES, both handled here, not by hand:

  a. `jack-planner: … ready=0 stalled=0` is the ordinary no-frontier state, not a stall. It is
     counted and printed on its own line so a reader can see it was not simply dropped, and it
     never enters an incident count.

  b. a `reclaim` / `lost-lease` / `swept=` that appears inside a Bash `command=` is command TEXT,
     not a runtime event. Every pattern here is ANCHORED to the message after the `[#N]` line-id
     field (`MSG`), so a `tool-call … command=grep 'lost-lease'` line cannot match. --self-test
     carries that false positive with a deny control beside it.

Usage:
    python3 conformance/ab/graph-planner/stall-incidents.py [LOGDIR ...] [--since WHEN]
                                                            [--json PATH] [--no-fail]
    python3 conformance/ab/graph-planner/stall-incidents.py --self-test

It lives here, beside the other `ab/` log analyses and their README, rather than under `ops/`:
this is the durable form of a COUNT taken over the debug corpus for a done-check, not supervisor
tooling, and the `ab/` directory is where a recount of a run is re-derived from.

LOGDIR defaults to ~/.jack/debug; every `jack-*.txt` in it is read. `--since` keeps only events
at or after WHEN (ISO-8601 UTC, or a relative age such as -48h); it defaults to -48h, the
criterion's window. An event with no parseable timestamp is kept, never silently dropped.

Exit 0 when every incident is explained, 1 when any is unexplained (so this is usable as a
check), 2 on a usage error. `--no-fail` always exits 0.

This tool COUNTS. It cannot say a window is clean of shapes it has no signal for: a build that
predates #131 writes no `swept=`/`already_claimed=`/`pending=`, so shape 3 can only be read off
`lost=` there. The run prints which pool line format it saw for that reason.
"""
import argparse
import datetime
import json
import os
import re
import sys
from collections import Counter, defaultdict

DEFAULT_LOGDIR = "~/.jack/debug"
DEFAULT_WINDOW = "-48h"

# A timestamped, line-id-carrying debug line. The optional `tag:` group is peeled off and put
# back below, so every shape pattern below anchors on the MESSAGE and cannot match a `command=`.
MSG = re.compile(r"^(\d{4}-\d\d-\d\dT[\d:.]+Z) \[[A-Z]+\] \[#(\d+)\] (?:([a-z0-9-]+): )?(.*)$")

# Shape 1: the runtime claim and its two possible closes.
BG_START = re.compile(r"^subagent-bg-start spawn_id=(\S+) label=\"(graph subtask (\S+))\"")
BG_END = re.compile(r"^subagent-bg-end spawn_id=(\S+) label=\"(graph subtask (\S+))\"")
FG_END = re.compile(r"^subagent-end agent=\S+ label=\"(graph subtask (\S+))\"")

# Shape 2: the escalation and the two plausibly-normal planner lines. `stalled=0` is filed as
# ordinary, which is false positive (a); `stalled>=1` is a candidate incident.
ESCALATE = re.compile(r"^jack-subtask-escalate: turns=(\d+) failed=(\d+)")
PLANNER = re.compile(r"^jack-planner: inference trigger=(\S+) ready=(\d+) stalled=(\d+)")
DECOMPOSE = re.compile(r"^jack-planner: decomposition of (\d+) node\(s\) is a serial chain")
EXIT = re.compile(r"^jack-exit: ")

# The citing re-plan (`Re-plan:` steer) is the ONLY thing that arms the escalation rung
# (`ReplanBudget::cited` -> `is_laddered`). Recorded so an unexplained stall can say whether the
# rung was even reachable, instead of leaving that to be re-derived from the source.
CITED = re.compile(r"^request final_user .*preview=\"\d+ graph subtask\(s\) ended without "
                   r"completing:")

# Shape 3: the pool round line, old and #131 shapes.
POOL = re.compile(r"^jack-worker-pool: (.*)$")

TS_FORMATS = ("%Y-%m-%dT%H:%M:%S.%fZ", "%Y-%m-%dT%H:%M:%SZ", "%Y-%m-%dT%H:%M:%S.%f",
              "%Y-%m-%dT%H:%M:%S")
MAX_EXAMPLES = 5

SHAPES = ("claimed-never-finished", "parent-idling-on-dead-child", "lost-lease")


def parse_ts(text):
    for fmt in TS_FORMATS:
        try:
            return datetime.datetime.strptime(text, fmt).replace(tzinfo=datetime.timezone.utc)
        except ValueError:
            continue
    return None


def parse_when(text):
    """An ISO-8601 UTC instant, or a relative age such as -48h."""
    if text.startswith("-"):
        m = re.fullmatch(r"-(\d+)([smhd])", text)
        if not m:
            raise SystemExit("stall-incidents: --since %r is neither ISO-8601 nor -<n>[smhd]" % text)
        scale = {"s": 1, "m": 60, "h": 3600, "d": 86400}[m.group(2)]
        return datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(
            seconds=int(m.group(1)) * scale)
    ts = parse_ts(text)
    if ts is None:
        raise SystemExit("stall-incidents: --since %r is not an ISO-8601 UTC instant" % text)
    return ts


def field(text, key):
    return text.split(key, 1)[-1].split()[0] if key in text else ""


# ---------------------------------------------------------------------------------------------
# Parsing — one pass, events in file order
# ---------------------------------------------------------------------------------------------

def parse_log(path, since=None):
    """Yield (kind, payload) for one log. Anchored: a marker in `command=` never matches."""
    with open(path, errors="replace") as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip("\n")
            m = MSG.match(line)
            if not m:
                continue
            ts, _lid, tag, rest = m.groups()
            stamp = parse_ts(ts)
            if since is not None and stamp is not None and stamp < since:
                continue
            body = tag + ": " + rest if tag else rest
            base = {"line": lineno, "ts": ts, "stamp": stamp}

            s = BG_START.match(body)
            if s:
                yield "start", dict(base, spawn=s.group(1), label=s.group(2), id=s.group(3))
                continue
            e = BG_END.match(body)
            if e:
                yield "end", dict(base, spawn=e.group(1), label=e.group(2), id=e.group(3))
                continue
            f = FG_END.match(body)
            if f:
                yield "end", dict(base, spawn=None, label=f.group(1), id=f.group(2))
                continue
            x = ESCALATE.match(body)
            if x:
                yield "escalate", dict(base, turns=int(x.group(1)), failed=int(x.group(2)))
                continue
            p = PLANNER.match(body)
            if p:
                yield "planner", dict(base, trigger=p.group(1), ready=int(p.group(2)),
                                      stalled=int(p.group(3)))
                continue
            d = DECOMPOSE.match(body)
            if d:
                yield "decline", dict(base, nodes=int(d.group(1)))
                continue
            if EXIT.match(body):
                yield "exit", base
                continue
            if CITED.match(body):
                yield "cited", base
                continue
            w = POOL.match(body)
            if w:
                # Old rounds carry no #131 counters; absent is not zero, so keep the raw text.
                yield "pool", dict(base, raw=w.group(1), new_format="swept=" in w.group(1),
                                   lost=_int(w.group(1), "lost"), swept=_int(w.group(1), "swept"),
                                   already=_int(w.group(1), "already_claimed"),
                                   claimed=_int(w.group(1), "claimed"))
                continue


def _int(text, key):
    """An int field, or None when absent (absent is not zero — that is the whole #131 point)."""
    v = field(text, key + "=")
    return int(v) if v.isdigit() else None


# ---------------------------------------------------------------------------------------------
# Analysis — per log, then aggregate
# ---------------------------------------------------------------------------------------------

def analyse(path, since=None):
    """Return (stats, rows) for one log. rows = (shape, verdict, file, line, evidence)."""
    starts, ends, escalates, planns, declines, pools, exits, cites = \
        [], [], [], [], [], [], [], []
    for kind, p in parse_log(path, since=since):
        {"start": starts, "end": ends, "escalate": escalates, "planner": planns,
         "decline": declines, "pool": pools, "exit": exits, "cited": cites}[kind].append(p)

    rows = []
    st = defaultdict(int)

    # --- shape 1 -----------------------------------------------------------------------------
    # An end explains every start of the same spawn AND of the same id: a relaunched child logs
    # a second start for the id, and one end per distinct id is the pairing the operator used.
    ended_spawn = {e["spawn"] for e in ends if e["spawn"]}
    ended_id = {e["id"] for e in ends}
    last_exit = max((x["line"] for x in exits), default=0)
    for s in starts:
        st["starts"] += 1
        if s["spawn"] in ended_spawn or s["id"] in ended_id:
            continue
        st["unpaired_starts"] += 1
        if not exits:
            st["start_live_log"] += 1
            rows.append((SHAPES[0], "explained", path, s["line"],
                         "log has no jack-exit: the session was still live at the end"))
        elif s["line"] > last_exit:
            st["start_after_exit"] += 1
            rows.append((SHAPES[0], "explained", path, s["line"],
                         "started after the log's last jack-exit (line %d)" % last_exit))
        else:
            rows.append((SHAPES[0], "UNEXPLAINED", path, s["line"],
                         "spawn %s / %s has no end and the log had already exited"
                         % (s["spawn"], s["id"])))

    # --- shape 2 -----------------------------------------------------------------------------
    # An escalation is judged against the starts in ITS OWN log at the moment it fired; a start
    # that ends LATER is a slow child, not a dead one. A stalled planner line is judged forward,
    # by whether the same turn then resolved the frontier (declined, or escalated).
    for esc in escalates:
        st["escalations"] += 1
        live = [s for s in starts if s["line"] < esc["line"]
                and s["spawn"] not in ended_spawn and s["id"] not in ended_id]
        if not live:
            st["escalation_children_accounted"] += 1
            rows.append((SHAPES[1], "explained", path, esc["line"],
                         "every child of this log already had an end by this point"))
            continue
        later = [s for s in live if any(e["line"] > esc["line"]
                                        and (e["spawn"] == s["spawn"] or e["id"] == s["id"])
                                        for e in ends)]
        if later:
            st["escalation_slow_child"] += 1
            rows.append((SHAPES[1], "explained", path, esc["line"],
                         "%d child(ren) still running, ended later — slow, not dead" % len(later)))
        else:
            rows.append((SHAPES[1], "UNEXPLAINED", path, esc["line"],
                         "%d child(ren) with no end at all: %s"
                         % (len(live), ", ".join(s["id"] for s in live[:MAX_EXAMPLES]))))

    for pl in planns:
        if pl["stalled"] == 0:
            # False positive (a): the ordinary no-frontier state. Counted, never an incident.
            st["planner_no_frontier"] += 1
            continue
        st["planner_stalled"] += 1
        done = next((d for d in declines if d["line"] > pl["line"]), None)
        esc = next((e for e in escalates if e["line"] > pl["line"]), None)
        if done and (esc is None or done["line"] < esc["line"]):
            st["stall_declined"] += 1
            rows.append((SHAPES[1], "explained", path, pl["line"],
                         "turn declined the plan at line %d (serial chain, left to the main "
                         "thread)" % done["line"]))
        elif esc:
            st["stall_escalated"] += 1
            rows.append((SHAPES[1], "explained", path, pl["line"],
                         "turn escalated at line %d (designed response)" % esc["line"]))
        elif not exits:
            st["stall_live_log"] += 1
            rows.append((SHAPES[1], "explained", path, pl["line"],
                         "stalled=%d, log still live with no resolution yet" % pl["stalled"]))
        else:
            prior_cite = max((c["line"] for c in cites if c["line"] < pl["line"]), default=0)
            prior_esc = max((e["line"] for e in escalates if e["line"] < pl["line"]), default=0)
            if prior_esc:
                ladder = ("the ladder had ALREADY escalated at line %d, so `may_escalate` "
                          "refused a second time" % prior_esc)
            elif prior_cite:
                ladder = ("a citing re-plan went out at line %d, arming a ladder whose "
                          "escalation rung is turn- or frontier-guarded" % prior_cite)
            else:
                ladder = "no citing re-plan had armed the escalation rung"
            rows.append((SHAPES[1], "UNEXPLAINED", path, pl["line"],
                         "stalled=%d, unresolved at exit, %s — pre-#130 this is the wedged-child "
                         "shape (ready=0 stalls iff a `TodoWrite` row reads running with nothing "
                         "in flight, blocked from t0 by the claim `create_new` CAS)"
                         % (pl["stalled"], ladder)))

    # --- shape 3 -----------------------------------------------------------------------------
    for po in pools:
        st["pool_rounds"] += 1
        st["pool_new_format" if po["new_format"] else "pool_old_format"] += 1
        if po["lost"]:
            st["lease_lost"] += 1
            rows.append((SHAPES[2], "UNEXPLAINED", path, po["line"],
                         "a worker lost a lease it was executing under (lost=%d)" % po["lost"]))
        if po["swept"]:
            st["lease_swept"] += 1
            rows.append((SHAPES[2], "swept", path, po["line"],
                         "swept=%d expired lease(s): a reclaim, a loss only if the holder was "
                         "alive" % po["swept"]))
        if po["already"]:
            st["pool_refused"] += 1
            rows.append((SHAPES[2], "refused", path, po["line"],
                         "already_claimed=%d: every attempt refused, the row is another holder's"
                         % po["already"]))
        if po["swept"] and not po["claimed"]:
            st["pool_swept_and_nothing"] += 1
            rows.append((SHAPES[2], "refused", path, po["line"],
                         "swept then claimed nothing — the exact round #131 was added to expose"))

    st["lines"] = max((p["line"] for p in starts + ends + escalates + planns + declines
                       + pools + exits), default=0)
    return st, rows


def logs_in(dirs, since):
    """Every `jack-*.txt` under the dirs, oldest first, mtime-filtered by the window."""
    found = []
    for d in dirs:
        d = os.path.expanduser(d)
        if os.path.isfile(d):
            found.append(d)
            continue
        try:
            names = os.listdir(d)
        except OSError as exc:
            raise SystemExit("stall-incidents: cannot read %s (%s)" % (d, exc))
        for name in names:
            if name.startswith("jack-") and name.endswith(".txt"):
                found.append(os.path.join(d, name))
    cut = since.timestamp()
    return sorted({p for p in found if _mtime(p) >= cut}, key=_mtime)


def _mtime(path):
    try:
        return os.path.getmtime(path)
    except OSError:
        return 0.0


def collect(paths, since=None):
    totals = defaultdict(int)
    rows = []
    for path in paths:
        try:
            st, r = analyse(path, since=since)
        except OSError as exc:
            print("stall-incidents: skipping %s (%s)" % (path, exc), file=sys.stderr)
            continue
        for k, v in st.items():
            totals[k] += v
        rows.extend(r)
    totals["files"] = len(paths)
    return {"totals": totals, "rows": rows}


# ---------------------------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------------------------

def counts(a):
    t = a["totals"]
    return {SHAPES[0]: t.get("unpaired_starts", 0), SHAPES[1]: t.get("planner_stalled", 0),
            SHAPES[2]: t.get("lease_lost", 0)}


def unexplained(a):
    return [r for r in a["rows"] if r[1] == "UNEXPLAINED"]


def render(a, since):
    t = a["totals"]
    c = counts(a)
    un = unexplained(a)
    out = ["window: since %s" % since.isoformat(),
           "files=%d lines_with_signal=%d" % (t.get("files", 0), t.get("lines", 0)),
           "",
           "shape                                   incidents  unexplained"]
    for shape in SHAPES:
        n = sum(1 for r in a["rows"] if r[0] == shape and r[1] == "UNEXPLAINED")
        out.append("  %-38s %9d  %11d" % (shape, c[shape], n))
    out.append("  %-38s %9d  %11d"
               % ("TOTAL", sum(c.values()), len(un)))
    out.append("")
    out.append("supporting signal (not incidents):")
    out.append("  ordinary `ready=0 stalled=0` planner lines: %d"
               % t.get("planner_no_frontier", 0))
    out.append("  escalations=%d (children accounted=%d, slow-child=%d, stalled-line "
               "declined=%d escalated=%d)"
               % (t.get("escalations", 0), t.get("escalation_children_accounted", 0),
                  t.get("escalation_slow_child", 0), t.get("stall_declined", 0),
                  t.get("stall_escalated", 0)))
    out.append("  pool rounds=%d, of which new (#131) format=%d, old format=%d"
               % (t.get("pool_rounds", 0), t.get("pool_new_format", 0),
                  t.get("pool_old_format", 0)))
    if t.get("pool_rounds") and not t.get("pool_new_format"):
        out.append("  ! no round carries swept=/already_claimed=: this window predates the "
                   "#131 build, so shape 3 can only be read off lost=")
    out.append("  swept rounds=%d, all-refused rounds=%d, swept-then-nothing=%d"
               % (t.get("lease_swept", 0), t.get("pool_refused", 0),
                  t.get("pool_swept_and_nothing", 0)))
    out.append("  unpaired starts=%d of %d (live-log=%d, after-exit=%d)"
               % (t.get("unpaired_starts", 0), t.get("starts", 0),
                  t.get("start_live_log", 0), t.get("start_after_exit", 0)))
    out.append("")
    if un:
        out.append("UNEXPLAINED ROWS (file:line)")
        for shape, _v, path, line, detail in un[:200]:
            out.append("  [%s] %s:%s  %s" % (shape, os.path.basename(path), line, detail))
    else:
        out.append("UNEXPLAINED ROWS: none")
    out.append("")
    out.append("EXPLAINED ROWS (what made each zero, so it can be re-derived)")
    for shape in SHAPES:
        for _s, verdict, path, line, detail in [r for r in a["rows"]
                                                if r[0] == shape and r[1] != "UNEXPLAINED"]:
            out.append("  [%s] %s %s:%s  %s" % (shape, verdict, os.path.basename(path), line,
                                                detail))
    return "\n".join(out)


def summary(a, since):
    return {
        "since": since.isoformat(),
        "note": "counts, never a verdict: swept/refused rows need a human; see --help",
        "totals": dict(a["totals"]),
        "counts": counts(a),
        "unexplained": len(unexplained(a)),
        "rows": [{"shape": s, "verdict": v, "path": p, "line": l, "evidence": d}
                 for s, v, p, l, d in a["rows"]],
    }


# ---------------------------------------------------------------------------------------------
# Self-test — every allow has a deny control beside it
# ---------------------------------------------------------------------------------------------

T = "2026-12-11T10:00:%02d.000Z [DEBUG] [ #%d ]"

FIX_FP = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] tool-call name=Bash call_id=c1 outcome=ok agent=main \
command=grep -rn 'lost-lease\\|reclaim' crates/ && echo swept=1
2026-12-11T10:00:02.000Z [DEBUG] [#2] tool-call name=Bash call_id=c2 outcome=ok agent=main \
command=grep -n 'jack-planner: inference trigger=arrival ready=0 stalled=3' x
"""

FIX_NO_FRONTIER = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-planner: inference trigger=arrival ready=0 stalled=0
"""

FIX_STALL_DECLINED = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-planner: inference trigger=blocked ready=0 stalled=1
2026-12-11T10:00:05.000Z [DEBUG] [#2] jack-planner: decomposition of 3 node(s) is a serial chain - \
leaving it to the main thread
"""

FIX_STALL_OPEN = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-planner: inference trigger=blocked ready=0 stalled=1
2026-12-11T10:00:09.000Z [DEBUG] [#2] jack-exit: stage=signal-join ms=0
"""

# The same open stall, but behind an escalation that already happened: the rung that would have
# resolved it is `may_escalate`-refused, which the unexplained detail must say rather than leave
# a reader to re-derive it.
FIX_STALL_AFTER_ESCALATION = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-subtask-escalate: turns=9 failed=1
2026-12-11T10:00:02.000Z [DEBUG] [#2] jack-planner: inference trigger=blocked ready=0 stalled=1
2026-12-11T10:00:09.000Z [DEBUG] [#3] jack-exit: stage=signal-join ms=0
"""

FIX_START_PAIRED = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] subagent-bg-start spawn_id=s1 label="graph subtask \
todo-a-0" kind=subagent agent_type=general-purpose adopted
2026-12-11T10:00:05.000Z [DEBUG] [#2] subagent-bg-end spawn_id=s1 label="graph subtask \
todo-a-0" kind=subagent agent_type=general-purpose outcome=ok cancelled=false report_chars=9
2026-12-11T10:00:09.000Z [DEBUG] [#3] jack-exit: stage=signal-join ms=0
"""

FIX_START_ORPHAN = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] subagent-bg-start spawn_id=s1 label="graph subtask \
todo-a-0" kind=subagent agent_type=general-purpose adopted
2026-12-11T10:00:09.000Z [DEBUG] [#2] jack-exit: stage=signal-join ms=0
"""

FIX_START_LIVE = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] subagent-bg-start spawn_id=s1 label="graph subtask \
todo-a-0" kind=subagent agent_type=general-purpose adopted
"""

FIX_ESCALATE_SLOW = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] subagent-bg-start spawn_id=s1 label="graph subtask \
todo-a-0" kind=subagent agent_type=general-purpose adopted
2026-12-11T10:00:02.000Z [DEBUG] [#2] jack-subtask-escalate: turns=9 failed=1
2026-12-11T10:00:40.000Z [DEBUG] [#3] subagent-end agent=subagent-1 label="graph subtask \
todo-a-0" pass=first outcome=EndTurn rounds=8 report_chars=12
"""

FIX_POOL_LOST = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-worker-pool: claimed=2 done=1 retried=0 exhausted=0 \
lost=1 swept=0 already_claimed=0 pending=0 max_width=2
"""

FIX_POOL_REFUSED = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-worker-pool: claimed=0 done=0 retried=0 exhausted=0 \
lost=0 swept=0 already_claimed=1 pending=1 max_width=0
"""

FIX_POOL_SWEPT_NOTHING = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-worker-pool: claimed=0 done=0 retried=0 exhausted=0 \
lost=0 swept=1 already_claimed=0 pending=0 max_width=0
"""

FIX_POOL_OLD = """\
2026-12-11T10:00:01.000Z [DEBUG] [#1] jack-worker-pool: claimed=1 done=1 retried=0 exhausted=0 \
lost=0 max_width=1
"""


def _self_test():
    import tempfile

    ok = 0

    def check(label, got, want):
        nonlocal ok
        if got == want:
            ok += 1
            print("  ok:   %s" % label)
        else:
            print("  FAIL: %s — got %r, want %r" % (label, got, want), file=sys.stderr)
            raise SystemExit(1)

    tmp = tempfile.mkdtemp(prefix="stall-incidents-selftest.")

    def run(body):
        path = os.path.join(tmp, "jack-%d.txt" % ok)
        with open(path, "w") as fh:
            fh.write(body)
        return analyse(path)

    # 1. THE guarded false positives.
    st, rows = run(FIX_FP)
    check("a reclaim/lost-lease/swept= inside command= is not a pool round", st["pool_rounds"], 0)
    check("and raises no incident", len(unexplained({"rows": rows})), 0)
    check("a whole planner line inside command= is not a planner line", st["planner_stalled"], 0)
    # ...deny controls: the real lines DO fire.
    st, _ = run(FIX_NO_FRONTIER)
    check("a real ready=0 stalled=0 line is a planner line", st["planner_no_frontier"], 1)
    check("and is not a stalled incident", st["planner_stalled"], 0)
    st, _ = run(FIX_POOL_OLD)
    check("a real pool line is a pool round", st["pool_rounds"], 1)
    check("an old-format round is recognised as old", st["pool_old_format"], 1)

    # 2. Shape 2: resolution explains, its absence does not.
    st, rows = run(FIX_STALL_DECLINED)
    check("a stalled line the turn declines is explained", len(unexplained({"rows": rows})), 0)
    check("and is still counted as an incident to explain", st["planner_stalled"], 1)
    st, rows = run(FIX_STALL_OPEN)
    check("a stalled line that never resolves before exit is UNEXPLAINED",
          len(unexplained({"rows": rows})), 1)
    check("the unexplained row names the missing ladder",
          "no citing re-plan" in unexplained({"rows": rows})[0][4], True)
    # ...and the deny control: a stall behind an escalation names `may_escalate`, not the void.
    st, rows = run(FIX_STALL_AFTER_ESCALATION)
    check("a stall after an escalation is still UNEXPLAINED",
          len(unexplained({"rows": rows})), 1)
    check("...and its detail blames the ladder, not the absence of one",
          "ALREADY escalated" in unexplained({"rows": rows})[0][4], True)
    st, rows = run(FIX_ESCALATE_SLOW)
    check("an escalation on a slow child that ends later is explained",
          len(unexplained({"rows": rows})), 0)

    # 3. Shape 1: pairing, and the live-log cage.
    st, rows = run(FIX_START_PAIRED)
    check("a start with its bg-end is paired", st["unpaired_starts"], 0)
    st, rows = run(FIX_START_ORPHAN)
    check("an orphan start before an exit is UNEXPLAINED", st["unpaired_starts"], 1)
    check("...and reported as unexplained", len(unexplained({"rows": rows})), 1)
    st, rows = run(FIX_START_LIVE)
    check("an orphan start in a live log is explained", st["start_live_log"], 1)
    check("...and not reported", len(unexplained({"rows": rows})), 0)

    # 4. Shape 3 counters, including that absent is not zero.
    st, rows = run(FIX_POOL_LOST)
    check("lost>0 is an unexplained shape-3 incident", len(unexplained({"rows": rows})), 1)
    st, rows = run(FIX_POOL_REFUSED)
    check("already_claimed>0 is reported as a refusal", st["pool_refused"], 1)
    check("but is not unexplained on its own", len(unexplained({"rows": rows})), 0)
    st, _ = run(FIX_POOL_SWEPT_NOTHING)
    check("a swept-then-nothing round is recognised", st["pool_swept_and_nothing"], 1)
    st, _ = run(FIX_POOL_OLD)
    check("an old-format line yields no swept/claimed keys", st["lease_swept"], 0)

    # 5. --since filters; without it the same event is kept.
    path = os.path.join(tmp, "jack-since.txt")
    with open(path, "w") as fh:
        fh.write(FIX_POOL_LOST)
    cut = parse_when("2026-12-11T10:00:02Z")
    check("--since past the event drops it", analyse(path, since=cut)[0]["pool_rounds"], 0)
    check("unfiltered, it is kept", analyse(path)[0]["pool_rounds"], 1)
    check("a relative --since parses", isinstance(parse_when("-48h"), datetime.datetime), True)
    try:
        parse_when("nope")
        check("a bad --since exits", False, True)
    except SystemExit:
        check("a bad --since exits", True, True)

    # 6. The JSON summary is well formed and the totals agree with the rows.
    agg = collect([os.path.join(tmp, n) for n in os.listdir(tmp)])
    doc = summary(agg, parse_when("-48h"))
    json.loads(json.dumps(doc))
    check("the summary carries counts and the unexplained total",
          set(doc) >= {"counts", "unexplained", "rows"}, True)
    check("the unexplained total equals the unexplained rows",
          doc["unexplained"], sum(1 for r in doc["rows"] if r["verdict"] == "UNEXPLAINED"))
    check("each of the three shapes is reported", set(doc["counts"]) == set(SHAPES), True)


# ---------------------------------------------------------------------------------------------

def main(argv):
    ap = argparse.ArgumentParser(
        description="Count #120 criterion 2 stall incidents over a debug-log window.")
    ap.add_argument("logdir", nargs="*", default=None,
                    help="log dir or file(s); default %s" % DEFAULT_LOGDIR)
    ap.add_argument("--since", default=DEFAULT_WINDOW,
                    help="window start: ISO-8601 UTC or -<n>[smhd] (default %s)" % DEFAULT_WINDOW)
    ap.add_argument("--json", metavar="PATH", help="write the JSON summary here too")
    ap.add_argument("--no-fail", action="store_true", help="exit 0 even with unexplained rows")
    ap.add_argument("--self-test", action="store_true", help="prove the classifier both ways")
    a = ap.parse_args(argv)

    if a.self_test:
        _self_test()
        print("\nPASS")
        return 0

    since = parse_when(a.since)
    dirs = a.logdir or [DEFAULT_LOGDIR]
    agg = collect(logs_in(dirs, since), since=since)
    print(render(agg, since))
    if a.json:
        with open(a.json, "w") as fh:
            json.dump(summary(agg, since), fh, indent=1)
    n = len(unexplained(agg))
    if n and not a.no_fail:
        print("\nFAIL: %d unexplained incident(s)" % n, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
