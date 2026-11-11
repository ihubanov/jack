#!/usr/bin/env bash
# Fresh-node activation gate (#364 acceptance).
#
# THE BUG THIS ROW GRADES: a fresh SAGE home used only through short `jack` processes never reached
# app-v24 activation, because every short run's exit path stopped the node it had just started — so
# each run restarted the pending-plan climb from a few blocks and the chain never got there. The
# issue's own wording is "a fresh node used only via short `jack -p` turns"; the DEFECT however sits
# in `detach_on_exit()`, which is the SINGLE shared exit path (one `-p` turn, one `--invoke-tool`
# run, one refused subcommand that attached). This row drives that shared path directly with
# `--invoke-tool remember_fact` — no model gateway, no stub server — so the only thing under test is
# the node lifecycle, which is what #364 is about.
#
# Three things are measured, each from the NODE'S OWN state (its sentinel + `GET /ready` +
# `GET /status`), never from a wall clock:
#
#   A HOLD        after a short run exits while the node still says it is waiting for app-v24, the
#                 sentinel must still name the SAME live pid — the node outlived its last attacher.
#   B ACTIVATION  the node's own verdict must become `vendored_agent.state == "ready"` with a
#                 non-zero `latest_block_height`, and a fact COMMITTED after that must NOT be refused
#                 by the first-time-setup grace, and must come back from a recall in a separate
#                 process. The row runs the node with the memory gate PINNED OFF (`run_jack`): this
#                 gate grades the node lifecycle and the store, not SAGE's managed judge. With the
#                 gate at its default ON and no managed Ollama on a CI runner, the node's judge is
#                 UNAVAILABLE and every write stays `proposed` (`committed: 0, held: 1` — jobs
#                 176118/176905 and 177115 on the default branch), so "committed >= 1" would be
#                 unsatisfiable on this host and the red would grade the runner's missing model,
#                 not #364. A `proposed` TURN-END is a snapshot, not a verdict: the write's
#                 read-back is one shot (`crates/jack-sage/src/wire.rs` `commit_staged`) while the
#                 node's own auto-voter ticks every 2 s (`crates/jack-cli/src/sage_node.rs`
#                 `detach_on_exit`), so it can see a row that is merely pre-vote (job 177248:
#                 `votes=(0,'')`, row age 2.4 s). The arm therefore settles a held turn-end against
#                 the node's OWN evidence — its `/v1/dashboard/health` gate report (did the pin
#                 take: is there a gate at all?) and a bounded poll of the COMMITTED recall lane —
#                 and only a row that never settles is red. Held-row markers are excluded from that
#                 poll, so a gate-active recall cannot satisfy it with a row awaiting review.
#                 `--invoke-tool-commit` is what makes the store a node write: without it
#                 `remember_fact` only stages on the exiting process's buffer (§13.8), so the recall
#                 half could never see it. The READ-BACK is a BOUNDED POLL to the recall verdict
#                 (#414), not a one-shot sample: the commit ACK is jack-layer but recall reads
#                 consensus-committed memory, so a record can lag by a block or two (#209's rule —
#                 a deadline, not a tick). It prints the time-to-surface, and a NEVER-STORED phrase
#                 is the negative control in the same window: without that control a phrase-present
#                 hit would prove nothing. An empty read-back prints the node's own evidence: the
#                 `/ready` voter block (does this node have the only thing that can make a memory
#                 `committed`), and the mirror row (status, age, FTS membership, validator votes).
#
# A run that never sees the waiting state (a chain that activated instantly) REFUSES rather than
# passing: the hold arm would be vacuous, and a vacuous green is worse than a refusal.
#
# This is deliberately NOT a wall-clock verdict. No line says "we waited N minutes". The failure
# word carries the node's last own state and height, because "it timed out" is not an observation.
# The read-back deadline (#414) only BOUNDS a poll — the verdict remains the record's presence, and
# the printed `surfaced after Ns` is a measurement of lag, never the verdict itself.
#
# The default --bound (1200s) sits inside `sage_node::SETUP_CAP_SECS` (1800s) on purpose: the hold is
# only armed while that window is open, so a bound at or past the cap would grade a lockout rather
# than an activation. The real climb is ~16 min, so 1200s leaves margin for a slow runner.
#
# Usage:
#   bash ops/fresh-node-activation-gate.sh --jack path/to/jack [--sage-bin path/to/sage-gui]
#        [--bound 1200] [--turns 3] [--turn-bound 120] [--recall-bound 60] [--keep]
#   bash ops/fresh-node-activation-gate.sh --self-test    # grades the grader; needs no jack, no node
#
# Entry points (tokens; the CI job greps these and nothing else):
#   PASS: fresh-node activation gate green — <summary>
#   FRESH-NODE: A HOLD ok — ...
#   FRESH-NODE: B ACTIVATION ok — ...
#   SELF-TEST ok — <n> checks graded ...        (--self-test only; never carries the PASS token)
# and on red, one of:
#   FRESH-NODE: A HOLD FAIL — <why, with the node's own last state>
#   FRESH-NODE: B ACTIVATION FAIL — <why, with the node's own last state>
#   FRESH-NODE: REFUSED — <why the row could not be measured here>
#   SELF-TEST FAIL — <n> of <m> check(s) failed
set -uo pipefail

PROG="fresh-node-activation-gate"
say() { printf '%s: %s\n' "$PROG" "$*" >&2; }
tok() { printf '%s\n' "$*" >&2; }
die() { tok "FRESH-NODE: $1 FAIL — $2"; exit "${3:-1}"; }
refuse() { tok "FRESH-NODE: REFUSED — $1"; exit 4; }

# --- node-state probe + classifiers (defined early so --self-test can grade them without a node) ---
# The node's OWN state: sentinel on disk, `GET /ready` (vendored_agent verdict) and `GET /status`
# (CometBFT height). Prints one JSON line; `sentinel:false` means unobservable, never "ready".
# A non-2xx answer with a JSON body IS the answer (#403): a pre-activation node says 503 +
# `{"vendored_agent":{"state":"waiting_for_app_v24"}}`, and only an unreadable body is unobservable.
# An explicit path argument exists only for --self-test; the run always uses $SENTINEL.
probe_node() {
    python3 - "${1:-${SENTINEL:-}}" <<'PY'
import json, os, sys, urllib.error, urllib.request
sent = sys.argv[1]
out = {"sentinel": False, "pid": None, "alive": False, "state": None,
       "required": None, "height": None, "attachers": None,
       "ready_status": None, "voter": None, "answered": False}
try:
    with open(sent) as fh:
        doc = json.load(fh)
except Exception:
    print(json.dumps(out)); raise SystemExit(0)

out["sentinel"] = True
pid = doc.get("pid")
out["pid"] = pid
if isinstance(pid, int):
    try:
        os.kill(pid, 0); out["alive"] = True
    except ProcessLookupError:
        out["alive"] = False
    except PermissionError:
        out["alive"] = True   # exists, just not ours to signal
att = doc.get("attachers")
out["attachers"] = len(att) if isinstance(att, list) else None

def get(url):
    try:
        with urllib.request.urlopen(url, timeout=2) as r:
            return json.loads(r.read().decode("utf-8", "replace"))
    except urllib.error.HTTPError as e:
        # #403: a non-2xx with a JSON body is still the node's ANSWER, not a probe failure.
        # A pre-activation node answers /ready 503 + JSON (sage_node.rs's own contract: "a 503
        # with a JSON body is still the node's answer"), and jack's http_get_json parses it
        # regardless of status. urlopen raises before the body is read, so the old code turned
        # "the node said waiting" into "unobservable" and refused on every host.
        try:
            return json.loads(e.read().decode("utf-8", "replace"))
        except Exception:
            return None
    except Exception:
        return None

addr = doc.get("addr")
body = get("http://%s/ready" % addr) if isinstance(addr, str) else None
out["answered"] = body is not None
if body is not None:
    v = body.get("vendored_agent") or {}
    out["required"] = v.get("required")
    out["state"] = v.get("state")
    out["ready_status"] = body.get("status")
    # #364: the node's OWN voter verdict. A memory leaves status='proposed' only when this
    # node's memory auto-voter casts a vote that reaches quorum; with no voter running every
    # submission strands at `proposed` and the recall's status='committed' filter hides it.
    # /ready reports this block on every pinned node (internal/metrics/health.go VoterStatus).
    # A body WITHOUT the block stays None — never "running", never "not running".
    vt = body.get("voter")
    if isinstance(vt, dict):
        out["voter"] = {k: vt.get(k) for k in (
            "checked", "running", "validator_id", "last_vote_unix",
            "pending_proposed", "oldest_proposed_age_seconds")}

port = (doc.get("ports") or {}).get("cmt_rpc")
status = get("http://127.0.0.1:%d/status" % port) if isinstance(port, int) else None
if status is not None:
    sync = ((status.get("result") or {}).get("sync_info") or {})
    h = sync.get("latest_block_height")
    try:
        out["height"] = int(h)
    except (TypeError, ValueError):
        pass
print(json.dumps(out))
PY
}

# Field out of a probe line; empty string when absent.
pfield() {
    python3 -c 'import json,sys; v=json.loads(sys.argv[1]).get(sys.argv[2]); print("" if v is None else v)' \
        "$1" "$2"
}

