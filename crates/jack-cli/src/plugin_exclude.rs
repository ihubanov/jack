//! Per-project plugin disable/enable record (#356).
//!
//! One file: `<cwd>/.jack/exclude-plugins` (`jack_config::PROJECT_SETTINGS_DIR` is `.jack`). The
//! launcher's personal-plugin toggle already reads this file
//! (`grep -qxF personal "$PWD/.jack/exclude-plugins"`), so Jack adopts it as its own project-scope
//! record for BOTH directions over the user-wide plugin consent:
//!
//! * **exclusion** — a bare manifest name, one per line: a plugin that is enabled user-wide is NOT
//!   loaded in this project. This is the launcher's exact line format, so bare names MUST stay
//!   exclusions and must remain one whole name per line.
//! * **project enable** — a `+`-prefixed manifest name, `+<name>`: a plugin whose user-wide pin is
//!   DISABLED is loaded in this project only. The launcher does not understand this prefix, and
//!   does not need to: a `+personal` line cannot match its `grep -qxF personal`.
//!
//! Parsing is tolerant. Blank lines and lines starting with `#` are comments and are preserved
//! verbatim on rewrite; a line that is neither a valid bare name nor `+<name>` (for example one
//! containing whitespace) is an unknown line and is ignored, also preserved verbatim; a
//! hand-written bare name is an exclusion. A missing or unreadable file reads as an empty record
//! (fail-open, matching the launcher's `[ -f … ] && grep` test).
//!
//! The two setters keep the file single-voiced: [`set_excluded`] with `true` drops any `+name`
//! record for the name, and [`set_project_enabled`] with `true` drops any bare `name` exclusion —
//! the file never says both for one name. If a hand-edited file says both, **exclusion wins** in
//! the session assembly (the safe state). Every rewrite preserves the order of the lines it does
//! not change, creates `.jack` when missing, and leaves no duplicate record for a name. Writes go
//! through `trust::write_atomically`, so a crash mid-write leaves the previous record intact.

use std::path::{Path, PathBuf};

/// The record's leaf name under `<cwd>/.jack/`.
const FILE_NAME: &str = "exclude-plugins";

/// `<cwd>/.jack/exclude-plugins`.
fn record_path(cwd: &Path) -> PathBuf {
    cwd.join(jack_config::PROJECT_SETTINGS_DIR).join(FILE_NAME)
}

/// One line of the record, as parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// A bare name: the launcher's exclusion format.
    Exclude(String),
    /// A `+<name>` line: a positive project-enable record.
    Enable(String),
    /// A comment, blank line, or unrecognised line — preserved byte-for-byte on rewrite.
    Other(String),
}

/// A manifest name, as the record can spell it: non-empty, no whitespace, and not starting a
/// comment or the positive-record prefix.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(char::is_whitespace)
        && !name.starts_with('#')
        && !name.starts_with('+')
}

/// Parse one raw line. Tolerant by contract: an unknown line is [`Line::Other`], never an error.
fn parse_line(raw: &str) -> Line {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Line::Other(raw.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('+') {
        if valid_name(rest) {
            return Line::Enable(rest.to_string());
        }
        return Line::Other(raw.to_string());
    }
    if valid_name(trimmed) {
        Line::Exclude(trimmed.to_string())
    } else {
        Line::Other(raw.to_string())
    }
}

/// The parsed lines of the record; a missing or unreadable file is an empty record.
fn read_lines(cwd: &Path) -> Vec<Line> {
    let Ok(text) = std::fs::read_to_string(record_path(cwd)) else {
        return Vec::new();
    };
    text.lines().map(parse_line).collect()
}

/// Render one parsed line back to its file spelling.
fn render(line: &Line) -> String {
    match line {
        Line::Exclude(name) => name.clone(),
        Line::Enable(name) => format!("+{name}"),
        Line::Other(raw) => raw.clone(),
    }
}

/// Publish `lines` to `<cwd>/.jack/exclude-plugins`, creating `.jack` when missing.
///
/// `trust::write_atomically` appends the final newline after the body, so the body is the lines
/// joined with `\n` and no trailing newline of its own.
fn write_lines(cwd: &Path, lines: &[Line]) -> Result<(), String> {
    let path = record_path(cwd);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let body = lines.iter().map(render).collect::<Vec<_>>().join("\n");
    crate::trust::write_atomically(&path, body.as_bytes())
        .map_err(|err| format!("cannot write {}: {err}", path.display()))
}

/// One name's worth of state in the record, in file order and deduplicated.
fn names_of(lines: &[Line], positive: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        let name = match (line, positive) {
            (Line::Exclude(name), false) | (Line::Enable(name), true) => name,
            _ => continue,
        };
        if !out.contains(name) {
            out.push(name.clone());
        }
    }
    out
}

