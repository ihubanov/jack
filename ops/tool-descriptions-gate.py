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

# `Bash`, `Read` and `Edit` are NOT shipped as frozen strings: the reference builds each
# description once per session from the environment (#304, note 15352). Their `.txt` files are
# scaffolds with `{{slot}}` markers, and `crates/jack-tools/src/description.rs` renders the slots.
# This gate checks the SCAFFOLD half: expand with the capture environment's values and require
# the result to equal the capture byte for byte. The generated half is pinned by the Rust tests
# beside the renderer (`the_dedicated_block_carries_every_captured_row`,
# `the_vision_bridge_flag_changes_the_image_bullet`, …).
TEMPLATES = ("Bash", "Read", "Edit", "WebSearch")
# The two large conditional blocks live in part files so the renderer and this gate read the SAME
# bytes instead of each carrying a copy. They are inserted verbatim in the capture environment.
PARTS = ("Bash.dedicated-tools.txt", "Bash.git.txt")
# The capture's own environment. Each value is checked against the capture by the byte compare
# below: a stale value reds here rather than passing silently.
CAPTURE_ENV: dict[str, str] = {
    # WebSearch's "current month" line follows the session clock (#316); the capture's own
    # value pins the byte compare.
    "current_month_year": "October 2026",
    "profile_shell": "bash or zsh",
    "read_line_limit": "2000",
    "pdf_max_pages": "20",
    "image_guidance": (
        "This tool allows Jack to read images (eg PNG, JPG, etc). When reading an image file"
        " the contents are presented visually as Jack is a multimodal LLM."
    ),
    "line_prefix_guidance": (
        "When editing text from Read tool output, ensure you preserve the exact indentation"
        " (tabs/spaces) as it appears AFTER the line number prefix. The line number prefix"
        " format is: line number + tab. Everything after that is the actual file content to"
        " match. Never include any part of the line number prefix in the old_string or"
        " new_string."
    ),
}
# `Agent` lives in jack-core, not jack-tools, and is a *generated* description: the capture's
# per-machine agent-type list is replaced by a static pointer, and the list itself travels in a
# session-start system reminder (#304). The transform below is the declared divergence; everything
# else must still match the capture byte for byte.
CORE_DESCRIPTIONS = Path("crates/jack-core/src/descriptions")
CORE_SRC = Path("crates/jack-core/src")
# The `jack-cli` crate's adopted tools (#304). A named set, not a directory sweep: this crate
# also ships Jack's OWN SAGE tool descriptions, which have no capture in the fixture and so can
# never be held verbatim. Naming the adopted set keeps them out of the arm instead of forcing a
# placeholder file per tool — and `check_verbatim` still calls out any stray `.txt` here, so a
# future description cannot ride in unchecked.
CLI_DESCRIPTIONS = Path("crates/jack-cli/src/descriptions")
CLI_SRC = Path("crates/jack-cli/src")
CLI_ADOPTED: tuple[str, ...] = ("remember_fact",)
AGENT_LIST_HEADER = "Available agent types and the tools they have access to:\n"
AGENT_LIST_END = "\n\nWhen using the Agent tool"
AGENT_POINTER = (
    "Available agent types are listed in <system-reminder> messages in the conversation."
)

# The declared divergence. The publish voice gate forbids vendor names anywhere in
# the export and does not allowlist prose, and the capture's examples name the
# vendor. The declaration lives in a JSON file BESIDE this script — outside the
# publish export, where the observed vendor wording is allowed — and the Rust drift
# test reads the same file, so the two readers cannot silently diverge.
VOICE_TABLE = Path(__file__).resolve().parent / "tool-voice-substitutions.json"


def load_substitutions() -> tuple[tuple[str, str], ...]:
    rows = json.loads(VOICE_TABLE.read_text(encoding="utf-8"))["substitutions"]
    return tuple((row["observed"], row["shipped"]) for row in rows)


# Longest first: the footer and trailer contain the bare vendor name, so substituting
# the short form first would leave a scarred URL behind.
SUBSTITUTIONS: tuple[tuple[str, str], ...] = load_substitutions()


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


