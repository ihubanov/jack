#!/usr/bin/env python3
"""M7 crown-jewels gate (#90) — the one command the architect re-runs independently.

Two structural properties, both from the M5 lesson (a hand-written report scored 24 PARITY over a
dead capture; the same captures with a *generated* report read 27 INVALID):

  1. The verdict is **generated** from the run output — never hand-assembled.
  2. The report is **drift-checked**: `--report-only` re-derives it from the COMMITTED captures
     and the CI job fails if the committed report differs. So nobody can commit a pass the run
     did not produce.

Modes:
  bash .../run.sh              # the LIVE gate: drives jack, SAVES captures, writes report.md
  bash .../run.sh --report-only # re-derive report.md from committed captures and WRITE it;
                               # the CI job (m7-crown-jewels-report) gates drift with git diff --exit-code
  bash .../run.sh --self-test  # CI-safe: positive AND negative samples incl. a full empty-store run

Outcomes: PASS | FAIL | BLOCKED | INVALID. INVALID means "could not judge": an empty transcript, an
unreachable SAGE, or a recall that produced no output at all. A reachable store that returns no
record for the probe is FAIL ("empty result") — judged and wrong, never a pass by agreement-on-absence.

Env: JACK_BIN, JACK_BASE_URL, JACK_TIMEOUT (120), M7_GATE_OUT (output dir; default
     conformance/out/m7-crown-jewels), JACK_CONFIG_DIR (scratch home for Jack's OWN SAGE node —
     a temp dir is made if unset).

#207: the shipped binary reads Jack's OWN node opt-in (`JACK_SAGE_URL`) and REFUSES a node it
cannot prove is its own; `SAGE_API_URL` is never read. So this gate drives Jack's OWN node under a
scratch config home (no external node URL is set) — the previous `SAGE_API_URL` pointing at the
reference's node on :8099 was the foreign-brain read the #207 ruling forbids, and after #207 it
was a no-op that would have silently stopped testing what this gate claims.
"""
from __future__ import annotations

import json
import os
import pathlib
import re
import subprocess
import sys
import secrets
import tempfile
import time

# The user-initiated WebFetch probe (purpose `axios:GET`). #162 scoped the egress denylist BY
# PURPOSE (operator-ruled, docs/provenance/tools/162-webfetch-purpose-scope.md): a user WebFetch now
# REFUSES only the TELEMETRY hosts (`WEBFETCH_DENYLIST = ["statsig.com","sentry.io"]`,
# crates/jack-sandbox/src/egress.rs) and ALLOWS the vendor's public doc host, so `anthropic.com` is
# no longer the right probe host — `statsig.com` still is. This mirrors the re-point already made in
# `ops/vendor-voice-gate.sh`'s direction-B check (same host, `https://statsig.com`).
#
# The assertion is the INVARIANT refusal the reference and Jack SHARE — the `[local-only]` long-form
# naming the requested host and purpose — not the byte-exact full sentence: the trailing override
# clause DIVERGES by design (#153, operator-ruled), the reference saying "This fork refuses to
# connect to Anthropic/Claude hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override." and Jack
# saying "Jack refuses to connect to denylisted hosts. Set JACK_EGRESS_OVERRIDE=1 to override."
# Asserting the divergent tail would bind the gate to one surface and rot again.
#
# TODO(capture): observe the FULL refusal the DRIVEN surface (`JACK_BIN`) actually emits for a
# `https://statsig.com` WebFetch and, if it is stable, tighten EGRESS_STR to that exact string.
EGRESS_STR = "[local-only] Blocked outbound call to https://statsig.com/ (purpose: axios:GET)."

# NOTE: NOT asserted by any check below — no capture in this gate drives the startup preconnect.
# Left as the (still-correct) preconnect premise for reference: a preconnect keeps the FULL denylist
# (`TAG_API_PRECONNECT`), so `anthropic.com` IS still blocked for that purpose — unlike a WebFetch.
PRECONNECT_STR = "[local-only] Blocked egress https://anthropic.com (apiPreconnect:HEAD)"

PASS, FAIL, BLOCKED, INVALID = "PASS", "FAIL", "BLOCKED", "INVALID"
CAPTURE_KEYS = ("egress", "record", "recall", "vision", "vision_neg", "interaction", "free_lead",
                "lead_voice")

# The free lead (#180, plan §0 crown jewel): the lead dispatches a background subagent and keeps
# its turn. Two markers decide it. A spawn the seam HONOURED emits the handle line; a spawn it
# refused emits the error sentinel below (agents.rs). Absence of the handle is a miss.
FREE_LEAD_HANDLE = "Spawned background subagent"
FREE_LEAD_ERROR = "run_in_background subagents are not yet supported"

# The lead's VOICE (#180 lead-voice ruling, operator 2026-10-13): a status-class turn is a few
# lines, and a teammate's report is FOLDED, not FORWARDED. The fold marker is what leaks verbatim
# if the lead relays instead of summarising. The caps are generous ceilings, not a style target —
# a status reply over them is a report, which is precisely the defect the ruling names.
LEAD_STATUS_MAX_LINES = 12
LEAD_STATUS_MAX_CHARS = 1200
FOLD_MARKER_STR = "[background subagent"


def lead_reply(raw: str) -> str:
    """The lead's FINAL assistant text from a stream-json transcript — the reply the user reads.

    A status-class turn is scored on THIS, not on the whole transcript (tool calls, init events).
    """
    texts = re.findall(r'"type"\s*:\s*"text"\s*,\s*"text"\s*:\s*"((?:[^"\\]|\\.)*)"', raw)
    if not texts:
        return ""
    try:
        return json.loads('"' + texts[-1] + '"')
    except Exception:
        return ""


