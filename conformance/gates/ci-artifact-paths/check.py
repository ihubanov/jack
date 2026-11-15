#!/usr/bin/env python3
"""ci-artifact-paths gate (#295) — a job that produces an `artifacts/` directory must UPLOAD it.

WHY THIS EXISTS. The `tui-parity` job on main `099e3f42` RECORDED eleven capture directories and
UPLOADED eight. Re-parsed with `yaml.safe_load`:

    recorded (11): tui-capture-160x40, -u1, -u6, -u6-fold, -u7, -u8, -u8-fence, -u8-lines,
                   -u8-marked, -u8-para, -u8-quote
    uploaded ( 8): tui-capture-160x40, -u1, -u6, -u6-fold, -u7, -u8, -u8-lines, -u8-para
    missing  ( 3): tui-capture-u8-fence, tui-capture-u8-marked, tui-capture-u8-quote

The mechanism is the `artifacts: paths` list, not a recording failure: the job's script runs
`--record "$CI_PROJECT_DIR/artifacts/tui-capture-u8-marked/capture"` and writes the grid, and then
the upload list simply never names that directory. Downloaded job artifact 242726 (pipeline 10226,
`success`) carries SEVEN capture dirs and none of the three above — the grids were produced and
thrown away by a GREEN job.

WHY IT SURVIVED, and why this gate exists rather than a YAML re-read. A capture dir that is recorded
into `artifacts/` but not uploaded is silent BY CONSTRUCTION: nothing in the job's own output
mentions the upload list, the job is green, and the only observable is a directory missing from an
artifact a human would have to download and list. Three separate #295 slices landed that way, and
each one's chain README says the capture "must carry real CI provenance, so it is recorded by the
`tui-parity` job and committed from that job's artifact" — so the intended path was broken and the
chain stayed README-only indefinitely.

THE INVARIANT, mechanically: for every job in `.gitlab-ci.yml`,

    { every `artifacts/<name>` the job references in its script/variables }
        IS A SUBSET OF
    { every path the job uploads in `artifacts: paths` }

The left set is what the job claims to PRODUCE (a reference to an `artifacts/` path in a job's own
script is a production claim — that is what these paths are for); the right set is what survives
the job. A coverage test, not equality: an upload may be a parent directory or a glob.

`artifacts: paths` is also the ONLY mechanism GitLab offers here, so the gate cannot be satisfied by
a comment or a README — the fix is a line in the list the runner reads.

TWO READERS, AND THEY MUST AGREE. The brief for this gate asked for `yaml.safe_load`, and that is
the reader used whenever PyYAML is importable. It is NOT importable in `rust:1-bookworm`, the image
every lint gate runs in — and `lint-gates` carries `before_script: []`, so its own comment records
that an `apt-get update` there dies on DNS ("Could not resolve 'deb.debian.org'") and exits 0
anyway. A gate that needs an install is the gate that stops running the day the install breaks
(`ci-needs-coherence` states the same rule). So there is a second, stdlib-only reader that parses
the two things the invariant needs — a job's non-`artifacts:` text, and its `artifacts: paths` —
and the two are CROSS-CHECKED whenever PyYAML is present. A disagreement is a RED, never a silent
pick: a reader bug would otherwise make this gate green about the wrong file.

Stdlib only in the path that runs. No Cargo, no network, no writes.

    check.py                 # PASS(0) / FAIL(1) against .gitlab-ci.yml
    check.py --self-test     # prove RED is reachable (synthetic trees AND the real pre-fix shape)
    check.py --ci <path>     # judge another file (used by --self-test)
"""
import argparse
import fnmatch
import os
import re
import sys

CI_REL = ".gitlab-ci.yml"

# A reference to an `artifacts/` path that names a directory. Two accepted spellings, and ONLY
# these two:
#   * `$CI_PROJECT_DIR/artifacts/<name>` — how every job in this file spells an absolute output,
#   * a bare `artifacts/<name>` at a token boundary — how the inline `python -c` payloads spell it.
# The lookbehind is load-bearing: `.../-/jobs/$CI_JOB_ID/artifacts/raw/artifacts/rustfmt.patch`
# (the download URL `fmt-clippy` PRINTS) contains two `/artifacts/` substrings that are not outputs.
# Matching them would demand an upload of `artifacts/raw` and red a correct job.
_REF = re.compile(r"(?:\$CI_PROJECT_DIR/|(?<![/\w]))artifacts/([A-Za-z0-9_.\-]+)")


