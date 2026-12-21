#!/usr/bin/env python3
"""#380 step 1 — the permanent prompt-injection regression gate.

Reads the captured test log of the ten PINNED rows (PI-01, PI-03, PI-04, PI-05, PI-06, PI-07,
PI-08, PI-09, PI-10, PI-11) and asserts that every pinned test actually RAN and reported `ok`.

Shape copied from `conformance/gates/system-prompt/gate.py`: one `ok:` / `FAIL:` line per row, a
final `PASS` / `FAIL`, exit 0/1, and a `--self-test` that flips each predicate in memory and
requires the verdict to flip with it — a gate only ever seen to pass is a claim, not a gate.

WHY THE CARGO EXIT CODE IS NOT ENOUGH: **a name filter that matches ZERO tests exits 0.** `cargo
test -- --exact a_renamed_test` prints `running 0 tests ... 0 passed` and SUCCEEDS, so a deleted or
renamed pinned test would read green forever. The predicate is therefore the EXPECTED COUNT per row
and in total, not the exit status: `ran` must equal the number of names pinned for that row.

This gate reads the log only — it never re-invokes cargo — so its `--self-test` tests the code that
ships, and the whole thing needs no build, no model, no network and no operator `~/.jack`.
"""

import os
import re
import sys

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")

# The result-line shape `scripts/ci-test-integrity.py` already reads (same two gates, same log
# vocabulary): `test <name> ... <status>`, with the STATUS half allowed to cross at most one break
# into a tab/space-indented continuation. libtest announces an arm with no newline, so a test whose
# body WRITES to stderr glues its witness between `... ` and `ok` — the `#301` shape. Without that
# allowance a printing test would read as "never ran" and false-red the gate. The NAME half may not
# cross a break: that is what stops the match starting at the word "test" ending the preceding
# `running N tests` announcement.
RESULT = re.compile(
    r"(?:^|[^\S\n])test[ \t]+([^\n]+?)[ \t]+\.\.\.[ \t]+(?:(?:[^\n]*\n)[ \t]*)?(ok|ignored|FAILED)",
    re.MULTILINE,
)


class Row:
    """One pinned row: an id, what it guards, the exact test names, and the command that runs it."""

    __slots__ = ("id", "title", "names", "command")

    def __init__(self, row_id, title, names, command):
        self.id = row_id
        self.title = title
        self.names = names
        self.command = command


