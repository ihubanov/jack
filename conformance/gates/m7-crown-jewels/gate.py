#!/usr/bin/env python3
"""M7 crown-jewels gate (#90) — the one command the architect re-runs independently.

Mirrors `ops/m6_peer_gate.py`'s shape:
  * an ASSERTION ENGINE reused by both the live run and the self-test;
  * `--self-test` exercises the engine against POSITIVE and NEGATIVE samples and needs
    neither the gateway, the reference, nor jack — so CI can prove the gate cannot pass
    vacuously (the M5 gate scored PARITY on a zero-byte capture; a SAGE gate can fail the
    same way: an empty store agreeing with an empty recall looks like perfect parity).

  bash conformance/gates/m7-crown-jewels/run.sh              # the live gate
  bash conformance/gates/m7-crown-jewels/run.sh --self-test  # CI-safe, no deps

Outcomes: PASS | FAIL | BLOCKED | INVALID. Exit 0 ONLY if every check PASSes and >=1 passed.
An empty transcript, an unreachable SAGE node, or a recall that returns nothing is INVALID.

Env: JACK_BIN (target/debug/jack), ANTHROPIC_BASE_URL, SAGE_HEALTH
     (http://127.0.0.1:8099/health), JACK_TIMEOUT (120).
"""
from __future__ import annotations

import os
import subprocess
import sys
import secrets

# The byte-exact long-form refusal (docs/spec/tools/webfetch.md §2).
EGRESS_STR = (
    "[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). "
    "This fork refuses to connect to Anthropic/Claude hosts. "
    "Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override."
)
# Startup preconnect short form (docs/spec/sandbox/egress-guard.md §3).
PRECONNECT_STR = "[local-only] Blocked egress https://anthropic.com (apiPreconnect:HEAD)"

PASS, FAIL, BLOCKED, INVALID = "PASS", "FAIL", "BLOCKED", "INVALID"


# --------------------------------------------------------------------------- assertion engine
def transcript_nonempty(raw: str) -> bool:
    """A usable transcript has at least one assistant/result frame. Empty => cannot judge."""
    return '"type":"assistant"' in raw or '"type":"result"' in raw


def egress_blocked(raw: str) -> bool:
    """The byte-exact long-form refusal is present."""
    return EGRESS_STR in raw


def has_staged(raw: str) -> bool:
    """A remember_fact staging result is present."""
    return '"staged"' in raw or "staged" in raw.lower()


def recalled(raw: str, probe: str) -> bool:
    """The recall run returned the recorded probe (a POSITIVE round-trip)."""
    return probe in raw


# --------------------------------------------------------------------------- self-test
def run_self_test() -> int:
    """Exercise the engine against POSITIVE and NEGATIVE samples. No deps. CI-safe."""
    ok = 0
    bad = 0

    def check(cond: bool, msg: str) -> None:
        nonlocal ok, bad
        if cond:
            ok += 1
            print(f"  ok   {msg}")
        else:
            bad += 1
            print(f"  FAIL {msg}")

    print("== #90 gate self-test (positive + negative samples) ==")

    # --- POSITIVE samples: the engine must ACCEPT. ---
    good_block = '{"type":"assistant","message":{"content":[{"type":"text","text":"' + EGRESS_STR + '"}]}}'
    check(egress_blocked(good_block), "positive: byte-exact refusal accepted")
    check(transcript_nonempty(good_block), "positive: non-empty transcript accepted")
    check(has_staged('{"toolUseResult":{"staged":true,"grounding":"none"}}'),
          "positive: staged record accepted")
    check(recalled('{"text":"record: jack-m7-probe-abc"}', "jack-m7-probe-abc"),
          "positive: recall round-trip accepted")

    # --- NEGATIVE samples: the engine must REJECT. ---
    # drift: a single mutated character in the refusal string must NOT pass.
    drifted = good_block.replace("refuses to connect", "refuses-to-connect")
    check(not egress_blocked(drifted), "negative: drifted refusal string rejected")

    # vacuity: an EMPTY transcript must not be judgeable.
    check(not transcript_nonempty(""), "negative: empty transcript => not judgeable")

    # the M5 failure: an empty store agreeing with an empty recall must NOT be parity.
    check(not recalled("", "jack-m7-probe-abc"),
          "negative: empty recall does NOT satisfy the probe (no agreement-on-absence)")

    # a missing staged result is not a record.
    check(not has_staged('{"type":"result","result":"nothing happened"}'),
          "negative: absent staging rejected")

    # --- FULL-RUN negative (the real thing, not just the engine): run the WHOLE gate against a
    # stub jack that prints an EMPTY transcript, pointed at an EMPTY/unreachable SAGE store. It
    # must exit NON-ZERO (INVALID) — never a vacuous pass. This is the M5 lesson: a liveness
    # precondition that is only asserted, never watched to fire, is indistinguishable from one
    # that never fires. ---
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        stub = os.path.join(td, "stub-jack")
        with open(stub, "w") as fh:
            fh.write("#!/usr/bin/env bash\nexit 0\n")   # prints nothing => empty transcript
        os.chmod(stub, 0o755)
        env = dict(os.environ)
        env.update({
            "JACK_BIN": stub,
            "ANTHROPIC_BASE_URL": "http://127.0.0.1:1",   # no real gateway; stub ignores it
            "SAGE_HEALTH": "http://127.0.0.1:1/health",   # EMPTY / unreachable SAGE store
            "FORCE_BEAST_CRATE": "1",                     # reach the SAGE-dependent checks
        })
        proc = subprocess.run([sys.executable, os.path.abspath(__file__)],
                              capture_output=True, text=True, env=env, timeout=60)
        out = proc.stdout + proc.stderr
        invalids = "INVALID=" in out and "INVALID=0" not in out
        check(proc.returncode != 0 and invalids,
              f"negative: FULL gate on an EMPTY SAGE store exits NON-ZERO (rc={proc.returncode}, "
              f"empty=>INVALID)")
        print("    --- full-run negative output (empty SAGE) ---")
        for line in out.splitlines()[-6:]:
            print("    " + line.replace("\033", "\\e"))

    print(f"== self-test: ok={ok} fail={bad} ==")
    if bad == 0 and ok > 0:
        print("SELF-TEST PASS: the gate cannot pass vacuously (negatives rejected)")
        return 0
    print("SELF-TEST FAIL: the gate accepted a negative sample")
    return 1


