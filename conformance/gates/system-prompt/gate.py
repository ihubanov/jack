#!/usr/bin/env python3
"""Gate: every Jack turn carries a non-null `system` block naming Jack (#129).

Asserts over two captured wire fixtures (raw captures from conformance/tools/capture_gateway.py):

  provider/129-jack-system.json     post-fix capture  -> the predicate MUST hold
  provider/129-jack-no-system.json  pre-fix  capture  -> the predicate MUST FAIL (negative control)

A gate only ever seen to pass is a claim, not a gate (plan §6.4.1). `--self-test` flips each
fixture in memory — strip the system from the positive, splice a Jack block into the negative,
swap in a non-Jack identity — and requires the predicate to flip with it. It reads fixture DATA
and never re-invokes this script by absolute path, so a copy's self-test tests the copy.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
FIX = os.path.join(ROOT, "conformance", "fixtures", "provider")
POS = os.path.join(FIX, "129-jack-system.json")
NEG = os.path.join(FIX, "129-jack-no-system.json")


def names_jack(system):
    """The predicate: `system` is a non-empty list of text blocks, one of which names Jack."""
    if not isinstance(system, list) or not system:
        return False
    for block in system:
        if (
            isinstance(block, dict)
            and block.get("type") == "text"
            and isinstance(block.get("text"), str)
            and "Jack" in block["text"]
        ):
            return True
    return False


def system_of(doc):
    """The `system` field of a raw capture fixture: parse the recorded body string."""
    body = doc.get("body")
    if isinstance(body, str):
        try:
            return json.loads(body).get("system")
        except ValueError:
            return None
    return doc.get("system")  # a distilled fixture shape, tolerated


def load(path):
    with open(path) as fh:
        return json.load(fh)


def run():
    ok, bad = 0, 0
    for path, expect in ((POS, True), (NEG, False)):
        got = names_jack(system_of(load(path)))
        label = os.path.basename(path)
        if got == expect:
            print(f"ok:   {label} -> {'names Jack' if got else 'no Jack'} (expected)")
            ok += 1
        else:
            print(
                f"FAIL: {label} -> {'names Jack' if got else 'no Jack'}"
                f" (expected {'names Jack' if expect else 'no Jack'})",
                file=sys.stderr,
            )
            bad += 1
    print("PASS" if bad == 0 else "FAIL")
    return 0 if bad == 0 else 1


def self_test():
    """Prove the predicate distinguishes — each mutation must flip the verdict."""
    ok, bad = 0, 0

    def check(cond, msg):
        nonlocal ok, bad
        if cond:
            ok += 1
            print("ok:   " + msg)
        else:
            bad += 1
            print("FAIL: " + msg, file=sys.stderr)

    pos, neg = load(POS), load(NEG)
    check(names_jack(system_of(pos)), "positive fixture satisfies the predicate")
    check(not names_jack(system_of(neg)), "negative fixture fails the predicate")

    # Flip 1: strip the system from the positive -> the predicate must FAIL (guard is live).
    stripped = dict(pos)
    stripped["body"] = json.dumps(
        {k: v for k, v in json.loads(pos["body"]).items() if k != "system"}
    )
    check(not names_jack(system_of(stripped)), "positive with system stripped FAILS (guard is live)")

    # Flip 2: splice a Jack block into the negative -> the predicate must PASS.
    spliced = dict(neg)
    body = json.loads(neg["body"])
    body["system"] = [{"type": "text", "text": "You are Jack."}]
    spliced["body"] = json.dumps(body)
    check(names_jack(system_of(spliced)), "negative with a Jack block PASSES (guard is live)")

    # Flip 3: a non-null but NON-Jack identity must NOT satisfy it (it keys on the name).
    other = dict(pos)
    obody = json.loads(pos["body"])
    obody["system"] = [{"type": "text", "text": "You are a Claude agent, built on Anthropic."}]
    other["body"] = json.dumps(obody)
    check(
        not names_jack(system_of(other)),
        "a non-null, non-Jack identity does NOT satisfy the predicate",
    )

    if bad:
        print(f"SELF-TEST FAIL: {bad} case(s)", file=sys.stderr)
        return 1
    print(f"SELF-TEST PASS: ok={ok} fail=0")
    return 0


def check_one(path):
    """Assert the predicate on ONE fixture and exit non-zero if it does not hold.

    This is the negative-control demonstration: run it against today's pre-fix capture
    (`129-jack-no-system.json`) and the assertion MUST FAIL.
    """
    got = names_jack(system_of(load(path)))
    if got:
        print(f"PASS: {path} names Jack")
        return 0
    print(f"FAIL: {path} carries no non-null system block naming Jack", file=sys.stderr)
    return 1


def main():
    args = sys.argv[1:]
    if "--self-test" in args:
        return self_test()
    if "--fixture" in args:
        return check_one(args[args.index("--fixture") + 1])
    return run()


if __name__ == "__main__":
    sys.exit(main())
