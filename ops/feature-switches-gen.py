#!/usr/bin/env python3
"""Generate docs/feature-switches.md from the code that reads each switch (#824).

    ops/feature-switches-gen.py [--root DIR] [--out FILE] [--tsv FILE]

The output file is NOT committed (#123) — .gitignore covers it. It is generated here, in CI, and
into the release export by ops/publish-export.sh, where it IS published (docs/recommended-settings.md
links it). Committing it made every two branches that add a switch conflict on a generated file.

WHY. Every behaviour change ships opt-in (house rule), and nothing ever PROMOTED one after it
proved itself, so "opt-in" decayed into "off forever": #824 measured that every switch the operator
runs with is OFF in the product when unset (only JACK_THEME=toxic matches), and a fresh install
therefore gets none of ~47 merged improvements. A table of the switch surface is only worth having
if it is COMPLETE, so the SET is derived from code — never from a hand list — and
ops/feature-switches-gate.sh fails while the two halves disagree.

WHAT IS GENERATED vs CURATED. Three columns cannot be read off the code:

  * `state`       — a judgement: experimental / proven / ab-arm / never,
  * `evidence`    — a located A/B note id, issue note or field measurement, or the literal `none`,
  * `measurement` — for an unproven row, the measurement that would earn it a promotion,

so they live in ops/feature-switches.tsv, one row per switch, and the pairing is gated two-way: a
switch with no row is RED (drift), and a row with no switch is RED (stale). Everything else — the
default, the owning issue, the one-line purpose — IS derived here from the switch's own definition
comment. The ladder below is deliberately conservative: a default it cannot read must be resolved by
the curation, and the gate reds on a `?` that nobody resolved rather than printing a guess.

Deterministic by construction: rows are sorted by name, nothing is timestamped, and a rerun on an
unchanged tree reproduces a byte-identical file (the gate relies on both).
"""
import argparse
import pathlib
import re
import sys

# Exactly these four. The state selects which PROPOSAL section a row lands in, so a row filed as
# `proven` is a row this table actively proposes to the operator.
STATES = {
    "experimental": "experimental",
    "proven": "proven (propose default-on)",
    "ab-arm": "A/B arm (never default)",
    "never": "run-ending or operator-only (never default)",
}

SWITCH_RE = re.compile(r"\"(JACK_[A-Z0-9_]+)\"")
TEST_MOD_RE = re.compile(r"\s*mod\s+\w+\s*\{")
DEF_HEAD_RE = re.compile(
    r"(?:const|static)\s+[A-Z0-9_]+\s*:\s*&(?:str|\[&str\]|\[\s*&str;\s*\d+\s*\])\s*=\s*(?:&)?(?:\s*\[)?"
)

# The default ladder, most specific first. Each pattern is a phrasing this codebase actually uses
# to document a polarity; anything undecided stays `?` and the gate holds the tree red until the
# curation supplies a value. Emphasis markers are stripped before matching (see `polarity`), so the
# patterns never have to spell the typesetting.
DEFAULT_ON = [
    r"default\s*ON\b",
    r"absent\s+counts\s+as\s+enabled",
    r"only\s+an\s+explicit\s+falsy",
    r"unset\s+means\s+on\b",
    r"unset\s+now\s+means\s+on\b",
    r"absent[^.]{0,60}\bON\b",
    r"absent,?\s+the\s+feature\s+is\s+on",
    r"on\s+by\s+default",
    r"default\s+on\b",
    r"default\s*:\s*on\b",
    r"default\s+`?\w+`?,?\s*which\s+is\s+(?:also\s+)?the\s+(?:mode\s+)?the\s+measurement\s+chose",
]
DEFAULT_OFF = [
    r"default\s*OFF\b",
    r"unset\s+(?:means|is)\s+OFF\b",
    r"unset\s+(?:means|is)\s+off",
    r"opt-in\s+only",
    r"only\s+an\s+explicit\s+truthy",
    r"absent\s+(?:means|is)\s+off",
    r"off\s+by\s+default",
    r"default\s+off\b",
    r"shipped\s+that\s+way",
    r"absent,?\s+empty,?\s+or\s+not\s+truthy",
    r"unset,?\s+empty,?\s+or\s+anything\s+else\s+leaves\s+it\s+off",
]
# A VALUE knob has no polarity to read: unset means "no override", and the code's own constant
# applies. These are the ways the tree documents one, so `unset` is derived rather than guessed.
VALUE_KNOB = [
    r"env(?:ironment)?\s+name\s+for",
    r"env\s+override\s+for",
    r"environment\s+variable\s+an\s+operator\s+(?:sets|uses)",
    r"environment\s+(?:knob|key|keys?)\b",
    r"a\s+path\s+only",
    r"env\s+override\b",
]

