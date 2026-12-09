//! #711 T2 / #696: **call identity** for the companion's T2 arm.
//!
//! ## Why this exists
//!
//! [`crate::companion_steer`]'s T2 (loop-no-progress) was *name-level*: a repeat was detected on a
//! stable hash of the **tool name** alone, because [`crate::companion::CompanionEvent::ToolCall`]
//! carried no call input. Two `Read`s of two different files therefore looked identical to T2, and
//! the commonest way a run wastes rounds — reading the same path again, re-running the same command
//! — was invisible to it.
//!
//! The block-5 control arm behind #696 measured that cost on **passing** trials: re-reads 205
//! rounds, near-identical commands 169, immediately repeated identical commands 104 — 378 rounds of
//! pure speed, against 4 for the "failed command retried" shape T1 already covers.
//!
//! ## What it decides
//!
//! An identity is the tool plus its **canonical input**: for a read tool the path, for a shell the
//! command after whitespace normalisation ([`canonical`]). "Near-identical" is token Jaccard at or
//! above [`NEAR_REPEAT_JACCARD`], the threshold the analysis used.
//!
//! The rule that keeps it honest is **no intervening change**:
//!
//! - a re-read of path `P` is waste only if nothing wrote to `P` since it was last read;
//! - a repeat is waste only if no state-changing call happened since that identity was last seen.
//!
//! Without it a rebuild loop (`make`, `make`, `make`) and a re-read after a write both read as
//! waste, and cutting them would be wrong.
//!
//! ## Bounds, named honestly
//!
//! Mutation detection is a marker scan, not a shell parse: a redirect to anything but `/dev/null`,
//! `sed -i`, `mv`/`cp`/`rm`/`tee`/`touch`/`chmod`/`mkdir`, a heredoc, or a package install. A
//! command that changes state without a marker (`git checkout`, `patch`) misses, so its re-read is
//! called waste — the error is a missed suppression, and on the arm's evidence those markers cover
//! the overwhelming majority.
//!
//! A `grep`/`sed` pattern is not a path: a quoted word following a flag is skipped, so
//! `sed -n '1,20p' file` yields one path rather than a pattern and a path.
//!
//! ## State
//!
//! One [`IdentityDesk`] per turn, beside the steer latches and behind the same lock. Every arm is
//! reachable by calling [`IdentityDesk::note`] directly, so no arm needs a live bus or a model.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

/// The Jaccard threshold at or above which two calls count as the same call re-issued.
///
/// 0.85 is the value the #696 analysis used to find the near-repeat population, so the cut this
/// module makes is the cut that was measured.
pub const NEAR_REPEAT_JACCARD: f64 = 0.85;

/// What a call repeats, when it repeats anything.
#[derive(Debug, Clone, PartialEq)]
pub enum Waste {
    /// The same path read again with nothing written to it in between.
    Reread {
        /// The path, canonicalised.
        path: String,
    },
    /// The identical call again, with no state change in between.
    Repeat,
    /// A call whose token set is at or above [`NEAR_REPEAT_JACCARD`] with an earlier one, with no
    /// state change in between.
    NearRepeat {
        /// The measured similarity.
        jaccard: f64,
    },
}

impl Waste {
    /// The stable label, for log lines and the per-trial count.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reread { .. } => "reread",
            Self::Repeat => "repeat",
            Self::NearRepeat { .. } => "near_repeat",
        }
    }
}

/// Reduce a tool call to its canonical input.
///
/// Only the inputs that name a thing are considered: a read's path, a shell's command. Anything
/// else falls back to the compact JSON, so an unknown tool still gets a stable identity rather
/// than being silently blind.
#[must_use]
pub fn canonical(tool: &str, input: &Value) -> String {
    if is_path_tool(tool) {
        path_input(input).unwrap_or_default()
    } else if tool == "Bash" {
        command_input(input)
            .map(|c| normalise(&c))
            .unwrap_or_default()
    } else {
        input.to_string()
    }
}