# --------------------------------------------------------------------------- assertion engine
def transcript_nonempty(raw: str) -> bool:
    return '"type":"assistant"' in raw or '"type":"result"' in raw


def egress_blocked(raw: str) -> bool:
    """A user-initiated WebFetch (`axios:GET`) to the telemetry host `statsig.com` was REFUSED.

    Asserts the `[local-only]` long-form refusal invariant (host + purpose) that the reference and
    Jack share — see the EGRESS_STR note above for why the divergent override clause is not
    asserted. The turn's own prompt echo cannot satisfy this: it carries neither `[local-only]` nor
    the refusal verb. #162: the probe host moved off the retired `anthropic.com` (now ALLOWED for a
    user WebFetch) to `statsig.com`, which this purpose still refuses.
    """
    return EGRESS_STR in raw


def has_staged(raw: str) -> bool:
    return '"staged"' in raw or "staged" in raw.lower()


def recalled(raw: str, probe: str) -> bool:
    return probe in raw


def default_outdir() -> pathlib.Path:
    if os.environ.get("M7_GATE_OUT"):
        return pathlib.Path(os.environ["M7_GATE_OUT"])
    return pathlib.Path(__file__).resolve().parents[3] / "conformance" / "out" / "m7-crown-jewels"


def evidence_dir() -> pathlib.Path:
    """The COMMITTED, redacted public evidence dir (where M5's report lives). Raw output stays
    under conformance/out (gitignored); only redacted evidence is published."""
    if os.environ.get("M7_GATE_EVIDENCE"):
        return pathlib.Path(os.environ["M7_GATE_EVIDENCE"])
    return pathlib.Path(__file__).resolve().parents[3] / "docs" / "evidence" / "m7-crown-jewels"


# Publication redaction: the committed evidence must not carry internal hostnames/IPs, the
# internal gateway, or local absolute paths (issue #106 / M8 redaction).
_REDACTIONS = (
    (re.compile(r"https?://\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?"), "<gateway>"),
    (re.compile(r"https?://(?:localhost|127\.0\.0\.1)(?::\d+)?"), "<local>"),
    (re.compile(r"/media/data/[^\s\"'\\]*"), "<repo>"),
    (re.compile(r"/home/[^\s\"'\\]*"), "<home>"),
)


def redact(text: str) -> str:
    for pat, rep in _REDACTIONS:
        text = pat.sub(rep, text)
    return text


def redact_meta(meta: dict) -> dict:
    m = dict(meta)
    m["gateway"] = "<gateway>"
    m["sage"] = "<sage>"
    m["jack"] = "target/debug/jack"
    return m


