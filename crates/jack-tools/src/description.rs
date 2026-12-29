//! **Environment-built tool descriptions** (#304).
//!
//! The pinned capture does not advertise fixed description strings for `Bash`, `Read` and `Edit`:
//! each is **built once at session start from the environment** and then kept for the whole
//! session, so the tool-schema prompt cache never breaks mid-session (issue #304, note 15352).
//! The captured text (`conformance/fixtures/tools/tools.json`) is therefore a **scaffold**: the
//! static prose is pinned verbatim by each module's byte test, and the environment-specific
//! parts are generated here from facts the session actually runs on.
//!
//! ## What is generated, and from what
//!
//! | tool | generated part | source of the value |
//! |---|---|---|
//! | `Bash` | the profile-shell phrase in "initialized from the user's profile (…)" | `$SHELL`, default `/bin/bash` (the same [`profile_shell`](crate::bash) the tool runs commands with) |
//! | `Bash` | the dedicated-tools block ("Use Glob (NOT find or ls)", …) | the registered tool set: a missing tool drops its row and its shell command from the avoid-list |
//! | `Bash` | the git commit / pull-request guide | whether the session's cwd is a git repository (`<cwd>/.git` exists) |
//! | `Read` | "reads up to N lines" | [`DEFAULT_LIMIT`](crate::read) — the same cap the reader enforces |
//! | `Read` | the PDF page cap | [`PDF_MAX_PAGES`](crate::read) — the same cap the schema states |
//! | `Read` | the image bullet | the pinned capture's vision-on text for [`DescriptionEnv::captured`]; a live session renders the as-is (vision-off) text because the bridge forwards images unchanged (#431) |
//! | `Edit` | the line-prefix guidance | [`LINE_PREFIX`](crate::read) — whether `Read` numbers its output |
//! | `WebSearch` | the "current month" line | the session clock's UTC month, read once at build |
//!
//! The static scaffold lives in `descriptions/{Bash,Read,Edit}.txt` with `{{slot}}` markers; the
//! two large conditional blocks live in `descriptions/parts/` so this module and the Python gate
//! (`ops/tool-descriptions-gate.py`) read the **same** bytes instead of carrying a copy each.
//!
//! ## Stability
//!
//! [`DescriptionEnv`] is resolved once, when the session's [`ToolSet`](crate::ToolSet) is built,
//! and each tool stores its rendered description. A turn never re-renders, so a change in the
//! environment (a new git checkout, a different `$SHELL`) cannot rewrite a schema mid-session.

use std::path::Path;

/// Which dedicated-search/read/edit tools are registered in this session.
///
/// The `Bash` scaffold tells the model to prefer Jack's own tools over shell equivalents; a row
/// is only truthful when that tool is actually advertised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dedicated {
    /// `Glob` is registered.
    pub glob: bool,
    /// `Grep` is registered (behind the `grep-tool` feature).
    pub grep: bool,
    /// `Read` is registered.
    pub read: bool,
    /// `Edit` is registered.
    pub edit: bool,
    /// `Write` is registered.
    pub write: bool,
}

impl Dedicated {
    /// Every dedicated tool — the capture machine's set, and the set a stock session exposes.
    #[must_use]
    pub fn all() -> Self {
        Self {
            glob: true,
            grep: true,
            read: true,
            edit: true,
            write: true,
        }
    }

    fn none_registered(&self) -> bool {
        !(self.glob || self.grep || self.read || self.edit || self.write)
    }
}