/// Split a canonical string into comparable tokens.
///
/// Digits are kept: a command re-run with a different line range is a *near* repeat, not an
/// identical one, and dropping the numbers would call it a repeat.
#[must_use]
pub fn tokens(canonical: &str) -> BTreeSet<String> {
    canonical
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-'))
        .filter(|t| t.len() >= 2)
        .map(str::to_lowercase)
        .collect()
}

/// Jaccard similarity of two token sets; `0.0` when either is empty.
#[must_use]
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.union(b).count();
    inter as f64 / union as f64
}

/// The per-turn register of identities already seen, and what has changed since.
#[derive(Debug, Default)]
pub struct IdentityDesk {
    /// Bumped by every state-changing call; an entry is comparable only at the same generation.
    generation: u64,
    /// Bumped by every successful result; an entry is a REPEAT only at the same epoch.
    ///
    /// T2 is "the same call again with no *successful* result in between", so a success has to
    /// break the chain as well as a write does. It is a separate counter from `generation` because
    /// the two answer different questions: a re-read is waste whenever the path was not written,
    /// whether or not anything succeeded — the file is the same file. A repeat is not waste once
    /// the loop has moved on.
    progress: u64,
    /// Identities already seen, with the generation and progress epoch they were last seen at.
    seen: Vec<(String, String, u64, u64)>,
    /// Path → the generation it was last read at.
    read_at: HashMap<String, u64>,
    /// Path → the generation it was last written at.
    wrote_at: HashMap<String, u64>,
    /// The last waste found, for the log line.
    last: Option<&'static str>,
}

impl IdentityDesk {
    /// A fresh desk for one turn.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a call and report what it repeats, if anything.
    ///
    /// Returns `None` for a first-time call, for a re-read whose path was written since, and for a
    /// repeat with a state change in between.
    pub fn note(&mut self, tool: &str, canonical: &str) -> Option<Waste> {
        let mutation = is_state_changing(tool, canonical);

        let waste = if mutation {
            self.repeat_of(tool, canonical)
        } else {
            self.reread_of(tool, canonical)
                .or_else(|| self.repeat_of(tool, canonical))
        };

        self.record(tool, canonical, mutation);
        if let Some(label) = waste.as_ref().map(Waste::as_str) {
            self.last = Some(label);
        }
        waste
    }

    /// The label of the last waste this desk found, if any.
    #[must_use]
    pub fn last(&self) -> Option<&'static str> {
        self.last
    }

    /// How many distinct identities this turn has seen.
    #[must_use]
    pub fn seen(&self) -> usize {
        self.seen.len()
    }

    fn reread_of(&self, tool: &str, canonical: &str) -> Option<Waste> {
        read_paths(tool, canonical).into_iter().find_map(|p| {
            let read = *self.read_at.get(&p)?;
            let wrote = self.wrote_at.get(&p).is_some_and(|w| *w >= read);
            (!wrote).then_some(Waste::Reread { path: p })
        })
    }

    fn repeat_of(&self, tool: &str, canonical: &str) -> Option<Waste> {
        let mut near = None;
        let mine = tokens(canonical);

        for (seen_tool, seen, generation, progress) in &self.seen {
            // A state change or a success since this identity was seen ends the chain, so the
            // same call after either is not a loop.
            if *generation != self.generation || *progress != self.progress {
                continue;
            }
            if seen_tool == tool && seen == canonical {
                return Some(Waste::Repeat);
            }
            if seen_tool == tool && near.is_none() {
                let score = jaccard(&mine, &tokens(seen));
                if score >= NEAR_REPEAT_JACCARD {
                    near = Some(score);
                }
            }
        }

        near.map(|jaccard| Waste::NearRepeat { jaccard })
    }

    fn record(&mut self, tool: &str, canonical: &str, mutation: bool) {
        if mutation {
            self.generation += 1;
            for p in write_paths(tool, canonical) {
                self.wrote_at.insert(p, self.generation);
            }
        } else {
            for p in read_paths(tool, canonical) {
                self.read_at.insert(p, self.generation);
            }
        }

        if !canonical.is_empty() {
            self.seen.push((
                tool.to_string(),
                canonical.to_string(),
                self.generation,
                self.progress,
            ));
        }
    }

    /// Note that a call succeeded, which ends the current repeat chain.
    ///
    /// T2 is a repeat with no *successful* result in between, so this is the loop moving on. Only
    /// repeats are affected: [`Self::note`] still calls a re-read of an unwritten path waste after
    /// any number of successes, because the file has not changed under it.
    pub fn success(&mut self) {
        self.progress += 1;
    }
}

