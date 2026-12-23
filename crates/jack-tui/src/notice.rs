//! Notice presentation (#685).
//!
//! A background `UiEvent::Notice` used to reach the pane as a full transcript line, verbatim:
//! `[note] <message>`. In a busy session those rows outnumbered the conversation, carried
//! absolute filesystem paths and raw uuids, and read like ordinary output.
//!
//! This module is the **pure** half of the fix: what a notice line looks like, and which notices
//! belong to the same source so repeats can collapse. The renderer (`tui::TuiUi`) owns the half
//! that needs transcript state — dimming the row, and rewriting it in place as a group grows.
//!
//! Deliberately renderer-side. The event's `message` is what the model and the `-p`/stream-json
//! sink receive, and #685 requires both to stay byte-identical — so none of this may move into
//! the emitters. Redacting at the emitter would change the model-facing text AND the headless
//! output, which the issue forbids.

/// Split a token into (leading punctuation, core, trailing punctuation).
///
/// A trailing `.` is deliberately NOT stripped: it is far more often part of a file name
/// (`/var/log/jack.log`) than sentence punctuation, and eating it would turn `jack.log` into
/// `jack`. Leading punctuation IS stripped, because a path is routinely written in parentheses
/// (`see (/home/u/x.json)`) and the check has to see the `/` to recognise it.
fn split_punct(token: &str) -> (&str, &str, &str) {
    let start = token
        .find(|c: char| !matches!(c, '(' | '[' | '{' | '"' | '\'' | '<'))
        .unwrap_or(token.len());
    let (lead, rest) = token.split_at(start);
    let end = rest
        .trim_end_matches(|c: char| {
            matches!(c, ')' | ']' | '}' | ',' | ';' | ':' | '"' | '\'' | '>')
        })
        .len();
    let (core, tail) = rest.split_at(end);
    (lead, core, tail)
}

