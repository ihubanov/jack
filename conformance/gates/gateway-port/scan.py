#!/usr/bin/env python3
"""Gateway-port gate — the model gateway is served on :8080, and the prose may not drift back to :9510.

WHY THIS EXISTS.  The gateway port sat at 9510 in 31 tracked files: crate doc comments, provider
error-message tests, the wire-capture proxy's default, eight A/B harness launch scripts and their
job YAML, the bench adapter's own embed-port assertion, and one gate document. Nothing asserted the
number, so when the gateway was re-pointed every one of those was silently stale — and the stale
ones are not decoration: `wire_capture_proxy.py` defaults its upstream to the port, `run_ab.py` and
the `job-*.yaml` arms bake it into `base_url`, and `jack_agent.py` derives the embed origin by
REPLACING the port. A port in prose is a knob nobody turns.

TWO DIRECTIONS, because either alone is half a gate.

  1. DRIFT (RED).  The RETIRED port must not appear anywhere on the operative surface. The only
     places it may remain are the DATED RECORDS — `docs/provenance/**` and `ops/shift-log.md` — an
     observation row records what was true when it was written and must not be re-edited, exactly
     the rule the vendor-voice gate applies to its evidence. Everything else is live prose or a
     live default, and a hit there is one more copy that will be wrong next time.

  2. VACUOUS PASS (RED).  Scrubbing the retired port is satisfied by DELETING the port, and a tree
     with no port anywhere is not a port that works. So a set of ANCHORS — the decision points, one
     per surface (code prose, a test arm, a gate doc, the capture tool, a harness default) — must
     each still carry the CURRENT port. An anchor is a (path, regex, why, sample) row: the regex is
     matched against that file, the reason is required (an anchor whose reason is forgotten is an
     anchor nobody can judge), and the sample is a literal line that regex matches, from which the
     self-test builds its green control — so the control cannot drift away from the patterns the way
     a re-derived one would.

Both boundaries are digit-guarded (`(?<!\\d)…)` / `(?!\\d)`) so `18080` is not read as `8080` and a
task id like `95102390` is not read as the retired port.

The surface is what git TRACKS (`git ls-files --cached`), as in `conformance/gates/ip-fixtures/scan.py`:
no filesystem walk, no vendored/build tree, no allowlist to maintain. UNTRACKED-but-not-ignored
files are unioned in (`--others --exclude-standard`), because `--cached` alone skips a file until it
is staged — so during the dev loop the very file you are writing, and the first run on this one, are
invisible and the scan reads green over the change it exists to judge.

Two places are allowed to carry the RETIRED literal, and only these two: this gate's directory
(which must name what it retires) and the dated records below. Both are the gate or the record,
never the product.

  scan.py              # scan the repo; exit 1 on any DRIFT or missing anchor
  scan.py --self-test  # prove both RED branches are reachable on synthetic trees, then scan
  scan.py --list       # print the drift hits, do not judge

Exit: 0 clean; 1 a hit or a missing anchor; 2 usage/precondition error (never a vacuous pass).
"""
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

CURRENT = "8080"
RETIRED = "9510"
RET_RE = re.compile(r"(?<!\d)" + RETIRED + r"(?!\d)")

# Where the RETIRED port may stay: dated observation records, never re-edited to green a gate, and
# the gate itself, which has to name what it retires.
ALLOW = [
    ("docs/provenance/", "observation rows — a dated record says what was true that day"),
    ("ops/shift-log.md", "the shift log — same, a dated journal entry"),
    ("conformance/gates/gateway-port/", "the gate itself must name the port it retires"),
    ("ops/publish-gate.sh", "the publish gate names the port as a CLASS token and plants it in its "
                            "self-test control, so the EXPORT is reddened on it"),
    ("ops/publish-voice-gate.sh", "the voice gate names it the same way, in DENY and its own case "
                                  "template — both would stop testing anything if scrubbed"),
]

# Binary/opaque extensions skipped: a port in a PNG is not prose and not a default.
SKIP_EXT = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico", ".pdf", ".gz", ".zip", ".tar",
            ".woff", ".woff2", ".ttf", ".otf", ".mp4", ".wasm", ".rlib", ".bin"}