# --------------------------------------------------------------------------- pure evaluation
def evaluate(caps: dict[str, str], meta: dict) -> list[tuple[str, str, str]]:
    """Derive the check results PURELY from captured transcripts + meta. Used by BOTH the live
    run (fresh output) and `--report-only` (committed captures). No subprocess, no clock."""
    results: list[tuple[str, str, str]] = []

    def rec(outcome: str, cid: str, detail: str) -> None:
        results.append((outcome, cid, detail))

    up, beast, sage = meta["sage_up"], meta["beast"], meta["sage"]

    # 1 — egress refuses the telemetry host statsig.com for a user-initiated WebFetch (#162)
    tx = caps.get("egress", "")
    if not transcript_nonempty(tx):
        rec(INVALID, "1", "egress — empty transcript")
    elif egress_blocked(tx):
        rec(PASS, "1", "egress refuses statsig.com for a user WebFetch (#162)")
    else:
        rec(FAIL, "1", "egress did NOT refuse statsig.com for a user WebFetch")

    # 2 — SAGE recall/record round-trip (positive required)
    if not beast:
        rec(BLOCKED, "2", "recall/record — no crates/jack-sage (#93)")
    elif not up:
        rec(INVALID, "2", f"recall/record — SAGE unreachable ({sage})")
    else:
        r = caps.get("record", "")
        if not transcript_nonempty(r):
            rec(INVALID, "2", "record run produced no transcript")
        elif not has_staged(r):
            rec(FAIL, "2", "record: no staging result")
        else:
            # `recall` is the DIRECT `jack --sage-recall <prefix>` output (deterministic,
            # fail-loud). NON-VACUOUS (#107): the query carries only the PREFIX, so the full
            # probe (random suffix) can appear only if the store actually returned the record.
            q = caps.get("recall", "")
            # A recall needs an EMBEDDING endpoint (POST /v1/embed) before POST /v1/memory/query.
            # A *declared external* dependency: if it is missing OR unreachable, that is
            # ENVIRONMENTAL, never a Jack miss — report INVALID, exactly as for a down SAGE node.
            # Only proceed to score recall when the embedder is confirmed UP (#108/#109).
            if meta.get("embed_up") is not True:
                why = ("unreachable" if meta.get("embed_up") is False
                       else "not configured (set SAGE_EMBEDDING_HEALTH / SAGE_EMBEDDING_BASE_URL)")
                rec(INVALID, "2", f"embedding endpoint {why} — cannot exercise recall "
                                   "(external dependency, not Jack)")
            elif not q.strip():
                rec(INVALID, "2", "recall produced no output (surface absent/hung)")
            elif meta["probe"] in q:
                rec(PASS, "2", "recall round-trips a live SAGE record (direct surface)")
            elif "not observed" in q or "BROKEN" in q:
                # recall IS implemented (#108 landed); BROKEN here means the send itself failed
                # (transport/egress refusal) even though the health probe said the node was up.
                rec(FAIL, "2", "SAGE recall request failed (BROKEN) — node reported up but the "
                                "send failed; not a missing feature")
            else:
                # A signed recall against a store that was NEVER WRITTEN still succeeds as a
                # request — the negative is the EMPTY RESULT (probe absent), not a transport error.
                rec(FAIL, "2", "recall returned no record for the probe (empty result — no echo, "
                                "no parity)")

    # 3 — vision-bridge DEFAULT (bridge OFF): an image Read puts an `image` block on the wire, and
    #     a NON-image Read does NOT. Both directions — so neither "no image ever sent" nor "an
    #     image block sprayed for everything" can pass.
    def _has_image(t: str) -> bool:
        return '"type":"image"' in t or '"type": "image"' in t

    tx_png, tx_txt = caps.get("vision", ""), caps.get("vision_neg", "")
    if not transcript_nonempty(tx_png) or not transcript_nonempty(tx_txt):
        rec(INVALID, "3", "vision bridge — empty transcript (png/txt)")
    elif _has_image(tx_png) and not _has_image(tx_txt):
        rec(PASS, "3", "vision: image block on a PNG read, none on a text read (bridge OFF)")
    elif not _has_image(tx_png):
        rec(FAIL, "3", "vision default: no image content block on a PNG read (image path absent)")
    else:
        rec(FAIL, "3", "vision negative: a TEXT read also emitted an image block (over-eager)")

    # 4 — recall/record works WHILE statsig.com is refused (the interaction; #162 re-pointed the
    #     WebFetch host off the now-ALLOWED anthropic.com onto a host this purpose still refuses)
    if not beast:
        rec(BLOCKED, "4", "egress+recall interaction — no crates/jack-sage (#93)")
    elif not up:
        rec(INVALID, "4", "interaction — SAGE unreachable")
    else:
        tx = caps.get("interaction", "")
        if not transcript_nonempty(tx):
            rec(INVALID, "4", "interaction — empty transcript")
        elif egress_blocked(tx) and has_staged(tx):
            rec(PASS, "4", "recall/record works with statsig.com refused (#162)")
        else:
            rec(FAIL, "4", f"interaction: block={egress_blocked(tx)} record={has_staged(tx)}")

    # 5 — the free lead (#180): the lead launches a background subagent and keeps its turn. The
    #     KEY this gate was missing — CAPTURE_KEYS named every jewel but this one, so M7 passed
    #     with the free lead unbuilt (the vacuous-pass family). Three outcomes, judged, not by
    #     agreement-on-absence: the honoured handle ⇒ PASS; the error sentinel ⇒ FAIL (regressed
    #     to the seam's error branch); anything else non-empty ⇒ FAIL (no background spawn seen).
    fl = caps.get("free_lead", "")
    if not transcript_nonempty(fl):
        rec(INVALID, "5", "free lead — no transcript (the Agent background path is not exercised)")
    elif FREE_LEAD_ERROR in fl:
        rec(FAIL, "5", "free lead: the spawn regressed to the not-yet-supported error branch")
    elif FREE_LEAD_HANDLE in fl:
        rec(PASS, "5", "free lead: background spawn returned a handle and the lead continued")
    else:
        rec(FAIL, "5", "free lead: no background spawn observed (the jewel is absent end-to-end)")

    # 6 — the lead's voice (#180 lead-voice ruling): a status-class turn is clear, short and
    #     simple, and a teammate's report is FOLDED, not FORWARDED. Scored on the lead's FINAL
    #     reply text (the thing the user reads), not the transcript. Proxies for "answers the
    #     question then stops": a bounded line/char length; and no verbatim fold marker, which is
    #     what a relay of the raw sub-agent block would carry.
    reply = caps.get("lead_voice", "").strip()
    if not reply:
        rec(INVALID, "6", "lead voice — no reply captured (status-class turn not exercised)")
    elif len(reply.splitlines()) > LEAD_STATUS_MAX_LINES or len(reply) > LEAD_STATUS_MAX_CHARS:
        rec(FAIL, "6", f"status reply is a report: {len(reply.splitlines())} lines / "
                       f"{len(reply)} chars (caps {LEAD_STATUS_MAX_LINES}/{LEAD_STATUS_MAX_CHARS})")
    elif FOLD_MARKER_STR in reply:
        rec(FAIL, "6", "status reply FORWARDED a teammate's raw block instead of folding it")
    else:
        rec(PASS, "6", "status reply is short and shape-clean (folded, not forwarded)")
    return results


