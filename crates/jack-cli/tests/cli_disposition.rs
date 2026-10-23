//! H-05S golden test — the CLI-surface spec's per-flag / per-command **Disposition** column.
//!
//! `docs/spec/core/cli-surface.md` §3 (Options) and §4 (Commands) carry a Disposition cell and a
//! Grounding cell for every reference flag and every subcommand. This test is the assertion that
//! the column cannot silently rot:
//!
//!   * the §3 table's flag set **equals** the fixture's flag set
//!     (`conformance/fixtures/core/cli-help.txt`, alias-expanded) — no flag lacks a row, and no
//!     row names a flag the fixture does not have;
//!   * the §4 table's command set equals the fixture's command set;
//!   * every row carries a Disposition in
//!     `{implemented, gap, dropped-with-ruling, surface-only-pending}` **and** a non-empty Grounding
//!     (a `file:line` citation or a cited ruling);
//!   * the two counts are the pinned `52 flags` / `8 subcommands` (H-05S) — a shrunk fixture or a
//!     dropped row is a failure, not a quiet pass.
//!
//! Static and hermetic: both inputs are `include_str!`-embedded, so the test needs no built binary
//! and no filesystem, and runs in the ordinary `cargo test` job. This is the same golden-fixture
//! style as `crates/jack-cli/tests/cli.rs` (which pins the parser strings from the same fixture) and
//! the conformance runner's fixture-backed assertions.
//!
//! Scope: this proves the column is COMPLETE and well-formed. It does not re-derive each grounding
//! (those cite `crates/jack-cli/src/main.rs` and `conformance/surface-gaps.txt`); a wrong grounding
//! is caught by review, not here.

/// The captured reference `--help` (§3, §4 enumeration source).
const FIXTURE: &str = include_str!("../../../conformance/fixtures/core/cli-help.txt");
/// The spec page whose §3/§4 tables carry the disposition column.
const SPEC: &str = include_str!("../../../docs/spec/core/cli-surface.md");

/// The accepted disposition values (H-05S, extended 2026-10-22 by #172). All four are in use on
/// the page: `implemented` and `gap` on the ordinary rows (plus `--plugin-dir`, which #158 moved
/// there when the `agents` load path landed), `dropped-with-ruling` on the `auth` and #155
/// bucket-D rows, `surface-only-pending` on `plugin`/`plugins`.
///
/// `surface-only-pending` is the token for a surface present in the parser whose `--help` renders
/// but whose runtime behaviour is not established; the row's Grounding cell says **how** it
/// responds — refuses by name, or accepted-and-ignored. It asserts **no** ruling — that is what
/// separates it from `dropped-with-ruling`, which carries an operator or #155 bucket-D decision.
const DISPOSITIONS: [&str; 4] = [
    "implemented",
    "gap",
    "dropped-with-ruling",
    "surface-only-pending",
];

/// The pinned surface size (H-05S): 52 long flags (aliases counted separately) and 8 subcommands.
const EXPECTED_FLAGS: usize = 52;
const EXPECTED_COMMANDS: usize = 8;

/// Every `--long` token appearing in `line` (alnum + hyphen body, like the surface gate's
/// `grep -oE -- '--[A-Za-z][A-Za-z0-9-]*'`).
fn flags_in(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' && bytes[i + 2].is_ascii_alphabetic() {
            let start = i;
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
                j += 1;
            }
            out.push(line[start..j].to_string());
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// The fixture's long flags: every `--token` in the `Options:` section (descriptions included, as
/// the gate does — the union over lines is the surface).
fn fixture_flags() -> Vec<String> {
    let mut out = Vec::new();
    let mut in_opts = false;
    for line in FIXTURE.lines() {
        if line.starts_with("Options:") {
            in_opts = true;
            continue;
        }
        if line.starts_with("Commands:") {
            break;
        }
        if in_opts {
            out.extend(flags_in(line));
        }
    }
    out
}

/// The fixture's subcommand names: the leading token of each `Commands:` line, before any `|`
/// alias (`plugin|plugins` -> `plugin`), matching `ops/surface-coverage-gate.sh`.
fn fixture_commands() -> Vec<String> {
    let mut out = Vec::new();
    let mut in_cmds = false;
    for line in FIXTURE.lines() {
        if line.starts_with("Commands:") {
            in_cmds = true;
            continue;
        }
        if !in_cmds {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let first = trimmed.split_whitespace().next().unwrap_or("");
        out.push(first.split('|').next().unwrap_or("").to_string());
    }
    out
}

/// Split a markdown table row on *unescaped* `|`, so an escaped `\|` inside a cell (the §4
/// `plugin \| plugins` row) does not read as a column break.
fn split_row(line: &str) -> Vec<String> {
    let protected = line.replace("\\|", "\u{1}");
    protected
        .trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().replace('\u{1}', "|"))
        .collect()
}

/// A row is the `|---|---|` separator iff every character is a hyphen or space.
fn is_separator(cells: &[String]) -> bool {
    cells
        .iter()
        .all(|c| c.chars().all(|ch| ch == '-' || ch == ' '))
}