# Endpoint configuration that is only correct on the host that wrote it — a URL, a model id, a key.
# The bundled profile ships SWITCHES; these would point the next installer at a machine it has
# never seen, so `render_profile` drops them and the operator (or `install.sh`) supplies its own.
# `JACK_MODEL_TIMEOUT_SECS` is deliberately NOT here: it is a duration, the same everywhere.
HOST_SPECIFIC = frozenset(
    {
        "JACK_API_KEY",
        "JACK_BASE_URL",
        "JACK_EMBED_MODEL",
        "JACK_EMBED_URL",
        "JACK_MODEL",
        # The rerank endpoint pair is the same class as the two above — a URL and a model id the
        # operator's host supplies. `JACK_RERANK_KIND` is NOT here: it is a fixed vocabulary word
        # (`tei`), the same everywhere, so it ships like a duration would.
        "JACK_RERANK_MODEL",
        "JACK_RERANK_URL",
    }
)


def polarity(text: str) -> str:
    """`on` / `off` / `unset` / `?` from a definition comment — never from a guess."""
    flat = " ".join(text.replace("**", " ").replace("`", " ").split())
    for pat in DEFAULT_ON:
        if re.search(pat, flat, re.I):
            return "on"
    for pat in DEFAULT_OFF:
        if re.search(pat, flat, re.I):
            return "off"
    for pat in VALUE_KNOB:
        if re.search(pat, flat, re.I):
            return "unset"
    return "?"


def of_switch(entry: dict) -> str:
    """The polarity of ONE switch: its own `///` doc, never the module doc.

    A module doc belongs to the MODULE's subject. planner.rs's "## One switch, on by default"
    describes `JACK_GRAPH`, but a bare mention of `JACK_STAGNATION` in the same module picked that
    sentence up and turned a switch whose `install_default()` is `false` into a documented default-on.
    Falling back only when the switch has no doc at all keeps the honest `?` instead of a guess.
    """
    return polarity(entry["doc"] if entry["doc"] else "")


def sentence(text: str, limit: int = 150) -> str:
    """First sentence of a comment, flattened and truncated. Empty when the comment says nothing."""
    flat = " ".join(text.split())
    flat = re.sub(r"`([^`]*)`", r"\1", flat)
    flat = flat.replace("**", "")
    if not flat:
        return ""
    first = re.split(r"(?<=[.!?])\s", flat, maxsplit=1)[0]
    if len(first) > limit:
        first = first[: limit - 1].rstrip() + "…"
    return first.replace("|", "\\|")