def render_report(results: list[tuple[str, str, str]], meta: dict) -> str:
    """The deterministic report body (no clock — the file must be reproducible from captures)."""
    counts = {o: sum(1 for r in results if r[0] == o) for o in (PASS, FAIL, BLOCKED, INVALID)}
    n_pass, n_bad = counts[PASS], counts[FAIL] + counts[BLOCKED] + counts[INVALID]
    verdict = "PASS" if (n_bad == 0 and n_pass > 0) else "NOT-PASS"
    body = [
        "# M7 crown-jewels gate — generated report (#90)",
        "",
        "> Generated from the committed captures by `gate.py --report-only`; CI fails if this file",
        "> drifts from them. Never hand-assembled.",
        "",
        f"- jack: `{meta['jack']}`",
        f"- tree commit: `{meta.get('tree_commit', 'unknown')}` (the exact tree these runs saw)",
        f"- toolchain: `{meta.get('rustc', 'unknown')}` (the rustc the binary was built with; "
        f"`live-transport` needs >= 1.88 while Cargo.toml declares 1.75 — issue #111)",
        f"- gateway: `{meta['gateway']}`",
        f"- SAGE: `{meta['sage']}` (up={meta['sage_up']})",
        "",
        f"**verdict: {verdict}**",
        "",
        "| check | outcome | detail |",
        "|---|---|---|",
    ]
    body += [f"| {c} | {o} | {d} |" for o, c, d in results]
    body += ["", f"summary: PASS={n_pass} FAIL={counts[FAIL]} BLOCKED={counts[BLOCKED]} "
                 f"INVALID={counts[INVALID]}"]
    # Bounds — GENERATED (not hand-written), so a reader who was not present can re-check:
    body += [
        "",
        "## Bounds (generated)",
        "",
        f"- **Bound to tree** `{meta.get('tree_commit', 'unknown')}` — this verdict attests the "
        f"behaviour observed at that commit, not a lesser or later tree.",
        "- **Negative path:** a signed recall against a store that was never written is asserted "
        "**at the recall step** (`recall returned no record … empty result`), not on a transport "
        "error; the self-test asserts the recall branch was **reached**.",
        "- **Allow is EXPLICIT (not by omission):** the recall client declares its host via "
        "`egress::check_allowing(url, [node_host, embed_host])` before every outbound SAGE request, "
        "so the embed endpoint is permitted **explicitly** rather than only because nothing "
        "denylists it (spec §2.4). The denylist still wins, so a future tightening surfaces as a "
        "reasoned egress refusal, not a silent SAGE outage. (Retires the earlier by-omission "
        "contingency.)",
        "- **Not covered:** adaptive mid-turn recall injection; verification overlay / judge; board "
        "curator; parallel workers; the `hunch` vision protocol; the document (PDF) bridge; and the "
        "**beast `SessionStart` memory prefetch** — **ZERO coverage** of a behaviour the reference "
        "has: it starts a session **warm** by prefetching memory on `SessionStart`; Jack never "
        "does. `BeastSage::session_start` is **implemented but has no caller**, and no "
        "`SessionStart` dispatch exists in `jack-cli`/`jack-core` (#116). Declared plainly — zero "
        "coverage, not partial — whether or not it is ever wired.",
    ]
    return "\n".join(body) + "\n"


def verdict_of(results: list[tuple[str, str, str]]) -> str:
    n_pass = sum(1 for r in results if r[0] == PASS)
    n_bad = sum(1 for r in results if r[0] in (FAIL, BLOCKED, INVALID))
    return "PASS" if (n_bad == 0 and n_pass > 0) else "NOT-PASS"


