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
# `Agent` lives in jack-core, not jack-tools, and is a *generated* description: the capture's
# per-machine agent-type list is replaced by a static pointer, and the list itself travels in a
# session-start system reminder (#304). The transform below is the declared divergence; everything
# else must still match the capture byte for byte.
CORE_DESCRIPTIONS = Path("crates/jack-core/src/descriptions")
CORE_SRC = Path("crates/jack-core/src")
AGENT_LIST_HEADER = "Available agent types and the tools they have access to:\n"
AGENT_LIST_END = "\n\nWhen using the Agent tool"
AGENT_POINTER = (
    "Available agent types are listed in <system-reminder> messages in the conversation."
)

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
    # `SendMessage` names the vendor's *session*, not its product (#307): the
    # `Claude Code` pair below does not match this occurrence, and the whole word
    # `Claude` is what `ops/anthropic-trace-gate.sh` reds on.
    ("Local Claude session's socket", "Local Jack session's socket"),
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


def generated_expected(observed: str) -> str:
    """The capture with the per-machine agent-type list replaced by the static pointer.

    This is the ONE declared structural divergence for `Agent` (#304): the reference builds the
    list per session and moves it to a system reminder, so the captured bytes necessarily contain
    the capture machine's agents. A capture with no list block is a STALE transform — fail, never
    silently skip.
    """
    start = observed.find(AGENT_LIST_HEADER)
    if start < 0:
        raise ValueError(
            f"capture has no {AGENT_LIST_HEADER!r} — the generated transform is stale"
        )
    end = observed.find(AGENT_LIST_END, start)
    if end < 0:
        raise ValueError(
            f"capture has no {AGENT_LIST_END!r} after the agent list — the transform is stale"
        )
    return observed[:start] + AGENT_POINTER + observed[end:]


def check_generated(fixture_path: Path, desc_dir: Path, src_root: Path) -> list[str]:
    """Check the descriptions built from a capture plus a declared transform (`Agent`)."""
    observed = load_fixture(fixture_path)
    if "Agent" not in observed:
        return [f"{fixture_path}: no `Agent` description in the capture"]
    try:
        expected = apply_substitutions(generated_expected(observed["Agent"]))
    except ValueError as exc:
        return [f"Agent: {exc}"]

    path = desc_dir / "Agent.txt"
    if not path.exists():
        return [f"{path}: missing — the observed Agent scaffold is not shipped"]
    shipped = path.read_text(encoding="utf-8")
    failures: list[str] = []
    if shipped != expected:
        limit = min(len(shipped), len(expected))
        offset = next((i for i in range(limit) if shipped[i] != expected[i]), limit)
        failures.append(
            f"{path.name}: shipped {len(shipped)} B, capture+pointer {len(expected)} B; "
            f"first difference at char {offset}: "
            f"{shipped[offset:offset + 40]!r} != {expected[offset:offset + 40]!r}"
        )
    if path.name not in embedded_descriptions(src_root):
        failures.append(f"{path.name}: no `include_str!` of it under {src_root}")
    return failures