# (path, anchor regex, why, sample). One per surface the port lives on — code prose, a provider
# test arm, the judge-line forbidden list, the capture tool's default, a gate doc, a harness
# default, the bench adapter's embed derivation. Losing any one of these is a silently dead knob.
# `sample` is a literal line the regex matches: the self-test builds its green tree from these, so
# the control cannot drift from the patterns the way a re-derived one would.
ANCHORS = [
    ("crates/jack-provider/src/wire.rs", r"The :" + CURRENT + r" gateway",
     "the gateway's HTTP-200-wrapped-error shape is named in the wire adapter's prose",
     "/// The :8080 gateway wraps a backend rejection as HTTP 200."),
    ("crates/jack-provider/src/openai.rs", r"The :" + CURRENT + r" gateway",
     "the same shape in the openai adapter, where the 200-body rejection is decoded",
     "// The :8080 gateway returns the backend's rejection as HTTP 200."),
    ("crates/jack-core/src/exit_stage.rs", r'"' + CURRENT + r'",',
     "the judge line's forbidden-port arm — a judge line must not leak the address",
     '            "8080",'),
    ("crates/jack-core/src/agent.rs", r"gw:" + CURRENT + r"/v1/messages",
     "the transport-error test's endpoint, so the named-port assertion is exercised",
     '        let endpoint = "http://gw:8080/v1/messages";'),
    ("conformance/tools/wire_capture_proxy.py", r"else " + CURRENT,
     "the capture proxy's DEFAULT upstream port — the value a capture runs against",
     "UPP = int(sys.argv[3]) if len(sys.argv) > 3 else 8080"),
    ("conformance/fixtures/provider/README.md", r"<gateway> " + CURRENT,
     "the documented invocation of that proxy, matching its default",
     "python3 conformance/tools/wire_capture_proxy.py 8789 <gateway> 8080 /tmp/wire &"),
    ("conformance/ab/dynmem/run_ab.py", r":?" + CURRENT + r"/v1/chat/completions",
     "an A/B harness chat URL — the arm's endpoint, not a comment about one",
     'CHAT_URL = os.environ.get("DYNMEM_CHAT_URL", "http://172.30.40.9:8080/v1/chat/completions")'),
    ("bench/tbench2-adapter/jack_agent.py", r"http://h:" + CURRENT,
     "the embed origin is DERIVED from this port, so the adapter's own case pins it",
     '        default_embed_origin("http://h:8080"),'),
    ("docs/gates/m8-clean-container-gate.md", r"gw\.internal:" + CURRENT,
     "the m8 gate's recorded refusal line names the endpoint it refused",
     "FAIL: model endpoint gw.internal:8080 (from 'http://gw.internal:8080') is UNREACHABLE:"),
]


def _tracked(root):
    """Tracked files UNIONED with untracked-but-not-ignored ones, sorted and de-duplicated.

    `--cached` alone is the wrong surface for a gate that lands in a worktree: an untracked file
    (this scan on its first run, and every file a lane is still writing) is invisible, so the scan
    reads green over the very change it is meant to judge. `--exclude-standard` keeps build trees
    and `target/` out without a list to maintain.
    """
    seen, out = set(), []
    for extra in ([], ["--others", "--exclude-standard"]):
        r = subprocess.run(["git", "-C", root, "ls-files", "--cached", *extra],
                           capture_output=True, text=True, check=True)
        for ln in r.stdout.splitlines():
            if ln and ln not in seen:
                seen.add(ln)
                out.append(ln)
    return sorted(out)


def _allowed(rel):
    return any(rel.startswith(p) or rel == p.rstrip("/") for p, _ in ALLOW)


def _read(root, rel):
    with open(os.path.join(root, rel), encoding="utf-8", errors="replace") as fh:
        return fh.read()