/// The environment a session builds its `Bash`/`Read`/`Edit` descriptions from.
///
/// Construct once per session ([`Self::from_process`], or [`Self::captured`] for the pinned
/// reference environment) and pass it to the tools' `with_env` constructors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescriptionEnv {
    /// The user's profile shell (`$SHELL`); empty when unset.
    pub shell: String,
    /// Whether the session's working directory is a git repository.
    pub git: bool,
    /// The dedicated tools this session advertises.
    pub dedicated: Dedicated,
    /// Whether to render the captured **vision-on** image bullet. [`Self::captured`] sets this to
    /// reproduce the pinned bytes; a live session sets it `false` because the bridge
    /// forwards images as-is (the caption path was removed with #431).
    pub vision: bool,
    /// `Read`'s default line cap.
    pub read_lines: usize,
    /// `Read`'s maximum PDF pages per request.
    pub pdf_pages: usize,
    /// Whether `Read` prefixes its output with `cat -n` line numbers.
    pub line_prefix: bool,
    /// The month the session was built in, as `Month YYYY` (`October 2026`).
    ///
    /// WebSearch's captured guidance tells the model which year "recent" means; that fact comes
    /// from the running session's clock, not from the capture, so it is rendered here once and
    /// kept for the session like the other environment facts (#316 × #304).
    pub month_year: String,
    /// **#1024** — whether the runner this session runs on has a background dispatcher, so
    /// `run_in_background` and `Monitor` actually report back.
    ///
    /// Statement, not a lookup: [`Self::from_process`] takes it from the caller that is building the
    /// runner, because only that caller knows. A helper's runner has no dispatcher, and telling it
    /// otherwise sends it to a refusal.
    pub background: bool,
}

impl DescriptionEnv {
    /// The environment the pinned capture was taken in.
    ///
    /// Renders the captured bytes exactly; the per-tool `description_is_the_verbatim_reference_bytes`
    /// tests and the Python gate both rely on this being byte-identical to the capture.
    #[must_use]
    pub fn captured() -> Self {
        Self {
            shell: "/bin/bash".to_string(),
            git: true,
            dedicated: Dedicated::all(),
            vision: true,
            read_lines: crate::read::DEFAULT_LIMIT,
            pdf_pages: crate::read::PDF_MAX_PAGES,
            line_prefix: crate::read::LINE_PREFIX,
            month_year: "October 2026".to_string(),
            // #1024: the capture was taken in a lead session, which has a dispatcher. Pinned `true`
            // so the captured bytes stay byte-identical.
            background: true,
        }
    }

    /// Resolve the environment from the running process and the session working directory.
    ///
    /// `cwd` is the same value the session passes as [`ToolContext::cwd`](crate::ToolContext) —
    /// Jack's session runs from the workspace root, so this is the directory the guidance applies
    /// to.
    ///
    /// `dispatched` is the #1024 answer for the runner being built: `true` for a session, `false`
    /// for a spawned helper. It is a parameter because the build is the one place that knows, and
    /// a process-wide cell answered it wrongly for whoever asked later.
    #[must_use]
    pub fn from_process(cwd: &Path, dispatched: bool) -> Self {
        Self {
            shell: std::env::var("SHELL").unwrap_or_default(),
            git: cwd.join(".git").exists(),
            dedicated: Dedicated {
                glob: true,
                grep: cfg!(feature = "grep-tool"),
                read: true,
                edit: true,
                write: true,
            },
            // Jack's bridge forwards images as-is; the `JACK_SAGE_VISION_OFF` gate and its
            // caption path were removed (#431), so a live session always renders the as-is bullet.
            vision: false,
            read_lines: crate::read::DEFAULT_LIMIT,
            pdf_pages: crate::read::PDF_MAX_PAGES,
            line_prefix: crate::read::LINE_PREFIX,
            month_year: month_year_now(),
            background: dispatched,
        }
    }
}