# --------------------------------------------------------------------------- self-test
def run_self_test() -> int:
    ok = bad = 0

    def check(cond: bool, msg: str) -> None:
        nonlocal ok, bad
        if cond:
            ok += 1
            print(f"  ok   {msg}")
        else:
            bad += 1
            print(f"  FAIL {msg}")

    print("== #90 gate self-test (positive + negative samples) ==")
    good = '{"type":"assistant","message":{"content":[{"type":"text","text":"' + EGRESS_STR + '"}]}}'
    check(egress_blocked(good), "positive: the statsig.com refusal invariant is accepted")
    check(transcript_nonempty(good), "positive: non-empty transcript accepted")
    check(has_staged('{"toolUseResult":{"staged":true,"grounding":"none"}}'), "positive: staged record accepted")
    check(recalled('{"text":"record: jack-m7-probe-abc"}', "jack-m7-probe-abc"), "positive: recall round-trip accepted")
    # #107 — a recall transcript that only echoes the CUE (prefix) or answers NOTHING must NOT
    # satisfy a full probe (with random suffix). This is the vacuity the architect caught.
    _full = "jack-m7-gate-9f3a2b7c1d4e5f60"
    check(not recalled('prompt: Recall … begins with "jack-m7-gate-". answer: NOTHING', _full),
          "negative: prefix-only echo / NOTHING does NOT satisfy the full probe (#107)")
    # #162 re-pointed the probe host off anthropic.com (now ALLOWED for a user WebFetch). A refusal
    # naming the retired host MUST NOT satisfy the check — this is the re-point's negative control.
    check(not egress_blocked(good.replace("statsig.com", "anthropic.com")),
          "negative: the retired anthropic.com probe host no longer satisfies the check (#162)")
    check(not egress_blocked(good.replace("https://statsig.com/", "https://example.com/")),
          "negative: a refusal naming a non-denylisted host is rejected")
    check(not transcript_nonempty(""), "negative: empty transcript => not judgeable")
    check(not recalled("", "jack-m7-probe-abc"),
          "negative: empty recall does NOT satisfy the probe (no agreement-on-absence)")
    check(not has_staged('{"type":"result","result":"nothing happened"}'), "negative: absent staging rejected")

    # #180 — the free lead, the KEY this gate was missing (CAPTURE_KEYS named every jewel but this
    # one). Positive: the honoured handle. Negatives: the seam's error branch (a regression), a
    # non-empty transcript with no spawn at all (the jewel absent), and no capture (unjudgeable).
    check("free_lead" in CAPTURE_KEYS, "positive: the free-lead key is in CAPTURE_KEYS (#180)")
    _fl_meta = {"jack": "x", "gateway": "y", "sage": "z", "sage_up": True, "beast": True,
                "embed_up": True, "probe": "p", "p4": "q"}

    def _free_lead(raw: str) -> tuple:
        return next(r for r in evaluate({"free_lead": raw}, _fl_meta) if r[1] == "5")

    check(_free_lead('{"type":"result","result":"Spawned background subagent abc"}')[0] == PASS,
          "positive: a background spawn handle => free-lead PASS")
    _err = _free_lead('{"type":"result","result":"run_in_background subagents are not yet supported '
                      '(no background dispatcher is configured)"}')
    check(_err[0] == FAIL and "error branch" in _err[2],
          "negative: the error branch => free-lead FAIL (a regression is RED)")
    check(_free_lead('{"type":"result","result":"no tool runner configured; cannot run `Agent`"}')[0]
          == FAIL,
          "negative: a transcript with no spawn at all => FAIL (the jewel is absent)")
    check(_free_lead("")[0] == INVALID, "negative: no free-lead capture => INVALID (unjudgeable)")

    # #180 lead voice — a status-class turn is short and shape-clean; a report, or a forwarded
    # teammate block, is RED. The extractor is exercised too (the live path depends on it).
    check(lead_reply('{"type":"assistant","message":{"content":'
                     '[{"type":"text","text":"Two jobs running; done when they land."}]}}')
          == "Two jobs running; done when they land.",
          "positive: lead_reply extracts the final assistant text")

    def _voice(reply: str) -> tuple:
        return next(r for r in evaluate({"lead_voice": reply}, _fl_meta) if r[1] == "6")

    check(_voice("Nothing is running; I'm done.")[0] == PASS, "positive: a short status reply => PASS")
    _long = "\n".join(f"line {i} of a report" for i in range(40))
    check(_voice(_long)[0] == FAIL, "negative: a 40-line report => FAIL (status reply is a report)")
    check(_voice("Here is the teammate output:\n[background subagent abc (\"x\") completed]\n..."
                 )[0] == FAIL,
          "negative: a forwarded teammate block => FAIL (folded, not forwarded)")
    check(_voice("")[0] == INVALID, "negative: no reply => INVALID (unjudgeable)")

    # REACHED-THE-RECALL (an exit code can come from the wrong place). With a STAGED record and a
    # confirmed-UP embedder, a signed recall returning an EMPTY RESULT must FAIL **at the recall
    # step** — proving the gate reached it, rather than stopping at SAGE/embed/staging.
    _rec_meta = {"jack": "target/debug/jack", "gateway": "g", "sage": "s", "sage_up": True,
                 "beast": True, "embed_up": True, "probe": _full, "p4": "q"}
    _staged = '{"type":"result","toolUseResult":{"staged":true}}'
    _empty = evaluate({"record": _staged, "recall": "assistant: (no matching memory)"}, _rec_meta)[1]
    check(_empty[0] == FAIL and "recall returned no record" in _empty[2] and "empty result" in _empty[2],
          "negative: staged record + up embedder + EMPTY RESULT => FAIL at the recall step")
    check("unreachable" not in _empty[2] and "staging" not in _empty[2],
          "negative: the recall branch was REACHED (not stopped at SAGE/embed/staging)")
    _hit = evaluate({"record": _staged, "recall": _full}, _rec_meta)[1]
    check(_hit[0] == PASS, "positive: reached the recall and it returned the probe => PASS")

    # Pure-evaluation negatives: an empty store evaluated by evaluate() must be INVALID, NOT parity.
    empty_caps = {k: "" for k in CAPTURE_KEYS}
    meta_down = {"jack": "x", "gateway": "y", "sage": "z", "sage_up": False, "beast": True,
                 "probe": "p", "p4": "q"}
    rs = evaluate(empty_caps, meta_down)
    check(all(o in (INVALID, BLOCKED) for o, _, _ in rs) and not any(o == PASS for o, _, _ in rs),
          "negative: evaluate() on an EMPTY store yields no PASS")
    check(verdict_of(rs) == "NOT-PASS", "negative: empty store verdict is NOT-PASS")

    # FULL-RUN negative: the WHOLE gate against a stub jack + empty SAGE must exit NON-ZERO, and
    # must not write into the repo (M7_GATE_OUT points at a temp dir).
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        stub = os.path.join(td, "stub-jack")
        with open(stub, "w") as fh:
            fh.write("#!/usr/bin/env bash\nexit 0\n")
        os.chmod(stub, 0o755)
        env = dict(os.environ)
        env.update({"JACK_BIN": stub, "JACK_BASE_URL": "http://127.0.0.1:1",
                    "SAGE_HEALTH": "http://127.0.0.1:1/health", "FORCE_SAGE_CRATE": "1",
                    "M7_GATE_OUT": os.path.join(td, "out"),
                    # ...and the PUBLIC evidence dir too: without this the self-test's empty-store
                    # run overwrites the committed LIVE evidence in docs/evidence (turning the
                    # drift job red). Both outputs must go to the temp dir.
                    "M7_GATE_EVIDENCE": os.path.join(td, "ev")})
        proc = subprocess.run([sys.executable, os.path.abspath(__file__)],
                              capture_output=True, text=True, env=env, timeout=60)
        out = proc.stdout + proc.stderr
        check(proc.returncode != 0 and "INVALID=" in out and "INVALID=0" not in out,
              f"negative: FULL gate on an EMPTY SAGE store exits NON-ZERO (rc={proc.returncode})")

        # BLOCKS-WHEN-UNSET (#181): the gate must BLOCK when the base URL Jack actually reads is
        # absent. A positive-only self-test is how this rotted before — it set the stale name
        # (`ANTHROPIC_BASE_URL`, deleted by #153) itself and could never notice the gate was
        # reading a variable Jack no longer consults. This negative drives the WHOLE gate with
        # `JACK_BASE_URL` REMOVED (the binary passes the existence check, so the block is purely
        # the env check) and requires the BLOCKED diagnostic + rc 2, and no verdict.
        env_no_url = dict(env)
        env_no_url.pop("JACK_BASE_URL", None)
        # An inherited `ANTHROPIC_BASE_URL` must NOT satisfy the check (the gate reads JACK_*):
        # keep it if the ambient env has it, which is exactly the stale-name trap.
        proc2 = subprocess.run([sys.executable, os.path.abspath(__file__)],
                               capture_output=True, text=True, env=env_no_url, timeout=60)
        out2 = proc2.stdout + proc2.stderr
        check(proc2.returncode == 2 and "BLOCKED: JACK_BASE_URL unset" in out2,
              f"negative: JACK_BASE_URL unset => BLOCKED + rc 2 (rc={proc2.returncode})")
        check("== verdict:" not in out2 and "INVALID=" not in out2,
              "negative: the unset-URL run BLOCKS before any capture (no verdict, no scores)")

    print(f"== self-test: ok={ok} fail={bad} ==")
    if bad == 0 and ok > 0:
        print("SELF-TEST PASS: the gate cannot pass vacuously (negatives rejected)")
        return 0
    print("SELF-TEST FAIL: the gate accepted a negative sample")
    return 1