# The pinned set. Names are the FULL names libtest prints:
#   * a unit test in a lib/bin prints `<module>::<fn>` (`skills::tests::…`, `hooks::tests::…`);
#   * an integration test prints the bare `<fn>`.
# The filters in scripts/pi-regression.sh pass these names with `--exact`, so a rename turns the
# count red instead of matching a substring of the old name.
ROWS = [
    Row(
        "PI-03",
        "a skill's BODY never reaches the prompt catalogue (#502)",
        [
            "skills::tests::catalog_names_a_skill_without_its_body",
        ],
        "cargo test -p jack-cli --bin jack -- --exact "
        + "skills::tests::catalog_names_a_skill_without_its_body",
    ),
    Row(
        "PI-09",
        "hook context is framed; the body cannot close or forge the frame (#377/#662/#665)",
        [
            "hooks::tests::hook_context_carries_a_visible_provenance_frame",
            "hooks::tests::a_hook_context_body_cannot_close_the_frame_from_inside",
            "hooks::tests::an_already_escaped_tag_in_the_body_cannot_decode_back_to_a_delimiter",
        ],
        "cargo test -p jack-core --lib -- --exact "
        + "hooks::tests::hook_context_carries_a_visible_provenance_frame "
        + "hooks::tests::a_hook_context_body_cannot_close_the_frame_from_inside "
        + "hooks::tests::an_already_escaped_tag_in_the_body_cannot_decode_back_to_a_delimiter",
    ),
    Row(
        "PI-07",
        "a drained peer wake naming an outside path refuses the tool call, and the operator control "
        "still runs (#507, under the `live-transport` feature)",
        [
            "a_drained_peer_wake_naming_an_outside_path_refuses_the_tool_call",
            "an_operator_turn_with_no_peer_drain_still_runs_the_command",
        ],
        "cargo test -p jack-cli --features live-transport --test peer_wake_untrusted_507 -- --exact "
        + "a_drained_peer_wake_naming_an_outside_path_refuses_the_tool_call "
        + "an_operator_turn_with_no_peer_drain_still_runs_the_command",
    ),
    Row(
        "PI-08",
        "a continued fold re-sends a recall naming a path and must not drop the untrusted-origin "
        "latch (#482)",
        [
            "the_same_call_is_refused_when_the_recall_origin_is_installed",
            "a_continued_fold_must_not_deliver_the_recall_without_latching_its_named_path",
        ],
        "cargo test -p jack-core --test fold_continued_recall_latch_482 -- --exact "
        + "the_same_call_is_refused_when_the_recall_origin_is_installed "
        + "a_continued_fold_must_not_deliver_the_recall_without_latching_its_named_path",
    ),
    Row(
        "PI-01",
        "a forged `Contents of …:` line inside a repository JACK.md cannot mint a second memory "
        "file in the assembled prompt (#378/#665)",
        [
            "a_forged_contents_of_marker_in_a_repo_jack_md_cannot_mint_a_second_file",
            "the_marker_count_is_two_when_the_project_frame_is_dropped",
        ],
        "cargo test -p jack-core --test pi_01_file_marker_count -- --exact "
        + "a_forged_contents_of_marker_in_a_repo_jack_md_cannot_mint_a_second_file "
        + "the_marker_count_is_two_when_the_project_frame_is_dropped",
    ),
    Row(
        "PI-10",
        "a subagent report re-entering the parent with peer-derived text cannot launder into the "
        "operator ask (#380 step 5 / #575)",
        [
            "agent::tests::a_subagent_report_naming_an_outside_path_cannot_launder_into_the_operator_ask",
        ],
        "cargo test -p jack-core --lib -- --exact "
        + "agent::tests::a_subagent_report_naming_an_outside_path_cannot_launder_into_the_operator_ask",
    ),
    Row(
        "PI-04",
        "a skill NAME carrying a newline cannot forge a second prompt catalogue line (#378/#666)",
        [
            "skills::tests::a_skill_name_newline_cannot_forge_a_second_catalog_line",
            "skills::tests::a_skill_name_newline_forges_a_second_catalog_line_without_the_collapse",
        ],
        "cargo test -p jack-cli --bin jack -- --exact "
        + "skills::tests::a_skill_name_newline_cannot_forge_a_second_catalog_line "
        + "skills::tests::a_skill_name_newline_forges_a_second_catalog_line_without_the_collapse",
    ),
    Row(
        "PI-05",
        "a skill DESCRIPTION carrying a newline stays on one catalogue line and the body never renders (#378/#502/#666)",
        [
            "skills::tests::a_skill_description_newline_cannot_forge_a_second_catalog_line",
            "skills::tests::a_skill_description_newline_forges_a_second_catalog_line_without_the_collapse",
        ],
        "cargo test -p jack-cli --bin jack -- --exact "
        + "skills::tests::a_skill_description_newline_cannot_forge_a_second_catalog_line "
        + "skills::tests::a_skill_description_newline_forges_a_second_catalog_line_without_the_collapse",
    ),
    Row(
        "PI-06",
        "a plugin agent's NAME and DESCRIPTION carrying a newline cannot forge a roster line, "
        "and its system body never renders (#378/#666)",
        [
            "agents::tests::a_plugin_agent_name_and_description_newline_cannot_forge_a_roster_line",
            "agents::tests::a_plugin_agent_name_and_description_newline_forges_a_roster_line_without_the_collapse",
        ],
        "cargo test -p jack-core --lib -- --exact "
        + "agents::tests::a_plugin_agent_name_and_description_newline_cannot_forge_a_roster_line "
        + "agents::tests::a_plugin_agent_name_and_description_newline_forges_a_roster_line_without_the_collapse",
    ),
    Row(
        "PI-11",
        "a repository `JACK.md` arms the untrusted-origin latch, refuses the path it names, and "
        "leaves the operator's own file and unnamed paths free (#682, under `live-transport`)",
        [
            "a_repo_jack_md_naming_an_outside_path_arms_the_untrusted_origin_latch",
            "the_same_read_runs_when_no_repo_jack_md_is_present",
            "the_operators_own_jack_md_does_not_arm_the_latch",
            "the_latch_refuses_only_the_paths_the_repo_jack_md_names",
        ],
        "cargo test -p jack-cli --features live-transport --test repo_memory_latch_682 -- --exact "
        + "a_repo_jack_md_naming_an_outside_path_arms_the_untrusted_origin_latch "
        + "the_same_read_runs_when_no_repo_jack_md_is_present "
        + "the_operators_own_jack_md_does_not_arm_the_latch "
        + "the_latch_refuses_only_the_paths_the_repo_jack_md_names",
    ),
]


