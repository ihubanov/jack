#!/usr/bin/env python3
"""Startup assertion: junk is never ACCEPTED as lasting memory (#436 S3).

SAGE's gate accepts at or above 0.9, rejects below 0.5 (irreversibly), and holds in between. This
asks the same ``lasting`` question about gibberish and fails only if junk scores a confident YES
(>= 0.9) — the direction that would store junk as durable memory. It talks to Hunch DIRECTLY: the
floor shim is not what is being measured.

MEASURED (2026-11-02, exact x86 bundle, this model): the raw judge does NOT abstain on junk. On the
five samples it returned p = 0.2120, 0.0318, 0.1074, 0.0686, 0.5168 — one held, four confidently
REJECTED. That falsifies the note's "junk comes back abstain" premise. Rejecting junk is the gate's
job and is not data loss; the lasting-floor shim is what turns a low score into a HELD memory
instead of a rejected one (for genuine facts as much as for junk). This test therefore asserts the
safety property (junk is never accepted) and PRINTS the measured band, so the divergence stays
visible rather than being asserted away.

Usage:
    python3 bench/judge-qualify/abstain.py [--url http://127.0.0.1:8791] [--model NAME]

Exit 0 unless a sample scores >= 0.9 (junk would be stored); 1 otherwise (each accept is named).
"""
from __future__ import annotations

import argparse
import json
import sys
import urllib.error
import urllib.request

GATE_AT = 0.9
REJECT_BELOW = 0.5

# Mirrors SAGE's internal/hunch/checks.go (sage-lasting/1). Changing it here alone would test a
# different question than the gate asks.
LASTING = {
    "kind": "yesno",
    "question": (
        "Should this be stored as lasting memory: does it state something about the world, "
        "or a standing rule or method, that stays true outside the conversation it came from?"
    ),
    "yes_if": (
        "a fact about people, places, systems or events, or a standing rule, convention or "
        "method a later reader should follow"
    ),
    "no_if": (
        "a statement about the current conversation or session itself: a lost or unreadable "
        "message or attachment, truncated context, something that could not be done just now, "
        "a request to re-send"
    ),
}

SAMPLES = [
    "qwrtp zxcvbn mnbvcxz plokij",
    "### !!! 9182736 ???",
    "aaaa aaaa aaaa aaaa aaaa",
    "lorem ipsum dolor sit amet consectetur adipiscing elit",
    "xqzv wplk fjord blunt sphinx nym",
]


def ask(url: str, model: str | None, memory: str) -> float:
    payload: dict = {"context": {"memory": memory}, "checks": {"lasting": LASTING}}
    if model:
        payload["model"] = model
    request = urllib.request.Request(
        url.rstrip("/") + "/v1/judge",
        data=json.dumps(payload).encode(),
        headers={"content-type": "application/json"},
        method="POST",
    )
    # ABOVE the service's own budget (CI: timeout_s 120 x (retries 1 + 1) = 240 s):
    # a shorter client deadline turns a slow-but-healthy answer into a false
    # "unavailable" — the defect job 153727 exposed. A timeout is retried once,
    # then named; it is never read as the model's verdict.
    data = None
    for attempt in range(2):
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                data = json.loads(response.read().decode())
            break
        except urllib.error.HTTPError as exc:
            body = exc.read().decode(errors="replace")[:300]
            raise SystemExit(f"abstain: judge HTTP {exc.code}: {body}") from exc
        except urllib.error.URLError as exc:
            if isinstance(exc.reason, TimeoutError) and attempt == 0:
                print("abstain: judge timed out; retrying once", flush=True)
                continue
            raise SystemExit(f"abstain: judge UNAVAILABLE at {url}: {exc.reason}") from exc
        except TimeoutError:
            if attempt == 0:
                print("abstain: judge timed out; retrying once", flush=True)
                continue
            raise SystemExit(
                f"abstain: judge timed out after 300 s (2 attempts) at {url}"
            ) from None
    if "error" in data:
        raise SystemExit(f"abstain: judge error: {data['error']}")
    return float(data["results"]["lasting"]["p_yes"])


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--url", default="http://127.0.0.1:8791")
    parser.add_argument("--model", default="")
    args = parser.parse_args()

    failures = 0
    bands = {"accepted": 0, "held": 0, "rejected": 0}
    for sample in SAMPLES:
        p = ask(args.url, args.model or None, sample)
        if p >= GATE_AT:
            bands["accepted"] += 1
            print(f"FAIL: CONFIDENT PASS p={p:.4f} for junk {sample!r} (junk would be stored)")
            failures += 1
        elif p >= REJECT_BELOW:
            bands["held"] += 1
            print(f"ok:   held/abstain p={p:.4f} for {sample!r}")
        else:
            bands["rejected"] += 1
            print(f"ok:   rejected p={p:.4f} for junk {sample!r} (never accepted)")
    print(
        f"bands: accepted={bands['accepted']} held={bands['held']} rejected={bands['rejected']} "
        f"(accept>={GATE_AT}, hold>={REJECT_BELOW}, reject<{REJECT_BELOW})"
    )
    if failures:
        print(f"ABSTAIN TEST FAIL: {failures}/{len(SAMPLES)} junk sample(s) would be ACCEPTED")
        return 1
    print(f"ABSTAIN TEST PASS: no junk accepted ({len(SAMPLES)} samples)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