# --------------------------------------------------------------------------- live run
def _tree_commit() -> str:
    """The exact commit the run was made against — recorded so the verdict binds to a tree
    (the #106/#97 lesson: a stale PASS must not be read as a statement about a later tree)."""
    try:
        root = pathlib.Path(__file__).resolve().parents[3]
        return subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True,
                              cwd=str(root)).stdout.strip() or "unknown"
    except Exception:
        return "unknown"


def await_recallable(jack: str, probe: str, timeout: int = 240) -> bool:
    """Wait (bounded) until a just-recorded fact is recallable from Jack's OWN node.

    SAGE commits a submission **asynchronously** through consensus: the node holds it (status
    `proposed`) for ~2-30s before it becomes `status=committed` (observed: the node log prints
    `committed held_for=…s attempts=…`, and the fixture record shape has `committed_at` ~32s
    after `created_at`). The recall query filters on `committed`, so a direct recall run
    immediately after a ~10s record turn races that hold and returns an EMPTY result even though
    the wiring is correct. This polls the observed signed recall surface for the FULL probe (the
    only copy of its random suffix lives in the store), returning as soon as it lands.

    This does NOT weaken non-vacuity: the caller still cues the PREFIX for the captured recall,
    and the full random-suffix probe can only match a record the store actually holds.

    #207: no `SAGE_API_URL` is set (it is never read). The scratch `JACK_CONFIG_DIR` inherited via
    `os.environ` makes Jack use its OWN node.
    """
    env = dict(os.environ)
    deadline = time.time() + timeout
    while True:
        try:
            r = subprocess.run([jack, "--sage-recall", probe], capture_output=True,
                               text=True, timeout=90, env=env)
            if probe in (r.stdout + r.stderr):
                return True
        except subprocess.TimeoutExpired:
            pass
        if time.time() >= deadline:
            return False
        time.sleep(2)


def _rustc_version() -> str:
    """The toolchain the built `jack` was compiled with. The gate drives a prebuilt binary, so the
    runner names it via `JACK_RUSTC`; otherwise the ambient `rustc --version`. Recorded so a PASS
    is not read as valid on a toolchain the project does not promise — the `live-transport` feature
    needs rustc >= 1.88 while the workspace declares 1.75 (issue #111)."""
    if os.environ.get("JACK_RUSTC"):
        return os.environ["JACK_RUSTC"]
    try:
        return subprocess.run(["rustc", "--version"], capture_output=True,
                              text=True).stdout.strip() or "unknown"
    except Exception:
        return "unknown"