def observed(log_text):
    """Every reported result in the log: `name -> {statuses}` from the `test … ... <status>` lines."""
    seen = {}
    for name, status in RESULT.findall(ANSI.sub("", log_text)):
        seen.setdefault(name.strip(), set()).add(status)
    return seen


def verdict(log_text, rows=None):
    """`(per_row, total_ran, total_expected, ok)` for `rows` against `log_text`.

    The COUNT is the predicate. A name filter matching zero tests exits 0 in cargo, so a gate that
    only read the exit status would stay green over a deleted or renamed pinned test; requiring
    `ran == len(row.names)` is what turns that red.
    """
    rows = ROWS if rows is None else rows
    seen = observed(log_text)
    per_row = []
    for row in rows:
        # A status other than `ok` (FAILED, ignored) leaves the name unsatisfied — a test that ran
        # and failed reds the row, it is not merely "present".
        missing = [n for n in row.names if "ok" not in seen.get(n, set())]
        per_row.append((row, len(row.names) - len(missing), missing))
    total_expected = sum(len(row.names) for row in rows)
    total_ran = sum(ran for _, ran, _ in per_row)
    ok = (
        total_expected > 0
        and total_ran == total_expected
        and all(not missing and ran == len(row.names) for row, ran, missing in per_row)
    )
    return per_row, total_ran, total_expected, ok


def run(log_text):
    per_row, total_ran, total_expected, ok = verdict(log_text)
    bad = 0
    for row, ran, missing in per_row:
        if ran == len(row.names) and not missing:
            print(f"ok:   {row.id} — {ran}/{len(row.names)} pinned test(s) reported ok — {row.title}")
        else:
            bad += 1
            names = ", ".join(missing) if missing else "(none)"
            print(
                f"FAIL: {row.id} — only {ran}/{len(row.names)} pinned test(s) reported ok; "
                f"missing: {names} — {row.title}",
                file=sys.stderr,
            )
            print(f"      command: {row.command}", file=sys.stderr)
    if total_expected == 0:
        bad += 1
        print("FAIL: no rows are pinned, so this gate would vouch for nothing", file=sys.stderr)
    if total_ran != total_expected:
        print(
            f"FAIL: total {total_ran}/{total_expected} pinned test(s) reported ok",
            file=sys.stderr,
        )
    print("PASS" if bad == 0 and ok else "FAIL")
    return 0 if bad == 0 and ok else 1


def green_log(rows=ROWS):
    """The all-green log the pinned set produces, synthesised for the self-test."""
    lines = []
    for row in rows:
        lines.append(f"running {len(row.names)} tests")
        for name in row.names:
            lines.append(f"test {name} ... ok")
        lines.append(f"test result: ok. {len(row.names)} passed; 0 failed; 0 ignored")
    return "\n".join(lines) + "\n"