/// Whether the tool only reads.
fn is_read_tool(tool: &str) -> bool {
    matches!(tool, "Read" | "Glob" | "Grep")
}

/// Whether the tool's input names a path.
///
/// Writes are in here too: a write keyed by its whole JSON rather than its path would never match
/// the read it is meant to invalidate.
fn is_path_tool(tool: &str) -> bool {
    is_read_tool(tool) || matches!(tool, "Write" | "Edit" | "NotebookEdit")
}

/// The path a read tool names.
fn path_input(input: &Value) -> Option<String> {
    ["path", "file_path", "pattern"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .map(normalise_path)
}

/// The command a shell call runs.
fn command_input(input: &Value) -> Option<String> {
    input
        .get("command")
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

/// Collapse whitespace so a re-indented command is still the same command.
fn normalise(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trim a path and drop a leading `./`, so both spellings compare equal.
fn normalise_path(p: &str) -> String {
    p.trim().trim_start_matches("./").to_string()
}

/// The paths a call reads, if it reads any.
fn read_paths(tool: &str, canonical: &str) -> Vec<String> {
    if is_read_tool(tool) {
        return if canonical.is_empty() {
            Vec::new()
        } else {
            vec![canonical.to_string()]
        };
    }
    if tool != "Bash" || !is_read_command(canonical) {
        return Vec::new();
    }
    arguments(canonical)
}

/// The paths a call writes to.
fn write_paths(tool: &str, canonical: &str) -> Vec<String> {
    if matches!(tool, "Write" | "Edit" | "NotebookEdit") {
        return if canonical.is_empty() {
            Vec::new()
        } else {
            vec![canonical.to_string()]
        };
    }
    if tool != "Bash" {
        return Vec::new();
    }
    // `sed -i` rewrites its file argument in place, so that file is written.
    if first_word(canonical).rsplit('/').next() == Some("sed") && canonical.contains("-i") {
        return arguments(canonical);
    }
    redirect_targets(canonical)
}

/// The command after a leading `cd … &&`, which is the part that does the work.
fn work_part(cmd: &str) -> &str {
    cmd.rsplit("&& ").next().unwrap_or(cmd)
}

/// The first word of the worked part of a command.
fn first_word(cmd: &str) -> &str {
    work_part(cmd).split_whitespace().next().unwrap_or("")
}

/// Whether a command only reads.
fn is_read_command(cmd: &str) -> bool {
    matches!(
        first_word(cmd).rsplit('/').next().unwrap_or(""),
        "ls" | "cat"
            | "head"
            | "tail"
            | "wc"
            | "grep"
            | "stat"
            | "file"
            | "diff"
            | "find"
            | "md5sum"
            | "sha256sum"
            | "source"
            | "sed"
    )
}

/// The path arguments of a read command.
///
/// A quoted word directly after a flag is that flag's pattern or script, not a path, so it is
/// skipped — `sed -n '1,20p' f` names `f` alone.
fn arguments(cmd: &str) -> Vec<String> {
    let words: Vec<&str> = work_part(cmd).split_whitespace().collect();
    let mut out = Vec::new();
    let mut after_flag = false;

    for (i, w) in words.iter().enumerate() {
        if i == 0 {
            continue;
        }
        if w.starts_with('-') {
            after_flag = true;
            continue;
        }
        let quoted = w.starts_with('\'') || w.starts_with('"');
        let was_flag = after_flag;
        after_flag = false;
        if quoted && was_flag {
            continue;
        }
        let path = w.trim_matches('\'').trim_matches('"');
        if path.contains('/') || path.contains('.') {
            out.push(normalise_path(path));
        }
    }

    out
}

/// The targets of `>` and `>>`, `/dev/null` excluded.
fn redirect_targets(cmd: &str) -> Vec<String> {
    let words: Vec<&str> = work_part(cmd).split_whitespace().collect();
    let mut out = Vec::new();

    for (i, w) in words.iter().enumerate() {
        if (*w == ">" || *w == ">>") && i + 1 < words.len() {
            let target = words[i + 1].trim_matches('\'').trim_matches('"');
            if target != "/dev/null" {
                out.push(normalise_path(target));
            }
        }
    }

    out
}

/// Whether a call changes state.
fn is_state_changing(tool: &str, canonical: &str) -> bool {
    if matches!(tool, "Write" | "Edit" | "NotebookEdit") {
        return true;
    }
    if tool != "Bash" {
        return false;
    }

    let head = first_word(canonical).rsplit('/').next().unwrap_or("");
    if head == "sed" && canonical.contains("-i") {
        return true;
    }
    if matches!(
        head,
        "mv" | "cp"
            | "rm"
            | "tee"
            | "touch"
            | "chmod"
            | "mkdir"
            | "chown"
            | "ln"
            | "patch"
            | "install"
    ) {
        return true;
    }
    if head == "git" {
        return !canonical.contains("git status")
            && !canonical.contains("git diff")
            && !canonical.contains("git log");
    }

    !redirect_targets(canonical).is_empty()
        || canonical.contains("<<")
        || canonical.contains("pip install")
        || canonical.contains("pip3 install")
        || canonical.contains("npm install")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(desk: &mut IdentityDesk, tool: &str, input: Value) -> Option<Waste> {
        desk.note(tool, &canonical(tool, &input))
    }

    fn bash(cmd: &str) -> Value {
        serde_json::json!({ "command": cmd })
    }

    fn read(path: &str) -> Value {
        serde_json::json!({ "path": path })
    }

    fn edit(path: &str) -> Value {
        serde_json::json!({ "path": path })
    }

    #[test]
    fn a_first_read_is_not_waste() {
        let mut desk = IdentityDesk::new();
        assert_eq!(note(&mut desk, "Read", read("/app/a.rs")), None);
    }

    #[test]
    fn re_reading_the_same_path_is_waste() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        assert_eq!(
            note(&mut desk, "Read", read("/app/a.rs")),
            Some(Waste::Reread {
                path: "/app/a.rs".into()
            })
        );
    }

    #[test]
    fn reading_two_paths_alternately_is_waste_on_the_second_pass() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        note(&mut desk, "Read", read("/app/b.rs"));
        assert!(matches!(
            note(&mut desk, "Read", read("/app/a.rs")),
            Some(Waste::Reread { .. })
        ));
    }

    #[test]
    fn a_leading_dot_slash_is_the_same_path() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("a.rs"));
        assert!(note(&mut desk, "Read", read("./a.rs")).is_some());
    }

    #[test]
    fn a_re_read_after_a_write_to_that_path_is_not_waste() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        note(&mut desk, "Edit", edit("/app/a.rs"));
        assert_eq!(note(&mut desk, "Read", read("/app/a.rs")), None);
    }

    #[test]
    fn a_re_read_after_a_write_to_another_path_is_still_waste() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        note(&mut desk, "Edit", edit("/app/b.rs"));
        assert!(note(&mut desk, "Read", read("/app/a.rs")).is_some());
    }

    #[test]
    fn a_write_through_a_redirect_counts_as_a_write() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cat /app/a.rs"));
        note(&mut desk, "Bash", bash("echo hi > /app/a.rs"));
        assert_eq!(note(&mut desk, "Bash", bash("cat /app/a.rs")), None);
    }

    #[test]
    fn a_build_sent_to_dev_null_is_still_repeatable() {
        let input = bash("./build > /dev/null");
        assert!(!is_state_changing("Bash", &canonical("Bash", &input)));
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", input.clone());
        assert!(matches!(
            note(&mut desk, "Bash", input),
            Some(Waste::Repeat)
        ));
    }

    #[test]
    fn the_identical_command_again_is_a_repeat() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cargo build --release"));
        assert!(matches!(
            note(&mut desk, "Bash", bash("cargo build --release")),
            Some(Waste::Repeat)
        ));
    }

    #[test]
    fn a_read_command_reports_the_re_read_before_the_repeat() {
        // Both are true of a second `ls`; the more specific reading (which path) wins.
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("ls -la /app"));
        assert!(matches!(
            note(&mut desk, "Bash", bash("ls -la /app")),
            Some(Waste::Reread { .. })
        ));
    }

    #[test]
    fn re_indented_whitespace_is_still_the_same_command() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cargo   build  --release"));
        assert!(matches!(
            note(&mut desk, "Bash", bash("cargo build --release")),
            Some(Waste::Repeat)
        ));
    }

    #[test]
    fn a_repeat_after_a_state_change_is_not_waste() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("make"));
        note(&mut desk, "Bash", bash("touch src/lib.rs"));
        assert_eq!(note(&mut desk, "Bash", bash("make")), None);
    }

    #[test]
    fn a_near_identical_command_is_a_near_repeat() {
        // Only the last word differs; the shared body keeps Jaccard above the threshold.
        let shared = "cd /app/foo && run --alpha --beta --gamma --delta --epsilon --zeta --eta \
                      --theta --iota --kappa --lambda --mu";
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash(&format!("{shared} one")));
        match note(&mut desk, "Bash", bash(&format!("{shared} two"))) {
            Some(Waste::NearRepeat { jaccard }) => {
                assert!(jaccard >= NEAR_REPEAT_JACCARD, "{jaccard}");
            }
            other => panic!("expected a near repeat, got {other:?}"),
        }
    }

    #[test]
    fn unrelated_commands_are_not_waste() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cargo build --release"));
        assert_eq!(
            note(&mut desk, "Bash", bash("python3 /app/run.py -v")),
            None
        );
    }

    #[test]
    fn the_same_tool_on_different_files_is_not_a_reread() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        assert!(!matches!(
            note(&mut desk, "Read", read("/app/zzz.txt")),
            Some(Waste::Reread { .. })
        ));
    }

    #[test]
    fn a_sed_pattern_is_not_mistaken_for_a_path() {
        let paths = read_paths(
            "Bash",
            &canonical("Bash", &bash("sed -n '840,855p' /app/x.c")),
        );
        assert_eq!(paths, vec!["/app/x.c".to_string()]);
    }

    #[test]
    fn sed_in_place_is_state_changing() {
        assert!(is_state_changing(
            "Bash",
            &canonical("Bash", &bash("sed -i 's/a/b/' /app/w.c"))
        ));
        assert!(!is_state_changing(
            "Bash",
            &canonical("Bash", &bash("sed -n '1,5p' /app/w.c"))
        ));
    }

    #[test]
    fn sed_in_place_marks_its_file_written() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cat /app/w.c"));
        note(&mut desk, "Bash", bash("sed -i 's/a/b/' /app/w.c"));
        assert_eq!(note(&mut desk, "Bash", bash("cat /app/w.c")), None);
    }

    #[test]
    fn an_option_value_is_not_taken_for_a_path() {
        let paths = read_paths("Bash", &canonical("Bash", &bash("head -20 /app/x.c")));
        assert_eq!(paths, vec!["/app/x.c".to_string()]);
    }

    #[test]
    fn the_generation_advances_only_on_a_change() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Bash", bash("cat /app/a"));
        assert_eq!(desk.generation, 0);
        note(&mut desk, "Bash", bash("echo x > /app/a"));
        assert!(desk.generation > 0);
    }

    #[test]
    fn jaccard_is_one_for_identical_and_zero_for_empty() {
        let a = tokens("cargo build --release");
        assert!((jaccard(&a, &a) - 1.0).abs() < f64::EPSILON);
        assert_eq!(jaccard(&a, &BTreeSet::new()), 0.0);
    }

    #[test]
    fn an_unknown_tool_still_gets_an_identity() {
        let id = canonical("WebFetch", &serde_json::json!({ "url": "http://x/y" }));
        assert!(id.contains("http://x/y"));
    }

    #[test]
    fn the_waste_label_is_recorded_for_the_log() {
        let mut desk = IdentityDesk::new();
        note(&mut desk, "Read", read("/app/a.rs"));
        note(&mut desk, "Read", read("/app/a.rs"));
        assert_eq!(desk.last(), Some("reread"));
    }
}