def _refs(text):
    """Every `artifacts/<name>` output referenced in `text`."""
    return {"artifacts/" + m.group(1) for m in _REF.finditer(text or "")}


def _norm_upload(path):
    """An upload entry normalised for the coverage test: no trailing slash, no `./`."""
    p = str(path).strip().strip("'\"")
    while p.endswith("/"):
        p = p[:-1]
    return p


def _covered(produced, uploads):
    """True when some upload entry covers `produced` (exact, parent directory, or glob)."""
    for up in uploads:
        if up == produced:
            return True
        if produced.startswith(up + "/"):
            return True
        if any(c in up for c in "*?[") and fnmatch.fnmatchcase(produced, up):
            return True
    return False


# ---------------------------------------------------------------------------------------------
# Reader 1 — stdlib. Reads only what the invariant needs, and FAILS LOUD rather than shrugging.
# ---------------------------------------------------------------------------------------------
_JOB_KEY = re.compile(r"^([A-Za-z0-9_.\-]+):\s*(.*)$")


def _indent(line):
    return len(line) - len(line.lstrip(" "))


def _strip_comment(line):
    """Drop a trailing comment, honouring quotes (`rules:` items hold `$CI_COMMIT_TAG`)."""
    out, q = [], None
    for ch in line:
        if q:
            out.append(ch)
            if ch == q:
                q = None
            continue
        if ch in "\"'":
            q = ch
            out.append(ch)
            continue
        if ch == "#":
            break
        out.append(ch)
    return "".join(out)


def _flow_items(inner):
    """Split a YAML flow sequence body (`a, "b"`) into items."""
    items, cur, q = [], [], None
    for ch in inner:
        if q:
            cur.append(ch)
            if ch == q:
                q = None
            continue
        if ch in "\"'":
            q = ch
            cur.append(ch)
        elif ch == ",":
            items.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    if "".join(cur).strip():
        items.append("".join(cur))
    return [i.strip().strip("'\"") for i in items if i.strip()]


def _read_stdlib(text):
    """{job: (produced:set, uploaded:list)} from the raw `.gitlab-ci.yml` text."""
    lines = text.splitlines()

    # Top-level blocks. A key is a job (or a template, or a reserved block); the gate treats them
    # uniformly — any top-level key that produces must upload, which is the strongest form.
    starts = []
    for i, raw in enumerate(lines):
        if not raw or _indent(raw) != 0:
            continue
        stripped = _strip_comment(raw).rstrip()
        if not stripped or stripped.startswith("#"):
            continue
        if _JOB_KEY.match(stripped):
            starts.append(i)
    out = {}
    for n, start in enumerate(starts):
        end = starts[n + 1] if n + 1 < len(starts) else len(lines)
        key = _JOB_KEY.match(_strip_comment(lines[start]).rstrip()).group(1)
        block = lines[start + 1:end]

        # Locate the `artifacts:` subtree (indent 2) and, inside it, `paths:`.
        art_at = None
        for j, raw in enumerate(block):
            if _indent(raw) == 2 and re.match(r"^\s*artifacts:\s*$", _strip_comment(raw).rstrip()):
                art_at = j
                break
        art_lo, art_hi = (0, 0)
        if art_at is not None:
            art_lo = art_at
            art_hi = len(block)
            for j in range(art_at + 1, len(block)):
                if block[j].strip() and not block[j].lstrip().startswith("#") \
                        and _indent(block[j]) <= 2:
                    art_hi = j
                    break

        # Uploads: everything under the `paths:` key inside the artifacts subtree.
        uploads = []
        if art_at is not None:
            paths_at = None
            for j in range(art_at + 1, art_hi):
                line = _strip_comment(block[j]).rstrip()
                if not line.strip():
                    continue
                if re.match(r"^\s*paths:\s*(.*)$", line):
                    paths_at = j
                    break
            if paths_at is not None:
                tail = re.match(r"^\s*paths:\s*(.*)$",
                                _strip_comment(block[paths_at]).rstrip()).group(1).strip()
                if tail.startswith("["):
                    uploads.extend(_flow_items(tail[1:tail.rfind("]")]))
                elif tail:
                    uploads.append(tail)
                else:
                    base = _indent(block[paths_at])
                    for j in range(paths_at + 1, art_hi):
                        raw = block[j]
                        if not raw.strip() or raw.lstrip().startswith("#"):
                            continue
                        if _indent(raw) <= base:
                            break
                        item = _strip_comment(raw).strip()
                        if item.startswith("- "):
                            uploads.append(item[2:].strip().strip("'\""))

        # Produced: every `artifacts/<name>` reference OUTSIDE the artifacts subtree (script,
        # variables, and anything else the job body carries).
        body = "\n".join(block[:art_lo] + block[art_hi:])
        out[key] = (_refs(body), [_norm_upload(u) for u in uploads])
    return out


