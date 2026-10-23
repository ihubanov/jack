#!/usr/bin/env python3
"""Provenance IP / clean-room gate (#98).

Fails if any provenance row's *basis* is the reference **source tree**, rather than an
observation of the RUNNING reference (or Jack's own design/tests, or the separate
`herdr-web` consumer spec). This is the check that gates open-sourcing: a row that
transcribes reference source is a license/IP defect.

Scans, for each data row (a line beginning ``| 20``), the **"Established by"** column
(3rd) of every ``docs/provenance/<area>/<issue>-<slug>.md`` fragment, and the same
column-free text of every ``docs/spec/**/*.md`` page.

Exit: 0 = clean; 1 = at least one row FLAGS. ``--self-test`` plants a bad row in a
scratch copy and proves the scan catches it (a clean result must be distinguishable
from a scan that matches nothing).

Stdlib only. No network, no Cargo.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

# A row's basis FLAGS if it grounds the claim in the reference SOURCE tree — including a
# citation of a *recon inventory* (the M0 inventories were built by READING the reference and
# must never become spec content; citing one is the same defect).
FLAG = re.compile(
    r"claude-local/(src|tools|crates|dist|Cargo\.toml|package\.json)\b"  # a path into the tree
    r"|read the (reference|claude-local)\s+source"                       # explicit reading
    r"|reference source tree"
    r"|from the (reference )?source\b"
    r"|src/ink/"
    r"|recon[ -]?inventor|source[ -]recon|reconnaissance\s+inventor",   # source-derived inventory
    re.I,
)
# Clean-room attestations that must NOT flag (negations are the opposite of a citation).
# The last alternative is the clean-room GUARD'S OWN REFUSAL, quoted verbatim in a spec page
# ("Clean-room guard: this command reads the reference source tree, which is blocked…"): the
# guard naming itself is the attestation that the read was BLOCKED, not a citation of it. It is
# anchored on the refusal's own shape (`: this command reads` / `: reading`), never the bare
# phrase "clean-room guard", so a sentence that merely MENTIONS the guard still FLAGs when it
# also cites the source tree. Self-test arms (4)/(5) pin both directions on one sentence.
NEG = re.compile(
    r"no reference source|never (from|by|read)|not the `?claude-local`? reference tree|"
    r"without reading|not from the reference|"
    r"clean-room guard:\s+(this command reads|reading)\b",
    re.I,
)

PROV_GLOB = os.path.join("docs", "provenance")


def _rows(root):
    """Yield (path, lineno, behavior, basis) for each data row under root."""
    prov = os.path.join(root, PROV_GLOB)
    if not os.path.isdir(prov):
        return
    for area in sorted(os.listdir(prov)):
        d = os.path.join(prov, area)
        if not os.path.isdir(d):
            continue
        for fn in sorted(os.listdir(d)):
            if not fn.endswith(".md"):
                continue
            path = os.path.join(d, fn)
            with open(path, encoding="utf-8") as fh:
                for i, line in enumerate(fh, 1):
                    if not line.startswith("| 20"):
                        continue
                    cols = [c.strip() for c in line.strip().strip("|").split("|")]
                    if len(cols) < 3:
                        continue
                    yield path, i, cols[1], cols[2]


def scan(root):
    flags = []
    for path, i, behavior, basis in _rows(root):
        if FLAG.search(basis) and not NEG.search(basis):
            flags.append((path, i, behavior, basis))
    return flags


def _spec_flags(root):
    flags = []
    for base, _dirs, files in os.walk(os.path.join(root, "docs", "spec")):
        for fn in files:
            if not fn.endswith(".md"):
                continue
            path = os.path.join(base, fn)
            with open(path, encoding="utf-8") as fh:
                for i, line in enumerate(fh, 1):
                    if FLAG.search(line) and not NEG.search(line):
                        flags.append((path, i, line.strip()[:80], line.strip()))
    return flags


COVERAGE = """
COVERAGE — this gate checks ONLY that no provenance row / spec line rests on the
reference SOURCE tree. It does NOT cover, and a green result must not be read as
covering:
  * the recon inventories (built by reading the reference in M0) — must never appear
    in docs/spec; a containment check is separate;
  * secrets / redaction in the fixtures (captures must carry no credentials, keys,
    hostnames);
  * third-party copyrighted material embedded in captured fixtures (e.g. page bodies);
  * the licence decision for the corpus itself (see M8 / #101).
Those are the residual actions listed in docs/provenance-corpus-audit.md.
""".rstrip()


def _report(flags, spec_flags):
    total = sum(1 for _ in _rows(".")) if os.path.isdir(PROV_GLOB) else 0
    if flags or spec_flags:
        for path, i, beh, basis in flags + spec_flags:
            print(f"FLAG {path}:{i}")
            print(f"     basis: {basis}")
        print(f"\nFAIL: {len(flags) + len(spec_flags)} row(s) cite the reference source tree.")
        return 1
    print(f"OK: 0 rows cite the reference source tree (scanned {total} provenance rows "
          f"+ all docs/spec pages).")
    print(COVERAGE)
    return 0


SCANNED = re.compile(r"scanned (\d+) provenance rows")


def self_test():
    """Prove the GATE CAN FAIL, and that its output NAMES what it found: run the *script*
    over a scratch copy that is (1) clean -> exit 0 with a parseable row count, (2) planted
    with a reference-source row -> exit NON-ZERO *and* print `FLAG <...999-selftest.md>` plus
    that row's basis, (3) planted with a clean-room negation -> exit 0 *and* the OK line's
    `scanned N provenance rows` is (1)'s count + 1, and (4)/(5) a SPEC page in both
    directions on ONE sentence: with the guard marker removed it FLAGs (4 = control), and
    quoted as the clean-room guard's own refusal it exits 0 (5).

    rc alone is not enough in either direction: a traceback satisfies (2) without ever
    flagging a row, and a scan that never opens the planted file satisfies (3) without ever
    reading it. The (3) count is asserted RELATIVE to (1)'s so the control does not rot when
    rows are added upstream. (4) runs BEFORE (5) for the same reason: it proves the planted
    spec page is read, so (5)'s exit 0 cannot be a page the scan never opened."""
    here = os.path.abspath(__file__)                                    # .../conformance/gates/ip-provenance/scan.py
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(here))))
    tmp = tempfile.mkdtemp(prefix="ip-gate-")

    def run(path):
        p = subprocess.run([sys.executable, here, path], capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr

    try:
        shutil.copytree(os.path.join(root, "docs", "provenance"),
                        os.path.join(tmp, "docs", "provenance"))
        victim = None
        for a in sorted(os.listdir(os.path.join(tmp, "docs", "provenance"))):
            d = os.path.join(tmp, "docs", "provenance", a)
            if os.path.isdir(d):
                victim = os.path.join(d, "999-selftest.md")
                break
        # (1) clean corpus -> exit 0 (the scan is not over-broad) AND a parseable count
        clean_rc, clean_out = run(tmp)
        clean_m = SCANNED.search(clean_out)
        if clean_rc != 0 or clean_m is None:
            print("SELF-TEST FAIL: clean corpus exited non-zero (scan is over-broad), or "
                  "printed no `scanned N provenance rows` count.")
            return 1
        base_rows = int(clean_m.group(1))
        # (2) planted reference-source row -> exit NON-ZERO and the row is NAMED.
        plant_basis = "read the reference source `claude-local/src/foo.ts`"
        with open(victim, "w", encoding="utf-8") as fh:
            fh.write(f"| 2026-01-01 | planted bad row | {plant_basis} "
                     "to establish this | §0 | — |\n")
        rc2, out2 = run(tmp)
        if rc2 == 0:
            print("SELF-TEST FAIL: planted reference-source row did NOT exit non-zero.")
            return 1
        missing = [tok for tok in ("FLAG ", "999-selftest.md", plant_basis)
                   if tok not in out2]
        if missing:
            print(f"SELF-TEST FAIL: planted row exited {rc2} but its output never named it "
                  f"(missing: {'; '.join(missing)}) — rc alone is satisfied by a traceback.")
            return 1
        # (3) clean-room negation -> exit 0 (attestations are not citations) AND the planted
        # file is inside the scanned-row count, relative to (1).
        with open(victim, "w", encoding="utf-8") as fh:
            fh.write("| 2026-01-01 | attestation row | observed by running the reference; "
                     "no reference source read | §0 | — |\n")
        rc3, out3 = run(tmp)
        if rc3 != 0:
            print("SELF-TEST FAIL: a clean-room negation row exited non-zero.")
            return 1
        neg_m = SCANNED.search(out3)
        if neg_m is None:
            print("SELF-TEST FAIL: negation run exited 0 but printed no "
                  "`scanned N provenance rows` count.")
            return 1
        planted_rows = int(neg_m.group(1))
        if planted_rows != base_rows + 1:
            print(f"SELF-TEST FAIL: negation run scanned {planted_rows} provenance rows, "
                  f"expected {base_rows + 1} (clean {base_rows} + the planted row) — the "
                  "count does not include the planted file, so exit 0 proves it was never read.")
            return 1
        # (4) the SPEC-page exemption is NARROW, proven in one run on one page: the guard's
        # refusal banner (must NOT flag) sits directly above a genuine source citation (must
        # flag, and be the ONLY flag). This is both directions at once — a bare exit 0 could be
        # a page never read, and a bare exit 1 could be an exemption that stopped nothing.
        spec_page = os.path.join(tmp, "docs", "spec", "999-selftest.md")
        os.makedirs(os.path.dirname(spec_page), exist_ok=True)
        banner = ("Clean-room guard: this command reads the reference source tree, which is "
                  "blocked. RUN the reference CLI and capture behavior instead.")
        cite = "This page cites claude-local/src/foo.ts as its basis."
        with open(spec_page, "w", encoding="utf-8") as fh:
            fh.write(banner + "\n" + cite + "\n")
        rc4, out4 = run(tmp)
        missing = [tok for tok in ("FLAG ", "999-selftest.md", cite, "FAIL: 1 row(s)")
                   if tok not in out4]
        if rc4 == 0 or missing or "Clean-room guard" in out4:
            print(f"SELF-TEST FAIL: a spec page mixing the guard banner and a real citation "
                  f"exited {rc4}; expected NON-ZERO naming the citation and ONLY it (missing: "
                  f"{'; '.join(missing) or 'none'}; banner wrongly flagged: "
                  f"{'Clean-room guard' in out4}).")
            return 1
        # (5) the banner ALONE -> exit 0. (4) ran first and proved this page is read, so a green
        # here cannot be a page the scan never opened.
        with open(spec_page, "w", encoding="utf-8") as fh:
            fh.write(banner + "\n")
        rc5, out5 = run(tmp)
        if rc5 != 0 or "OK: 0 rows" not in out5:
            print("SELF-TEST FAIL: a spec page quoting the clean-room guard's own refusal "
                  f"exited {rc5}; the read it attests was BLOCKED and must not FLAG:")
            print(out5)
            return 1
        print(f"SELF-TEST PASS: clean corpus exit 0 (scanned {base_rows} rows); planted "
              "reference-source row exit NON-ZERO and FLAGs `999-selftest.md` with its basis; "
              f"clean-room negation exit 0 (scanned {planted_rows} rows = {base_rows} + 1); "
              "a spec page with the guard banner above a real citation flags that citation "
              "ONLY, and the banner alone exits 0.")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _counts(root):
    frags, rows = set(), 0
    for path, _i, _beh, _basis in _rows(root):
        frags.add(os.path.dirname(path))
        rows += 1
    return len(frags), rows


def generate(root):
    """Emit the committed IP-review verdict as a GENERATED doc — so the recorded result
    cannot be anything other than what the scan produced (the m5-report pattern)."""
    flags = scan(root)
    spec = _spec_flags(root)
    nfrag, nrows = _counts(root)
    nspec = sum(1 for _b, _d, fs in os.walk(os.path.join(root, "docs", "spec"))
                for f in fs if f.endswith(".md")
                for _ in open(os.path.join(_b, f), encoding="utf-8", errors="replace"))
    nflag = len(flags) + len(spec)
    verdict = "CLEAN" if nflag == 0 else "FAIL"
    out = [
        "# Provenance corpus — license & IP review (GENERATED)",
        "",
        "<!-- GENERATED by `conformance/gates/ip-provenance/scan.py --report-only`. Do NOT edit by",
        "     hand: CI regenerates this and fails if the committed file drifts (the `m5-report`",
        "     pattern) — a verdict about the corpus must be exactly what the scan produced. The scan",
        "     is proven able to FAIL by `--self-test` (a planted reference-source row exits non-zero). -->",
        "",
        "## Verdict",
        "",
        f"- **result: {verdict}**",
        f"- rows/lines citing the reference **source tree**: **{nflag}**",
        "",
        "(This scans every `docs/provenance/<area>/*.md` fragment and every `docs/spec/**/*.md` line.",
        "Exact counts are printed by a live run, **not committed here** — so this verdict changes only",
        "when the verdict changes, never on an unrelated merge. A committed verdict that counted every",
        "row would re-drift on nearly every merge, which is churn, not a gate.)",
        "",
        "## Examined matches",
        "",
    ]
    if nflag == 0:
        out.append("None. No provenance row and no `docs/spec` line rests on the reference source "
                   "tree; every basis is an observation of the running reference (or Jack's own "
                   "design/tests, or the separate `herdr-web` consumer spec).")
    else:
        for path, i, _beh, basis in flags + spec:
            out.append(f"- `{path}:{i}` — {basis}")
    out += [
        "",
        "## Method",
        "",
        "Every data row (`| 20…`) of every `docs/provenance/<area>/<issue>-<slug>.md` fragment — its",
        "**\"Established by\"** column — plus every `docs/spec/**/*.md` line is scanned. A row FLAGS",
        "when its basis cites the reference source tree (`claude-local/<path>`, \"read the reference",
        "source\", \"reference source tree\", `src/ink/`). Clean-room **negations** (\"no reference",
        "source read\", \"never from the reference source\", \"not the `claude-local` reference tree\")",
        "are explicitly not flagged — they are the attestation, not a citation.",
        "",
        "So is the clean-room **guard's own refusal**, quoted verbatim (`Clean-room guard: this",
        "command reads …` / `Clean-room guard: reading …`): the guard naming itself is the",
        "attestation that the read was BLOCKED. That negation is anchored on the refusal's own",
        "shape, so a sentence that merely mentions the guard still FLAGs when it also cites the",
        "source tree. `--self-test` pins both directions on one sentence.",
        "",
        "## Also checked",
        "",
        "- **recon-inventory containment**: no source-derived recon inventory is cited in `docs/spec`",
        "  (the scan flags any reference to a recon / source inventory, and the M0 inventories were",
        "  built by reading the reference and never became spec content).",
        "",
        "## Not covered by this scan (a green verdict must not be read as covering)",
        "",
        "- the secret / redaction scan of the fixtures — see `docs/fixtures-publication-scan.md`",
        "  (`conformance/gates/ip-fixtures/`);",
        "- third-party material in captured fixtures;",
        "- the licence decision for the corpus itself (#101).",
        "",
    ]
    return "\n".join(out)


def main(argv):
    if "--self-test" in argv:
        return self_test()
    outfile = None
    if "--outfile" in argv:
        outfile = argv[argv.index("--outfile") + 1]
    if "--report-only" in argv:
        root = next((a for a in argv[1:] if not a.startswith("-")
                     and a != outfile), ".")
        text = generate(root)
        if outfile:
            with open(outfile, "w", encoding="utf-8") as fh:
                fh.write(text)
            print(f"wrote {outfile}")
            return 0
        print(text)
        return 0
    args = [a for a in argv[1:] if not a.startswith("-")]
    root = args[0] if args else "."
    os.chdir(root)
    flags = scan(".")
    spec = _spec_flags(".")
    return _report(flags, spec)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