/// Is this a uuid in the 8-4-4-4-12 hex shape?
///
/// Recognises session uuids and `todo-<uuid>`-style internal ids, so the default view can drop
/// the identifier entirely.
#[must_use]
pub fn is_uuid(core: &str) -> bool {
    const LENS: [usize; 5] = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = core.split('-').collect();
    parts.len() == LENS.len()
        && parts
            .iter()
            .zip(LENS)
            .all(|(p, want)| p.len() == want && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Is this an absolute or home-relative path with more than one segment?
///
/// Single-segment forms like `/tmp` are left alone: they are short already, and shortening them
/// to `tmp` would read as a bare word rather than a path.
fn is_long_path(core: &str) -> bool {
    let body = core.strip_prefix("~/").or_else(|| core.strip_prefix('/'));
    body.is_some_and(|rest| rest.contains('/'))
}

/// The last component of a path.
fn last_component(core: &str) -> &str {
    core.rsplit('/').find(|s| !s.is_empty()).unwrap_or(core)
}

/// The default one-line form of a notice message: no absolute paths, no raw uuids.
///
/// The substitution is per whitespace-delimited token, so it never rewrites prose: an ordinary
/// word is returned untouched, and only a token that IS a path or a uuid is replaced. Detail is
/// not destroyed — the original message is what the expand affordance renders.
#[must_use]
pub fn shorten(message: &str) -> String {
    // #685: a notice is ONE row, and several producers carry embedded newlines (a child's report
    // is `header\nbody`, a monitor window is `header\noutput\nfull output: …`). ratatui's `Line`
    // eats a `\n`, which welds `update]working` into one word — the #186 defect in miniature. The
    // newlines become single spaces here, so the row reads as prose and the full-detail view's
    // `full.replace('\n', " ")` renders the same thing this does.
    shorten_line(&message.replace('\n', " "))
}

/// The same redaction over ONE line: no absolute paths, no raw uuids, indentation untouched.
///
/// Split out of [`shorten`] for #757. A *block* notice (the `/takeover` help, an import listing)
/// must keep one row per source line, and a table's columns ARE its leading spaces — so the
/// per-line unit has to be reachable without the newline weld the one-row form needs.
///
/// Leading spaces survive because `split(' ')` yields the empty tokens they create, and each one
/// is re-emitted as the joining space.
fn shorten_line(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for (i, token) in message.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let (lead, core, tail) = split_punct(token);
        if is_uuid(core) {
            out.push_str(lead);
            out.push_str("<id>");
            out.push_str(tail);
        } else if is_long_path(core) {
            out.push_str(lead);
            out.push_str(last_component(core));
            out.push_str(tail);
        } else {
            out.push_str(token);
        }
    }
    out
}

/// #757: a block notice's rows — every SOURCE line keeps its own row and its own indentation.
///
/// Used where a notice is a *block* rather than a progress line: `/takeover help` is one verb per
/// row and its columns are the indentation, and welding it into a single wrapped paragraph is the
/// reported defect. Each line gets the same redaction the one-row form applies, so a block cannot
/// leak a path or a raw uuid that a one-row notice would have hidden.
///
/// `lines()` drops a trailing newline, so a producer's final `\n` cannot add a blank row.
#[must_use]
pub fn shorten_lines(message: &str) -> Vec<String> {
    message.lines().map(shorten_line).collect()
}

/// Which source a notice belongs to, for collapsing repeats — `None` when it is not a repeat.
///
/// `UiEvent::Notice` carries only `level` and `message` (#685 leaves the model-facing shape
/// alone), so the source is recovered from the message's own leading form. Only THREE kinds
/// repeat, and each is recognised by the exact header its producer emits:
///
/// - a monitor's poll window, `[monitor "<desc>" output[ N unchanged window(s) folded]] full output: <path>`
///   (`crates/jack-cli/src/monitor_relay.rs::render`) — key `monitor <desc>`;
/// - a child's progress window, `[background subagent <id> ("<desc>") update]`
///   (`agent.rs::CompletionNotification::folded`) — key `subagent <id>`;
/// - a watched background shell's progress window, `[background shell <id> ("<desc>") update]`
///   (the same `folded`, one marker across) — key `shell <id>` (#845: a watch posted a full
///   block per poll, so an unchanged line stacked identical rows down the transcript).
///
/// Everything else returns `None` and keeps its own row, which is what the issue requires:
///
/// - a monitor's **exit** (`… finished: Exit 0]`) is a state change, not a repeat of the window
///   that preceded it — and it carries the outcome the operator needs, so folding it into the
///   count would lose it (`#463` draws the same window/terminal distinction for the lead);
/// - a child's **`completed`/`failed`** report is the finish line, which must show once with its
///   outcome and elapsed time rather than be absorbed into `subagent <id>: 7 updates`. Windows
///   and the terminal report share an id but not a status, so the status IS the discriminator;
/// - a `/model` switch (`model: <name>`) or any slash reply repeats nothing, and collapsing two
///   switches would hide *which* model — the only fact the line carries;
/// - a retry ladder groups to its own row, which [`is_retry`] owns, not this key.
///
/// A heuristic by nature, with a benign failure mode: anything not recognised above is simply
/// not grouped, which is exactly the pre-#685 behaviour for it.
#[must_use]
pub fn source_key(message: &str) -> Option<String> {
    // A monitor's poll window. Its sibling `finished:` line is deliberately NOT a match: the
    // header between the quotes is followed by ` output` for a window and ` finished:` for the
    // exit, and only the former repeats. #768 appends a fold note to the window header
    // (` output 3 unchanged window(s) folded]`), so the test is on the status WORD rather than on
    // the closing `]` — matching the bracket exactly would quietly stop grouping every window that
    // followed an unchanged run.
    if let Some(rest) = message.strip_prefix("[monitor \"") {
        let (desc, tail) = rest.split_once('"')?;
        if !tail.starts_with(" output") {
            return None;
        }
        return Some(format!("monitor {desc}"));
    }
    // A child's progress window. `update` is the non-terminal status; `completed` and `failed`
    // are the finish line and stay on their own row.
    if let Some(rest) = message.strip_prefix("[background subagent ") {
        let (id, tail) = rest.split_once(' ')?;
        if !tail.contains(") update]") {
            return None;
        }
        return Some(format!("subagent {id}"));
    }
    // #845: the same for a watched BACKGROUND SHELL, which had no key at all — so a watch on an
    // unchanged line stacked one identical block per poll down the transcript instead of counting
    // onto one row. The two markers differ only by kind; the `) update]` test is the same, so the
    // `failed`/`completed` finish line still keeps its own row.
    if let Some(rest) = message.strip_prefix("[background shell ") {
        let (id, tail) = rest.split_once(' ')?;
        if !tail.contains(") update]") {
            return None;
        }
        return Some(format!("shell {id}"));
    }
    None
}

/// The row a notice group of `count` renders as.
#[must_use]
pub fn grouped_line(key: &str, count: usize) -> String {
    format!("[note] {key}: {count} updates")
}

/// Is this a model-call retry step (`… retrying — attempt 3 of 10`)?
///
/// Retries are the ONE kind of notice that must reuse its row: the ladder is a progress
/// indicator, so attempt 3 replaces attempt 2 rather than appending. Every other notice —
/// including a sub-agent's start and its later finish — is a distinct fact that must keep its
/// own row, which is why this is a pattern test rather than a source-key comparison.
#[must_use]
pub fn is_retry(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("retrying — attempt ") || lower.contains("retrying - attempt ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absolute_path_is_reduced_to_its_file_name() {
        assert_eq!(
            shorten("monitor m-1: log at /var/log/jack/monitor-1.log"),
            "monitor m-1: log at monitor-1.log"
        );
    }

    #[test]
    fn a_path_inside_parentheses_keeps_its_closing_paren() {
        assert_eq!(
            shorten("see (/home/u/.jack/session.json)"),
            "see (session.json)"
        );
    }

    #[test]
    fn a_home_relative_path_is_shortened_too() {
        assert_eq!(shorten("wrote ~/.jack/state/run.log"), "wrote run.log");
    }

    #[test]
    fn a_single_segment_path_is_left_alone() {
        // `/tmp` is short already; shortening it to `tmp` would read as a bare word.
        assert_eq!(shorten("mounted /tmp"), "mounted /tmp");
    }

    #[test]
    fn a_uuid_is_replaced_by_a_short_label() {
        assert_eq!(
            shorten("todo 0a0fdec4-1234-4abc-8def-0123456789ab added"),
            "todo <id> added"
        );
    }

    #[test]
    fn a_uuid_shaped_word_that_is_not_one_is_kept() {
        // Four groups, not five: not a uuid.
        assert_eq!(
            shorten("ref 0a0fdec4-1234-4abc-8def"),
            "ref 0a0fdec4-1234-4abc-8def"
        );
    }

    #[test]
    fn ordinary_prose_is_untouched() {
        for line in [
            "exiting",
            "model: opus",
            "Press Ctrl-C again to exit",
            "no agents are running",
            "teammate child-a stalled [cause=ttfb]: never started; idle 310s",
        ] {
            assert_eq!(shorten(line), line, "prose must survive shortening");
        }
    }

    #[test]
    fn repeats_from_one_source_share_a_key() {
        // The exact shapes `monitor_relay::render` emits for two windows of one watch.
        assert_eq!(
            source_key("[monitor \"tail the log\" output] full output: /var/log/a.log"),
            source_key("[monitor \"tail the log\" output] full output: /var/log/a.log")
        );
        assert_eq!(
            source_key("[monitor \"tail the log\" output] full output: /var/log/a.log"),
            Some("monitor tail the log".to_string())
        );
    }

    /// #768 puts a fold count inside the window header, before the closing bracket. The grouping
    /// key must survive that, or every window following an unchanged run would stop grouping —
    /// the exact repeat-collapsing this module exists for.
    #[test]
    fn a_window_with_a_fold_note_still_shares_its_sources_key() {
        assert_eq!(
            source_key(
                "[monitor \"tail the log\" output 3 unchanged window(s) folded] full output: /var/log/a.log"
            ),
            Some("monitor tail the log".to_string())
        );
        assert_eq!(
            source_key("[monitor \"tail the log\" output] full output: /var/log/a.log"),
            source_key(
                "[monitor \"tail the log\" output 3 unchanged window(s) folded] full output: /var/log/a.log"
            )
        );
    }

    /// A stalled watch's ONE report is a state change, not another poll window: it says the watch
    /// has stopped printing, which is a different fact from "it printed the same thing again".
    /// Folding it into the window count would leave `N updates` as the only trace of a watch the
    /// lead needs to go and look at, so it keeps its own row — the same rule as `finished:` below,
    /// and it falls out of the header being ` stalled:` rather than ` output`.
    #[test]
    fn a_stall_report_is_not_a_repeat_of_its_window() {
        assert_eq!(
            source_key(
                "[monitor \"watch a\" stalled: no new output for 120s] full output: /var/log/a.log"
            ),
            None
        );
    }

    #[test]
    fn two_monitors_are_distinct_sources() {
        assert_ne!(
            source_key("[monitor \"watch a\" output] full output: /var/log/a.log"),
            source_key("[monitor \"watch b\" output] full output: /var/log/b.log")
        );
    }

    #[test]
    fn different_kinds_do_not_share_a_key() {
        assert_ne!(
            source_key("[monitor \"watch a\" output] full output: /var/log/a.log"),
            source_key("[background subagent sub-1 (\"explore the repo\") update]\nworking")
        );
    }

    /// A monitor's window repeats, but its EXIT is a state change carrying the outcome — folding
    /// it into the count would lose `Exit 0` / `Exit 7`.
    #[test]
    fn a_monitor_exit_is_not_a_repeat_of_its_window() {
        assert_eq!(
            source_key("[monitor \"watch a\" finished: exit 0] full output: /var/log/a.log"),
            None
        );
    }

    /// The issue requires a sub-agent's start, finish and failure to show once EACH, with the
    /// label, the outcome and the elapsed time — so a finish must never collapse into the
    /// `… N updates` row its progress windows earned.
    #[test]
    fn a_child_start_and_finish_never_collapse() {
        // The two non-terminal child forms (`folded` writes `update`; a start notice names it).
        assert_eq!(
            source_key("[background subagent sub-1 (\"explore\") update]\nworking"),
            Some("subagent sub-1".to_string())
        );
        // The finish line, in both terminal statuses, keeps its own row.
        assert_eq!(
            source_key("[background subagent sub-1 (\"explore\") completed]\ndone"),
            None
        );
        assert_eq!(
            source_key("[background subagent sub-1 (\"explore\") failed]\nboom"),
            None
        );
    }

    /// #845: a watched background shell's updates collapse onto ONE counted row, and its finish
    /// line keeps its own — the same contract a sub-agent already had.
    #[test]
    fn a_shell_updates_collapse_but_its_finish_does_not() {
        assert_eq!(
            source_key("[background shell watch-4 (\"the Release run finishes\") update]\nstep"),
            Some("shell watch-4".to_string())
        );
        assert_eq!(
            source_key("[background shell watch-4 (\"the Release run finishes\") failed]\nx"),
            None
        );
        assert_eq!(
            source_key("[background shell watch-4 (\"the Release run finishes\") completed]\nx"),
            None
        );
        // Two watches stay distinct, and a shell never shares a key with a sub-agent.
        assert_ne!(
            source_key("[background shell watch-4 (\"a\") update]\nx"),
            source_key("[background shell watch-5 (\"b\") update]\nx")
        );
        assert_ne!(
            source_key("[background shell sub-1 (\"a\") update]\nx"),
            source_key("[background subagent sub-1 (\"a\") update]\nx")
        );
    }

    /// A retry ladder reuses its row (attempt k replaces k-1) rather than counting, so it must
    /// not produce a grouping key — [`is_retry`] owns that row instead.
    #[test]
    fn a_retry_is_not_a_grouped_source() {
        assert_eq!(
            source_key("model call failed (reset); retrying — attempt 3 of 10"),
            None
        );
    }

    /// A `/model` switch repeats nothing, and collapsing two would hide WHICH model — the only
    /// fact the line carries.
    #[test]
    fn a_model_switch_is_not_grouped() {
        assert_eq!(source_key("model: opus"), None);
    }

    #[test]
    fn a_notice_with_no_label_is_not_a_repeat() {
        assert_eq!(source_key("exiting"), None);
    }

    #[test]
    fn the_group_row_names_the_source_and_the_count() {
        assert_eq!(grouped_line("monitor-1", 7), "[note] monitor-1: 7 updates");
    }

    /// #757's defect at its smallest: `shorten` welds a block into one row, which is right for a
    /// progress line and destroys a help table.
    #[test]
    fn shorten_welds_a_block_into_one_row() {
        assert_eq!(
            shorten("detect   what the install holds\nconfig  show the config"),
            "detect   what the install holds config  show the config"
        );
    }

    /// ...and the block form keeps every source line on its own row (#757 item 1).
    #[test]
    fn a_block_keeps_one_row_per_source_line() {
        assert_eq!(
            shorten_lines("detect   what the install holds\nconfig  show the config"),
            vec!["detect   what the install holds", "config  show the config"]
        );
    }

    /// A table's columns ARE its leading spaces, which `split(' ')` preserves as empty tokens --
    /// the reason `shorten_line` re-emits them rather than collapsing whitespace.
    #[test]
    fn a_blocks_indentation_survives() {
        assert_eq!(
            shorten_lines("usage:\n    session <uuid>\n      --dry-run"),
            vec!["usage:", "    session <uuid>", "      --dry-run"]
        );
    }

    /// A block is redacted line by line, so it cannot leak what the one-row form hides.
    #[test]
    fn a_block_is_redacted_per_line() {
        assert_eq!(
            shorten_lines(
                "wrote ~/.jack/state/run.log\nimported 0a0fdec4-1234-4abc-8def-0123456789ab"
            ),
            vec!["wrote run.log", "imported <id>"]
        );
    }

    /// `lines()` drops a trailing newline, so a producer's own `\n` cannot add a blank row.
    #[test]
    fn a_trailing_newline_does_not_add_a_blank_row() {
        assert_eq!(shorten_lines("one\ntwo\n"), vec!["one", "two"]);
        assert!(shorten_lines("").is_empty());
    }
}