/// The static `Bash` scaffold, with `{{slot}}` markers.
pub(crate) const BASH_TEMPLATE: &str = include_str!("descriptions/Bash.txt");
/// The captured "use the dedicated tool instead" block (rows filtered per session).
pub(crate) const BASH_DEDICATED: &str = include_str!("descriptions/parts/Bash.dedicated-tools.txt");
/// The captured git commit / pull-request guide (present only in a git repository).
pub(crate) const BASH_GIT: &str = include_str!("descriptions/parts/Bash.git.txt");
/// The static `Read` scaffold, with `{{slot}}` markers.
pub(crate) const READ_TEMPLATE: &str = include_str!("descriptions/Read.txt");
/// The static `Edit` scaffold, with `{{slot}}` markers.
pub(crate) const EDIT_TEMPLATE: &str = include_str!("descriptions/Edit.txt");
/// The static `WebSearch` scaffold, with the `{{current_month_year}}` slot (#316).
pub(crate) const WEBSEARCH_TEMPLATE: &str = include_str!("descriptions/WebSearch.txt");
/// The captured `EnterWorktree` description, embedded here so there is ONE copy: the tool itself
/// lives in `jack-cli` (it needs that crate's worktree state), and it reads these bytes rather
/// than re-embedding them (#431).
pub const ENTER_WORKTREE_DESCRIPTION: &str = include_str!("descriptions/EnterWorktree.txt");
/// The captured `ExitWorktree` description, embedded here for the same one-copy reason (#431).
pub const EXIT_WORKTREE_DESCRIPTION: &str = include_str!("descriptions/ExitWorktree.txt");

/// The command list in the captured dedicated-tools block (rebuilt when a tool is absent).
const CAPTURED_COMMAND_LIST: &str =
    "`find`, `grep`, `cat`, `head`, `tail`, `sed`, `awk`, or `echo`";

/// The captured image bullet's text (vision bridge on).
const CAPTURED_IMAGE_GUIDANCE: &str = "This tool allows Jack to read images (eg PNG, JPG, etc). \
When reading an image file the contents are presented visually as Jack is a multimodal LLM.";

/// The image bullet when the vision bridge is off (Jack's default): the file is forwarded as an
/// as-is base64 `image` block, so a text-only model cannot see its pixels.
const VISION_OFF_IMAGE_GUIDANCE: &str =
    "This tool can read image files (eg PNG, JPG, etc). With the \
vision bridge off, the file is returned as a base64 `image` content block forwarded as-is; a model \
without vision cannot see its pixels.";

/// The captured line-prefix guidance (Read numbers its output).
const CAPTURED_LINE_PREFIX_GUIDANCE: &str = "When editing text from Read tool output, ensure you \
preserve the exact indentation (tabs/spaces) as it appears AFTER the line number prefix. The line \
number prefix format is: line number + tab. Everything after that is the actual file content to \
match. Never include any part of the line number prefix in the old_string or new_string.";

/// **#1024** — the timeout bullet's second half when the runner HAS a dispatcher.
const LONG_CALL_DISPATCHED: &str = "Anything expected to outlive that bound — a build, a training \
run, a download, a long-running server — should go to `run_in_background` and be watched with \
`Monitor`, not run in the foreground.";

/// The same bullet when it does not: name what is actually there (a longer timeout) and nothing
/// that is not.
const LONG_CALL_FOREGROUND: &str = "Anything expected to outlive that bound — a build, a training \
run, a download, a long-running server — takes a longer timeout instead (up to the maximum above); \
there is no background here to hand it to.";

/// **#1024** — the `run_in_background` bullet, rendered only when the runner has a dispatcher.
const BACKGROUND_PARAM_DISPATCHED: &str =
    "You can use the `run_in_background` parameter to run the \
command in the background. Only use this if you don't need the result immediately and are OK being \
notified when the command completes later. You do not need to check the output right away - you'll \
be notified when it finishes. You do not need to use '&' at the end of the command when using this \
parameter.";

/// What replaces it when the runner has none. One sentence on what to do INSTEAD, because a
/// helper's `Bash` has no `run_in_background` and its `Monitor` is not the reporter either.
const BACKGROUND_PARAM_FOREGROUND: &str = "There is no `run_in_background` parameter here: give a \
long command a longer `timeout`, and if it needs longer than the maximum, report back that it \
takes longer. A trailing '&' still returns at once, but nothing reports the job to you later.";