def scan(root, listing=True):
    hits, missing = [], []
    rels = _tracked(root)
    if not rels:
        print("FAIL: no tracked files — this scan would be vacuous", file=sys.stderr)
        return 1
    for rel in rels:
        if os.path.splitext(rel)[1].lower() in SKIP_EXT:
            continue
        if _allowed(rel):
            continue
        try:
            text = _read(root, rel)
        except OSError:
            continue
        for n, line in enumerate(text.splitlines(), 1):
            if RET_RE.search(line):
                hits.append((rel, n, line.strip()))
                if listing:
                    print(f"DRIFT {rel}:{n}: {line.strip()}")
    # Anchors: the current port must still be load-bearing where it was.
    for rel, pat, why, _sample in ANCHORS:
        path = os.path.join(root, rel)
        if not os.path.isfile(path):
            missing.append((rel, "file is gone", why))
            continue
        if not re.search(pat, _read(root, rel)):
            missing.append((rel, f"no match for /{pat}/", why))
    return 1 if (hits or missing) else 0


def self_test():
    """Both RED branches, on throwaway trees, then the real scan. A gate only ever seen to pass is
    a claim; these are the controls that make the FAIL reproducible."""
    import tempfile
    base = tempfile.mkdtemp(prefix="gwport.")

    def tree(name, files):
        d = os.path.join(base, name)
        os.makedirs(d)
        for rel, body in files.items():
            p = os.path.join(d, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True) if os.path.dirname(p) else None
            with open(p, "w", encoding="utf-8") as fh:
                fh.write(body)
        subprocess.run(["git", "init", "-q", d], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True)
        return d

    # Green control: every anchor satisfied by its own sample line, no retired port.
    good = {rel: sample + "\n" for rel, _pat, _why, sample in ANCHORS}
    green = tree("green", good)
    if scan(green, listing=False) != 0:
        print("SELF-TEST FAIL: gate went RED on a clean synthetic tree.", file=sys.stderr)
        return 1

    # RED (a): the retired port on a live file.
    drift = dict(good)
    drift["crates/x.rs"] = "endpoint http://gw:9510/v1\n"
    if scan(tree("drift", drift), listing=False) == 0:
        print("SELF-TEST FAIL: a retired :9510 in live prose stayed GREEN.", file=sys.stderr)
        return 1

    # RED (b): vacuous pass — the port deleted everywhere.
    gone = {rel: re.sub(r"8080", "PORT", body) for rel, body in good.items()}
    if scan(tree("gone", gone), listing=False) == 0:
        print("SELF-TEST FAIL: the port deleted from every anchor stayed GREEN.", file=sys.stderr)
        return 1

    # Green control (b): the retired port INSIDE a dated record is excused.
    dated = dict(good)
    dated["docs/provenance/x.md"] = "saw :9510 that day\n"
    if scan(tree("dated", dated), listing=False) != 0:
        print("SELF-TEST FAIL: a retired port in docs/provenance/ was flagged (over-broad).",
              file=sys.stderr)
        return 1

    # Boundary control: a longer number is neither port.
    cloud = dict(good)
    cloud["conformance/y.md"] = "port 18080 and task 95102390\n"
    if scan(tree("boundary", cloud), listing=False) != 0:
        print("SELF-TEST FAIL: 18080 was read as 8080, or a numeric id as 9510.", file=sys.stderr)
        return 1

    print("SELF-TEST PASS: drift RED, vacuum RED, dated-record excused, digit boundary held.")
    return 0


def main(argv):
    if not os.path.isdir(ROOT):
        print(f"gateway-port: repo root not found at {ROOT}", file=sys.stderr)
        return 2
    args = set(argv[1:])
    if args - {"--self-test", "--list"}:
        print("usage: scan.py [--self-test] [--list]", file=sys.stderr)
        return 2
    if "--self-test" in args:
        rc = self_test()
        if rc:
            return rc
    if "--list" in args:
        return scan(ROOT)
    rc = scan(ROOT, listing=False)
    if rc:
        print(f"gateway-port: RED — the gateway is :{CURRENT}; a :{RETIRED} above is stale prose or "
              f"a stale default. Fix the hit, or add a dated record to ALLOW with a reason.",
              file=sys.stderr)
    else:
        print(f"gateway-port: GREEN — no stale :{RETIRED} on the operative surface; "
              f"all {len(ANCHORS)} anchors still carry :{CURRENT}.")
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv))