# The node's /ready `voter` block as one JSON object, or `absent` when the node did not report
# one. `absent` is not `running:false`: an old node that has no block says nothing about its voter.
voter_line() {
    python3 -c 'import json,sys; v=json.loads(sys.argv[1]).get("voter"); print("absent" if v is None else json.dumps(v, sort_keys=True))' \
        "$1"
}

# `waiting` covers both "waiting_for_app_v24" and "checking" (sage_node's own classification).
is_waiting() { case "${1:-}" in waiting_for_app_v24|checking) return 0 ;; *) return 1 ;; esac; }
is_ready()   { [ "${1:-}" = ready ]; }

# The B-arm store predicate over one `--invoke-tool` JSON object. Under the production config
# (`commit_on_remember: false`) the tool's `content` is rendered AT CALL TIME, so on the SUCCESS
# path it still reads "Staged, NOT YET STORED …" — the commit happens at the verified end of the
# turn and is reported ONLY in `turn_end`. The verdict is therefore the turn end's, never the
# note's: `status == ok` + `turn_end.status == ok` + `turn_end.committed >= 1`. Reading the note
# as a refusal is what made a committed store grade as a drop (133429 line 110 had
# `grace_refusal=True` and `committed: 1` on the same line). Kept as a function so `--self-test`
# can prove it REJECTS the vacuous shapes #364 is about — a stage that dies with its process
# (`committed: 0`) and the pre-deferral wire shape that carried no `turn_end` at all.
#
# A `held` turn-end is also non-zero here, but it is a SNAPSHOT of a one-shot read-back, not a
# final verdict: the node's auto-voter may not have ticked yet. `store_shape` classifies it, and
# the B arm settles it against the node's own gate report + a bounded committed-lane poll.
grade_store() {
    python3 - "$1" <<'PY'
import json, sys
raw = open(sys.argv[1]).read()
try:
    doc = json.loads(raw)
except Exception:
    print("  (tool output is not JSON, cannot be graded as a store)")
    raise SystemExit(1)
status = doc.get("status")
note = doc.get("content") or ""
end = doc.get("turn_end") or {}
committed = end.get("committed")
held = end.get("held")
held = held if isinstance(held, int) else 0
print("  store: status=%s call_note_staged=%s turn_end=%s note=%r"
      % (status, "NOT YET STORED" in note, end, note[:200]))
# #364/#494: a held row LANDED (the node's read-back saw it as `proposed`); a staged-only row
# died with its process. They are different outcomes and neither is a durable commit. Whether a
# held row is the gate's hold or the auto-voter's next tick is decided in the B arm from the
# NODE's own report — never assumed from the env Jack supplied.
if end.get("status") == "ok" and isinstance(committed, int) and committed == 0 and held > 0:
    print("  store: the write LANDED and the turn-end read-back saw it HELD (proposed, "
          "committed=0 held=%d) — a one-shot snapshot; the arm settles it on the node's own "
          "gate report and a bounded committed-lane poll; it is NOT a silent drop" % held)
ok = (status == "ok"
      and end.get("status") == "ok" and isinstance(committed, int) and committed >= 1)
raise SystemExit(0 if ok else 1)
PY
}

# Which store outcome one `--invoke-tool-commit` JSON carries:
#   committed    the turn-end read-back saw `committed` — the existing PASS shape
#   held         the read-back saw `proposed`; NOT yet a verdict (see the B arm)
#   staged-only  no durable record and no held row — the #364 stage-and-die shape
#   refused      the tool itself returned non-ok
#   unreadable   the file is not JSON
# Pure, so --self-test grades the classifier on the exact shapes the arm branches on.
store_shape() {
    python3 - "$1" <<'PY'
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
except Exception:
    print("unreadable"); raise SystemExit(0)
status = doc.get("status")
end = doc.get("turn_end") or {}
committed = end.get("committed")
held = end.get("held")
if status != "ok":
    print("refused")
elif end.get("status") == "ok" and isinstance(committed, int) and committed >= 1:
    print("committed")
elif isinstance(committed, int) and committed == 0 and isinstance(held, int) and held > 0:
    print("held")
else:
    print("staged-only")
PY
}

# The node's OWN memory-gate report (`GET /v1/dashboard/health` → `memory_gate`). This is the
# witness that the row's `JACK_SAGE_MEMORY_GATE=off` pin reached the node that BUILDS the gate
# (`crates/jack-cli/src/sage_node.rs` `spawn_command` → `apply_judge_env(gate_enabled())`, which
# removes `SAGE_LOCAL_JUDGE_MODEL`). It is never inferred from the env Jack supplied: a node that
# reports `enabled:true` under this row means the pin did not take, and a held row is then the
# gate's. The route is the dashboard SPA's: browser shape only, no agent identity (#447).
# Takes the SENTINEL path (an explicit one exists only for --self-test). Prints one JSON object;
# `answered:false` is "the node did not answer", never `enabled:false`.
gate_state() {
    python3 - "${1:-${SENTINEL:-}}" <<'PY'
import json, sys, urllib.request, urllib.error
try:
    with open(sys.argv[1]) as fh:
        doc = json.load(fh)
except Exception:
    doc = {}
addr = doc.get("addr")
out = {"answered": False, "enabled": None, "mode": None, "judges": None}
body = None
if isinstance(addr, str):
    url = "http://%s/v1/dashboard/health" % addr
    req = urllib.request.Request(url, headers={
        "Origin": "http://%s" % addr, "Sec-Fetch-Site": "same-origin"})
    try:
        with urllib.request.urlopen(req, timeout=2) as r:
            body = json.loads(r.read().decode("utf-8", "replace"))
    except urllib.error.HTTPError as e:
        try:
            body = json.loads(e.read().decode("utf-8", "replace"))
        except Exception:
            body = None
    except Exception:
        body = None
if isinstance(body, dict):
    out["answered"] = True
    mg = body.get("memory_gate")
    if isinstance(mg, dict):
        out["enabled"] = mg.get("enabled")
        out["mode"] = mg.get("mode")
        out["judges"] = mg.get("judges")
print(json.dumps(out))
PY
}

# Did the pin take, per the NODE's report: `off` (it built no gate), `on` (it built one, so a
# held row is the gate's and the pin failed), `unknown` (no readable report — says nothing).
gate_pin_verdict() {
    python3 - "$1" <<'PY'
import json, sys
try:
    g = json.loads(sys.argv[1])
except Exception:
    print("unknown"); raise SystemExit(0)
e = g.get("enabled")
print("on" if e is True else ("off" if e is False else "unknown"))
PY
}

# Grade one `--sage-recall --json` envelope against the exact phrase. `positive` exits 0 iff the
# node returned records AND the phrase appears in the rendered content (the read-back hit).
# `absent` exits 0 iff the phrase does NOT appear — the negative control's property, so a poll can
# never pass on a matcher that returns a record for any query. The hit test is on `content` (the
# shape pinned in `recall_json`), never a records array that does not exist. Kept as a function so
# `--self-test` can prove BOTH branches (a present hit, and the anti-mask absence).
recall_check() {
    python3 - "$1" "$2" "$3" <<'PY'
import json, sys
mode, path, phrase = sys.argv[1], sys.argv[2], sys.argv[3]
try:
    doc = json.load(open(path))
except Exception:
    print("  recall: (envelope is not JSON, cannot be graded)")
    raise SystemExit(1)
status = doc.get("status") or ""
content = doc.get("content") or ""
hit = phrase in content
# #364: the LANE is part of the evidence. `recall_json` reports `recall_mode` whenever the live
# envelope carried it, so printing it separates "the read ran the wrong lane" (semantic) from
# "the right lane found nothing" (keyword_only) — the two produce the identical `status=empty`.
print("  recall: status=%s lane=%s degraded=%s sentinel=%s phrase_present=%s"
      % (status, doc.get("recall_mode") or "-", doc.get("semantic_degraded"),
         doc.get("sentinel"), hit))
if mode == "positive":
    raise SystemExit(0 if (status == "records" and hit) else 1)
raise SystemExit(0 if not hit else 1)   # absent: the phrase must NOT appear
PY
}

# A recall hit on the COMMITTED lane only: the phrase must appear on a record line that positively
# carries the COMMITTED status token. A gate-active node's recall appends held rows to the same
# envelope, so the plain phrase test could go green on a row awaiting review — exactly what the
# settle poll must never count as a durable store.
#
# #499: the guard keys on the renderer's stable status token, never on the sentence in front of it.
# It used to look for the literal `[HELD FOR REVIEW`, which coupled this gate to user-facing
# English: rewording the row — a thing a user-facing surface is entitled to do at any time — would
# have flipped every held row to "committed" here, silently, with nothing to notice it by.
#
# The test is POSITIVE on purpose. A held-only marker would fail open: a row with no marker is
# indistinguishable from a committed row, so dropping the marker would make a held row count as a
# durable store. Requiring the committed token means a row that carries no token is unproven, and
# unproven is never a durable store. The Rust test `the_held_marker_is_a_pinned_wire_token` pins
# these literals; the self-test below proves both directions — a reworded sentence keeps the
# verdict, and a missing token REDs.
recall_committed() {
    python3 - "$1" "$2" <<'PY'
import json, sys
# Kept as literals, deliberately NOT read from the Rust source: this script runs against a jack
# binary that may be older or newer than the tree it sits in, so it must carry the contract it
# expects. A drift from the pinned literals is what the self-test's arms are for.
COMMITTED_TOKEN = "[[SAGE:STATUS:committed]]"
path, phrase = sys.argv[1], sys.argv[2]
try:
    doc = json.load(open(path))
except Exception:
    print("  recall: (envelope is not JSON, cannot be graded)")
    raise SystemExit(1)
status = doc.get("status") or ""
content = doc.get("content") or ""
hit = any(phrase in line and COMMITTED_TOKEN in line
          for line in content.splitlines())
print("  recall: committed-lane status=%s phrase_on_committed_row=%s" % (status, hit))
raise SystemExit(0 if (status == "records" and hit) else 1)
PY
}