def template_env(desc_dir: Path) -> tuple[dict[str, str], list[str]]:
    """The capture environment's slot values; the large blocks come from their part files."""
    env = dict(CAPTURE_ENV)
    for filename, slot in (
        ("Bash.dedicated-tools.txt", "dedicated_tools_block"),
        ("Bash.git.txt", "git_sections"),
    ):
        path = desc_dir / "parts" / filename
        # A missing part leaves its slot unexpanded, which `expand_template` reports against the
        # template that uses it — a part no template references is not a failure here.
        if path.exists():
            env[slot] = path.read_text(encoding="utf-8")
    return env


def expand_template(name: str, text: str, env: dict[str, str]) -> tuple[str, list[str]]:
    """Render a scaffold for the capture environment; leftovers are failures, not passes."""
    failures: list[str] = []
    if "{{" not in text:
        failures.append(
            f"{name}.txt: no `{{{{slot}}}}` — the description is frozen, not environment-built (#304)"
        )
    out = text
    for slot, value in env.items():
        out = out.replace("{{" + slot + "}}", value)
    if "{{" in out:
        offset = out.index("{{")
        failures.append(
            f"{name}.txt: unexpanded slot {out[offset:offset + 40]!r} — the scaffold and the"
            " renderer disagree"
        )
    return out, failures


def check(fixture_path: Path, desc_dir: Path) -> list[str]:
    """Return the human-readable failures; empty means PASS."""
    observed = load_fixture(fixture_path)
    failures: list[str] = []
    env = template_env(desc_dir)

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
        if name in TEMPLATES:
            shipped, slot_failures = expand_template(name, shipped, env)
            failures.extend(slot_failures)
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
    # The reverse direction — a tool the crate ADVERTISES with no captured source (an
    # inline copy, or a vanished file) — is pinned on the Rust side, where the registry
    # is reachable: `description::tests::every_advertised_tool_description_matches_the_capture`
    # (crates/jack-tools/src/description.rs).
    embedded = embedded_descriptions(desc_dir.parent)
    for path in shipped_files:
        if path.name not in embedded:
            failures.append(f"{path.name}: no `include_str!` of it under {desc_dir.parent}")
    # The part files are inserted into the scaffold at render time, so an un-embedded part would
    # be a block no model ever reads — the same failure class as an un-embedded description.
    for filename in PARTS:
        if (desc_dir / "parts" / filename).exists() and f"parts/{filename}" not in embedded:
            failures.append(
                f"parts/{filename}: no `include_str!` of it under {desc_dir.parent}"
            )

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


def check_verbatim(
    fixture_path: Path,
    desc_dir: Path,
    src_root: Path,
    names: tuple[str, ...],
    *,
    exempt: tuple[str, ...] = (),
    strict: bool = True,
) -> list[str]:
    """Check the named descriptions that are the capture verbatim (#307, #304).

    A NAMED set, not a directory sweep: a crate that also ships descriptions with no capture
    to compare against (Jack's own SAGE tools in `jack-cli`) cannot use a sweep without
    inventing a placeholder per tool. Naming the adopted set is what makes the arm reusable.

    Two vacuity guards, because a whitelist that names the wrong tool checks nothing and a
    sweep that misses a file compares nothing: `names` must be non-empty, and every name must
    actually appear in the capture. `strict` keeps the original sweep's remaining teeth — any
    `*.txt` in the directory that is neither adopted nor exempt is called out rather than
    shipping unchecked. The embedded check is the arm that stops a stand-in coming back: a
    module that reverts to inline prose while leaving the captured file on disk no longer
    `include_str!`s it, so the file would pass the byte compare while no model reads it — a
    failure, not a silent pass.
    """
    observed = load_fixture(fixture_path)
    failures: list[str] = []
    if not names:
        return [f"no adopted description named for {desc_dir} — nothing was checked"]
    if strict:
        allowed = {f"{name}.txt" for name in names} | set(exempt)
        for stray in sorted(p for p in desc_dir.glob("*.txt") if p.name not in allowed):
            failures.append(
                f"{stray}: shipped description is neither adopted nor exempt — name it in"
                f" the adopted set or delete it"
            )
    embedded = embedded_descriptions(src_root)
    for name in names:
        if name not in observed:
            failures.append(
                f"{name}: adopted for {desc_dir} but absent from {fixture_path}"
            )
            continue
        path = desc_dir / f"{name}.txt"
        if not path.exists():
            failures.append(
                f"{path}: adopted description {name!r} has no shipped file"
            )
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
            failures.append(
                f"{path.name}: no `include_str!` of it under {src_root} — a reverted inline"
                f" copy cannot pass"
            )
    return failures