/// The sleep bullets that only make sense with a dispatcher — a job to wait on, and a wake to
/// wait for. Two slots, not one: the capture interleaves these between the static bullets, so a
/// single slot could not reproduce its order.
const SLEEP_ADVICE_A_DISPATCHED: &str = "  - Use the Monitor tool to stream events from a \
background process (each stdout line is a notification). For one-shot \"wait until done,\" use Bash \
with run_in_background instead.\n  - If your command is long running and you would like to be \
notified when it finishes — use `run_in_background`. No sleep needed.\n";

const SLEEP_ADVICE_B_DISPATCHED: &str =
    "  - If waiting for a background task you started with `run_in_background`, you will be notified \
when it completes — do not poll.\n";

/// The same run with nothing to be woken by: a long command is answered with a longer timeout, not
/// with a sleep and not with a poll. It occupies slot `a` only, so it flows into the static
/// `sleep N` bullet below it.
const SLEEP_ADVICE_A_FOREGROUND: &str =
    "  - A long command gets a longer `timeout` set on it, up to \
the maximum. No sleep in front of it and no poll behind it.\n";

/// The line-prefix guidance when `Read` returns raw text.
const RAW_LINE_GUIDANCE: &str = "When editing text from Read tool output, match the file's raw text \
exactly: Read returns the file without a line-number prefix, so `old_string` and `new_string` carry \
no gutter.";

/// The `Bash` description for `env`.
#[must_use]
pub fn bash(env: &DescriptionEnv) -> String {
    // #1024: ONE answer decides every sentence that sends the model to a background job. The
    // runner says whether it has a dispatcher; a helper's does not, so it must not be told to use
    // `run_in_background` and `Monitor`. A slot renders EMPTY (not the word "none") when there is
    // no dispatcher, so the surviving bullets stay a list.
    let dispatched = env.background;
    BASH_TEMPLATE
        .replace("{{profile_shell}}", &shell_phrase(&env.shell))
        .replace(
            "{{dedicated_tools_block}}",
            &dedicated_tools_block(&env.dedicated),
        )
        .replace(
            "{{long_call}}",
            if dispatched {
                LONG_CALL_DISPATCHED
            } else {
                LONG_CALL_FOREGROUND
            },
        )
        .replace(
            "{{background_param_advice}}",
            if dispatched {
                BACKGROUND_PARAM_DISPATCHED
            } else {
                BACKGROUND_PARAM_FOREGROUND
            },
        )
        .replace(
            "{{sleep_advice_a}}",
            if dispatched {
                SLEEP_ADVICE_A_DISPATCHED
            } else {
                SLEEP_ADVICE_A_FOREGROUND
            },
        )
        .replace(
            "{{sleep_advice_b}}",
            // Empty, not a lone blank: slot `b` has no bullet of its own without a dispatcher, so
            // the `sleep N` bullet below it follows on directly.
            if dispatched {
                SLEEP_ADVICE_B_DISPATCHED
            } else {
                ""
            },
        )
        .replace("{{git_sections}}", if env.git { BASH_GIT } else { "\n\n" })
}

/// The `Read` description for `env`.
#[must_use]
pub fn read(env: &DescriptionEnv) -> String {
    READ_TEMPLATE
        .replace("{{read_line_limit}}", &env.read_lines.to_string())
        .replace("{{pdf_max_pages}}", &env.pdf_pages.to_string())
        .replace(
            "{{image_guidance}}",
            if env.vision {
                CAPTURED_IMAGE_GUIDANCE
            } else {
                VISION_OFF_IMAGE_GUIDANCE
            },
        )
}

/// The `Edit` description for `env`.
#[must_use]
pub fn edit(env: &DescriptionEnv) -> String {
    EDIT_TEMPLATE.replace(
        "{{line_prefix_guidance}}",
        if env.line_prefix {
            CAPTURED_LINE_PREFIX_GUIDANCE
        } else {
            RAW_LINE_GUIDANCE
        },
    )
}