def check_core_verbatim(fixture_path: Path, desc_dir: Path, src_root: Path) -> list[str]:
    """Check the `jack-core` descriptions that are the capture verbatim (everything but `Agent`).

    `Agent.txt` is generated (see `check_generated`); every other `*.txt` under
    `crates/jack-core/src/descriptions/` must equal the capture after the declared voice
    substitutions, exactly as the `jack-tools` files do (#307). The embedded check below is the
    arm that stops a stand-in coming back: a module that reverts to inline prose while leaving the
    captured file on disk no longer `include_str!`s it, so the file would pass the byte compare
    while no model reads it — a failure, not a silent pass.
    """
    observed = load_fixture(fixture_path)
    failures: list[str] = []
    shipped_files = sorted(p for p in desc_dir.glob("*.txt") if p.name != "Agent.txt")
    if not shipped_files:
        return [
            f"no *.txt under {desc_dir} besides the generated Agent.txt — nothing was checked"
        ]
    embedded = embedded_descriptions(src_root)
    for path in shipped_files:
        name = path.stem
        if name not in observed:
            failures.append(f"{path}: no description for tool `{name}` in the capture")
            continue
        expected = apply_substitutions(observed[name])
        shipped = path.read_text(encoding="utf-8")
        if shipped != expected:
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
        if path.name not in embedded:
            failures.append(f"{path.name}: no `include_str!` of it under {src_root}")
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
        "A Local Claude session's socket.\n"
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
            4,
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

    # The generated-description arm: removing the per-machine agent list is a DECLARED transform,
    # so the controls must prove both halves — a transformed copy passes, and a leftover list, a
    # drifted scaffold or a capture whose list block vanished each go red.
    agent_capture = (
        "Intro line.\n\n"
        "Available agent types and the tools they have access to:\n"
        "- demo: a demo agent (Tools: *)\n"
        "\n"
        "When using the Agent tool, pick a subagent_type.\n"
    )
    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        desc = tmpdir / "descriptions"
        desc.mkdir()
        (tmpdir / "demo.rs").write_text(
            'const D: &str = include_str!("descriptions/Agent.txt");\n',
            encoding="utf-8",
        )
        fixture = tmpdir / "tools.json"

        def case_agent(label: str, expected_failures: int, shipped: str, capture: str) -> None:
            fixture.write_text(
                json.dumps([{"name": "Agent", "description": capture}]), encoding="utf-8"
            )
            (desc / "Agent.txt").write_text(shipped, encoding="utf-8")
            failures = check_generated(fixture, desc, tmpdir)
            results.append((label, len(failures) == expected_failures, failures))

        clean = generated_expected(agent_capture)
        case_agent("generated scaffold copy passes", 0, clean, agent_capture)
        case_agent(
            "generated scaffold drift fails",
            1,
            clean.replace("Intro line.", "Intro lines."),
            agent_capture,
        )
        case_agent(
            "per-machine list left inline fails", 1, agent_capture, agent_capture
        )
        case_agent(
            "capture with no list block fails",
            1,
            clean,
            "Intro line.\n\nNo list here.\n",
        )

    # The core verbatim arm (#307): `SendMessage` ships the capture. The controls prove a
    # verbatim copy passes, a paraphrase fails, and a captured file nothing `include_str!`s
    # fails — the last one is the stand-in-come-back arm.
    core_capture = "Send a message to another agent.\n"
    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        desc = tmpdir / "descriptions"
        desc.mkdir()
        fixture = tmpdir / "tools.json"
        fixture.write_text(
            json.dumps([{"name": "SendMessage", "description": core_capture}]),
            encoding="utf-8",
        )

        def case_core(label: str, expected_failures: int, shipped: str, embed: bool) -> None:
            (desc / "SendMessage.txt").write_text(shipped, encoding="utf-8")
            (tmpdir / "team.rs").write_text(
                'const D: &str = include_str!("descriptions/SendMessage.txt");\n'
                if embed
                else 'const D: &str = "Send a message to another agent.";\n',
                encoding="utf-8",
            )
            failures = check_core_verbatim(fixture, desc, tmpdir)
            results.append((label, len(failures) == expected_failures, failures))

        case_core(
            "core verbatim copy passes", 0, apply_substitutions(core_capture), embed=True
        )
        case_core(
            "core paraphrase fails",
            1,
            apply_substitutions(core_capture.replace("another agent", "a teammate")),
            embed=True,
        )
        case_core(
            "core description nothing embeds fails",
            1,
            apply_substitutions(core_capture),
            embed=False,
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
        " substitution and an unbacked capture entry each fail; the generated Agent copy"
        " passes and a scaffold drift, a leftover per-machine list and a vanished list"
        " block each fail; the core verbatim copy passes and a paraphrase and a captured"
        " file nothing embeds each fail."
    )
    return 1 if failed else 0


def main(argv: list[str]) -> int:
    if "--self-test" in argv:
        return self_test()

    failures = check(ROOT / FIXTURE, ROOT / DESCRIPTIONS)
    failures += check_generated(ROOT / FIXTURE, ROOT / CORE_DESCRIPTIONS, ROOT / CORE_SRC)
    failures += check_core_verbatim(ROOT / FIXTURE, ROOT / CORE_DESCRIPTIONS, ROOT / CORE_SRC)
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}")
        print(f"TOOL-DESCRIPTIONS: FAIL ({len(failures)} problem(s))")
        return 1
    print(
        "TOOL-DESCRIPTIONS: PASS — every shipped description is the captured text"
        " after the declared voice substitutions (including the `jack-core` verbatim"
        " SendMessage description), and the generated Agent description is the capture with"
        " the per-machine agent list replaced by the declared pointer."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
