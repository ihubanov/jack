#!/usr/bin/env python3
"""Fixture publication scan (#98 residual): secrets, redaction leaks, third-party material.

The ip-provenance gate (#98) checks that no provenance row rests on the reference SOURCE.
This is the companion the audit's residual list named — the things a *capture* can leak that
the source-check cannot see:

  * SECRETS   — API keys / private keys / bearer tokens that must never ship;
  * REDACTION — environment-specific identifiers (internal IPs, hostnames, local absolute
                paths, usernames) that are not the reader's business;
  * THIRD-PARTY — captured third-party content (page bodies) embedded in a fixture.

Enforced: it exits 1 if any finding is present, and the `ip-publication` CI job runs the live
scan with no allow_failure — so a finding fails the pipeline. Stdlib only; no network.
`--self-test` plants one of each and proves the scan catches them (a clean result must not be a
scan that matches nothing).
"""
import fnmatch
import os
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(
    os.path.abspath(__file__)))))
# Scan the whole PUBLISH surface, not just the fixtures: secrets / redaction / third-party can
# hide anywhere that ships (docs, spec pages, evidence, ops scripts, provenance, transcripts).
# Skip build artifacts and local-only state.
#
# The publish-EXCLUDED paths (`.claude-local/**`, `ops/shift-log.md`, ...) are NOT hardcoded in
# this SKIP set. They are DERIVED at runtime from the one canonical list `ops/publish-exclude.txt`
# — the SAME file `ops/publish-export.sh` prunes from and `ops/publish-gate.sh` checks. A second
# hand-maintained list here would drift from the export's, and the drift is exactly the bug this
# guards: the scanner goes green over a path that still ships. One list, consumed by both.
# See docs/fixtures-publication-scan.md §"#106 — publish-scope decision".
SKIP = {"target", ".git", "node_modules", "__pycache__"}   # build/local dirs (not publish scope)
SKIP_EXT = {".png", ".jpg", ".jpeg", ".gif", ".ico", ".pdf", ".woff", ".woff2", ".so", ".rlib"}