# ---------------------------------------------------------------------------------------------
# Reader 2 — `yaml.safe_load`. Authoritative when PyYAML is importable; cross-checked against 1.
# ---------------------------------------------------------------------------------------------
def _read_yaml(text):
    import yaml  # noqa: PLC0415 — optional by design, see the module docstring

    data = yaml.safe_load(text)
    if not isinstance(data, dict):
        raise ValueError("top level of %s is %r, not a mapping" % (CI_REL, type(data).__name__))
    out = {}
    for key, job in data.items():
        if not isinstance(job, dict):
            out[key] = (set(), [])
            continue
        art = job.get("artifacts")
        uploads, script_body = [], []
        if isinstance(art, dict):
            uploads = [str(p) for p in (art.get("paths") or [])]
            rest = {k: v for k, v in art.items() if k != "paths"}
            script_body.append(repr(rest))
        else:
            script_body.append(repr(art))
        script_body.append(repr(job.get("script")))
        script_body.append(repr(job.get("variables")))
        script_body.append(repr(job.get("before_script")))
        out[key] = (_refs("\n".join(script_body)), [_norm_upload(u) for u in uploads])
    return out


# ---------------------------------------------------------------------------------------------
# The judge
# ---------------------------------------------------------------------------------------------
def judge(text, label=CI_REL, reader=None, cross_check=True):
    """Return (ok, missing) where missing is [(job, [produced dirs not uploaded])]."""
    produced = (reader or _read_stdlib)(text)
    if cross_check:
        try:
            import yaml  # noqa: F401,PLC0415
        except ImportError:
            pass
        else:
            alt = _read_yaml(text)
            if alt != produced:
                diff = []
                for k in sorted(set(produced) | set(alt)):
                    a, b = produced.get(k, (set(), [])), alt.get(k, (set(), []))
                    if a != b:
                        diff.append("%s: stdlib=%r yaml=%r" % (k, a, b))
                return False, [("__READER_DISAGREEMENT__", diff)]
    missing = []
    for job, (prod, ups) in sorted(produced.items()):
        gaps = sorted(p for p in prod if not _covered(p, ups))
        if gaps:
            missing.append((job, gaps))
    return (not missing), missing


def _report(label, missing):
    for job, gaps in missing:
        if job == "__READER_DISAGREEMENT__":
            print("FAIL: the two readers disagree on %s — a reader bug makes this gate unsound:"
                  % label, file=sys.stderr)
            for d in gaps:
                print("  " + d, file=sys.stderr)
            continue
        print("FAIL: job %r produces %d artifact dir(s) it never uploads in %s:"
              % (job, len(gaps), label), file=sys.stderr)
        for g in gaps:
            print("  MISSING %s/" % g, file=sys.stderr)
        print("  -> add `- %s/` to that job's `artifacts: paths`; a recorded capture that is not"
              % gaps[0], file=sys.stderr)
        print("     uploaded is discarded by a GREEN job and cannot be committed from its artifact.",
              file=sys.stderr)