/// Parse the rows of the markdown table that starts at `header_prefix`, returning
/// `(first_cell, disposition, grounding)` for every data row.
fn table_rows(
    header_prefix: &str,
    disp_idx: usize,
    grnd_idx: usize,
) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    let mut started = false;
    for line in SPEC.lines() {
        if line.starts_with(header_prefix) {
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        if !line.starts_with('|') {
            break; // the table ends at the first non-row line
        }
        let cells = split_row(line);
        if is_separator(&cells) {
            continue;
        }
        let get = |idx: usize| cells.get(idx).cloned().unwrap_or_default();
        rows.push((get(0), get(disp_idx), get(grnd_idx)));
    }
    rows
}

/// The command name from a §4 first cell: strip backticks, take the first whitespace token, then
/// the part before any `|` alias (`plugin` \| `plugins` -> `plugin`).
fn command_name(cell: &str) -> String {
    let plain = cell.replace('`', "");
    let first = plain.split_whitespace().next().unwrap_or("");
    first.split('|').next().unwrap_or("").to_string()
}

/// Return the first row whose disposition is invalid/absent or whose grounding is empty, else
/// `None`. Shared by the live test and its negative control so both exercise one code path.
fn first_bad_row(rows: &[(String, String, String)]) -> Option<String> {
    for (key, disposition, grounding) in rows {
        if !DISPOSITIONS.contains(&disposition.as_str()) {
            return Some(format!(
                "row `{key}` has an invalid/empty disposition `{disposition}`"
            ));
        }
        if grounding.trim().is_empty() {
            return Some(format!("row `{key}` has an empty grounding"));
        }
    }
    None
}

fn s3_rows() -> Vec<(String, String, String)> {
    // `| Flag (aliases) | Argument | Help-text semantics | Disposition | Grounding |`
    table_rows("| Flag (aliases) |", 3, 4)
}

fn s4_rows() -> Vec<(String, String, String)> {
    // `| Command | Purpose | Disposition | Grounding |`
    table_rows("| Command |", 2, 3)
}

/// The §3 table's flag set, alias-expanded, must EQUAL the fixture's — both directions.
#[test]
fn every_fixture_flag_has_a_row_and_every_row_a_fixture_flag() {
    let mut fixture: Vec<String> = fixture_flags();
    fixture.sort();
    fixture.dedup();

    let mut table: Vec<String> = s3_rows()
        .iter()
        .flat_map(|(key, _, _)| flags_in(key))
        .collect();
    table.sort();
    table.dedup();

    assert_eq!(
        table, fixture,
        "§3 flag set and the fixture flag set differ (left = spec table, right = fixture)"
    );
    assert_eq!(
        table.len(),
        EXPECTED_FLAGS,
        "the pinned surface is 52 long flags"
    );
}

/// The §4 table's command set must equal the fixture's, and the count is the pinned 8.
#[test]
fn every_fixture_command_has_a_row_and_every_row_a_fixture_command() {
    let mut fixture: Vec<String> = fixture_commands();
    fixture.sort();
    fixture.dedup();

    let mut table: Vec<String> = s4_rows()
        .iter()
        .map(|(key, _, _)| command_name(key))
        .collect();
    table.sort();
    table.dedup();

    assert_eq!(
        table, fixture,
        "§4 command set and the fixture command set differ (left = spec table, right = fixture)"
    );
    assert_eq!(
        table.len(),
        EXPECTED_COMMANDS,
        "the pinned surface is 8 subcommands"
    );
}

/// No flag and no command is left without a grounded disposition.
#[test]
fn every_row_has_a_grounded_disposition() {
    for (label, rows) in [("§3 Options", s3_rows()), ("§4 Commands", s4_rows())] {
        if let Some(bad) = first_bad_row(&rows) {
            panic!("{label}: {bad}");
        }
    }
}

/// Negative control: the validator must REJECT a missing disposition and an empty grounding, and
/// ACCEPT a well-formed row. Without this the "every row is grounded" assertion could pass while
/// checking nothing.
#[test]
fn disposition_validator_rejects_missing_or_ungrounded_rows() {
    let missing_disp = vec![("--x".to_string(), String::new(), "main.rs:1".to_string())];
    assert!(
        first_bad_row(&missing_disp).is_some(),
        "an empty disposition must be rejected"
    );

    let bogus = vec![(
        "--x".to_string(),
        "maybe".to_string(),
        "main.rs:1".to_string(),
    )];
    assert!(
        first_bad_row(&bogus).is_some(),
        "an unknown disposition must be rejected"
    );

    let ungrounded = vec![("--x".to_string(), "implemented".to_string(), String::new())];
    assert!(
        first_bad_row(&ungrounded).is_some(),
        "an empty grounding must be rejected"
    );

    let ok = vec![(
        "--x".to_string(),
        "gap".to_string(),
        "surface-gaps.txt:30".to_string(),
    )];
    assert!(
        first_bad_row(&ok).is_none(),
        "a well-formed row must be accepted"
    );
}