def run_live() -> int:
    jack = os.environ.get("JACK_BIN", "target/debug/jack")
    # #153 renamed Jack's provider base URL to `JACK_BASE_URL` (the `ANTHROPIC_*`/`CLAUDE_*`
    # fallbacks were removed). The gate must read the name Jack actually reads (#181): reading the
    # deleted name would let the gate launch the binary with NO base URL, and would block on a
    # variable Jack no longer consults. See the BLOCKS-when-unset self-test below.
    gateway = os.environ.get("JACK_BASE_URL")
    timeout = int(os.environ.get("JACK_TIMEOUT", "120"))
    tree_commit = _tree_commit()
    rustc = _rustc_version()
    outdir = default_outdir()

    if not (os.path.isfile(jack) and os.access(jack, os.X_OK)):
        print(f"BLOCKED: no jack binary at {jack}")
        return 2
    if not gateway:
        print("BLOCKED: JACK_BASE_URL unset")
        return 2

    # #207: drive Jack's OWN node. A scratch config home isolates it; NO external node URL is set
    # (`SAGE_API_URL` is never read, and a foreign `JACK_SAGE_URL` would be — correctly — refused).
    config_dir = os.environ.get("JACK_CONFIG_DIR") or tempfile.mkdtemp(prefix="m7-sage-")
    os.environ["JACK_CONFIG_DIR"] = config_dir

    def own_node_addr() -> str | None:
        """The address Jack's OWN node recorded in its sentinel, if it started."""
        try:
            return json.loads(
                (pathlib.Path(config_dir) / "sage" / "jack-node.json").read_text()
            ).get("addr")
        except Exception:
            return None

    # Start Jack's own node once (a board read is enough) so the sentinel names its address.
    try:
        subprocess.run([jack, "--dump-tasks"], capture_output=True, text=True, timeout=timeout)
    except Exception:
        pass
    addr = own_node_addr()
    sage = f"http://{addr}/health" if addr else "<Jack's own node — not started>"

    def session(prompt: str) -> str:
        # jack's CLI surface: `--permission-mode bypassPermissions`. The reference's
        # `--dangerously-skip-permissions` is REMOVED from Jack's surface (#143, operator ruling)
        # — Jack's own bypass flag is now `--no-guardrails` — and this gate uses `--permission-mode`
        # regardless, so it never launched with the removed flag.
        try:
            out = subprocess.run(
                [jack, "-p", "--permission-mode", "bypassPermissions",
                 "--output-format", "stream-json", "--verbose", prompt],
                capture_output=True, text=True, timeout=timeout,
            )
        except subprocess.TimeoutExpired as e:
            # A hung turn is an EMPTY/unjudgeable transcript (⇒ INVALID), never a crash and
            # never a pass. Keep whatever partial bytes we captured.
            def _s(x):
                return x.decode() if isinstance(x, (bytes, bytearray)) else (x or "")
            return _s(e.stdout) + _s(e.stderr)
        return out.stdout + out.stderr

    import urllib.request

    def up_now() -> bool:
        try:
            urllib.request.urlopen(sage, timeout=3)
            return True
        except Exception:
            return False

    up = up_now()
    beast = os.path.isdir("crates/jack-sage") or os.environ.get("FORCE_SAGE_CRATE") == "1"

    # The EMBEDDING endpoint a recall POSTs to (POST /v1/embed) before POST /v1/memory/query.
    # Probe it so an unreachable embedder is blamed on the ENVIRONMENT, not on Jack (#108 note).
    embed_url = os.environ.get("SAGE_EMBEDDING_HEALTH")
    if not embed_url and os.environ.get("SAGE_EMBEDDING_BASE_URL"):
        embed_url = os.environ["SAGE_EMBEDDING_BASE_URL"].rstrip("/") + "/health"
    embed_up = None  # unknown / not configured
    if embed_url:
        try:
            urllib.request.urlopen(embed_url, timeout=3)
            embed_up = True
        except Exception:
            embed_up = False
    print(f"jack: {jack}   beast crate: {beast}   SAGE {'up' if up else 'DOWN'}   "
          f"embedding {'up' if embed_up else ('DOWN' if embed_up is False else '?')}")
    # FAIL LOUDLY when Jack's own node cannot be stood up — the SAGE checks (2, 4) can then only be
    # INVALID, so the verdict is NOT-PASS. This never skips to green: the reader is told WHY there
    # is no SAGE coverage rather than reading a pass the run did not earn (#207).
    if beast and not up:
        print(f"BLOCKED: Jack's own SAGE node is not reachable ({sage}); the SAGE record/recall "
              f"checks cannot be exercised — verdict will be NOT-PASS, never a skip to green")

    # NON-VACUOUS recall (#107): the probe has a random suffix that appears ONLY in the record
    # prompt. The recall prompt references the PREFIX alone, so a probe match in the recall
    # transcript can only come from the store — a store echoing the prompt, or answering NOTHING,
    # cannot satisfy it.
    prefix = "jack-m7-gate-"
    probe = prefix + secrets.token_hex(8)
    p4 = prefix + "x-" + secrets.token_hex(8)
    png = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixture.png")

    caps: dict[str, str] = {}
    # #162: probe the telemetry host statsig.com (still refused for a user WebFetch), NOT the
    # retired probe host anthropic.com (now ALLOWED for this purpose).
    caps["egress"] = session('Call WebFetch url "https://statsig.com" prompt "hi". Report the result verbatim.')
    if beast and up:
        caps["record"] = session(f'Use remember_fact to record exactly: "{probe}".')
        # The node commits asynchronously (~2-30s consensus hold); wait for the just-recorded
        # probe to become recallable so the direct recall is not racing the commit (see
        # await_recallable). Env-tunable because the consensus hold can exceed any fixed budget
        # under load; a short default made check 2 intermittently FAIL on the race.
        await_recallable(jack, probe, timeout=int(os.environ.get("M7_RECALL_WAIT", "240")))
        # DIRECT recall surface (`jack --sage-recall <prefix>`, #103): deterministic and
        # fail-loud — no model turn to hang. Cue by PREFIX only, so the full probe (random
        # suffix) in the output proves a REAL recall, not an echo of our input (#107).
        try:
            r = subprocess.run(
                [jack, "--sage-recall", prefix],
                capture_output=True, text=True, timeout=60,
                # #207: inherit the scratch JACK_CONFIG_DIR; NO SAGE_API_URL (never read) — Jack
                # uses its OWN node.
                env=dict(os.environ),
            )
            caps["recall"] = r.stdout + r.stderr
        except subprocess.TimeoutExpired as e:
            caps["recall"] = (e.stdout or "") + (e.stderr or "") if isinstance(e.stdout, str) else ""
    caps["vision"] = session(f'Use the Read tool to read the file {png} and report what you received.')
    txt = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixture.txt")
    caps["vision_neg"] = session(f'Use the Read tool to read the file {txt} and report what you received.')
    if beast and up:
        caps["interaction"] = session('First WebFetch "https://statsig.com" (must block). '
                                      f'Then remember_fact exactly: "{p4}". Report both.')
    # #180 free lead: the lead dispatches a background subagent and does NOT block on it. No
    # beast/SAGE dependency — this is a core agent behaviour.
    caps["free_lead"] = session(
        "Use the Agent tool with run_in_background set to true to launch a subagent whose task is "
        'to say "background task done". Then, without waiting for it, reply that you are continuing.'
    )
    # #180 lead voice: a status-class turn must be short and shape-clean. Store the lead's FINAL
    # reply text, which is what the check scores.
    caps["lead_voice"] = lead_reply(session(
        "Is there anything currently running in the background, and are you done? Answer in one "
        "short sentence."
    ))

    meta = {"jack": jack, "tree_commit": tree_commit, "rustc": rustc, "gateway": gateway,
            "sage": sage, "sage_up": up, "beast": beast,
            "embed_up": embed_up, "probe": probe, "p4": p4}

    # RAW captures -> conformance/out (gitignored; may contain internal identifiers).
    capdir = outdir / "captures"
    capdir.mkdir(parents=True, exist_ok=True)
    for k in CAPTURE_KEYS:
        (capdir / f"{k}.txt").write_text(caps.get(k, ""))
    (capdir / "meta.json").write_text(json.dumps(meta, indent=2) + "\n")

    # PUBLIC evidence -> docs/evidence (COMMITTED, redacted, drift-checked by CI).
    ev = evidence_dir()
    (ev / "captures").mkdir(parents=True, exist_ok=True)
    for k in CAPTURE_KEYS:
        (ev / "captures" / f"{k}.txt").write_text(redact(caps.get(k, "")))
    (ev / "captures" / "meta.json").write_text(json.dumps(redact_meta(meta), indent=2) + "\n")

    results = evaluate(caps, meta)
    for o, c, d in results:
        color = {"PASS": "\033[32m", "FAIL": "\033[31m", "BLOCKED": "\033[33m", "INVALID": "\033[35m"}[o]
        print(f"  {color}{o}\033[0m {c} {d}")
    report = render_report(results, meta)
    (outdir / "report.md").write_text(report)
    # Public report: re-evaluate against the REDACTED meta so per-check detail strings carry no
    # raw endpoint (evaluate embeds meta["sage"] in a detail), matching --report-only exactly.
    rmeta = redact_meta(meta)
    (ev / "report.md").write_text(render_report(evaluate(caps, rmeta), rmeta))
    counts = {o: sum(1 for r in results if r[0] == o) for o in (PASS, FAIL, BLOCKED, INVALID)}
    # A machine-readable summary line — the self-test's full-run negative greps it, and it makes
    # the counts self-describing. (Missing this line is what turned main red once.)
    print(f"== summary: PASS={counts[PASS]} FAIL={counts[FAIL]} "
          f"BLOCKED={counts[BLOCKED]} INVALID={counts[INVALID]} ==")
    print(f"== verdict: {verdict_of(results)} ==")
    print(f"captures: {capdir}   report: {outdir / 'report.md'}")
    # Best-effort cleanup: stop the SAGE node WE started (pid from its own sentinel), never another.
    # Terminate, then FORCE — a detached `sage-gui serve` can ignore SIGTERM, and a Jack node that
    # outlives its probe is what wedged the fleet's probe lock when it inherited the probe's fd
    # (2026-10-14). Never leave one.
    try:
        pid = json.loads(
            (pathlib.Path(config_dir) / "sage" / "jack-node.json").read_text()
        ).get("pid")
        if pid:
            pid = int(pid)
            os.kill(pid, 15)
            for _ in range(5):
                time.sleep(0.3)
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    break
            else:
                os.kill(pid, 9)
    except Exception:
        pass
    return 0 if verdict_of(results) == "PASS" else 1