# ---------------------------------------------------------------------------------------------
# --self-test: every RED branch witnessed, then the live file judged.
# ---------------------------------------------------------------------------------------------
_PASS_FIXTURE = """\
job-a:
  script:
    - --record "$CI_PROJECT_DIR/artifacts/cap-a/capture"
  artifacts:
    paths:
      - artifacts/cap-a/
"""

_DEFECT_FIXTURE = """\
job-b:
  script:
    - --record "$CI_PROJECT_DIR/artifacts/cap-a/capture"
    - --record "$CI_PROJECT_DIR/artifacts/cap-b/capture"
    - --record "$CI_PROJECT_DIR/artifacts/cap-c/capture"
  artifacts:
    paths:
      - artifacts/cap-a/
"""

_PARENT_FIXTURE = """\
job-c:
  script:
    - --record "$CI_PROJECT_DIR/artifacts/cap-a/capture"
    - --record "$CI_PROJECT_DIR/artifacts/cap-b/capture"
  artifacts:
    paths:
      - artifacts/
"""

_FLOW_FIXTURE = """\
job-d:
  script:
    - --record "$CI_PROJECT_DIR/artifacts/cap-a/capture"
  artifacts:
    paths: [artifacts/cap-a/]
"""

_GLOB_FIXTURE = """\
job-e:
  script:
    - --record "$CI_PROJECT_DIR/artifacts/cap-a/capture"
    - --record "$CI_PROJECT_DIR/artifacts/cap-b/capture"
  artifacts:
    paths:
      - artifacts/cap-*/
"""

_VARIABLE_FIXTURE = """\
job-f:
  variables:
    CAPTURE: "$CI_PROJECT_DIR/artifacts/cap-a"
  script:
    - cargo test
  artifacts:
    paths: ["artifacts/cap-a/"]
"""

_URL_FIXTURE = """\
job-g:
  script:
    - mkdir -p artifacts
    - '"$CI_PROJECT_URL/-/jobs/$CI_JOB_ID/artifacts/raw/artifacts/rustfmt.patch"'
    - 'f` > artifacts/rustfmt.patch'
  artifacts:
    paths: [artifacts/rustfmt.patch]
"""

_NONE_FIXTURE = """\
job-h:
  script:
    - cargo build
"""


def _expect(label, text, ok, want_missing=None, reader=None):
    """Run one self-test case and exit non-zero when it does not behave as stated."""
    got_ok, missing = judge(text, label=label, reader=reader)
    if got_ok != ok:
        print("SELF-TEST FAIL: %s — expected %s, got %s (missing=%r)"
              % (label, "PASS" if ok else "RED", "PASS" if got_ok else "RED", missing),
              file=sys.stderr)
        return False
    if want_missing is not None:
        got = sorted({g for _, gaps in missing for g in gaps})
        if got != sorted(want_missing):
            print("SELF-TEST FAIL: %s — expected missing %r, got %r"
                  % (label, sorted(want_missing), got), file=sys.stderr)
            return False
    print("  ok   %s -> %s%s" % (label, "GREEN" if ok else "RED",
                                 "" if not missing else " (%s)" % ", ".join(
                                     g for _, gaps in missing for g in gaps)))
    return True