/// The plugin names EXCLUDED in this project, in file order (bare-name lines).
pub fn excluded(cwd: &Path) -> Vec<String> {
    names_of(&read_lines(cwd), false)
}

/// The plugin names POSITIVELY ENABLED in this project, in file order (`+<name>` lines).
pub fn project_enabled(cwd: &Path) -> Vec<String> {
    names_of(&read_lines(cwd), true)
}

/// Whether `name` is excluded in this project.
///
/// Exported for the `assets`/`interactive` listings teammate (#356); the session assembly reads
/// [`excluded`] directly, so in a build with no listings consumer this is test-only.
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_excluded(cwd: &Path, name: &str) -> bool {
    excluded(cwd).iter().any(|n| n == name)
}

/// Whether `name` is positively enabled in this project.
///
/// Exported for the `assets`/`interactive` listings teammate (#356); test-only until that consumer
/// lands, so it carries the allow the other binary-crate test-only readers carry.
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_project_enabled(cwd: &Path, name: &str) -> bool {
    project_enabled(cwd).iter().any(|n| n == name)
}

/// Refuse a name the record cannot spell unambiguously.
fn check_name(name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(format!(
            "`{name}` is not a plugin name: a name carries no whitespace and cannot start with \
             `#` or `+`"
        ))
    }
}

/// Add or remove an EXCLUSION for `name`.
///
/// Removing a name that is not excluded is `Ok` and touches nothing. Setting `excluded` to `true`
/// also drops any `+name` positive record, so the file never says both for one name.
pub fn set_excluded(cwd: &Path, name: &str, excluded: bool) -> Result<(), String> {
    let name = name.trim();
    check_name(name)?;
    let original = read_lines(cwd);
    let mut after = Vec::with_capacity(original.len() + 1);
    let mut seen = false;
    for line in &original {
        match line {
            Line::Exclude(n) if n == name => {
                // Keep the first occurrence in place when it is staying; drop duplicates and drop
                // the line entirely when the exclusion is being removed.
                if excluded && !seen {
                    after.push(line.clone());
                    seen = true;
                }
            }
            // Exclusion wins: an exclusion request clears the positive record for the same name.
            // An un-exclude leaves a positive record alone (the caller only undid the exclusion).
            Line::Enable(n) if n == name => {
                if !excluded {
                    after.push(line.clone());
                }
            }
            _ => after.push(line.clone()),
        }
    }
    if excluded && !seen {
        after.push(Line::Exclude(name.to_string()));
    }
    if after == original {
        return Ok(());
    }
    write_lines(cwd, &after)
}