# The node's OWN mirror, read read-only when the read-back times out (#364). An empty recall has
# three shapes and the envelope alone cannot tell them apart: the record is absent from the
# mirror, present but missing from `memories_fts`, or present in both and filtered by the node's
# recall gates. This prints which. Measurement only — it never decides a verdict.
probe_sage_db() {
    local db="$SAGE_HOME/data/sage.db"
    if [ ! -f "$db" ]; then
        printf '  node.db: no SQLite mirror at %s (nothing to inspect)\n' "$db" >&2
        return 0
    fi
    python3 - "$db" "$PHRASE" <<'PY' >&2
import sqlite3, sys
db, phrase = sys.argv[1], sys.argv[2]
try:
    con = sqlite3.connect("file:%s?mode=ro" % db, uri=True, timeout=5)
except Exception as exc:
    print("  node.db: cannot open read-only: %s" % exc)
    raise SystemExit(0)
def one(sql, args=()):
    try:
        return con.execute(sql, args).fetchone()
    except Exception as exc:
        return ("ERR", str(exc))
total = one("SELECT count(*) FROM memories")
fts = one("SELECT count(*) FROM memories_fts")
row = one("SELECT memory_id, status, domain_tag, provider, confidence_score, memory_type, "
          "COALESCE(embedding_provider, ''), created_at, substr(content, 1, 100) "
          "FROM memories WHERE content LIKE ?", ("%" + phrase + "%",))
indexed = one("SELECT count(*) FROM memories_fts WHERE content LIKE ?", ("%" + phrase + "%",))
print("  node.db: memories=%s memories_fts=%s" % (total, fts))
print("  node.db: row=%s" % (row,))
print("  node.db: fts_rows_matching_phrase=%s" % (indexed,))
# #364: the recall filters `status='committed'` in SQL, so a row that is PRESENT and INDEXED but
# still `proposed` returns zero records without any text matching ever running. How long it has
# been proposed, and whether ANY validator vote exists for it, is what separates "the voter never
# ran" (no rows) from "the voter voted but quorum never applied it" (a row, status still proposed).
def age_seconds(created_at):
    try:
        from datetime import datetime, timezone
        s = str(created_at).replace("Z", "+00:00")
        t = datetime.fromisoformat(s)
        if t.tzinfo is None:
            t = t.replace(tzinfo=timezone.utc)
        return round((datetime.now(timezone.utc) - t).total_seconds(), 1)
    except Exception:
        return "?"
if isinstance(row, tuple) and len(row) > 1:
    mid = row[0]
    print("  node.db: row_age_since_created=%ss" % age_seconds(row[7]))
    votes = one("SELECT count(*), COALESCE(group_concat(validator_id || ':' || decision), '') "
                "FROM validation_votes WHERE memory_id = ?", (mid,))
    print("  node.db: votes=%s" % (votes,))
PY
}

# The node's own consensus identity vs the validator set it bootstrapped with (#364). A vote signed
# by a key that is not in the genesis set carries ZERO weight, so quorum can never be reached and
# the memory strands at `proposed` — which the DB alone cannot distinguish from "no vote was cast".
# Both halves are plain files under SAGE_HOME. Read-only; prints `absent` when a file is not there.
probe_node_identity() {
    python3 - "${SAGE_HOME:-}" <<'PY' >&2
import base64, json, os, sys
home = (sys.argv[1] or "").rstrip("/")
print("  node.id: home=%s" % (home or "?"))
def find(name, maxdepth=3):
    for d, dirs, files in os.walk(home):
        depth = d[len(home):].count(os.sep)
        if depth >= maxdepth:
            dirs[:] = []
        if name in files:
            return os.path.join(d, name)
    return None
for name in ("priv_validator_key.json", "genesis.json"):
    path = find(name) if home else None
    if not path:
        print("  node.id: %s absent under home" % name)
        continue
    try:
        doc = json.load(open(path))
    except Exception as exc:
        print("  node.id: %s unreadable: %s" % (name, exc))
        continue
    if name == "priv_validator_key.json":
        try:
            raw = base64.b64decode(((doc.get("priv_key") or {}).get("value") or ""))
            print("  node.id: consensus_signer=%s (path %s, %d bytes)" % (raw[32:64].hex(), path, len(raw)))
        except Exception as exc:
            print("  node.id: priv_validator_key unparsable: %s" % exc)
    else:
        vals = []
        for v in (doc.get("validators") or []):
            try:
                hexid = base64.b64decode(((v.get("pub_key") or {}).get("value") or "")).hex()
            except Exception:
                hexid = "?"
            vals.append({"id": hexid, "power": v.get("power"), "name": v.get("name")})
        print("  node.id: genesis_validators=%s" % json.dumps(vals, sort_keys=True))
PY
}

# --- self-test: grades the GRADER, and never prints the activation PASS token ---------------
# Promotion precondition for removing `allow_failure:` on the CI row. This mode feeds the probe and
# the classifiers SYNTHETIC node state and prints EVERY parsed field it graded, so a reader can see
# which arm produced each verdict. It deliberately never emits the activation PASS token: a self-test
# that printed the green token could let the row go green without measuring a node. The one network
# use is a loopback HTTP server, so the probe's real /ready + /status fetch path is exercised as-is.
self_test() {
    local fails=0 total=0
    local st; st="$(mktemp -d "${TMPDIR:-/tmp}/fresh-node-selftest.XXXXXX")" || { say "SELF-TEST FAIL — cannot create scratch dir"; return 1; }
    local fake_pid="" FAKE_PORT="" p="" h=""

    selftest_cleanup() {
        [ -n "$fake_pid" ] && kill "$fake_pid" 2>/dev/null
        rm -rf "$st"
    }

    # expect <label> <actual> <want>
    expect() {
        total=$((total + 1))
        if [ "$2" = "$3" ]; then
            say "  self-test ok   $1 = $2"
        else
            say "  self-test FAIL $1 = '$2' (want '$3')"
            fails=$((fails + 1))
        fi
    }
    yn() { if "$@" >/dev/null 2>&1; then printf 'yes'; else printf 'no'; fi; }

    # start_fake <ready-json> <status-json> [ready-code] — a loopback server so the probe's HTTP
    # path is real. The optional third argument sets /ready's HTTP status (default 200), so the
    # pre-activation 503 shape is exercised as the node actually sends it (#403).
    start_fake() {
        printf '%s' "$1" > "$st/fake-ready.json"
        printf '%s' "$2" > "$st/fake-status.json"
        printf '%s' "${3:-200}" > "$st/fake-code"
        cat > "$st/fake_node.py" <<'PY'
import sys, http.server
ready = open(sys.argv[1]).read(); stat = open(sys.argv[2]).read()
code = int(open(sys.argv[3]).read().strip())
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = ready if self.path == "/ready" else (stat if self.path == "/status" else "{}")
        b = body.encode()
        self.send_response(code if self.path == "/ready" else 200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b))); self.end_headers(); self.wfile.write(b)
    def log_message(self, *a): pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
