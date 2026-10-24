#!/usr/bin/env python3
"""Compare every shipped tool description against the captured one, byte for byte.

`crates/jack-tools/src/descriptions/<Tool>.txt` is what a model reads. It is
`include_str!`-embedded, so the byte count is pinned in each tool's own module —
but a pin cannot tell a *paraphrase* from the capture, only that nothing changed
since the pin was written. This gate closes that: the capture
(`conformance/fixtures/tools/tools.json`) is the observation, and the shipped
text must equal it after exactly the **declared voice substitutions** and nothing
else (#304 × #242).

The capture lives under `conformance/`, which the publish export prunes, so this
check cannot be `include_str!`'d into the crate — it lives in `ops/` (also
pruned) and runs as its own CI job.

Usage:
    ops/tool-descriptions-gate.py              # gate
    ops/tool-descriptions-gate.py --self-test  # planted controls

Exit codes: 0 PASS, 1 FAIL.
"""

from __future__ import annotations

import json
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = Path("conformance/fixtures/tools/tools.json")
DESCRIPTIONS = Path("crates/jack-tools/src/descriptions")

# The declared divergence. The publish voice gate forbids vendor names anywhere in
# the export and does not allowlist prose, and the capture's examples name the
# vendor. Longest first: the footer and trailer contain the bare vendor name, so
# substituting the short form first would leave a scarred URL behind.
SUBSTITUTIONS: tuple[tuple[str, str], ...] = (
    (
        "🤖 Generated with [Claude Code](https://claude.com/claude-code)",
        "🤖 Generated with Jack",
    ),
    (
        "Co-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>",
        "Co-Authored-By: <name> <version> <email>",
    ),
    ("Claude Code", "Jack"),
)


def apply_substitutions(text: str) -> str:
    for observed, shipped in SUBSTITUTIONS:
        text = text.replace(observed, shipped)
    return text


def load_fixture(path: Path) -> dict[str, str]:
    entries = json.loads(path.read_text(encoding="utf-8"))
    observed: dict[str, str] = {}
    for entry in entries:
        description = entry.get("description")
        if isinstance(description, str):
            observed[entry["name"]] = description
    return observed


def check(fixture_path: Path, desc_dir: Path) -> list[str]:
    """Return the human-readable failures; empty means PASS."""
    observed = load_fixture(fixture_path)
    failures: list[str] = []

    # The substitution table is a declaration, not a licence: a pair that no longer
    # matches the capture is stale (the fixture moved) and must be re-read, not
    # carried forward.
    for needle, _ in SUBSTITUTIONS:
        if not any(needle in text for text in observed.values()):
            failures.append(
                f"stale voice substitution: {needle!r} is no longer in {fixture_path}"
            )

    shipped_files = sorted(desc_dir.glob("*.txt"))
    if not shipped_files:
        return [f"no *.txt under {desc_dir} — nothing was checked"]

    for path in shipped_files:
        name = path.stem
        if name not in observed:
            failures.append(f"{path}: no description for tool `{name}` in the capture")
            continue
        expected = apply_substitutions(observed[name])
        shipped = path.read_text(encoding="utf-8")
        if shipped != expected:
            # Point at the first differing byte — a paraphrase usually diverges early.
            limit = min(len(shipped), len(expected))
            offset = next(
                (i for i in range(limit) if shipped[i] != expected[i]), limit
            )
            failures.append(
                f"{path.name}: shipped {len(shipped)} B, capture"
                f"{'+substitutions ' if expected != observed[name] else ' '}"
                f"{len(expected)} B; first difference at char {offset}: "
                f"{shipped[offset:offset + 40]!r} != {expected[offset:offset + 40]!r}"
            )

    # Forward only: the capture covers the whole reference surface, and `jack-tools`
    # implements a subset — a captured tool with no `jack` counterpart is expected,
    # not a failure. What IS a failure is a description file nothing embeds: it would
    # pass this gate while no model ever reads it.
    embedded = embedded_descriptions(desc_dir.parent)
    for path in shipped_files:
        if path.name not in embedded:
            failures.append(f"{path.name}: no `include_str!` of it under {desc_dir.parent}")

    return failures


def embedded_descriptions(root: Path) -> set[str]:
    """The `descriptions/*.txt` files some module under `root` actually `include_str!`s."""
    pattern = "descriptions/"
    found: set[str] = set()
    for source in root.glob("*.rs"):
        text = source.read_text(encoding="utf-8")
        for chunk in text.split('include_str!("')[1:]:
            literal, _, _ = chunk.partition('")')
            if literal.startswith(pattern):
                found.add(literal[len(pattern):])
    return found


def self_test() -> int:
    """Planted controls: a clean copy passes; each drift class fails."""
    capture = (
        "two generated lines:\n"
        "🤖 Generated with [Claude Code](https://claude.com/claude-code)\n"
        "Co-Authored-By: Claude Opus 4.6 <noreply@anthropic.com>\n"
        "Claude Code reads images.\n"
    )
    clean = apply_substitutions(capture)
    results: list[tuple[str, bool, list[str]]] = []

    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        (tmpdir / "demo.rs").write_text(
            'const D: &str = include_str!("descriptions/Demo.txt");\n', encoding="utf-8"
        )

        def case(label: str, expected_failures: int, mutate) -> None:
            fixture = tmpdir / "tools.json"
            desc = tmpdir / "descriptions"
            desc.mkdir(exist_ok=True)
            for stale in desc.glob("*.txt"):
                stale.unlink()
            entries = mutate(json.loads(json.dumps(
                [{"name": "Demo", "description": capture}]
            )), desc)
            fixture.write_text(json.dumps(entries), encoding="utf-8")
            failures = check(fixture, desc)
            results.append((label, len(failures) == expected_failures, failures))

        def write(desc: Path, text: str) -> None:
            (desc / "Demo.txt").write_text(text, encoding="utf-8")

        case("verbatim copy passes", 0, lambda entries, desc: (write(desc, clean), entries)[1])
        case(
            "one re-wrapped line fails",
            1,
            lambda entries, desc: (
                write(desc, clean.replace("reads images.", "reads\nimages.")),
                entries,
            )[1],
        )
        case(
            "re-introduced vendor name fails",
            1,
            lambda entries, desc: (
                write(desc, capture.replace("Claude Code reads", "Jack reads")),
                entries,
            )[1],
        )
        case(
            "stale substitution pair fails",
            3,
            lambda entries, desc: (
                write(desc, apply_substitutions("nothing to substitute")),
                [{"name": "Demo", "description": "nothing to substitute"}],
            )[1],
        )
        case(
            "capture entry with no shipped file fails",
            1,
            lambda entries, desc: ([], entries)[1],
        )

    failed = False
    for label, ok, failures in results:
        print(f"  {'ok:  ' if ok else 'FAIL:'} {label}")
        if not ok:
            failed = True
            for failure in failures:
                print(f"        {failure}")
    print(
        "SELF-TEST "
        + ("FAIL" if failed else "PASS")
        + ": a verbatim copy passes; a re-wrap, a re-introduced vendor name, a stale"
        " substitution and an unbacked capture entry each fail."
    )
    return 1 if failed else 0


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return self_test()

    failures = check(ROOT / FIXTURE, ROOT / DESCRIPTIONS)
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}")
        print(f"TOOL-DESCRIPTIONS: FAIL ({len(failures)} problem(s))")
        return 1
    print(
        "TOOL-DESCRIPTIONS: PASS — every shipped description is the captured text"
        " after the declared voice substitutions and nothing else."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
