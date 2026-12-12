#!/usr/bin/env python3
"""SAGE federation privacy gate (#71). Stdlib only; no Cargo, no network.

The requirement: org knowledge shared, private memory private. Federation ships (#683) but there
is no spec, so the fences that keep a private memory from crossing are unnamed and ungraded. This
gate pins them, and pins them in the direction that FAILS CLOSED.

  fence_default   FEDERATION_ENV unset/local/unknown => LOCAL. The knob can never be read into a
                  federated recall by accident, and an unrecognised value is not a guess.
  fence_no_peers  resolve_federation on `Ok(0)` sends NOTHING federated and states one reason.
                  A node with nowhere to go never posts a federated ask.
  fence_scope     the recall body's domain is the caller's `domain` or "" — and is NOT injected
                  anywhere in resolve_federation. The unscoped default is what makes gap G1
                  real; if a fix starts injecting a domain, THIS is what says so.
  ownership       a hub is a peer, never the transport. `owns_url` must reach the pinning verdict
                  for https and the sentinel test locally, so neither arm can be satisfied by a
                  remote hub.
  behaviour       the three tests that prove the fences behaviourally must exist by name, so the
                  gate is not a source scan pretending to be an execution.
  coherence       the spec must still name G1 and G3 while they are open, and state the
                  hub-is-a-peer rule. A page that quietly drops an open gap fails here.

The fences' behaviour is proven by `cargo test` in CI (#412 forbids building here), so this gate
pins the STRUCTURE the behaviour needs and requires the named tests to exist.

  check.py --self-test   # prove every check goes RED when it should
  check.py               # run every check against this worktree

Exit: 0 clean; 1 a violation (or a self-test failure).
"""
import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))

WIRE = "crates/jack-sage/src/wire.rs"
NODE = "crates/jack-cli/src/sage_node.rs"
SPEC = "docs/spec/sage/federation.md"

# The behavioural half. CI's `test` job runs these; the names are duplicated on purpose so a
# rename has to be noticed here too.
OFF_TEST = "federation_off_sends_nothing_new_even_when_the_caller_asks"
ON_TEST = "federation_on_with_a_live_node_sends_scope_and_chains"
DEGRADE_TEST = "federation_on_with_the_listener_absent_degrades_to_local"


def _read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


def _body(text):
    """The `federation_scope_from` body, so a match cannot come from a neighbouring fn."""
    start = text.find("pub fn federation_scope_from")
    if start < 0:
        return ""
    end = text.find("\n}", start)
    return text[start:end if end > 0 else start + 800]


# ---------------------------------------------------------------------------------
# checks
# ---------------------------------------------------------------------------------
def check_fence_default(wire_text):
    out = []
    body = _body(wire_text)
    if not body:
        out.append("federation_scope_from is gone; the default-local fence cannot be checked")
        return out
    if not re.search(r'_ => None', body):
        out.append(
            "federation_scope_from has no `_ => None`: an unset or unrecognised value would no "
            "longer fall back to LOCAL (#71)"
        )
    if "RecallScope::Local" in body:
        out.append(
            "federation_scope_from returns RecallScope::Local explicitly; None IS local and two "
            "spellings drift apart (#71)"
        )
    for word in ("auto", "federated"):
        if word not in body:
            out.append("federation_scope_from no longer recognises %r (#71)" % word)
    return out


def check_fence_no_peers(wire_text):
    out = []
    start = wire_text.find("fn resolve_federation")
    if start < 0:
        out.append("resolve_federation is gone; the no-peers fence cannot be checked")
        return out
    body = wire_text[start : start + 1200]
    if not re.search(r"Ok\(0\)", body):
        out.append(
            "resolve_federation no longer special-cases `Ok(0)` peers: a node with nowhere to go "
            "would post a federated ask (#71)"
        )
    if "FederationSend::default()" not in body:
        out.append(
            "the `Ok(0)` arm does not send FederationSend::default(); a federated key would ride "
            "the body with no peer to serve it (#71)"
        )
    if "federation_degrade(" not in body:
        out.append("the `Ok(0)` arm states no degrade reason (#71)")
    return out


def check_fence_scope(wire_text):
    out = []
    line = re.search(r"domain_tag: request\.domain\.clone\(\)\.unwrap_or_default\(\)", wire_text)
    if not line:
        out.append(
            "the recall body no longer says `domain_tag: request.domain…unwrap_or_default()`; the "
            "unscoped default is gap G1 and the spec describes it (#71)"
        )
    start = wire_text.find("fn resolve_federation")
    if start > 0:
        body = wire_text[start : start + 1200]
        if "domain" in body:
            out.append(
                "resolve_federation now mentions a domain: G1 may be FIXED — update the spec's "
                "§6 fence 4 and §7 G1 in the same change (#71)"
            )
    return out


def _fn_body(text, name, span=1200):
    """One function's body, so a match cannot come from a neighbouring fn in the same file."""
    start = text.find("fn %s" % name)
    return "" if start < 0 else text[start : start + span]


def check_ownership(node_text):
    out = []
    if not re.search(r"fn owns_url\([^)]*\)[^{]*\{\s*node_verdict\([^)]*\)\.is_admitted\(\)", node_text):
        out.append(
            "owns_url no longer delegates to node_verdict().is_admitted(): the pinning arm and the "
            "sentinel arm can drift (#71, #691)"
        )
    verdict = _fn_body(node_text, "node_verdict")
    if not verdict:
        out.append("node_verdict is gone; neither admission arm can be checked (#71)")
        return out
    # Scoped to the arm that DECIDES: `https://` also appears in the refusal strings, so a
    # file-wide match would stay green after the arm itself was deleted.
    if "https://" not in verdict:
        out.append("node_verdict no longer enters the https arm, so a pinned remote is refused (#71)")
    if "node_is_jacks(" not in verdict:
        out.append("node_verdict no longer runs the local sentinel arm; a remote hub could satisfy it (#71)")
    return out