sys.stdout.write(str(srv.server_address[1]) + "\n"); sys.stdout.flush()
srv.serve_forever()
PY
        : > "$st/port"
        python3 "$st/fake_node.py" "$st/fake-ready.json" "$st/fake-status.json" "$st/fake-code" \
            > "$st/port" 2>"$st/port.err" &
        fake_pid=$!
        local n=0
        while [ ! -s "$st/port" ] && [ "$n" -lt 50 ]; do n=$((n + 1)); sleep 0.1; done
        FAKE_PORT="$(head -n1 "$st/port" 2>/dev/null)"
    }
    stop_fake() { [ -n "$fake_pid" ] && kill "$fake_pid" 2>/dev/null; fake_pid=""; }

    # 1. no sentinel at all.
    p="$(probe_node "$st/absent.json")"
    say "  probe[absent] sentinel-shape: $p"
    expect "absent sentinel -> sentinel" "$(pfield "$p" sentinel)" "False"

    # 2. malformed sentinel.
    printf 'not json' > "$st/bad.json"
    p="$(probe_node "$st/bad.json")"
    say "  probe[malformed] sentinel-shape: $p"
    expect "malformed sentinel -> sentinel" "$(pfield "$p" sentinel)" "False"

    # 3. sentinel naming a DEAD pid.
    printf '{"pid":999999,"attachers":[]}' > "$st/dead.json"
    p="$(probe_node "$st/dead.json")"
    say "  probe[dead-pid] sentinel-shape: $p"
    expect "dead pid -> sentinel"  "$(pfield "$p" sentinel)"  "True"
    expect "dead pid -> alive"     "$(pfield "$p" alive)"     "False"
    expect "dead pid -> attachers" "$(pfield "$p" attachers)" "0"

    # 4. live pid + attachers (this shell is alive).
    printf '{"pid":%d,"attachers":["a","b"]}' "$$" > "$st/live.json"
    p="$(probe_node "$st/live.json")"
    say "  probe[live-pid] sentinel-shape: $p"
    expect "live pid -> alive"     "$(pfield "$p" alive)"     "True"
    expect "live pid -> attachers" "$(pfield "$p" attachers)" "2"

    # 5. /ready=ready + /status height 42, through a real loopback HTTP fetch.
    start_fake '{"vendored_agent":{"required":"app-v24","state":"ready"}}' \
               '{"result":{"sync_info":{"latest_block_height":"42"}}}'
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/ready.json"
    p="$(probe_node "$st/ready.json")"
    say "  probe[ready@42] parsed: $p"
    expect "ready -> /ready.required" "$(pfield "$p" required)" "app-v24"
    expect "ready -> /ready.state"    "$(pfield "$p" state)"    "ready"
    expect "ready -> /status.height"  "$(pfield "$p" height)"   "42"
    h="$(pfield "$p" height)"
    say "  height-compare: height=$h -> guarded=yes >0=$([ "$h" -gt 0 ] && echo yes || echo no)"
    expect "height 42 -> >0"              "$([ -n "$h" ] && [ "$h" -gt 0 ] && echo yes || echo no)" "yes"
    expect "state ready -> is_ready"      "$(yn is_ready ready)"      "yes"
    expect "state ready -> is_waiting"    "$(yn is_waiting ready)"    "no"

    # 6. pre-activation state + height 0.
    stop_fake
    start_fake '{"vendored_agent":{"required":"app-v24","state":"waiting_for_app_v24"}}' \
               '{"result":{"sync_info":{"latest_block_height":"0"}}}'
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/waiting.json"
    p="$(probe_node "$st/waiting.json")"
    say "  probe[waiting@0] parsed: $p"
    expect "waiting -> /ready.state"   "$(pfield "$p" state)"  "waiting_for_app_v24"
    expect "waiting -> /status.height" "$(pfield "$p" height)" "0"
    h="$(pfield "$p" height)"
    say "  height-compare: height=$h -> guarded=yes >0=$([ "$h" -gt 0 ] && echo yes || echo no)"
    expect "height 0 -> >0"                  "$([ -n "$h" ] && [ "$h" -gt 0 ] && echo yes || echo no)" "no"
    expect "is_waiting(waiting_for_app_v24)" "$(yn is_waiting waiting_for_app_v24)" "yes"
    expect "is_waiting(checking)"            "$(yn is_waiting checking)"            "yes"
    expect "state waiting -> is_ready"       "$(yn is_ready waiting_for_app_v24)" "no"

    # 7. /status carries a non-numeric height -> treated as absent, never as 0.
    stop_fake
    start_fake '{"vendored_agent":{"required":"app-v24","state":"ready"}}' \
               '{"result":{"sync_info":{"latest_block_height":"abc"}}}'
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/badheight.json"
    p="$(probe_node "$st/badheight.json")"
    say "  probe[ready@abc] parsed: $p"
    expect "non-numeric height -> height" "$(pfield "$p" height)" ""

    # 8. #403 — a pre-activation node's 503 + JSON body IS the answer. Before this arm existed the
    # probe accepted only 2xx, so `state` was permanently empty and the hold arm refused on every
    # host. This arm fails against the old 2xx-only probe and passes only when the body is parsed.
    stop_fake
    start_fake '{"vendored_agent":{"required":"app-v24","state":"waiting_for_app_v24"}}' \
               '{"result":{"sync_info":{"latest_block_height":"0"}}}' 503
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/waiting503.json"
    p="$(probe_node "$st/waiting503.json")"
    say "  probe[waiting@503] parsed: $p"
    expect "503+JSON -> /ready.state"     "$(pfield "$p" state)"    "waiting_for_app_v24"
    expect "503+JSON -> /ready.required"  "$(pfield "$p" required)" "app-v24"
    expect "503+JSON -> is_waiting"       "$(yn is_waiting "$(pfield "$p" state)")" "yes"

    # 9. ... but the control survives: a 503 whose body is NOT JSON (a proxy's HTML error page) is
    # still unobservable. Without this arm the fix would turn any 503 into "the node is waiting",
    # which would certify the hold arm on evidence the node never gave.
    stop_fake
    start_fake '<html><body>upstream connect error</body></html>' \
               '{"result":{"sync_info":{"latest_block_height":"0"}}}' 503
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/html503.json"
    p="$(probe_node "$st/html503.json")"
    say "  probe[html@503] parsed: $p"
    expect "503+non-JSON -> /ready.state" "none:$(pfield "$p" state)" "none:"
    expect "503+non-JSON -> is_waiting"   "$(yn is_waiting "$(pfield "$p" state)")" "no"

    # 9b. #364 — the node's /ready `voter` block is carried through the probe, and its ABSENCE
    #     reads as `absent`, never as "off": an old node that never reported a voter says nothing
    #     about one. Both branches are graded so the timeout line can be trusted either way.
    stop_fake
    start_fake '{"status":"ready","vendored_agent":{"required":"app-v24","state":"ready"},"voter":{"checked":true,"running":true,"validator_id":"ab12cd34","last_vote_unix":0,"pending_proposed":1,"oldest_proposed_age_seconds":61.2}}' \
               '{"result":{"sync_info":{"latest_block_height":"207"}}}'
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/voter.json"
    p="$(probe_node "$st/voter.json")"
    say "  probe[ready+voter] parsed: $p"
    expect "voter block -> ready_status"     "$(pfield "$p" ready_status)" "ready"
    expect "voter block -> running"          "$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["voter"]["running"])' "$p" 2>/dev/null)" "True"
    expect "voter block -> pending_proposed" "$(python3 -c 'import json,sys;print(json.loads(sys.argv[1])["voter"]["pending_proposed"])' "$p" 2>/dev/null)" "1"
    expect "voter block -> voter_line has it" "$(voter_line "$p" | grep -c 'last_vote_unix' || true)" "1"
    stop_fake
    start_fake '{"status":"ready","vendored_agent":{"required":"app-v24","state":"ready"}}' \
               '{"result":{"sync_info":{"latest_block_height":"207"}}}'
    printf '{"pid":%d,"addr":"127.0.0.1:%s","ports":{"cmt_rpc":%s},"attachers":[]}' \
        "$$" "$FAKE_PORT" "${FAKE_PORT:-0}" > "$st/novoter.json"
    p="$(probe_node "$st/novoter.json")"
    say "  probe[ready, no voter block] parsed: $p"
    expect "no voter block -> voter is None" "$(pfield "$p" voter)" ""
    expect "no voter block -> voter_line"    "$(voter_line "$p")" "absent"

    # 9c. #364 — the DB probe names the facts that separate the empty-recall shapes: the row's
    #     STATUS, its age, whether the phrase is in memories_fts, and whether any validator VOTE
    #     exists. A row that is present and indexed but `proposed` is excluded by the recall's
    #     `status='committed'` filter before any text matching runs; a vote row with the status
    #     still `proposed` is the different shape "voted but never applied". Both graded here.
    stop_fake
    mkdir -p "$st/dbhome/data"
    python3 - "$st/dbhome/data/sage.db" <<'PY'
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
con.executescript("""
CREATE TABLE memories (memory_id TEXT PRIMARY KEY, status TEXT, domain_tag TEXT, provider TEXT,
  confidence_score REAL, memory_type TEXT, embedding_provider TEXT, created_at TEXT, content TEXT);
CREATE VIRTUAL TABLE memories_fts USING fts5(memory_id UNINDEXED, content, domain_tag UNINDEXED);
CREATE TABLE validation_votes (memory_id TEXT, validator_id TEXT, decision TEXT);
""")
con.execute("INSERT INTO memories VALUES ('m-1','proposed','d','beast-sage',0.8,'fact','hash',"
            "strftime('%Y-%m-%dT%H:%M:%fZ','now','-61 seconds'),'SELF-TEST-PHRASE-XYZ body')")