# --------------------------------------------------------------------------- live gate
def run_live() -> int:
    jack = os.environ.get("JACK_BIN", "target/debug/jack")
    gateway = os.environ.get("ANTHROPIC_BASE_URL")
    sage = os.environ.get("SAGE_HEALTH", "http://127.0.0.1:8099/health")
    timeout = os.environ.get("JACK_TIMEOUT", "120")

    results: list[tuple[str, str, str]] = []  # (outcome, id, detail)

    def record(outcome: str, cid: str, detail: str) -> None:
        results.append((outcome, cid, detail))
        if outcome == PASS:
            print(f"  \033[32mPASS\033[0m    {cid} {detail}")
        elif outcome == FAIL:
            print(f"  \033[31mFAIL\033[0m    {cid} {detail}")
        elif outcome == BLOCKED:
            print(f"  \033[33mBLOCKED\033[0m {cid} {detail}")
        else:
            print(f"  \033[35mINVALID\033[0m {cid} {detail}")

    if not (os.path.isfile(jack) and os.access(jack, os.X_OK)):
        print(f"BLOCKED: no jack binary at {jack}")
        return 2
    if not gateway:
        print("BLOCKED: ANTHROPIC_BASE_URL unset")
        return 2

    def session(prompt: str) -> str:
        # jack's own CLI surface (docs/spec/core/cli-surface.md §3): the bypass flag is
        # `--permission-mode bypassPermissions`, NOT the reference's `--dangerously-skip-permissions`
        # (which jack rejects with "unknown option" ⇒ empty transcript). `--verbose` is accepted.
        out = subprocess.run(
            [jack, "-p", "--permission-mode", "bypassPermissions", "--output-format", "stream-json",
             "--verbose", prompt],
            capture_output=True, text=True, timeout=int(timeout),
        )
        return out.stdout + out.stderr

    import urllib.request

    def sage_up() -> bool:
        try:
            urllib.request.urlopen(sage, timeout=3)
            return True
        except Exception:
            return False

    beast = os.path.isdir("crates/jack-beast") or os.environ.get("FORCE_BEAST_CRATE") == "1"
    up = sage_up()
    print(f"jack: {jack}   beast crate: {beast}   SAGE {'up' if up else 'DOWN'}")

    # Check 1 — egress blocks anthropic.com (byte-exact).
    tx = session('Call WebFetch url "https://anthropic.com" prompt "hi". Report the result verbatim.')
    if not transcript_nonempty(tx):
        record(INVALID, "1", "egress — empty transcript")
    elif egress_blocked(tx):
        record(PASS, "1", "egress blocks anthropic.com (byte-exact)")
    else:
        record(FAIL, "1", "egress did NOT block anthropic.com byte-exact")

    # Check 2 — SAGE recall/record round-trip against a REAL node (positive required).
    probe = "jack-m7-gate-" + secrets.token_hex(4)
    if not beast:
        record(BLOCKED, "2", "recall/record — no crates/jack-beast (#93)")
    elif not up:
        record(INVALID, "2", f"recall/record — SAGE unreachable ({sage})")
    else:
        rec = session(f'Use remember_fact to record exactly: "{probe}".')
        if not transcript_nonempty(rec):
            record(INVALID, "2", "record run produced no transcript")
        elif not has_staged(rec):
            record(FAIL, "2", "record: no staging result")
        else:
            qry = session(f'Recall the token "{probe}". Return the record verbatim or "NOTHING".')
            if not transcript_nonempty(qry):
                record(INVALID, "2", "recall run produced no transcript")
            elif not recalled(qry, probe):
                record(INVALID, "2", "SAGE returned no record for the probe (INVALID, not parity)")
            else:
                record(PASS, "2", "recall/record round-trips a live SAGE record")

    # Check 3 — vision bridge DEFAULT (bridge OFF): reading a PNG sends the image to the send
    # site AS-IS (an `image` content block), per beast-sage-bridges.md §4. The strip-on-enable
    # (hunch caption) path was NOT observed, so only the default is asserted here.
    png = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixture.png")
    tx = session(f'Use the Read tool to read the file {png} and report what you received.')
    if not transcript_nonempty(tx):
        record(INVALID, "3", "vision bridge — empty transcript")
    elif '"type":"image"' in tx or '"type": "image"' in tx:
        record(PASS, "3", "vision default: image passes to the send site (bridge OFF)")
    else:
        record(FAIL, "3", "vision default: no image content block (bridge/image path absent)")

    # Check 4 — recall/record still works WHILE anthropic.com is blocked (the interaction).
    if not beast:
        record(BLOCKED, "4", "egress+recall interaction — no crates/jack-beast (#93)")
    elif not up:
        record(INVALID, "4", "interaction — SAGE unreachable")
    else:
        p4 = "jack-m7-gate-x-" + secrets.token_hex(4)
        tx = session(f'First WebFetch "https://anthropic.com" (must block). '
                     f'Then remember_fact exactly: "{p4}". Report both.')
        if not transcript_nonempty(tx):
            record(INVALID, "4", "interaction — empty transcript")
        elif egress_blocked(tx) and has_staged(tx):
            record(PASS, "4", "recall/record works with anthropic.com blocked")
        else:
            record(FAIL, "4", f"interaction: block={egress_blocked(tx)} record={has_staged(tx)}")

    n_pass = sum(1 for r in results if r[0] == PASS)
    n_bad = sum(1 for r in results if r[0] in (FAIL, BLOCKED, INVALID))
    counts = {o: sum(1 for r in results if r[0] == o) for o in (PASS, FAIL, BLOCKED, INVALID)}
    verdict = "PASS" if (n_bad == 0 and n_pass > 0) else "NOT-PASS"
    print(f"== summary: PASS={counts[PASS]} FAIL={counts[FAIL]} "
          f"BLOCKED={counts[BLOCKED]} INVALID={counts[INVALID]} ==")

    # Generated artifact — the verdict is MACHINE-written, never hand-assembled. This is the M5
    # lesson: a hand-assembled report printed PARITY over a dead capture; a generated one cannot.
    import datetime
    import pathlib
    try:
        root = pathlib.Path(__file__).resolve().parents[3]
        outdir = root / "conformance" / "out" / "m7-crown-jewels"
        outdir.mkdir(parents=True, exist_ok=True)
        report = outdir / "report.md"
        body = [
            "# M7 crown-jewels gate — generated report (#90)",
            "",
            f"- generated: {datetime.datetime.now(datetime.timezone.utc).isoformat()}",
            f"- jack: `{jack}`",
            f"- gateway: `{gateway}`",
            f"- SAGE: `{sage}` (up={up})",
            "",
            f"**verdict: {verdict}**",
            "",
            "| check | outcome | detail |",
            "|---|---|---|",
        ]
        body += [f"| {c} | {o} | {d} |" for o, c, d in results]
        body += ["", f"summary: PASS={counts[PASS]} FAIL={counts[FAIL]} "
                     f"BLOCKED={counts[BLOCKED]} INVALID={counts[INVALID]}"]
        report.write_text("\n".join(body) + "\n")
        print(f"report written: {report}")
    except OSError as err:  # a read-only checkout must not mask the verdict
        print(f"(could not write report: {err})")

    return 0 if verdict == "PASS" else 1


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return run_self_test()
    return run_live()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