def test_region_mask(lines: list[str]) -> list[bool]:
    """`True` for every line inside a `#[cfg(test)] mod … { … }` block (#403).

    Whole-file single-cut is wrong here: a large module can carry a small test module in the
    middle (interactive.rs's `repaint_size_tests` at line 927) and cutting there would erase the
    live production switches BELOW it. So each test module is cut on its own, from the
    `#[cfg(test)]` attribute to the line that closes the block at column 0.

    The attribute must lead to a `mod … {` (past any intervening attributes): a test-only
    `const`/`fn` also carries `#[cfg(test)]` and its region is still production code, and a
    `#[cfg(test)]` quoted in a doc comment or string fixture is not an attribute at all.
    """
    n = len(lines)
    mask = [False] * n
    i = 0
    while i < n:
        if not lines[i].strip().startswith("#[cfg(test)]"):
            i += 1
            continue
        j = i + 1
        while j < n:
            nxt = lines[j].strip()
            if nxt == "" or nxt.startswith("#["):
                j += 1
                continue
            break
        if j >= n or not TEST_MOD_RE.match(lines[j]):
            i += 1
            continue
        # Brace-match the module: the opener is on the `mod` line, the closer is a column-0 `}`.
        end = n - 1
        for k in range(j, n):
            if k > j or "{" in lines[k]:
                if lines[k].startswith("}"):
                    end = k
                    break
        for k in range(i, end + 1):
            mask[k] = True
        i = end + 1
    return mask


ITEM_RE = re.compile(
    r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:fn|struct|enum|impl|const|static|trait|mod|type)\b"
)


def enclosing_doc(lines: list[str], in_test: list[bool], idx: int, name: str) -> str:
    """The `///` doc of the enclosing item, when that doc NAMES the switch (#403).

    A switch read inside a function that documents its polarity — `narration.rs`'s
    `NarrationSettings::from_get` under "**default ON** … with any falsy spelling of
    `JACK_FORWARD_INTENT_CONTINUE` as the operator's off switch" — has no const-site doc of its
    own. Without this the polarity stays `?`, and `?` is silent: a row saying `off` for a
    default-ON switch was exactly the #403 defect, so the contradiction check can only catch it
    when the code's own words reach the reader.

    Deliberately restricted to the doc of an ENCLOSING item that names the switch — never an
    arbitrary neighbouring comment — so the existing `of_switch` rule (never guess from a module
    doc that merely mentions a name) still holds.
    """
    j = idx
    while j >= 0:
        if ITEM_RE.match(lines[j]) and not in_test[j]:
            k = j - 1
            while k >= 0 and (lines[k].strip().startswith("#[") or lines[k].strip() == ""):
                k -= 1
            doc = []
            while k >= 0 and lines[k].lstrip().startswith("///"):
                doc.append(lines[k].lstrip()[3:].strip())
                k -= 1
            doc.reverse()
            text = " ".join(doc)
            if name in text:
                return text
        j -= 1
    return ""


def scan(root: pathlib.Path) -> dict:
    """switch -> {site, doc, module_doc}. A definition site wins over a bare mention.

    A definition is a `const`/`static` whose right-hand side is a string literal, on the same line
    or at the head of an array literal just below it — a `KEYS` const spells several switches that
    way, and a same-line rule silently drops them.

    Only PRODUCTION occurrences count: a `#[cfg(test)] mod` region is skipped, so a name that
    exists only in a test fixture (a made-up `JACK_SHIPPED`, a test harness knob) is not a switch
    and must not carry a curated row (#403). The gate reads the set from the code, so a test-only
    name with a row is stale and RED, exactly as a hand-invented switch would be.
    """
    found: dict[str, dict] = {}
    for path in sorted(root.glob("crates/*/src/**/*.rs")):
        lines = path.read_text(errors="replace").split("\n")
        module_doc = []
        for line in lines:
            stripped = line.lstrip()
            if stripped.startswith("//!"):
                module_doc.append(stripped[3:].strip())
            elif stripped.startswith("//") or stripped == "":
                continue
            else:
                break
        mtext = " ".join(module_doc)
        in_test = test_region_mask(lines)
        for idx, line in enumerate(lines):
            if in_test[idx]:
                continue
            head = DEF_HEAD_RE.search(line)
            if head:
                tail = " ".join(lines[idx : idx + 6])
                # Stop at the closing bracket of the array literal (or at the next comment, which
                # begins the following item), so a short const never reads its neighbour's names.
                rest = tail[head.end() :] if head.end() < len(tail) else ""
                cut = len(rest)
                for stop in ("]", "///"):
                    at = rest.find(stop)
                    if at != -1:
                        cut = min(cut, at)
                rest = rest[:cut]
                names = [m.group(1) for m in SWITCH_RE.finditer(rest)]
            else:
                names = [m.group(1) for m in SWITCH_RE.finditer(line)]
            for name in names:
                doc = []
                back = idx - 1
                while back >= 0 and lines[back].lstrip().startswith("///"):
                    doc.append(lines[back].lstrip()[3:].strip())
                    back -= 1
                doc.reverse()
                doc_text = " ".join(doc)
                if not doc_text:
                    # #403: no doc at the site itself — fall back to the doc of an enclosing item
                    # that NAMES the switch, so a default stated there is read rather than missed.
                    doc_text = enclosing_doc(lines, in_test, idx, name)
                entry = found.setdefault(
                    name, {"site": "", "doc": "", "module_doc": "", "is_def": False}
                )
                if head and not entry["is_def"]:
                    entry.update(site=f"{path.relative_to(root)}:{idx + 1}", doc=doc_text,
                                 module_doc=mtext, is_def=True)
                elif not entry["doc"]:
                    entry["doc"] = doc_text
                    entry["module_doc"] = mtext
    return found