con.execute("INSERT INTO memories_fts VALUES ('m-1','SELF-TEST-PHRASE-XYZ body','d')")
con.commit()
PY
    local saved_phrase="$PHRASE" saved_home="${SAGE_HOME:-}"
    PHRASE="SELF-TEST-PHRASE-XYZ"; SAGE_HOME="$st/dbhome"
    local dbout; dbout="$(probe_sage_db 2>&1)"
    say "  db-probe: $(printf '%s' "$dbout" | tr '\n' ' ')"
    expect "db probe -> row status proposed" "$(printf '%s' "$dbout" | grep -c "'proposed'" || true)" "1"
    expect "db probe -> phrase in FTS"       "$(printf '%s' "$dbout" | grep -c 'fts_rows_matching_phrase=(1,)' || true)" "1"
    expect "db probe -> age is reported"     "$(printf '%s' "$dbout" | grep -c 'row_age_since_created=' || true)" "1"
    expect "db probe -> no votes yet"        "$(printf '%s' "$dbout" | grep -c 'votes=(0, ' || true)" "1"
    python3 - "$st/dbhome/data/sage.db" <<'PY'
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
con.execute("INSERT INTO validation_votes VALUES ('m-1','ab12cd34','accept')")
con.commit()
PY
    dbout="$(probe_sage_db 2>&1)"
    expect "db probe -> a vote is named"     "$(printf '%s' "$dbout" | grep -c 'votes=(1, .ab12cd34:accept' || true)" "1"
    expect "db probe -> still proposed"      "$(printf '%s' "$dbout" | grep -c "'proposed'" || true)" "1"
    PHRASE="$saved_phrase"; SAGE_HOME="$saved_home"

    # 10. the B-arm store predicate grades the TURN END, never the call-time note. The live success
    #    line (trace 133429 line 110) carries "Staged, NOT YET STORED" in `content` AND
    #    `turn_end.committed: 1` — grading the note read a committed store as a drop. Both a pass
    #    and a fail are proven here so the corrected grader is never seen only green.
    printf '%s' '{"tool":"remember_fact","status":"ok","content":"staged","data":{},"turn_end":{"status":"ok","committed":0}}' > "$st/store-staged.json"
    expect "staged-only store (committed 0) -> grade_store"        "$(yn grade_store "$st/store-staged.json")" "no"
    # #364/#494: a held write is a LANDED record, not a dropped stage — but this row pins the
    # memory gate OFF, so a held result must still be graded RED. The arm exists so a refactor
    # that starts counting `held` as durable cannot pass unnoticed.
    printf '%s' '{"tool":"remember_fact","status":"ok","content":"staged","data":{},"turn_end":{"status":"ok","committed":0,"held":1}}' > "$st/store-held.json"
    expect "held store (committed 0, held 1) -> grade_store"       "$(yn grade_store "$st/store-held.json")" "no"
    expect "held store -> trace names HELD, not a drop"            "$(grade_store "$st/store-held.json" 2>&1 | grep -c 'HELD (proposed')" "1"
    printf '%s' '{"tool":"remember_fact","status":"ok","content":"NOT YET STORED: setup pending","data":{}}' > "$st/store-no-turn-end.json"
    expect "no turn_end (pre-deferral wire) -> grade_store"        "$(yn grade_store "$st/store-no-turn-end.json")" "no"
    printf '%s' '{"tool":"remember_fact","status":"ok","content":"Staged, NOT YET STORED (grounding: none). It is written to SAGE only at the verified end of this turn","data":{},"turn_end":{"status":"ok","committed":1}}' > "$st/store-deferred.json"
    expect "deferred store committed (live shape) -> grade_store"  "$(yn grade_store "$st/store-deferred.json")" "yes"
    printf '%s' '{"tool":"remember_fact","status":"ok","content":"stored","data":{},"turn_end":{"status":"ok","committed":1}}' > "$st/store-ok.json"
    expect "committed store -> grade_store"                        "$(yn grade_store "$st/store-ok.json")"    "yes"
    # The B arm branches on `store_shape`, so each branch must be proven: a held turn-end is NOT
    # a verdict (it may be pre-vote) while a staged-only one IS the #364 shape.
    expect "store_shape committed"                                 "$(store_shape "$st/store-ok.json")"       "committed"
    expect "store_shape held"                                      "$(store_shape "$st/store-held.json")"     "held"
    expect "store_shape staged-only"                               "$(store_shape "$st/store-staged.json")"   "staged-only"
    printf '%s' '{"tool":"remember_fact","status":"error","content":"refused","data":{}}' > "$st/store-refused.json"
    expect "store_shape refused"                                   "$(store_shape "$st/store-refused.json")"  "refused"
    # The pin's witness is the NODE's report, never the env Jack supplied: a node that built a
    # gate under this row means the pin failed and a held row is the gate's; no gate means the row
    # can still settle on the auto-voter's tick. An unreadable report must stay `unknown` — it may
    # not be read as either verdict.
    printf '%s' '{"answered":true,"enabled":true,"mode":"managed-ollama","judges":1}' > "$st/gate-on.json"
    printf '%s' '{"answered":true,"enabled":false,"mode":null,"judges":null}'          > "$st/gate-off.json"
    printf '%s' '{"answered":false,"enabled":null,"mode":null,"judges":null}'          > "$st/gate-none.json"
    expect "gate report ON  -> pin on (pin did not take)"          "$(gate_pin_verdict "$(cat "$st/gate-on.json")")"  "on"
    expect "gate report OFF -> pin off (pin took)"                 "$(gate_pin_verdict "$(cat "$st/gate-off.json")")" "off"
    expect "gate report unreadable -> pin unknown"                 "$(gate_pin_verdict "$(cat "$st/gate-none.json")")" "unknown"
    printf '%s' '{"pid":1,"addr":"127.0.0.1:1"}' > "$st/gate-sentinel.json"
    expect "no health answer stays answered=false, never enabled=false" "$(pfield "$(gate_state "$st/gate-sentinel.json")" answered)" "False"

    # 11. the read-back predicate grades the recall VERDICT, not a single sample (#414). `positive`
    #    passes only on a records envelope whose rendered content carries the exact phrase;
    #    `absent` (the negative control) passes only when the phrase is NOT present — so the poll
    #    can never go green on a matcher that returns a record for any query. Both branches proven.
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m1] fresh-node activation gate SELF-TEST-ABC (0.900, general)\n"}' > "$st/recall-hit.json"
    expect "records+phrase -> recall_check positive" "$(yn recall_check positive "$st/recall-hit.json" "fresh-node activation gate SELF-TEST-ABC")" "yes"
    expect "records+phrase -> recall_check absent"   "$(yn recall_check absent   "$st/recall-hit.json" "fresh-node activation gate SELF-TEST-ABC")" "no"
    printf '%s' '{"status":"empty","sentinel":null,"content":"SAGE: no memories matched this query (the node returned 0 and withheld 0 — the store has no such record)\n"}' > "$st/recall-empty.json"
    expect "empty -> recall_check positive"          "$(yn recall_check positive "$st/recall-empty.json" "never-stored SELF-TEST-XYZ")" "no"
    expect "empty -> recall_check absent (control)"  "$(yn recall_check absent   "$st/recall-empty.json" "never-stored SELF-TEST-XYZ")" "yes"
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m2] an unrelated fact (0.700, general)\n"}' > "$st/recall-near.json"
    expect "records, phrase absent -> positive"      "$(yn recall_check positive "$st/recall-near.json" "never-stored SELF-TEST-XYZ")" "no"
    expect "records, phrase absent -> absent(ctrl)"  "$(yn recall_check absent   "$st/recall-near.json" "never-stored SELF-TEST-XYZ")" "yes"
    printf '%s' '{"status":"withheld","sentinel":"sage-memory","content":"SAGE MEMORY\n0 memory record(s); 3 withheld below floor 0.50\n"}' > "$st/recall-withheld.json"
    expect "withheld -> recall_check positive"       "$(yn recall_check positive "$st/recall-withheld.json" "never-stored SELF-TEST-XYZ")" "no"
    # The settle poll must count only a COMMITTED row. A gate-active node's recall appends held
    # rows to the same envelope, carrying the held token, so the plain phrase test would go green
    # on a row awaiting review — the one thing this poll must not call a durable store.
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m1] fresh-node activation gate SELF-TEST-ABC (0.900, general) [[SAGE:STATUS:committed]]\n"}' > "$st/recall-committed.json"
    expect "committed row -> recall_committed"       "$(yn recall_committed "$st/recall-committed.json" "fresh-node activation gate SELF-TEST-ABC")" "yes"
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m2] fresh-node activation gate SELF-TEST-ABC (0.900, general) [HELD FOR REVIEW: proposed] [[SAGE:STATUS:proposed]]\n1 of these is/are held for review (not committed knowledge)\n"}' > "$st/recall-held.json"
    expect "held-marked row -> recall_committed no"  "$(yn recall_committed "$st/recall-held.json" "fresh-node activation gate SELF-TEST-ABC")" "no"
    expect "empty -> recall_committed no"            "$(yn recall_committed "$st/recall-empty.json" "fresh-node activation gate SELF-TEST-ABC")" "no"

    # #499 BOTH DIRECTIONS. The guard must key on the TOKEN, not on the sentence — otherwise a
    # user-facing reword silently flips every held row to "committed" here. These arms are the whole
    # point of the issue, so none may be dropped:
    #   (a) RENAMED PROSE, held-status token intact -> the verdict must be UNCHANGED (`no`). A guard
    #       keyed on the English alone would be invariant under this rename, so this arm alone does
    #       not prove the token is load-bearing — arm (b) does. Together they prove the decision is
    #       made by the token.
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m3] fresh-node activation gate SELF-TEST-ABC (0.900, general) [PENDING CONSENSUS: proposed] [[SAGE:STATUS:proposed]]\n1 of these is/are pending consensus (not committed knowledge)\n"}' > "$st/recall-renamed.json"
    expect "renamed prose, held token -> recall_committed no" "$(yn recall_committed "$st/recall-renamed.json" "fresh-node activation gate SELF-TEST-ABC")" "no"
    #   (b) TOKEN REMOVED, held prose intact -> the guard must RED (`no`). This is the arm that makes
    #       the token load-bearing: a held-only marker would fail OPEN here (no marker reads as
    #       committed), turning a row awaiting review into a durable store. Positive evidence means
    #       an untokened row is unproven, and unproven is not committed.
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m4] fresh-node activation gate SELF-TEST-ABC (0.900, general) [HELD FOR REVIEW: proposed]\n1 of these is/are held for review (not committed knowledge)\n"}' > "$st/recall-tokenless.json"
    expect "token removed, prose kept -> recall_committed no"  "$(yn recall_committed "$st/recall-tokenless.json" "fresh-node activation gate SELF-TEST-ABC")" "no"
    #   (c) TOKEN REMOVED FROM A COMMITTED ROW -> also `no`. This is the arm that would have been
    #       green under the OLD prose guard and under a held-only marker: a committed row that lost
    #       its token must not be assumed durable. It is the direct "removing the marker still REDs"
    #       check the issue asks for.
    printf '%s' '{"status":"records","sentinel":"sage-memory","content":"SAGE MEMORY\n1 memory record(s):\n- [m5] fresh-node activation gate SELF-TEST-ABC (0.900, general)\n"}' > "$st/recall-untokened-committed.json"
    expect "committed row w/o token -> recall_committed no"    "$(yn recall_committed "$st/recall-untokened-committed.json" "fresh-node activation gate SELF-TEST-ABC")" "no"

    stop_fake
    selftest_cleanup
    if [ "$fails" -ne 0 ]; then
        say "SELF-TEST FAIL — $fails of $total check(s) failed"
        return 1
    fi
    say "SELF-TEST ok — $total checks graded the probe, the classifiers and the store predicate against synthetic node state (no jack, loopback HTTP only)"
    return 0
}