def check_behaviour(wire_text):
    out = []
    for name in (OFF_TEST, ON_TEST, DEGRADE_TEST):
        if not re.search(r"fn %s\(" % name, wire_text):
            out.append("the behavioural test `%s` is missing (#71)" % name)
    return out


def check_coherence(spec_text):
    out = []
    for gap in ("G1", "G3"):
        if gap not in spec_text:
            out.append(
                "the spec no longer names open gap %s; the page has drifted ahead of the code "
                "(#71)" % gap
            )
    # The rule is written as a blockquote that wraps onto a second `> ` line, so allow the marker.
    if not re.search(r"hub is a peer[^.]{0,40}never the\s+>\s*transport", spec_text, re.S):
        out.append("the spec no longer states that a hub is a peer, never the transport (#71)")
    if "#89" not in spec_text:
        out.append("the spec no longer links the guide agent (#89): the guide describes this page")
    if "sage-client.md" not in spec_text:
        out.append("the spec no longer cites sage-client.md, the surface it is grounded in")
    return out


ALL = (
    ("fence_default", lambda: check_fence_default(_read(WIRE))),
    ("fence_no_peers", lambda: check_fence_no_peers(_read(WIRE))),
    ("fence_scope", lambda: check_fence_scope(_read(WIRE))),
    ("ownership", lambda: check_ownership(_read(NODE))),
    ("behaviour", lambda: check_behaviour(_read(WIRE))),
    ("coherence", lambda: check_coherence(_read(SPEC))),
)


# ---------------------------------------------------------------------------------
# self-test: make every RED above reachable
# ---------------------------------------------------------------------------------
def _self_test():
    failed = 0

    def expect(label, violations, want_red):
        nonlocal failed
        got_red = bool(violations)
        print(("  ok   " if got_red == want_red else "  FAIL ") + label)
        if got_red != want_red:
            failed += 1
            for v in violations:
                print("        " + v)

    wire = _read(WIRE)
    node = _read(NODE)
    spec = _read(SPEC)

    print("self-test: the real tree is clean")
    expect("real fence_default", check_fence_default(wire), False)
    expect("real fence_no_peers", check_fence_no_peers(wire), False)
    expect("real ownership", check_ownership(node), False)
    expect("real behaviour", check_behaviour(wire), False)
    expect("real coherence", check_coherence(spec), False)

    print("self-test: fence_default")
    expect(
        "no catch-all arm -> RED",
        check_fence_default(wire.replace("        _ => None,", "")),
        True,
    )
    expect(
        "explicit Local spelling -> RED",
        check_fence_default(wire.replace('Some("auto") => Some(RecallScope::Auto),', 'Some("auto") => Some(RecallScope::Local),')),
        True,
    )

    print("self-test: fence_no_peers")
    expect(
        "no Ok(0) arm -> RED",
        check_fence_no_peers(wire.replace("Ok(0) => FederationRecall {", "Ok(_) => FederationRecall {")),
        True,
    )
    # Target the CALL SITE, not the `fn federation_degrade(` definition, which is earlier in the
    # file: a bare replace(…,1) would leave the arm's own call intact and stay green.
    expect(
        "degrades without a reason -> RED",
        check_fence_no_peers(wire.replace("note: Some(federation_degrade(", "note: Some(format!(")),
        True,
    )

    print("self-test: fence_scope")
    expect(
        "body domain default removed -> RED",
        check_fence_scope(wire.replace("domain_tag: request.domain.clone().unwrap_or_default()", "domain_tag: String::new()")),
        True,
    )

    print("self-test: ownership")
    expect(
        "owns_url stops delegating -> RED",
        check_ownership(node.replace("node_verdict(url).is_admitted()", "false")),
        True,
    )
    expect(
        "https arm removed -> RED",
        check_ownership(node.replace('starts_with("https://")', 'starts_with("http://")')),
        True,
    )

    print("self-test: behaviour")
    expect(
        "a named test missing -> RED",
        check_behaviour(wire.replace(DEGRADE_TEST, "something_else")),
        True,
    )

    print("self-test: coherence")
    expect("gap G1 dropped -> RED", check_coherence(spec.replace("G1", "g1")), True)
    expect("gap G3 dropped -> RED", check_coherence(spec.replace("G3", "g3")), True)
    # Perturb the phrase that sits on ONE line: the rule wraps as `never the` / `> transport`, so
    # replacing the joined sentence would match nothing and the tree would stay green.
    expect(
        "hub-as-peer rule dropped -> RED",
        check_coherence(spec.replace("hub is a peer", "hub can be a transport")),
        True,
    )
    expect("guide link dropped -> RED", check_coherence(spec.replace("#89", "some issue")), True)

    print("self-test: %s" % ("GREEN" if not failed else "RED"))
    return 1 if failed else 0


def main():
    ap = argparse.ArgumentParser(description="SAGE federation privacy gate (#71)")
    ap.add_argument("--self-test", action="store_true", help="prove every check goes RED when it should")
    args = ap.parse_args()
    if args.self_test:
        return _self_test()

    violations = []
    for _name, fn in ALL:
        violations += fn()

    if violations:
        print("FAIL: a private memory is not fenced from crossing (#71):", file=sys.stderr)
        for v in violations:
            print("  - " + v, file=sys.stderr)
        return 1
    print("sage-federation-privacy: the four fences hold; a hub is a peer, never the transport")
    return 0


if __name__ == "__main__":
    sys.exit(main())