# The `jack-core` descriptions that ship their capture verbatim (#307, #431, #534). A named
# constant, not a literal inside `check_core_verbatim`, so the self-test scaffold below is built
# from the SAME source: an arm that grows a name the controls never write would pass vacuously for
# that name.
CORE_ADOPTED_DESCRIPTIONS = ("ListPeers", "SendMessage", "TeamCreate", "TeamDelete")


def check_core_verbatim(fixture_path: Path, desc_dir: Path, src_root: Path) -> list[str]:
    """`jack-core`: every shipped file is its capture after declared voice swaps.

    `SendMessage` was the only one until #431; `TeamCreate`/`TeamDelete` join it there because the
    team tools are `jack-core`'s (`crate::team`), beside the inbox they manage — not `jack-tools`
    built-ins. `ListPeers` (#534) is the discovery half of the same peer surface and names the
    tool `SendMessage`'s captured text already points at. All four are verbatim captures: the
    only edits are the declared substitutions (the config-home path and product-name pairs), so a
    paraphrase still reds here.

    `Agent.txt` is generated, so it is exempt here and checked by `check_generated` instead.
    `strict` stays on, as it was when this arm swept the directory: any other `*.txt` appearing
    under `crates/jack-core/src/descriptions/` is a failure, not an unchecked extra.
    """
    return check_verbatim(
        fixture_path,
        desc_dir,
        src_root,
        ("ListPeers", "SendMessage", "TeamCreate", "TeamDelete"),
        exempt=("Agent.txt",),
        strict=True,
    )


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
    # The synthetic capture carries every declared needle verbatim, DERIVED from the declaration:
    # the self-test must not keep a private copy of the vendor wording that could drift from it,
    # and it must cover EVERY row — a new row that the control capture omits would make the
    # staleness arm pass vacuously for that row.
    needles = [observed for observed, _ in SUBSTITUTIONS]
    product = next(
        (observed for observed, shipped in SUBSTITUTIONS if shipped == "Jack"), needles[0]
    )
    session = next(
        (observed for observed, _ in SUBSTITUTIONS if "session" in observed), product
    )
    capture = (
        "two generated lines:\n"
        + "".join(f"{needle}\n" for needle in needles)
        + f"A {session} line.\n"
        + f"{product} reads images.\n"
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
                write(desc, capture.replace(f"{product} reads", "Jack reads")),
                entries,
            )[1],
        )
        case(
            "stale substitution pair fails",
            len(SUBSTITUTIONS),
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

    # The core verbatim arm (#307, #431): every name in CORE_ADOPTED_DESCRIPTIONS ships the
    # capture. The controls prove a verbatim copy passes, a paraphrase fails, and a captured file
    # nothing `include_str!`s fails — the last one is the stand-in-come-back arm.
    #
    # The scaffold is built FROM that constant rather than from a private list. When #431 widened
    # the arm to three names, a scaffold that still wrote only `SendMessage` reported the two new
    # names as "adopted but absent from the fixture" and went red — correctly, but for a reason
    # that had nothing to do with the descriptions under test. Deriving the scaffold means a name
    # adopted later is written here too, so its control cannot pass vacuously.
    core_capture = "Send a message to another agent.\n"
    probe = "SendMessage"
    assert probe in CORE_ADOPTED_DESCRIPTIONS, (
        f"the control probes {probe!r}, which the arm no longer adopts"
    )
    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        desc = tmpdir / "descriptions"
        desc.mkdir()
        fixture = tmpdir / "tools.json"
        fixture.write_text(
            json.dumps(
                [
                    {"name": name, "description": core_capture}
                    for name in CORE_ADOPTED_DESCRIPTIONS
                ]
            ),
            encoding="utf-8",
        )

        def case_core(label: str, expected_failures: int, shipped: str, embed: bool) -> None:
            # `shipped` and `embed` drive the ONE tool under control (`probe`); every other
            # adopted name is written clean and stays embedded, so the planted failure is the
            # only one counted instead of the whole set going red together.
            for name in CORE_ADOPTED_DESCRIPTIONS:
                (desc / f"{name}.txt").write_text(
                    shipped if name == probe else apply_substitutions(core_capture),
                    encoding="utf-8",
                )
            embeds = "".join(
                f'const D: &str = include_str!("descriptions/{name}.txt");\n'
                for name in CORE_ADOPTED_DESCRIPTIONS
                if embed or name != probe
            )
            (tmpdir / "team.rs").write_text(
                embeds or 'const D: &str = "Send a message to another agent.";\n',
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

    # The `jack-cli` verbatim arm (#304): a named adopted set rather than a directory sweep,
    # because that crate also ships Jack's own SAGE descriptions, which have no capture and so
    # cannot be held verbatim. The controls go through the new entry point so the whitelist
    # itself is exercised: a stray un-captured file must not be swept in, and an adopted name
    # with no capture must fail rather than pass vacuously.
    cli_capture = "Stage a durable project fact.\n"
    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        desc = tmpdir / "descriptions"
        desc.mkdir()
        fixture = tmpdir / "tools.json"
        fixture.write_text(
            json.dumps(
                [
                    {"name": "remember_fact", "description": cli_capture},
                    {"name": "SendMessage", "description": core_capture},
                ]
            ),
            encoding="utf-8",
        )
        # A resident SAGE description with no capture in `tools.json`. It must stay out of the
        # arm: a sweep would compare it against nothing, a whitelist ignores it.
        (desc / "sage_recall.txt").write_text("Recall memories.\n", encoding="utf-8")

        def case_cli(
            label: str,
            expected_failures: int,
            shipped: str | None,
            embed: bool,
            adopted: tuple[str, ...] = ("remember_fact",),
            strict: bool = False,
        ) -> None:
            if shipped is None:
                (desc / "remember_fact.txt").unlink(missing_ok=True)
            else:
                (desc / "remember_fact.txt").write_text(shipped, encoding="utf-8")
            (tmpdir / "sage.rs").write_text(
                'const D: &str = include_str!("descriptions/remember_fact.txt");\n'
                if embed
                else 'const D: &str = "Stage a durable project fact.";\n',
                encoding="utf-8",
            )
            failures = check_verbatim(fixture, desc, tmpdir, adopted, strict=strict)
            results.append((label, len(failures) == expected_failures, failures))

        case_cli("cli verbatim copy passes", 0, cli_capture, embed=True)
        case_cli(
            "cli paraphrase fails", 1, cli_capture.replace("durable", "lasting"), embed=True
        )
        case_cli("cli file nothing embeds fails", 1, cli_capture, embed=False)
        # Vacuous-pass guards: a forgotten name checks no file, and a named tool with no capture
        # must be red — not silently skipped, and not `KeyError`.
        case_cli("cli adopted name with no capture fails", 1, cli_capture, embed=True,
                 adopted=("remember_fact", "sage_recall"))
        case_cli("cli empty adopted set fails", 1, cli_capture, embed=True, adopted=())
        case_cli(
            "cli adopted name with no shipped file fails", 1, None, embed=True
        )
        # The sweep's remaining teeth survive as `strict`: an unadopted, unexempt description
        # in the directory is called out instead of shipping unchecked.
        case_cli(
            "cli stray unadopted description fails when strict", 1, cli_capture, embed=True,
            strict=True,
        )

    # The environment-built scaffold arm (#304). Both directions are exercised: a
    # capture-environment expansion passes; a drifted static char, an unexpanded slot, a frozen
    # (slot-free) scaffold, a capture from a DIFFERENT environment and an un-embedded part block
    # each go red.
    with tempfile.TemporaryDirectory() as tmp:
        tmpdir = Path(tmp)
        desc = tmpdir / "descriptions"
        (desc / "parts").mkdir(parents=True)
        (desc / "parts" / "Bash.dedicated-tools.txt").write_text("TOOLS", encoding="utf-8")
        (desc / "parts" / "Bash.git.txt").write_text("GIT", encoding="utf-8")
        fixture = tmpdir / "tools.json"

        # `check` also asserts the voice-substitution table matches the capture; carry every
        # needle in a second entry so this arm tests only the scaffold half. Derived from the
        # declaration — one source, no private copy in the self-test.
        voice_capture = "".join(f"{needle}\n" for needle, _ in SUBSTITUTIONS)
        (desc / "Voice.txt").write_text(
            apply_substitutions(voice_capture), encoding="utf-8"
        )

        def embed(parts: bool = True) -> None:
            text = (
                'const A: &str = include_str!("descriptions/Bash.txt");\n'
                'const V: &str = include_str!("descriptions/Voice.txt");\n'
            )
            if parts:
                text += (
                    'const B: &str = include_str!("descriptions/parts/Bash.dedicated-tools.txt");\n'
                    'const C: &str = include_str!("descriptions/parts/Bash.git.txt");\n'
                )
            (tmpdir / "demo.rs").write_text(text, encoding="utf-8")

        def case_template(
            label: str, expected_failures: int, template: str, capture: str
        ) -> None:
            fixture.write_text(
                json.dumps(
                    [
                        {"name": "Bash", "description": capture},
                        {"name": "Voice", "description": voice_capture},
                    ]
                ),
                encoding="utf-8",
            )
            (desc / "Bash.txt").write_text(template, encoding="utf-8")
            failures = check(fixture, desc)
            results.append((label, len(failures) == expected_failures, failures))

        clean_capture = "shell: bash or zsh\n2000 lines\n"
        clean_template = "shell: {{profile_shell}}\n{{read_line_limit}} lines\n"
        embed()
        case_template(
            "capture-environment scaffold expansion passes", 0, clean_template, clean_capture
        )
        case_template(
            "a drifted scaffold line fails",
            1,
            clean_template.replace("shell:", "Shell:"),
            clean_capture,
        )
        case_template(
            "an unexpanded slot fails",
            1,
            clean_template + "loose {{nope}}\n",
            clean_capture + "loose {{nope}}\n",
        )
        case_template(
            "a frozen (slot-free) scaffold fails",
            1,
            clean_capture,
            clean_capture,
        )
        case_template(
            "a capture from a different environment fails",
            1,
            clean_template,
            "shell: zsh\n2000 lines\n",
        )
        embed(parts=False)
        case_template(
            "a part block nothing embeds fails",
            2,
            clean_template,
            clean_capture,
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
    failures += check_verbatim(
        ROOT / FIXTURE, ROOT / CLI_DESCRIPTIONS, ROOT / CLI_SRC, CLI_ADOPTED
    )
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}")
        print(f"TOOL-DESCRIPTIONS: FAIL ({len(failures)} problem(s))")
        return 1
    print(
        "TOOL-DESCRIPTIONS: PASS — every shipped description is the captured text"
        " after the declared voice substitutions (including the `jack-core` verbatim"
        " SendMessage description and the `jack-cli` adopted set: remember_fact); the"
        " generated Agent description is the capture with"
        " the per-machine agent list replaced by the declared pointer; and the"
        " environment-built Bash/Read/Edit scaffolds expand, in the capture environment, to"
        " the captured bytes with every slot resolved."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