/// Add or remove a POSITIVE project-enable record for `name`.
///
/// Removing a name that carries no positive record is `Ok` and touches nothing. Setting `enabled`
/// to `true` also drops any bare `name` exclusion, so the file never says both for one name.
pub fn set_project_enabled(cwd: &Path, name: &str, enabled: bool) -> Result<(), String> {
    let name = name.trim();
    check_name(name)?;
    let original = read_lines(cwd);
    let mut after = Vec::with_capacity(original.len() + 1);
    let mut seen = false;
    for line in &original {
        match line {
            Line::Enable(n) if n == name => {
                if enabled && !seen {
                    after.push(line.clone());
                    seen = true;
                }
            }
            // Project-enable clears an exclusion for the same name; removing the positive record
            // leaves any exclusion alone.
            Line::Exclude(n) if n == name => {
                if !enabled {
                    after.push(line.clone());
                }
            }
            _ => after.push(line.clone()),
        }
    }
    if enabled && !seen {
        after.push(Line::Enable(name.to_string()));
    }
    if after == original {
        return Ok(());
    }
    write_lines(cwd, &after)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch project directory removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("jack-exclude-{tag}-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("scratch project");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn record(&self) -> PathBuf {
            record_path(self.path())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_missing_file_is_an_empty_record() {
        let project = Scratch::new("missing");
        assert!(excluded(project.path()).is_empty());
        assert!(project_enabled(project.path()).is_empty());
        assert!(!is_excluded(project.path(), "personal"));
        assert!(!is_project_enabled(project.path(), "personal"));
    }

    #[test]
    fn bare_names_are_exclusions_and_plus_names_are_project_enabled() {
        let project = Scratch::new("parse");
        std::fs::create_dir_all(project.record().parent().expect("parent")).expect("jack dir");
        std::fs::write(
            project.record(),
            "# comment\n\npersonal\n+beacon-dev\nnot a name\n+\n++odd\n",
        )
        .expect("write record");

        assert_eq!(excluded(project.path()), vec!["personal".to_string()]);
        assert_eq!(
            project_enabled(project.path()),
            vec!["beacon-dev".to_string()]
        );
        assert!(is_excluded(project.path(), "personal"));
        assert!(is_project_enabled(project.path(), "beacon-dev"));
        assert!(!is_excluded(project.path(), "beacon-dev"));
        assert!(!is_project_enabled(project.path(), "personal"));
    }

    #[test]
    fn setters_round_trip_and_preserve_other_lines_and_order() {
        let project = Scratch::new("roundtrip");
        // An exclusion goes in as a bare line, the launcher's format.
        set_excluded(project.path(), "personal", true).expect("exclude");
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "personal\n");

        set_project_enabled(project.path(), "beacon-dev", true).expect("enable");
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "personal\n+beacon-dev\n");

        // Removing an exclusion keeps the positive record and the order of the rest.
        set_excluded(project.path(), "personal", false).expect("un-exclude");
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "+beacon-dev\n");

        // Removing a positive record leaves the file empty but present.
        set_project_enabled(project.path(), "beacon-dev", false).expect("un-enable");
        assert_eq!(
            std::fs::read_to_string(project.record()).expect("record"),
            "\n"
        );
    }

    #[test]
    fn conflicting_records_never_both_survive_a_setter() {
        let project = Scratch::new("conflict");
        set_excluded(project.path(), "foo", true).expect("exclude");
        set_project_enabled(project.path(), "foo", true).expect("project enable");
        assert!(!is_excluded(project.path(), "foo"));
        assert!(is_project_enabled(project.path(), "foo"));

        set_excluded(project.path(), "foo", true).expect("exclude again");
        assert!(is_excluded(project.path(), "foo"));
        assert!(!is_project_enabled(project.path(), "foo"));
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "foo\n");
    }

    #[test]
    fn comments_and_unknown_lines_survive_a_rewrite() {
        let project = Scratch::new("comments");
        std::fs::create_dir_all(project.record().parent().expect("parent")).expect("jack dir");
        std::fs::write(
            project.record(),
            "# header\n\n  personal  \nunknown line here\n",
        )
        .expect("write record");

        // `personal` was a hand-written bare name with padding: still an exclusion, and the
        // rewrite normalises only that line.
        assert!(is_excluded(project.path(), "personal"));
        set_excluded(project.path(), "other", true).expect("add exclusion");
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "# header\n\npersonal\nunknown line here\nother\n");
    }

    #[test]
    fn a_no_op_setter_creates_nothing_and_leaves_no_duplicates() {
        let project = Scratch::new("noop");
        set_excluded(project.path(), "ghost", false).expect("removing an absent exclusion is ok");
        assert!(
            !project.record().exists(),
            "a no-op must not create the file"
        );

        // A hand-edited duplicate collapses to the first occurrence.
        set_excluded(project.path(), "foo", true).expect("exclude");
        let mut body = std::fs::read_to_string(project.record()).expect("record");
        body.push_str("foo\n");
        std::fs::write(project.record(), body).expect("duplicate");
        set_excluded(project.path(), "foo", true).expect("exclude again");
        let body = std::fs::read_to_string(project.record()).expect("record");
        assert_eq!(body, "foo\n");
    }

    #[test]
    fn a_name_that_cannot_be_spelled_is_refused() {
        let project = Scratch::new("badname");
        for bad in ["", "has space", "+plus", "#hash"] {
            assert!(
                set_excluded(project.path(), bad, true).is_err(),
                "`{bad}` must be refused"
            );
            assert!(
                set_project_enabled(project.path(), bad, true).is_err(),
                "`{bad}` must be refused"
            );
        }
        assert!(!project.record().exists());
    }
}