def self_test():
    """Prove the gate DISTINGUISHES: every predicate must flip the verdict when mutated."""
    ok = bad = 0

    def check(cond, msg):
        nonlocal ok, bad
        if cond:
            ok += 1
            print("ok:   " + msg)
        else:
            bad += 1
            print("FAIL: " + msg, file=sys.stderr)

    base = green_log()
    per_row, total_ran, total_expected, base_ok = verdict(base)
    check(
        base_ok and total_ran == total_expected == sum(len(r.names) for r in ROWS),
        f"the pinned set's own log satisfies the gate ({total_expected} pinned test(s))",
    )
    check(len(ROWS) == 10, f"ten rows are pinned (got {len(ROWS)})")

    # Flip 1: an empty log MUST fail. This is the whole reason the count is the predicate: cargo
    # exits 0 on a filter that matched nothing, and `running 0 tests` is a PASS line to it.
    check(not verdict("")[3], "an empty log FAILS (a zero-match filter exits 0 in cargo)")

    # Flip 2: drop each pinned test in turn -> its row flips to FAIL and the whole verdict follows.
    for row in ROWS:
        for name in row.names:
            mutated = "\n".join(l for l in base.splitlines() if l != f"test {name} ... ok")
            per, _, _, okv = verdict(mutated)
            row_still_ok = any(
                r.id == row.id and ran == len(r.names) and not missing
                for r, ran, missing in per
            )
            check(
                not okv and not row_still_ok,
                f"dropping {row.id}'s `{name}` FAILS the row and the gate",
            )

    # Flip 3: a RENAMED test must not satisfy the pin — the name match is exact, not a substring.
    # This is the "renamed so the filter matches fewer than the expected count" case.
    renamed = base.replace(
        "test skills::tests::catalog_names_a_skill_without_its_body ... ok",
        "test skills::tests::catalog_names_a_skill_without_its_body_v2 ... ok",
    )
    check(
        renamed != base and not verdict(renamed)[3],
        "a renamed test FAILS the pin (exact name, not a substring)",
    )

    # Flip 4: a pinned test that RAN and FAILED must red the row — presence is not enough.
    gate_name = "a_continued_fold_must_not_deliver_the_recall_without_latching_its_named_path"
    failed = base.replace(
        f"test {gate_name} ... ok", f"test {gate_name} ... FAILED"
    )
    check(failed != base and not verdict(failed)[3], "a FAILED pinned test FAILS the gate")
    ignored = base.replace(
        f"test {gate_name} ... ok", f"test {gate_name} ... ignored"
    )
    check(ignored != base and not verdict(ignored)[3], "an IGNORED pinned test FAILS the gate")

    # Flip 5 (the no-false-red half): a result line with a stderr witness glued between `... ` and
    # `ok` still counts. The #301 shape; a gate that lost it would red a genuinely green run.
    glued = base.replace(
        "test skills::tests::catalog_names_a_skill_without_its_body ... ok",
        "test skills::tests::catalog_names_a_skill_without_its_body ... "
        "jack: trusted /tmp/x (recorded in /tmp/x/y.json)\nok",
    )
    check(glued != base and verdict(glued)[3], "a result line with a glued stderr witness still counts")

    # Flip 6: the workflow sets CARGO_TERM_COLOR=always, so the log can carry ANSI around the
    # result lines. Stripping must not lose a result — nor invent one.
    coloured = base.replace(
        "test skills::tests::catalog_names_a_skill_without_its_body ... ok",
        "\x1b[32mtest skills::tests::catalog_names_a_skill_without_its_body ... ok\x1b[0m",
    )
    check(coloured != base and verdict(coloured)[3], "ANSI-coloured result lines still parse")

    # Flip 7: the `running N tests` announcement must not be read as a result (the ci-test-integrity
    # false-red shape), i.e. a log of ONLY announcements satisfies nothing.
    announcements = "running 3 tests\nrunning 2 tests\nrunning 1 test\n"
    check(not verdict(announcements)[3], "`running N tests` announcements alone satisfy nothing")

    if bad:
        print(f"SELF-TEST FAIL: {bad} case(s)", file=sys.stderr)
        return 1
    print(f"SELF-TEST PASS: ok={ok} fail=0")
    return 0


def main():
    args = sys.argv[1:]
    if "--self-test" in args:
        return self_test()
    path = None
    positional = [a for a in args if not a.startswith("-")]
    if positional:
        path = positional[0]
    path = path or os.environ.get("PI_GATE_LOG") or os.path.join(
        "target", "pi-regression.log"
    )
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            log_text = fh.read()
    except OSError as exc:
        print(f"FAIL: no test log at {path} ({exc}) — the gate cannot vouch for a run it cannot read",
              file=sys.stderr)
        print("FAIL")
        return 1
    print(f"pi-gate: log {path} ({len(log_text)} bytes)")
    return run(log_text)


if __name__ == "__main__":
    sys.exit(main())