def issue_of(*texts: str) -> str:
    for text in texts:
        hits = re.findall(r"#(\d{3,4})\b", text)
        if hits:
            return "#" + hits[0]
    return "none"


def read_tsv(path: pathlib.Path) -> tuple[dict[str, dict], list[str]]:
    """Parse the curation. Columns: switch, state, recommended, default, evidence, measurement, why."""
    rows: dict[str, dict] = {}
    errors: list[str] = []
    for n, line in enumerate(path.read_text().split("\n"), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = [p.strip() for p in line.split("\t")]
        if len(parts) < 2:
            errors.append(f"{path.name}:{n}: expected at least `switch` and `state`")
            continue
        name, state = parts[0], parts[1]
        rest = parts[2:] + [""] * (5 - len(parts[2:]))
        rows[name] = {"state": state, "recommended": rest[0], "default": rest[1],
                      "evidence": rest[2] or "none", "measurement": rest[3], "why": rest[4]}
    return rows, errors


def check_evidence(root: pathlib.Path, name: str, evidence: str) -> str:
    """`""` when the evidence locator is honest, else a failure sentence.

    `none` is fine and expected. A path must EXIST — a citation that moved is the whole failure
    mode this column has — and an issue note is `#NNN` (with an optional free-text tail).
    """
    if evidence == "none":
        return ""
    first = evidence.split()[0].rstrip(":")
    if first.startswith("#"):
        return "" if re.fullmatch(r"#\d{3,4}", first) else f"{name}: `{first}` is not an issue note"
    if not (root / first).exists():
        return f"{name}: evidence path `{first}` does not exist"
    return ""


def render_profile(rows: dict[str, dict]) -> str:
    """Render `profiles/full.env` — the `full` profile, from the rows tagged `recommended` (#88).

    Derived, never hand-maintained: the doc that describes the maintainers' setup and this file
    are then the same fact in two renderings, and `opts/docs-gate` reds if they drift.

    Only JACK_* rows ship. The `SAGE_*` embedding variables are endpoint configuration (a host,
    a model id, a vector width) rather than feature switches, so they cannot be derived from the
    switch scan and stay in the doc's endpoint section.

    A tagged row can still be **host-specific** — an endpoint URL, a model id, a key, a path —
    and such a value is only correct on the host that wrote it. Shipping one would hand the next
    installer a pointer to a machine it has never seen, so [`HOST_SPECIFIC`] rows are dropped: a
    profile sets switches, and endpoints stay the operator's. The rendering names what was
    dropped and why, so a reader does not think one was forgotten.
    """
    tagged = sorted(n for n, r in rows.items() if r.get("recommended"))
    dropped = sorted(n for n in tagged if n in HOST_SPECIFIC)
    shipped = [n for n in tagged if n not in HOST_SPECIFIC]
    out = [
        "# Jack profile: full — the settings the maintainers run every day (#88).",
        "#",
        "# GENERATED from the rows tagged `recommended` in ops/feature-switches.tsv — do not",
        "# hand-edit. Regenerate with ops/feature-switches-gen.py, whose gate reds while this",
        "# file and the curation disagree.",
        "#",
        "# Install it with `jack config profile full` (or `install.sh --profile full`), and see",
        "# which profile is active with `jack vitals` (row `settings-profile`).",
        "",
    ]
    if dropped:
        out.append("# Not set here — host-specific, so the installer supplies its own:")
        out.extend(f"#   {name}=..." for name in dropped)
        out.append("")
    out.extend(f"export {name}={rows[name]['recommended']}" for name in shipped)
    out.append("")
    return "\n".join(out)


def render(root: pathlib.Path, tsv: pathlib.Path) -> tuple[str, list[str]]:
    switches = scan(root)
    rows, errors = read_tsv(tsv)
    missing = sorted(set(switches) - set(rows))
    stale = sorted(set(rows) - set(switches))
    bad_state = sorted(n for n, r in rows.items() if r["state"] not in STATES)
    unresolved = sorted(
        n for n in rows
        if n in switches and not rows[n]["default"]
        and of_switch(switches[n]) == "?"
    )
    # #403: a curated `on`/`off` that the code's own definition comment contradicts. Only judged
    # when BOTH sides speak: a switch whose comment yields `?` is `unresolved`'s business, and a
    # value knob (a number, `unset`) has no polarity to contradict.
    contradicts = sorted(
        n for n in rows
        if n in switches
        and rows[n]["default"] in ("on", "off")
        and of_switch(switches[n]) in ("on", "off")
        and rows[n]["default"] != of_switch(switches[n])
    )
    bad_evidence = sorted(
        e for e in (check_evidence(root, n, r["evidence"]) for n, r in rows.items()) if e
    )
    no_why = sorted(n for n, r in rows.items() if r["state"] in ("ab-arm", "never") and not r["why"])

    fails = list(errors)
    for label, items in (
        ("switch(es) have NO curated row", missing),
        ("curated row(s) name a switch no code reads", stale),
        ("row(s) carry a state outside the four", bad_state),
        ("default(s) cannot be read from the code", unresolved),
        ("row(s) whose curated default contradicts the code", contradicts),
        ("row(s) carry a `why` the never-default section needs", no_why),
    ):
        if items:
            fails.append(f"{len(items)} {label}: " + ", ".join(items))
    fails.extend(bad_evidence)

    out = []
    out.append("<!-- generated by ops/feature-switches-gen.py — do not hand-edit the table -->")
    out.append("")
    out.append("# Feature switches")
    out.append("")
    out.append("Every `JACK_*` switch under `crates/*/src/`, one row each, generated from the code")
    out.append("that reads it (#824). Behaviour changes ship opt-in by house rule and nothing ever")
    out.append("retired a switch after it proved itself, so \"opt-in\" became \"off forever\" and a")
    out.append("fresh install got none of them. This table exists to make that visible and to give")
    out.append("each switch either a promotion case or the measurement that would earn it one.")
    out.append("")
    out.append("`default` is what a run gets when the variable is unset, read off the switch's own")
    out.append("definition comment. `evidence` is a located A/B result, issue note or field")
    out.append("measurement, or `none` — and `none` is the honest answer far more often than a")
    out.append("guess. A `proven` row reading `on` is already flipped to default-on (#824); every")
    out.append("other row stays opt-in until it has the measurement named beside it.")
    out.append("")
    out.append("States, exactly these four:")
    out.append("")
    out.append("| state | meaning |")
    out.append("| --- | --- |")
    out.append("| `experimental` | behaves correctly, has not earned a default yet |")
    out.append("| `proven (propose default-on)` | measured, wins, and is proposed for default-on |")
    out.append("| `A/B arm (never default)` | one arm of a live comparison; a default destroys the control |")
    out.append("| `run-ending or operator-only (never default)` | ends a run, or is config the operator supplies |")
    out.append("")
    out.append("Nothing here is a verdict on a switch's quality. `experimental` on a switch that")
    out.append("plainly works means only that no measurement has been taken — it says nothing about")
    out.append("the code, and says everything about the queue in the proposal.")
    out.append("")
    out.append("## Adding a switch")
    out.append("")
    out.append("Give it a `const …_ENV: &str = \"JACK_…\"` with a `///` comment that states its")
    out.append("polarity in the house wording and names its issue, add a row to")
    out.append("`ops/feature-switches.tsv`, and regenerate with `ops/feature-switches-gen.py`.")
    out.append("`ops/feature-switches-gate.sh` fails while either half is missing.")
    out.append("")
    if fails:
        out.append("## FAILING")
        out.append("")
        for f in fails:
            out.append(f"- {f}")
        out.append("")

    out.append("## The switches")
    out.append("")
    out.append(f"{len(switches)} switches.")
    out.append("")
    out.append("| switch | issue | default | purpose | evidence | state |")
    out.append("| --- | --- | --- | --- | --- | --- |")
    for name in sorted(switches):
        entry = switches[name]
        row = rows.get(name, {})
        text = entry["doc"] + " " + entry["module_doc"]
        default = row.get("default") or of_switch(entry)
        purpose = sentence(entry["doc"]) or sentence(entry["module_doc"]) or "(undocumented)"
        out.append(
            f"| `{name}` | {issue_of(entry['doc'], entry['module_doc'])} | {default} "
            f"| {purpose} | {row.get('evidence', 'none')} | {STATES.get(row.get('state', ''), row.get('state', ''))} |"
        )
    out.append("")
    out.append("## Proposal")
    out.append("")
    out.append("The first section is what the evidence earned and #824 flipped, the second is what")
    out.append("evidence is still owed, the third is what should never carry a default at all.")
    out.append("")

    proven = sorted(n for n, r in rows.items() if r["state"] == "proven")
    out.append(f"### Proven and default-on ({len(proven)})")
    out.append("")
    if proven:
        out.append("Each of these has a measurement in which the ON arm won, and #824 flipped it to")
        out.append("default-on. The flag still turns it off, so the opt-out survives as the A/B arm.")
        out.append("")
        out.append("| switch | evidence |")
        out.append("| --- | --- |")
        for name in proven:
            out.append(f"| `{name}` | {rows[name]['evidence']} |")
    else:
        out.append("Nothing is proposed yet.")
    out.append("")

    owed = sorted(n for n, r in rows.items() if r["state"] == "experimental" and r["evidence"] == "none")
    named = sorted(n for n, r in rows.items() if r["state"] == "experimental" and r["evidence"] != "none")
    out.append(f"### Experimental with no evidence yet ({len(owed)}) — each needs ONE measurement")
    out.append("")
    out.append("These stay opt-in. Each gets one named measurement instead of an opinion; a")
    out.append("measurement that shows no win is a valid result and the switch simply stays here.")
    out.append("")
    if owed:
        out.append("| switch | measurement that would earn a promotion |")
        out.append("| --- | --- |")
        for name in owed:
            measurement = rows[name]["measurement"] or "(measurement not yet named)"
            out.append(f"| `{name}` | {measurement} |")
    else:
        out.append("Every unproven switch has a named measurement.")
    out.append("")
    if named:
        out.append(f"### Experimental with a measurement recorded ({len(named)})")
        out.append("")
        out.append("The measurement exists but no promotion verdict does, so these stay opt-in.")
        out.append("")
        out.append("| switch | measurement |")
        out.append("| --- | --- |")
        for name in named:
            out.append(f"| `{name}` | {rows[name]['evidence']} |")
        out.append("")

    held = sorted(n for n, r in rows.items() if r["state"] in ("ab-arm", "never"))
    out.append(f"### Deliberately never default-on ({len(held)})")
    out.append("")
    out.append("An A/B arm defaulted destroys its own control; a run-ending arm defaulted can end")
    out.append("a run that would have finished; operator-only config has no default to flip because")
    out.append("the operator supplies the value.")
    out.append("")
    out.append("| switch | why it must not carry a default |")
    out.append("| --- | --- |")
    for name in held:
        out.append(f"| `{name}` | {rows[name]['why'] or STATES[rows[name]['state']]} |")
    out.append("")
    return "\n".join(out), fails


def doc_drift(rows: dict[str, dict], doc: pathlib.Path) -> list[str]:
    """Differences between `docs/recommended-settings.md` and the shipped profile (#88).

    The doc promises the two cannot drift apart, and the profile is generated while the doc is
    written by hand — so this is the check that makes the promise true. Both directions are drift:
    a switch the profile SHIPS and the doc never mentions is a setting nobody reading the page can
    find; a switch the doc tells the operator to set and no row tags is a value the profile will
    silently not carry, so the page and an installed profile disagree about the same setup.

    The only names excused from the profile are `HOST_SPECIFIC` (necessity — the doc's own endpoint
    section) and rows the doc states but no curation knows about, which stay flagged because "the
    page mentions a switch nothing reads" is worth seeing.
    """
    if not doc.exists():
        return [f"{doc.name} is missing, so the profile cannot be checked against it"]
    shipped = {n for n, r in rows.items() if r.get("recommended") and n not in HOST_SPECIFIC}
    # `export JACK_X=…` is the doc's machine-readable form; prose that names a switch does not opt
    # it into the profile, which keeps the check about what the page actually TELLS an operator.
    stated = set(
        re.findall(r"^\s*(?:export\s+)?(JACK_[A-Z0-9_]+)=", doc.read_text(), re.M)
    ) - HOST_SPECIFIC
    fails = []
    for name in sorted(shipped - stated):
        fails.append(f"`{name}` is in the full profile but the recommended-settings doc never sets it")
    for name in sorted(stated - shipped):
        why = "" if name in rows else " (no curated row either)"
        fails.append(f"the recommended-settings doc sets `{name}`, which the full profile does not{why}")
    return fails


def main() -> int:
    here = pathlib.Path(__file__).resolve().parent
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=str(here.parent))
    parser.add_argument("--out", default="")
    parser.add_argument("--tsv", default=str(here / "feature-switches.tsv"))
    parser.add_argument("--check", action="store_true", help="exit 1 when any check fails")
    parser.add_argument("--profile-out", default="",
                        help="path for the generated profile (default: <root>/profiles/full.env)")
    parser.add_argument("--doc", default="",
                        help="the recommended-settings page to check the profile against")
    args = parser.parse_args()
    root = pathlib.Path(args.root).resolve()
    out = pathlib.Path(args.out) if args.out else root / "docs" / "feature-switches.md"
    text, fails = render(root, pathlib.Path(args.tsv))
    out.write_text(text)
    print(f"feature-switches: wrote {out} ({text.count(chr(10) + '| `')} table rows)")

    # The `full` profile is the same curation rendered as an env file (#88). The gate diffs it, so
    # a switch tagged in the tsv and not in the profile (or the reverse) is RED.
    rows, _ = read_tsv(pathlib.Path(args.tsv))
    profile = pathlib.Path(args.profile_out) if args.profile_out else root / "profiles" / "full.env"
    profile.parent.mkdir(parents=True, exist_ok=True)
    profile.write_text(render_profile(rows))
    print(f"feature-switches: wrote {profile} ({len([n for n, r in rows.items() if r.get('recommended')])} switches)")
    # #88: the doc and the profile are the same setup, so a divergence between them is a FAIL. It
    # belongs with the other checks (`--check`) rather than the plain run, so the self-test can red
    # it by handing in a doctored page and a plain regeneration still never fails on prose.
    if args.check:
        fails.extend(doc_drift(rows, pathlib.Path(args.doc) if args.doc else root / "docs" / "recommended-settings.md"))
    for f in fails:
        print(f"FAIL: {f}", file=sys.stderr)
    if fails and args.check:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