JACK=""
SAGE_BIN="${JACK_SAGE_BIN:-}"
BOUND=1200
TURNS=3
TURN_BOUND=120
# Deadline on the read-back poll (#414). The commit ACK is jack-layer; recall reads consensus-
# committed memory, so a committed record can lag visibility by a block or two. 60 s spans many
# blocks — long enough for normal finality, short enough that a true drop reds well inside the job.
RECALL_BOUND=60
KEEP=0
SELF_TEST=0
PHRASE="fresh-node activation gate $(date -u +%Y%m%dT%H%M%SZ)"

while [ $# -gt 0 ]; do
    case "$1" in
        --jack)        JACK="${2:-}"; shift 2 ;;
        --sage-bin)    SAGE_BIN="${2:-}"; shift 2 ;;
        --bound)       BOUND="${2:-}"; shift 2 ;;
        --turns)       TURNS="${2:-}"; shift 2 ;;
        --turn-bound)  TURN_BOUND="${2:-}"; shift 2 ;;
        --recall-bound) RECALL_BOUND="${2:-}"; shift 2 ;;
        --keep)        KEEP=1; shift ;;
        --self-test)   SELF_TEST=1; shift ;;
        -h|--help)     sed -n '2,49p' "$0"; exit 0 ;;
        *) refuse "unknown argument: $1" ;;
    esac
done

if [ "$SELF_TEST" -eq 1 ]; then
    self_test
    exit $?
fi

# --- 0. preflight --------------------------------------------------------------------------
[ -n "$JACK" ] || refuse "no --jack <path> given (this row grades a BUILT binary, never a source tree)"
[ -x "$JACK" ] || refuse "not an executable file: $JACK"
command -v python3 >/dev/null 2>&1 || refuse "no python3 — the node's own state cannot be read (this row does not infer liveness from a clock)"

if [ -z "$SAGE_BIN" ]; then
    SAGE_BIN="$(dirname "$JACK")/sage-gui"
fi
[ -x "$SAGE_BIN" ] || refuse "no sage-gui next to jack and no --sage-bin/JACK_SAGE_BIN: $SAGE_BIN (Jack must be able to start its OWN node; an ambient node would make this row prove nothing)"

# A listening JACK_NODE_ADDR fallback is the one ambient-node shape that can make a "recall
# answered" true without Jack's own node ever starting (#364 diagnosis, hypothesis H3). Refuse
# before measuring rather than after a green.
if (exec 3<>/dev/tcp/127.0.0.1/8097) 2>/dev/null; then
    refuse "something is already listening on 127.0.0.1:8097 (the JACK_NODE_ADDR fallback) — a reply on this host could come from an ambient brain, so neither arm would be decidable"
fi

SB="$(mktemp -d "${TMPDIR:-/tmp}/fresh-node-gate.XXXXXX")" || refuse "cannot create a scratch directory"
HOME_DIR="$SB/home"
JACK_CONFIG_DIR="$HOME_DIR/.jack"
SAGE_HOME="$JACK_CONFIG_DIR/sage"
SENTINEL="$SAGE_HOME/jack-node.json"
mkdir -p "$JACK_CONFIG_DIR" || refuse "cannot create $JACK_CONFIG_DIR"
chmod 700 "$JACK_CONFIG_DIR"   # SAGE refuses a group/other-writable data root
TMPDIR_SB="$SB/tmp"; mkdir -p "$TMPDIR_SB"

NODE_PID=""
cleanup() {
    # Best-effort, and never a verdict: a node left behind is the teardown's business, not this row's.
    if [ -n "$NODE_PID" ] && kill -0 "$NODE_PID" 2>/dev/null; then
        kill -TERM "$NODE_PID" 2>/dev/null || true
    fi
    if [ "$KEEP" = 1 ]; then
        say "kept    scratch $SB"
    else
        rm -rf "$SB"
    fi
}
trap cleanup EXIT

say "jack    $JACK"
say "sage    $SAGE_BIN"
say "home    $HOME_DIR (fresh; sentinel $SENTINEL must not pre-exist)"
say "bound   ${BOUND}s activation, ${TURNS} short run(s), ${TURN_BOUND}s each, ${RECALL_BOUND}s read-back poll"
say "gate    memory gate OFF for this row (JACK_SAGE_MEMORY_GATE=off): this row grades the node lifecycle and the store, not SAGE's managed judge (see run_jack)"
[ -e "$SENTINEL" ] && refuse "a sentinel already exists at $SENTINEL — this home is not fresh, so the start path is not the one #364 is about"

# Everything runs in a scrubbed env: no inherited JACK_SAGE_URL/JACK_NODE_* can point the client at
# a node this row did not start.
#
# `JACK_SAGE_MEMORY_GATE=off` is PINNED here (#364). This row grades the node lifecycle and the
# store; SAGE's managed judge is a separate device concern (#448) and a CI runner has no managed
# Ollama. With the gate at its default ON the judge is unavailable there, so the node holds every
# write (`turn_end {'committed': 0, 'held': 1}` in jobs 176118/176905) and "committed >= 1" can
# never be met — the red would name the runner's missing model, not #364's silent drop. The pin is
# asserted by the store arm: a held write under this row is still a RED, never counted as durable.
run_jack() {
    env -i \
        HOME="$HOME_DIR" JACK_CONFIG_DIR="$JACK_CONFIG_DIR" TMPDIR="$TMPDIR_SB" \
        PATH="$(dirname "$JACK"):/usr/bin:/bin:/usr/sbin:/sbin" \
        JACK_SAGE_BIN="$SAGE_BIN" \
        JACK_SAGE_MEMORY_GATE=off \
        timeout --signal=TERM --kill-after=10 "$TURN_BOUND" "$JACK" "$@"
}