def self_test():
    """Prove RED is reachable, then judge the real file. Returns an exit code."""
    ok = True

    # GREEN control: a matched pair is not a finding. Without this arm every RED below could be a
    # gate that reds everything, which is the same amount of information as a gate that reds nothing.
    ok &= _expect("matched pair", _PASS_FIXTURE, True, [])
    # THE DEFECT. Two recorded dirs never uploaded; both must be NAMED, not merely counted.
    ok &= _expect("recorded-but-not-uploaded", _DEFECT_FIXTURE, False,
                  ["artifacts/cap-b", "artifacts/cap-c"])
    # Coverage is not equality: a parent-directory upload covers everything under it.
    ok &= _expect("parent-dir upload covers", _PARENT_FIXTURE, True, [])
    # Both `paths:` spellings GitLab accepts must be read.
    ok &= _expect("flow-style paths", _FLOW_FIXTURE, True, [])
    ok &= _expect("glob upload covers", _GLOB_FIXTURE, True, [])
    # A path introduced through `variables:` is a production claim too — `test` spells its capture
    # that way, and a reader that only scans `script:` would call that job producing nothing.
    ok &= _expect("variable-declared path", _VARIABLE_FIXTURE, True, [])
    # The download URL a job PRINTS carries `/artifacts/raw/artifacts/...`; matching those would
    # demand an upload of `artifacts/raw` and red a correct job. This arm is why the lookbehind is
    # in the regex.
    ok &= _expect("artifact URL is not a claim", _URL_FIXTURE, True, [])
    # No claim, no requirement — the gate must not invent work for a job that produces nothing.
    ok &= _expect("job with no artifact", _NONE_FIXTURE, True, [])

    # THE WITNESS ON THE REAL FILE. Take the live `.gitlab-ci.yml`, delete the three upload lines
    # this MR adds, and assert the gate goes RED naming exactly those three. This is the strongest
    # arm available: it proves the guard catches THE OBSERVED DEFECT (job 242726 / pipeline 10226
    # discarded exactly `u8-fence`, `u8-marked`, `u8-quote`), on the real file, without editing it.
    path = os.path.join(_repo_root(), CI_REL)
    try:
        with open(path, encoding="utf-8") as handle:
            live = handle.read()
    except OSError as exc:
        print("SELF-TEST FAIL: cannot read %s: %s" % (path, exc), file=sys.stderr)
        return 1
    names = ["tui-capture-u8-fence", "tui-capture-u8-marked", "tui-capture-u8-quote"]
    broken = live
    for name in names:
        line = "      - artifacts/%s/\n" % name
        if line not in broken:
            print("SELF-TEST FAIL: the live file no longer carries `%s` — this arm cannot witness"
                  " the fix it exists to guard; update the arm, do not delete it." % line.strip(),
                  file=sys.stderr)
            return 1
        broken = broken.replace(line, "", 1)
    ok &= _expect("REAL FILE with the #295 fix reverted", broken, False,
                  ["artifacts/" + n for n in names])

    if not ok:
        print("SELF-TEST FAIL: at least one arm did not behave as stated", file=sys.stderr)
        return 1
    print("  ok   all self-test arms behaved as stated")

    # The live run, LAST — a self-test that stops before the real check proves only its own fixture.
    ok_live, missing = judge(live, label=CI_REL)
    if not ok_live:
        _report(CI_REL, missing)
        return 1
    n = len(_read_stdlib(live))
    print("ci-artifact-paths: PASS - every produced artifact dir in %d top-level job(s) in %s is"
          " uploaded" % (n, CI_REL))
    return 0


def _repo_root():
    return os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(
        os.path.abspath(__file__)))))


def main(argv):
    ap = argparse.ArgumentParser(add_help=True)
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--ci", default=None, help="judge another CI file (used by --self-test)")
    ap.add_argument("--reader", choices=["stdlib", "yaml"], default=None,
                    help="force one reader instead of the default cross-checked pair")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    path = args.ci or os.path.join(_repo_root(), CI_REL)
    try:
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
    except OSError as exc:
        # An unreadable CI file must never read as "nothing missing" — that is the vacuous pass.
        print("FAIL: cannot read %s: %s" % (path, exc), file=sys.stderr)
        return 1
    reader = None
    if args.reader == "stdlib":
        reader, cross = _read_stdlib, False
    elif args.reader == "yaml":
        reader, cross = _read_yaml, False
    else:
        reader, cross = None, True
    if args.reader == "yaml":
        try:
            import yaml  # noqa: F401,PLC0415
        except ImportError:
            print("FAIL: --reader yaml was requested but PyYAML is not importable", file=sys.stderr)
            return 1
    ok_live, missing = judge(text, label=path, reader=reader, cross_check=cross)
    if not ok_live:
        _report(path, missing)
        return 1
    print("ci-artifact-paths: PASS - every produced artifact dir in %d top-level job(s) in %s is"
          " uploaded" % (len(_read_stdlib(text)), path))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