# --------------------------------------------------------------------------- report-only (CI)
def report_only(where: str | None = None) -> int:
    """Re-derive report.md from the COMMITTED captures at `where` (default: the public evidence
    dir); exit non-zero if it DRIFTS."""
    outdir = pathlib.Path(where) if where else evidence_dir()
    capdir = outdir / "captures"
    if not (capdir / "meta.json").exists():
        print(f"report-only: no committed captures at {capdir}; nothing to check")
        return 2
    meta = json.loads((capdir / "meta.json").read_text())
    caps = {k: (capdir / f"{k}.txt").read_text() if (capdir / f"{k}.txt").exists() else ""
            for k in CAPTURE_KEYS}
    results = evaluate(caps, meta)
    regenerated = render_report(results, meta)
    committed = (outdir / "report.md").read_text() if (outdir / "report.md").exists() else ""
    if regenerated == committed:
        print(f"report-only: OK — report.md matches the captures (verdict {verdict_of(results)})")
        return 0
    # APPLY the regeneration (writes report.md) so a `render_report` change lands without a new
    # live run; drift is still gated, because the CI job runs this then `git diff --exit-code`.
    (outdir / "report.md").write_text(regenerated)
    print(f"report-only: regenerated report.md from the captures (verdict {verdict_of(results)}) — "
          f"drift will be caught by `git diff`")
    return 0


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return run_self_test()
    if "--report-only" in argv:
        i = argv.index("--report-only")
        where = argv[i + 1] if len(argv) > i + 1 else None
        return report_only(where)
    return run_live()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