# --- 1. short runs: the shared exit path under test ------------------------------------------
# Each run is a SEPARATE process that starts or attaches the node, calls one SAGE tool, and exits
# through `detach_on_exit()`. That is the exact lifecycle #364 reports.
say "runs    exercising the start→attach→tool→detach exit path in $TURNS separate processes"
HOLD_OK=0
HOLD_WITNESS=""
# SAGE >= v11.25 records a fresh-genesis origin at its app version, so a node Jack starts on a
# fresh home applies app-v24 rules from height 1 (`internal/abci/fresh_genesis.go`
# postFreshGenesisRules; `appv24_memory_lifecycle.go`). It reports ready BEFORE the first short
# run can exit, which makes the HOLD arm vacuous rather than unmeasured. Capture that ready
# observation here and grade the activation/store arms against it instead of refusing.
INSTANT_READY=0
READY_WITNESS=""
READY_HEIGHT=""
i=1
while [ "$i" -le "$TURNS" ]; do
    out="$SB/run$i.out"; err="$SB/run$i.err"
    run_jack --invoke-tool remember_fact --input "{\"fact\":\"$PHRASE (run $i)\"}" \
        >"$out" 2>"$err" &
    turn_pid=$!

    # Snapshot the node WHILE the run holds it. Keep sampling for the whole run (0.2 s) and keep
    # the largest /status height seen: on a fresh-genesis node /ready is ready immediately, but
    # /status can still be at height 0 for a moment, and the B arm needs a non-zero height.
    pid_during=""; state_during=""; height_during=""
    tries=0
    while kill -0 "$turn_pid" 2>/dev/null && [ "$tries" -lt 200 ]; do
        p="$(probe_node)"
        if [ "$(pfield "$p" sentinel)" = "True" ]; then
            _pid="$(pfield "$p" pid)"; _state="$(pfield "$p" state)"; _h="$(pfield "$p" height)"
            [ -n "$_pid" ] && pid_during="$_pid"
            [ -n "$_state" ] && state_during="$_state"
            if [ -n "$_h" ] && { [ -z "$height_during" ] || [ "$_h" -gt "$height_during" ]; }; then
                height_during="$_h"
            fi
        fi
        tries=$((tries + 1)); sleep 0.2
    done

    wait "$turn_pid"; rc=$?
    case "$rc" in
        124|137) die "A HOLD" "short run $i did not finish within ${TURN_BOUND}s (timeout rc=$rc) — the tool call path is hung, so the exit path under test never ran (stderr: $(head -c 400 "$err" 2>/dev/null))" ;;
    esac
    [ "$rc" -ne 0 ] && die "A HOLD" "short run $i exited $rc against Jack's own node — the node did not come up (state during run: '${state_during:-unobservable}'; stderr: $(head -c 400 "$err" 2>/dev/null))"

    # The verdict the exit path made its decision on, read AFTER the process is gone.
    p="$(probe_node)"
    pid_after="$(pfield "$p" pid)"; alive_after="$(pfield "$p" alive)"
    state_after="$(pfield "$p" state)"; height_after="$(pfield "$p" height)"
    [ -n "$pid_after" ] && NODE_PID="$pid_after"

    say "run $i   rc=0  during: pid=${pid_during:-?} state=${state_during:-?} height=${height_during:-?}  after exit: sentinel=$(pfield "$p" sentinel) pid=${pid_after:-?} alive=${alive_after} state=${state_after:-?} height=${height_after:-?}"

    # A ready observation DURING the run means the fresh chain was born activated; no pending
    # climb exists for the exit path to abandon (#364's premise is absent on this node).
    if is_ready "$state_during"; then
        INSTANT_READY=1
        READY_WITNESS="run $i observed vendored_agent.state=ready while it held the node (pid ${pid_during:-?}, height ${height_during:-?})"
        [ -n "$height_during" ] && READY_HEIGHT="$height_during"
    fi

    # The hold is only exercised on an exit made while the node still reports it is waiting.
    if is_waiting "$state_during" || is_waiting "$state_after"; then
        # #364 clause 2: a pre-activation turn must SAY so with the node's real height. This gate
        # invokes `--invoke-tool`, which never reaches turn.rs's `-p` session notice, so the voices
        # here are the startup-grace ones: the remember_fact tool result on stdout (`NOT YET
        # STORED … (first-time setup: block N); memories are NOT stored yet`, sage.rs) and the
        # enrollment warning on stderr (`warning: SAGE is still starting … (first-time setup:
        # block N)`, also sage.rs). Both spell `first-time setup: block N`, so one pattern covers
        # them; a turn silent on both passes the hold arm above for reasons that have nothing to do
        # with #364, which is why the arm is only non-vacuous once this line can fail.
        #
        # `block not yet reported` is the OTHER truthful form (sage_node.rs `grace_message_for`):
        # the node answered `/ready` as waiting while its CMT `/status` had published no height yet
        # — job 141781 read `height=0` from that same probe ~2 s later. That is a boot window, not
        # the defect, so it passes; it is recorded in the witness so a run that only ever gets the
        # unreported form is visible rather than silently indistinguishable from a measured height.
        CL2_FORM="reported"
        if grep -qE 'first-time setup: block not yet reported' "$out" "$err" 2>/dev/null; then
            CL2_FORM="unreported"
        elif ! grep -qE 'first-time setup: block [0-9]+' "$out" "$err" 2>/dev/null; then
            die "A HOLD" "run $i ended pre-activation ('${state_after:-$state_during}') but neither the tool-result note (stdout) nor the enrollment warning (stderr) names the node's height as 'first-time setup: block <N>' — a silent pre-activation turn would pass this arm, which is #364 clause 2 (stdout: $(head -c 300 "$out" 2>/dev/null); stderr: $(head -c 300 "$err" 2>/dev/null))"
        fi
        if [ "$(pfield "$p" sentinel)" != "True" ]; then
            die "A HOLD" "run $i exited while the node reported '${state_after:-$state_during}' (pre-activation), and the sentinel was GONE afterwards — the node did not outlive its last attacher, which is #364's defect verbatim"
        fi
        if [ "$alive_after" != "True" ]; then
            die "A HOLD" "run $i exited pre-activation and the sentinel names pid $pid_after, which is NOT alive — the sentinel is stale, so there is no node climbing to activation"
        fi
        if [ -n "$pid_during" ] && [ "$pid_during" != "$pid_after" ]; then
            die "A HOLD" "run $i exited pre-activation and the pid CHANGED across the exit ($pid_during → $pid_after) — the node was restarted, so the climb did not continue"
        fi
        HOLD_OK=1
        HOLD_WITNESS="run $i exited at state='${state_after:-$state_during}' height=${height_after:-?}, sentinel live with the SAME pid $pid_after, setup notice height=$CL2_FORM"
    fi
    i=$((i + 1))
done

if [ "$HOLD_OK" -ne 1 ]; then
    if [ "$INSTANT_READY" -eq 1 ]; then
        tok "FRESH-NODE: A HOLD n/a — $READY_WITNESS — a fresh-genesis node is BORN at its app version (SAGE >= v11.25 postFreshGenesisRules), so there is no pending climb for the exit path to abandon; #364's premise is absent and the store/read-back arms below still run."
    else
        refuse "no short run exited while the node still reported it was waiting (last state '${state_after:-unobservable}'), and no run was observed ready — the row is unmeasured here, so it cannot certify #364 on this host"
    fi
else
    tok "FRESH-NODE: A HOLD ok — $HOLD_WITNESS"
fi

# --- 2. wait for the node's OWN verdict to become ready --------------------------------------
if [ "$INSTANT_READY" -eq 1 ] && [ "$HOLD_OK" -ne 1 ]; then
    # The node was observed ready while a short run held it; it was not left running. Use that
    # observation as the activation verdict (the node's own /ready + /status for that window).
    height="$READY_HEIGHT"
    last_voter="absent"
    [ -n "$height" ] && [ "$height" -gt 0 ] || die "B ACTIVATION" "the first short run observed vendored_agent.state=ready but no non-zero latest_block_height in its window — the activation claim is unverified"
    say "ready   vendored_agent.state=ready at block $height during the short run (fresh-genesis node; HOLD n/a)"
else
    say "wait    polling the node's own /ready until it reports vendored_agent.state=ready (bound ${BOUND}s; the verdict is the node's, not the clock's)"
    deadline=$((SECONDS + BOUND))
    last_state=""; last_height=""; last_voter="absent"
    while [ "$SECONDS" -lt "$deadline" ]; do
        p="$(probe_node)"
        last_state="$(pfield "$p" state)"; last_height="$(pfield "$p" height)"
        last_voter="$(voter_line "$p")"
        if is_ready "$last_state"; then
            break
        fi
        case "$last_state" in
            blocked)
                die "B ACTIVATION" "the node's own verdict is 'blocked' at height ${last_height:-?} — a blocked setup never becomes ready, so waiting longer cannot help" ;;
        esac
        sleep 5
    done

    if [ "$(pfield "$(probe_node)" sentinel)" != "True" ]; then
        die "B ACTIVATION" "the sentinel disappeared while waiting for activation — nothing was left climbing (last observed state '${last_state:-unobservable}' height ${last_height:-?})"
    fi
    if ! is_ready "$last_state"; then
        die "B ACTIVATION" "the node still reports '${last_state:-unobservable}' at height ${last_height:-?} after ${BOUND}s — it did not reach app-v24 activation (this is the node's own state, not a timeout verdict)"
    fi
    height="$(pfield "$(probe_node)" height)"
    [ -n "$height" ] && [ "$height" -gt 0 ] || die "B ACTIVATION" "the node reports ready but /status carried no non-zero latest_block_height — the activation claim is unverified"
    say "ready   vendored_agent.state=ready at block $height voter=$last_voter"
fi