/// The `WebSearch` description for `env` — the "current month" line follows the session clock.
#[must_use]
pub fn websearch(env: &DescriptionEnv) -> String {
    WEBSEARCH_TEMPLATE.replace("{{current_month_year}}", &env.month_year)
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The current UTC month as `Month YYYY` — the value WebSearch's guidance states.
///
/// No date crate: the workspace keeps its dependency floor at 1.87, and this needs only the
/// civil-date arithmetic below (which the unit test pins against known epoch days).
fn month_year_now() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    let (year, month, _day) = civil_from_days(days);
    format!("{} {year}", MONTH_NAMES[(month - 1) as usize])
}

/// Days since the Unix epoch → `(year, month, day)` (Howard Hinnant's civil-from-days).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32; // [1, 12]
    (if month <= 2 { y + 1 } else { y }, month, day)
}

/// The name of the profile shell as the guidance states it.
///
/// The capture was taken with a bash/zsh login shell and both are phrased the same way;
/// any other shell is named as itself, because the guidance is about *this* session's profile.
fn shell_phrase(shell: &str) -> String {
    let base = Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(shell);
    match base {
        "" | "bash" | "zsh" => "bash or zsh".to_string(),
        other => other.to_string(),
    }
}

/// The "prefer the dedicated tool" block, with rows and shell commands for absent tools removed.
fn dedicated_tools_block(tools: &Dedicated) -> String {
    if tools.none_registered() {
        return String::new();
    }
    if *tools == Dedicated::all() {
        return BASH_DEDICATED.to_string();
    }
    let mut commands: Vec<&str> = Vec::new();
    if tools.glob {
        commands.push("find");
    }
    if tools.grep {
        commands.push("grep");
    }
    if tools.read {
        commands.extend(["cat", "head", "tail"]);
    }
    if tools.edit {
        commands.extend(["sed", "awk"]);
    }
    if tools.write {
        commands.push("echo");
    }
    let mut out = BASH_DEDICATED.replace(CAPTURED_COMMAND_LIST, &join_or(&commands));
    for (present, marker) in [
        (tools.glob, " - File search:"),
        (tools.grep, " - Content search:"),
        (tools.read, " - Read files:"),
        (tools.edit, " - Edit files:"),
        (tools.write, " - Write files:"),
    ] {
        if !present {
            out = out
                .split('\n')
                .filter(|line| !line.starts_with(marker))
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    out
}

/// `` `a`, `b`, …, or `z` `` — the captured list's join shape.
fn join_or(items: &[&str]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("`{item}`")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} or {b}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> DescriptionEnv {
        DescriptionEnv::captured()
    }

    #[test]
    fn the_captured_environment_leaves_no_unexpanded_slot() {
        for text in [bash(&env()), read(&env()), edit(&env()), websearch(&env())] {
            assert!(!text.contains("{{"), "a slot survived: {text}");
        }
    }

    #[test]
    fn the_websearch_month_is_the_sessions_clock_not_a_frozen_string() {
        let october = websearch(&DescriptionEnv {
            month_year: "October 2026".to_string(),
            ..env()
        });
        assert!(october.contains("The current month is October 2026."));
        let february = websearch(&DescriptionEnv {
            month_year: "February 2027".to_string(),
            ..env()
        });
        assert!(february.contains("The current month is February 2027."));
        assert!(!february.contains("October 2026"));
    }

    #[test]
    fn civil_from_days_pins_known_epoch_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(20_751), (2026, 10, 25));
        assert_eq!(civil_from_days(20_758), (2026, 11, 1));
        assert_eq!(civil_from_days(20_850), (2027, 2, 1));
    }

    /// The declared voice substitutions (#304 × #242) — the **same declaration** the Python gate
    /// reads, `ops/tool-voice-substitutions.json`.
    ///
    /// One file, two readers: the Rust test drives the advertised `ToolSet` while the Python gate
    /// drives the publish export, and a change to either reader's copy would silently turn this
    /// drift check into a licence. The observed side names the vendor, so it lives in `ops/`
    /// (pruned from the publish export) rather than in this shipped source — a vendor literal here
    /// reds `ops/publish-voice-gate.sh` and the trace gate, cfg(test) or not.
    ///
    /// It is read at RUNTIME, not `include_str!`: the publish export prunes `ops/`, so a
    /// compile-time embed made the exported tree's test binaries unbuildable (#304). `None` means
    /// the declaration is ABSENT and the caller reports it and skips — never a vacuous pass.
    fn voice_substitutions() -> Option<Vec<(String, String)>> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../ops/tool-voice-substitutions.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#304): {path} is absent (a publish-export tree prunes ops/), so the \
                 declared-substitution drift check cannot run; it did NOT pass vacuously"
            );
            return None;
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).expect("the voice-substitution declaration parses");
        Some(
            parsed["substitutions"]
                .as_array()
                .expect("the declaration carries a substitutions array")
                .iter()
                .map(|row| {
                    (
                        row["observed"]
                            .as_str()
                            .expect("observed is a string")
                            .to_string(),
                        row["shipped"]
                            .as_str()
                            .expect("shipped is a string")
                            .to_string(),
                    )
                })
                .collect(),
        )
    }

    fn apply_voice_substitutions(rows: &[(String, String)], text: &str) -> String {
        let mut out = text.to_string();
        for (observed, shipped) in rows {
            out = out.replace(observed, shipped);
        }
        out
    }

    /// Every tool the default set **advertises** must serve the captured description (#304).
    ///
    /// The per-tool byte pins beside each tool cannot tell a paraphrase from the capture, and a
    /// pin only covers a tool that has one. This test iterates the advertised set itself, so a
    /// tool cannot escape the fixture comparison by being registered with an inline copy or by
    /// losing its description file: every advertised name must have a capture entry, and its
    /// `description()` must equal that entry after the declared voice substitutions.
    #[test]
    fn every_advertised_tool_description_matches_the_capture() {
        // The table is the export/prune marker (#304); skip before touching the capture, which is
        // pruned by the same list. In GitLab both are present and the assertions below run.
        let Some(rows) = voice_substitutions() else {
            return;
        };
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/tools/tools.json"
        ))
        .expect("the tool capture is present");
        let entries: Vec<serde_json::Value> =
            serde_json::from_str(&raw).expect("the tool capture parses");
        let observed: std::collections::BTreeMap<String, String> = entries
            .iter()
            .filter_map(|entry| {
                Some((
                    entry["name"].as_str()?.to_string(),
                    entry["description"].as_str()?.to_string(),
                ))
            })
            .collect();

        let set = crate::default_set_with_history_in(None, &env());

        // The pin makes the loop non-vacuous and makes a registration change deliberate.
        let advertised: Vec<&str> = set.names().collect();
        let mut expected_names = vec![
            "AskUserQuestion",
            "Bash",
            "Edit",
            "EnterPlanMode",
            "ExitPlanMode",
            "Glob",
            "Monitor",
            "NotebookEdit",
            "Read",
            "TodoWrite",
            "WatchOutput",
            "WebFetch",
            "WebSearch",
            "Write",
        ];
        #[cfg(feature = "grep-tool")]
        expected_names.push("Grep");
        expected_names.sort_unstable();
        assert_eq!(
            advertised, expected_names,
            "the advertised tool set drifted; a new tool needs a captured description in the \
             fixture, and a removed one must be removed here too"
        );

        for name in advertised {
            let capture = observed.get(name).unwrap_or_else(|| {
                panic!("`{name}` is advertised but the capture has no description for it")
            });
            let tool = set.get(name).expect("a name from this set resolves");
            assert_eq!(
                tool.description(),
                apply_voice_substitutions(&rows, capture),
                "`{name}` drifted from the captured description"
            );
        }
    }

    #[test]
    fn the_dedicated_block_carries_every_captured_row() {
        let block = dedicated_tools_block(&Dedicated::all());
        assert_eq!(block, BASH_DEDICATED);
        for row in [
            " - File search: Use Glob (NOT find or ls)",
            " - Content search: Use Grep (NOT grep or rg)",
            " - Read files: Use Read (NOT cat/head/tail)",
            " - Edit files: Use Edit (NOT sed/awk)",
            " - Write files: Use Write (NOT echo >/cat <<EOF)",
            " - Communication: Output text directly (NOT echo/printf)",
        ] {
            assert!(block.contains(row), "missing row {row:?}");
        }
    }

    #[test]
    fn a_missing_tool_drops_its_row_and_its_shell_commands() {
        let without_grep = Dedicated {
            grep: false,
            ..Dedicated::all()
        };
        let block = dedicated_tools_block(&without_grep);
        assert!(!block.contains("Use Grep (NOT grep or rg)"));
        assert!(!block.contains("`grep`"));
        assert!(block.contains("`find`, `cat`"));
        // The remaining rows and the always-on communication row are untouched.
        assert!(block.contains(" - Read files: Use Read (NOT cat/head/tail)"));
        assert!(block.contains(" - Communication: Output text directly"));
        assert!(block.contains("can do similar things"));
    }

    #[test]
    fn no_dedicated_tool_removes_the_whole_block() {
        let none = Dedicated {
            glob: false,
            grep: false,
            read: false,
            edit: false,
            write: false,
        };
        assert_eq!(dedicated_tools_block(&none), "");
        let text = bash(&DescriptionEnv {
            dedicated: none,
            ..env()
        });
        assert!(!text.contains("IMPORTANT: Avoid using this tool"));
        assert!(text.contains("# Instructions"));
    }

    #[test]
    fn a_non_git_workspace_drops_the_commit_and_pr_guide() {
        let text = bash(&DescriptionEnv {
            git: false,
            ..env()
        });
        assert!(!text.contains("# Committing changes with git"));
        assert!(!text.contains("# Creating pull requests"));
        assert!(text.contains("# Other common operations"));
        // The sleep guidance ends the instruction block; the next heading follows one blank line.
        assert!(text.contains("keep it under 2 seconds.\n\n# Other common operations"));
    }

    #[test]
    fn another_shell_is_named_as_itself() {
        let text = bash(&DescriptionEnv {
            shell: "/usr/bin/fish".to_string(),
            ..env()
        });
        assert!(text.contains("(fish)."));
        assert!(!text.contains("(bash or zsh)."));
    }

    #[test]
    fn read_limits_come_from_the_values_the_reader_enforces() {
        let text = read(&DescriptionEnv {
            read_lines: 500,
            pdf_pages: 5,
            ..env()
        });
        assert!(text.contains("up to 500 lines"));
        assert!(text.contains("Maximum 5 pages per request."));
    }

    #[test]
    fn the_vision_bridge_flag_changes_the_image_bullet() {
        let on = read(&DescriptionEnv {
            vision: true,
            ..env()
        });
        let off = read(&DescriptionEnv {
            vision: false,
            ..env()
        });
        assert!(on.contains("presented visually"));
        assert!(!off.contains("presented visually"));
        assert!(off.contains("base64 `image` content block"));
    }

    #[test]
    fn the_line_prefix_flag_changes_the_edit_guidance() {
        let prefixed = edit(&DescriptionEnv {
            line_prefix: true,
            ..env()
        });
        let raw = edit(&DescriptionEnv {
            line_prefix: false,
            ..env()
        });
        assert!(prefixed.contains("as it appears AFTER the line number prefix"));
        assert!(!raw.contains("line number prefix"));
        assert!(raw.contains("without a line-number prefix"));
    }
}