# (label, pattern). IP pattern excludes loopback/unspecified.
CATS = [
    ("SECRET", re.compile(
        r"sk-ant-[A-Za-z0-9-]{10,}|sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|"
        r"ghp_[A-Za-z0-9]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|"
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----")),
    ("REDACTION", re.compile(
        # ORG-AGNOSTIC by design (#201): this file SHIPS (a conformance gate is correctly in scope),
        # and a scanner holding a literal VALUE is a COPY, not self-reference — the pattern-vs-value
        # test applied to the scanner itself. So no org-specific host/domain/group literal here; the
        # org-specific string lives only in the runtime belt read from ~/.git-credentials, in the half
        # that does NOT ship. Classes kept: local absolute paths, RFC1918 literals, a generic
        # internal-host prefix shape, and a generic URL-encoded path separator.
        r"/home/[A-Za-z0-9_.-]+/|/media/[A-Za-z0-9_./,-]*|"
        r"\b(?:10|172|192\.168)\.\d{1,3}\.\d{1,3}\.\d{1,3}\b|"
        r"\bgl-[a-z0-9][a-z0-9-]*\b|"
        r"[A-Za-z0-9._%-]+%2F[A-Za-z0-9._-]+")),
    ("THIRD-PARTY", re.compile(
        # a captured third-party HTML BODY. Prose that merely NAMES a page (e.g. a spec line
        # describing the observed "Example Domain" response) is not the material itself.
        r"<!DOCTYPE\s+html|<html[\s>]", re.I)),
    ("IDENTITY", re.compile(r"\b[0-9a-f]{64}\b", re.I)),
]
# Lines that mention these only as prose about how a capture was taken (documentation).
ALLOW = re.compile(r"wire_capture_proxy\.py|ANTHROPIC_BASE_URL=|oracle|README", re.I)
# A bare 64-hex string is an Ed25519/agent identity ONLY in identity context; elsewhere it is a
# digest (SHA-256) and MUST NOT flag — else every checksum in the corpus becomes a finding. This is
# the deliberate false-positive trade: gate on CONTEXT, never on hex alone.
IDENTITY_CONTEXT = re.compile(r"agent|x-agent|signature|identity|nonce|public[_-]?key|ed25519", re.I)

EXCLUDE_FILE = os.path.join("ops", "publish-exclude.txt")


def _load_exclude(root):
    """(dir_prefixes, path_globs) read from the canonical list `ops/publish-exclude.txt`.
    A trailing `/` is a directory subtree; anything else is a glob matched against the
    repo-relative path. Falls back to this module's ROOT list when `root` is a non-repo
    scratch tree (the `--self-test`)."""
    dirs, globs = [], []
    for base in (root, ROOT):
        p = os.path.join(base, EXCLUDE_FILE)
        if not os.path.isfile(p):
            continue
        for ln in open(p, encoding="utf-8", errors="replace").read().splitlines():
            ln = ln.strip()
            if not ln or ln.startswith("#"):
                continue
            if ln.endswith("/"):
                dirs.append(ln.rstrip("/"))
            else:
                globs.append(ln)
        break
    return dirs, globs


def _excluded(rel, dirs, globs):
    for d in dirs:
        if rel == d or rel.startswith(d + "/"):
            return True
    return any(fnmatch.fnmatch(rel, g) for g in globs)


def _publish_files(root, ex_dirs=()):
    """The PUBLISH surface is what git TRACKS. Enumerate via `git ls-files --cached`, not a filesystem
    walk, so the scan never descends vendored/build trees (e.g. a CI `CARGO_HOME` inside the project
    dir — untracked, so invisible here) and there is no allowlist to maintain. Walk fallback for a
    non-git scratch tree (the `--self-test`)."""
    try:
        out = subprocess.run(["git", "-C", root, "ls-files", "--cached"],
                             capture_output=True, text=True, check=True)
        rels = [ln for ln in out.stdout.splitlines() if ln]
        if rels:
            return rels
    except Exception:
        pass
    rels = []
    for base, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d not in SKIP
                   and not _excluded(os.path.relpath(os.path.join(base, d), root), ex_dirs, [])]
        for fn in files:
            rels.append(os.path.relpath(os.path.join(base, fn), root))
    return rels


def scan(root):
    ex_dirs, ex_globs = _load_exclude(root)   # ONE list — same file the export prunes from
    hits = []
    for _rel in _publish_files(root, ex_dirs):
        if _excluded(_rel, ex_dirs, ex_globs):
            continue
        _parts = _rel.split("/")
        if any(p in SKIP for p in _parts[:-1]):        # belt: never descend vendored/build dirs
            continue
        for fn in [_parts[-1]]:
            if os.path.splitext(fn)[1].lower() in SKIP_EXT:
                continue
            path = os.path.join(root, _rel)
            base_name = fn
            if base_name == ".git":                                    # worktree gitfile
                continue
            # Which name-exemptions are LOAD-BEARING? An exemption is load-bearing only if removing
            # it would neuter the thing it protects. So the test is PATTERNS vs COPIES (#201):
            #   * scan.py holds its own REGEX (this file; also covered by the `conformance/gates/`
            #     clause below) -> self-reference by construction, nothing real escapes -> exempt.
            #   * the publishing TOOLCHAIN (publish-scope.sh, publish-gate.sh, …) also holds patterns
            #     and, in the redactor's case, literal find/replace pairs — but it is NOT exempted by
            #     NAME here. It is EXCLUDED from the export by ops/publish-exclude.txt (#201), which
            #     this scanner already derives its skip from at runtime — ONE list, no second to drift.
            #   * a LEDGER that lists LITERAL values is a COPY of the leak -> not exempt; redact it
            #     and let the scanner guard it (both ledgers are `<placeholders>`-only after #201).
            #   * sage-signing-observed.json carries the agent's PUBLIC identity BY DESIGN (it is what
            #     makes the captured goldens verifiable) -> exempt, operator's deployment call.
            if ("conformance/gates/" in path            # any gate's scanner code holds patterns by construction
                    or base_name in {"sage-signing-observed.json"}):  # public identity BY DESIGN
                # NB: shift-log.md is NOT listed here — it is excluded by ops/publish-exclude.txt
                # (the one canonical list) and skipped above, so listing it again would be the drift.
                continue
            try:
                text = open(path, encoding="utf-8", errors="replace").read()
            except OSError:
                continue
            for i, line in enumerate(text.splitlines(), 1):
                for label, rx in CATS:
                    m = rx.search(line)
                    if not m:
                        continue
                    # accepted-by-construction: the synthetic `/home/u` test path is NOT a leak
                    if label == "REDACTION" and m.group(0).startswith("/home/u/"):
                        continue
                    # a bare 64-hex is an identity ONLY in identity context; else a digest — no flag
                    if label == "IDENTITY":
                        if not IDENTITY_CONTEXT.search(line):
                            continue
                        if len(set(m.group(0))) == 1:  # all-same-char placeholder (bbbb…/0000…) — synthetic
                            continue
                    hits.append((label, path, i, line.strip()[:120]))
    return hits


def _report(hits):
    by = {}
    for label, *_ in hits:
        by[label] = by.get(label, 0) + 1
    for label in ("SECRET", "REDACTION", "THIRD-PARTY", "IDENTITY"):
        rows = [h for h in hits if h[0] == label]
        if not rows:
            continue
        print(f"\n{label} ({len(rows)}):")
        for _l, path, i, txt in rows[:40]:
            print(f"  {path}:{i}  {txt}")
    if hits:
        print(f"\nFOUND: {sum(by.values())} item(s) across {len({h[1] for h in hits})} file(s) — "
              "publication blockers; redact or exclude before publishing.")
        return 1
    print("OK: no secrets, redaction leaks, or third-party material found in the fixtures.")
    return 0


def self_test():
    tmp = tempfile.mkdtemp(prefix="ip-fixtures-")
    try:
        d = os.path.join(tmp, "conformance", "fixtures", "x")
        os.makedirs(d)
        clean = os.path.join(d, "clean.txt")
        open(clean, "w").write("nothing sensitive here\n")
        if scan(os.path.join(tmp, "conformance", "fixtures")):
            print("SELF-TEST FAIL: clean fixture flagged."); return 1
        planted = os.path.join(d, "bad.txt")
        open(planted, "w").write(
            "key sk-ant-abcdefghijklmn\n"
            "host 10.1.2.3 path /home/alice/x\n"
            "body <!DOCTYPE html>\n")
        hits = scan(os.path.join(tmp, "conformance", "fixtures"))
        got = {h[0] for h in hits}
        if not {"SECRET", "REDACTION", "THIRD-PARTY"} <= got:
            print(f"SELF-TEST FAIL: expected all three categories, got {got}"); return 1
        print("SELF-TEST PASS: clean fixture clean; planted secret+redaction+third-party all caught.")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main(argv):
    if "--self-test" in argv:
        return self_test()
    args = [a for a in argv[1:] if not a.startswith("-")]
    root = args[0] if args else ROOT
    return _report(scan(root))


if __name__ == "__main__":
    sys.exit(main(sys.argv))