# --- 3. the payoff: a store that STICKS, and a recall that returns it ------------------------
out="$SB/store.out"; err="$SB/store.err"
# `--invoke-tool-commit` is what makes this a STORE and not a stage: `remember_fact` alone only
# buffers the record on the client (the production config is stage-at-call, commit-at-verified-
# turn-end), and this process exits immediately — so an uncommitted stage can never be read back
# by the separate recall process below. The flag takes the same turn end a real turn takes.
run_jack --invoke-tool remember_fact --invoke-tool-commit --input "{\"fact\":\"$PHRASE\"}" >"$out" 2>"$err"; rc=$?
[ "$rc" -ne 0 ] && die "B ACTIVATION" "remember_fact did not complete after the node reported ready (rc=$rc; stderr: $(head -c 400 "$err" 2>/dev/null); output: $(head -c 400 "$out" 2>/dev/null))"
# `--invoke-tool` exits 0 for ANY completed call (#46), so the tool's own `status` is what decides —
# a rc of 0 with status "error" is a refusal, not a store. The predicate itself lives in
# `grade_store` so `--self-test` can prove it REJECTS a staged-only result.
if ! grade_store "$out"; then
    # #364/#494: name WHICH store outcome this is before deciding. A held row is present in the
    # node's store (status `proposed`) and recallable; a staged-only row died with its process.
    # The node's own /ready voter block, its gate report and the mirror row separate the shapes
    # the envelope alone cannot tell apart.
    shape="$(store_shape "$out")"
    pv="$(probe_node)"
    printf '  node.ready: status=%s voter=%s\n' \
        "$(pfield "$pv" ready_status)" "$(voter_line "$pv")" >&2
    # The node's OWN gate report is the witness for the pin. It is never inferred from the env
    # Jack supplied: with `JACK_SAGE_MEMORY_GATE=off`, `apply_judge_env` removes
    # `SAGE_LOCAL_JUDGE_MODEL` and SAGE builds no gate, so a held row there can only be the
    # auto-voter's next tick — not a review hold.
    gs="$(gate_state)"
    pin="$(gate_pin_verdict "$gs")"
    printf '  node.gate: %s (pin=%s; the node'"'"'s own /v1/dashboard/health report — this row pins JACK_SAGE_MEMORY_GATE=off)\n' \
        "$gs" "$pin" >&2
    case "$shape" in
        held)
            if [ "$pin" = on ]; then
                probe_sage_db
                die "B ACTIVATION" "the node BUILT a memory gate although this row pins JACK_SAGE_MEMORY_GATE=off (node report: $gs) — the pin did not take, so the held row is the gate's and not a vote lag (see the node's row above)"
            fi
            # The turn-end read-back is one shot; the node's auto-voter ticks every 2 s. Settle
            # the row on the COMMITTED recall lane, under the same bounded-poll discipline as the
            # read-back arm (#414). Held-row markers are excluded, so a gate-active recall can
            # never satisfy this with a row awaiting review.
            say "store   turn end saw the record proposed; the node reports no gate (pin=$pin), so polling the COMMITTED recall lane up to ${RECALL_BOUND}s for the auto-voter to settle it"
            srec="$SB/settle.out"; srerr="$SB/settle.err"
            t0="$(python3 -c 'import time; print(time.monotonic())')"
            attempt=0
            while :; do
                attempt=$((attempt + 1))
                run_jack --sage-recall "$PHRASE" --json >"$srec" 2>"$srerr"; rc=$?
                [ "$rc" -ne 0 ] && die "B ACTIVATION" "the settle recall after a held turn end was BROKEN, not empty (rc=$rc on attempt $attempt; stderr: $(head -c 400 "$srerr" 2>/dev/null))"
                if recall_committed "$srec" "$PHRASE"; then break; fi
                now="$(python3 -c 'import time; print(time.monotonic())')"
                if python3 -c 'import sys; raise SystemExit(0 if float(sys.argv[2])-float(sys.argv[1]) >= float(sys.argv[3]) else 1)' "$t0" "$now" "$RECALL_BOUND"; then
                    elapsed="$(python3 -c 'import sys; print(round(float(sys.argv[2])-float(sys.argv[1]),3))' "$t0" "$now")"
                    probe_sage_db
                    die "B ACTIVATION" "the record stayed PROPOSED (never committed) for ${elapsed}s (${attempt} settle attempt(s), bound ${RECALL_BOUND}s): node gate=${gs}, pin=${pin}, voter=$(voter_line "$pv") — a row the node's own voter never settles is not a durable store"
                fi
                sleep 1
            done
            elapsed="$(python3 -c 'import sys; print(round(float(sys.argv[2])-float(sys.argv[1]),3))' "$t0" "$(python3 -c 'import time; print(time.monotonic())')")"
            printf '  store: held at the turn end, COMMITTED by consensus after %ss (settle attempt %d; node gate pin=%s) — the one-shot read-back ran before the auto-voter tick\n' \
                "$elapsed" "$attempt" "$pin" >&2
            ;;
        *)
            probe_sage_db
            die "B ACTIVATION" "remember_fact did not COMMIT a durable record after the node reported ready (store shape '${shape}'; tool output and the node's own row above) — this row pins the memory gate OFF; a held row is NOT the silent drop #364 reports"
            ;;
    esac
    # The settle poll passed: fall through to the read-back arm below, which re-reads the same
    # phrase in a separate process and prints the time-to-surface.
fi

# READ-BACK IS A BOUNDED POLL TO THE RECALL VERDICT, NOT A ONE-SHOT SAMPLE (#414).
#
# `turn_end.committed: 1` above is a jack-layer commit ACK; `--sage-recall` reads CONSENSUS-
# COMMITTED memory. A record can be committed at the turn end and not yet queryable 0.5 s later,
# so a single-shot read cannot separate a lag from a drop — and the arm that refuses to trust a
# clock for readiness (`polling the node's own /ready ... the verdict is the node's, not the
# clock's`, observed polling 12 min) must not trust a 0.5 s clock for read-back either (job 133561
# sampled once at +0.514 s and failed). So we poll the recall verdict under a deadline — the same
# discipline as the /ready arm — and print the time-to-surface. The verdict is still the record's
# PRESENCE, never the clock: surfaces -> lag (the store is fine, the read was early); never
# surfaces inside the deadline -> a real #364 drop.
rec="$SB/recall.out"; rerr="$SB/recall.err"
t0="$(python3 -c 'import time; print(time.monotonic())')"
attempt=0
while :; do
    attempt=$((attempt + 1))
    run_jack --sage-recall "$PHRASE" --json >"$rec" 2>"$rerr"; rc=$?
    [ "$rc" -ne 0 ] && die "B ACTIVATION" "the recall after a successful store was BROKEN, not empty (rc=$rc on attempt $attempt; stderr: $(head -c 400 "$rerr" 2>/dev/null))"
    if recall_check positive "$rec" "$PHRASE"; then
        break
    fi
    now="$(python3 -c 'import time; print(time.monotonic())')"
    if python3 -c 'import sys; raise SystemExit(0 if float(sys.argv[2])-float(sys.argv[1]) >= float(sys.argv[3]) else 1)' "$t0" "$now" "$RECALL_BOUND"; then
        elapsed="$(python3 -c 'import sys; print(round(float(sys.argv[2])-float(sys.argv[1]),3))' "$t0" "$now")"
        # #364 evidence, printed at the moment the arm fails: the exact store ACK, the last
        # recall envelope verbatim, and the node's own row/index state. Without these an empty
        # read-back is one symptom with four indistinguishable causes.
        printf '  store: %s\n' "$(head -c 800 "$out" 2>/dev/null)" >&2
        printf '  recall: %s\n' "$(head -c 800 "$rec" 2>/dev/null)" >&2
        # #364: the node's OWN account of whether it can advance a memory past `proposed`.
        # `/ready` carries the voter block (running / last_vote_unix / pending_proposed), and it
        # is still live at this point; if it does not, the block reads `absent`, never "off".
        pv="$(probe_node)"
        pst="$(pfield "$pv" ready_status)"
        if [ "$(pfield "$pv" answered)" = "False" ]; then
            # #364: no `/ready` answer at all — the node was not running when this probed. Printing
            # `voter=absent` here once read as "the node has no auto-voter" (job 141023), which is
            # the wrong diagnosis: a node that does not answer says NOTHING about its voter.
            printf '  node.ready: UNOBSERVABLE — no /ready answer (the node was not running; says NOTHING about its voter)\n' >&2
            # The block the node DID report while it was answering (the ready probe) — so a dead node
            # never erases whether its voter was running, ticked, or blind to the row.
            printf '  node.ready: last voter seen while ready=%s\n' "${last_voter:-absent}" >&2
        else
            printf '  node.ready: status=%s voter=%s\n' "${pst:-none}" "$(voter_line "$pv")" >&2
        fi
        probe_sage_db
        probe_node_identity
        die "B ACTIVATION" "the committed record NEVER surfaced from recall within ${elapsed}s (${attempt} attempt(s), bound ${RECALL_BOUND}s) — a store that cannot be read back inside a bounded window is the silent drop #364 reports"
    fi
    sleep 1
done
elapsed="$(python3 -c 'import sys; print(round(float(sys.argv[2])-float(sys.argv[1]),3))' "$t0" "$(python3 -c 'import time; print(time.monotonic())')")"
printf '  recall: surfaced after %ss (attempt %d; bound %ss)\n' "$elapsed" "$attempt" "$RECALL_BOUND" >&2

# NEGATIVE CONTROL, in the same arm and the same window: a phrase that was NEVER stored must not
# surface. Without it the poll is a mask — a matcher that returns a record for any query would look
# green. This runs at the moment the real phrase IS visible, so "the real phrase is present" is only
# credible because the never-stored phrase is absent from the same route.
never="never-stored control $(date -u +%Y%m%dT%H%M%S%NZ)-$RANDOM"
nrec="$SB/recall-control.out"; nerr="$SB/recall-control.err"
run_jack --sage-recall "$never" --json >"$nrec" 2>"$nerr"; rc=$?
[ "$rc" -ne 0 ] && die "B ACTIVATION" "the negative-control recall (a never-stored phrase) was BROKEN, not empty (rc=$rc; stderr: $(head -c 400 "$nerr" 2>/dev/null))"
recall_check absent "$nrec" "$never" || die "B ACTIVATION" "the negative control MATCHED a phrase that was never stored — the recall returns the exact text for absent input, so a phrase-present hit on the real phrase proves nothing (the read-back poll is a mask)"
printf '  recall[control]: never-stored phrase absent inside the window (the hit test discriminates)\n' >&2

tok "FRESH-NODE: B ACTIVATION ok — vendored_agent.state=ready at block $height; remember_fact COMMITTED (turn_end ok, committed >= 1 — the call-time note reads 'staged' BY DESIGN) and a separate process's recall SURFACED the fact after ${elapsed}s (bounded poll to the verdict, #414; the never-stored control stayed absent)"
if [ "$HOLD_OK" -eq 1 ]; then
    tok "PASS: fresh-node activation gate green — a fresh home driven only by short processes kept ITS node alive to app-v24 activation (block $height); a fact stored after activation came back from recall (surfaced after ${elapsed}s) and a never-stored phrase did not"
else
    tok "PASS: fresh-node activation gate green — a fresh home was BORN ready (vendored_agent.state=ready at block $height; HOLD arm n/a because SAGE >= v11.25 activates a fresh genesis up front); a fact stored by a short process came back from recall (surfaced after ${elapsed}s) and a never-stored phrase did not"
fi
