//! #544: spill an oversized tool result to disk, and hand the model a path plus a bounded preview.
//!
//! The operator's rule: Jack never answers from silently cut-off information. A result too large to return
//! whole is **written to disk**, and the model receives a marker naming that file and carrying a
//! bounded preview — so a cut result can never be read as a complete one. What was measured: lanes
//! logged post-fold tails of up to 348,552 tokens against a 50,000 cap, with one tool result alone
//! carrying the 348k and nothing in the text saying it had been cut.
//!
//! The threshold and the preview size are constants here because nothing in the product asks to
//! tune them: the requirement is that the cut is *visible*, not that it is configurable.

use std::io::Write;
use std::path::{Path, PathBuf};

/// A result larger than this is written to disk instead of returned whole.
///
/// 64 KiB is roughly 16k tokens — large enough that an ordinary result is never spilled, small
/// enough that no single tool result can approach a context window on its own.
pub(crate) const SPILL_THRESHOLD_BYTES: usize = 64 * 1024;

/// How much of a spilled result still travels inline as the preview.
///
/// 8 KiB keeps the head of the output — usually the part that identifies what happened — while
/// staying far under the threshold.
pub(crate) const SPILL_PREVIEW_BYTES: usize = 8 * 1024;

/// The directory spills go in: `<config-home>/tool-output`, beside the other session evidence.
fn spill_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    // Read through `jack_config` (never re-implemented here) so the spill lands under the same
    // config home every other writer uses.
    let config = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    Some(jack_config::resolve_config_home(config.as_deref(), &home).join("tool-output"))
}

/// The longest char-boundary-safe prefix of `text` that is at most `max` bytes.
fn prefix_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A filesystem-safe file stem — a `call_id` is a model-supplied id, not a path.
fn safe_stem(stem: &str) -> String {
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "result".to_string()
    } else {
        cleaned
    }
}

/// Write `text` to `dir/<name>.log` and return the marker the model sees for it.
fn spill_to(dir: &Path, name: &str, tool: &str, text: &str) -> Option<String> {
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{}.log", safe_stem(name)));
    let mut file = std::fs::File::create(&path).ok()?;
    file.write_all(text.as_bytes()).ok()?;
    let preview = prefix_bytes(text, SPILL_PREVIEW_BYTES);
    Some(format!(
        "[{tool} output truncated: {} bytes captured, showing the first {}. The full output is \
         written to: {}]\n{preview}\n[... {} bytes total]",
        text.len(),
        preview.len(),
        path.display(),
        text.len()
    ))
}

/// Bound a tool result: return it unchanged when small, otherwise spill it and return the marker.
///
/// A spill that cannot be written still cuts — it just says so without a path. Returning the whole
/// payload because the file could not be created would be the exact silent-cut-off failure this
/// module exists to prevent.
pub(crate) fn bound(tool: &str, name: &str, text: String) -> String {
    bound_into(spill_dir().as_deref(), tool, name, text)
}

/// [`bound`] against an explicit directory, so the decision is testable without mutating the
/// process environment (a `set_var` in a test races every other test in the same binary).
fn bound_into(dir: Option<&Path>, tool: &str, name: &str, text: String) -> String {
    if text.len() <= SPILL_THRESHOLD_BYTES {
        return text;
    }
    if let Some(marker) = dir.and_then(|d| spill_to(d, name, tool, &text)) {
        return marker;
    }
    let preview = prefix_bytes(&text, SPILL_PREVIEW_BYTES);
    format!(
        "[{tool} output truncated: {} bytes captured, showing the first {}. The full output could \
         not be written to disk.]\n{preview}\n[... {} bytes total]",
        text.len(),
        preview.len(),
        text.len()
    )
}

/// Bound whichever arm of a completed outcome can carry output (#544).
///
/// A failed command's log is as able to be oversized as a successful one's, so both arms funnel
/// through the same place and `Denied` (no output at all) passes through untouched.
pub(crate) fn bound_outcome(tool: &str, name: &str, outcome: crate::Outcome) -> crate::Outcome {
    match outcome {
        crate::Outcome::Ok { content, data } => crate::Outcome::Ok {
            content: bound(tool, name, content),
            data,
        },
        crate::Outcome::Error { message } => crate::Outcome::Error {
            message: bound(tool, &format!("{name}-error"), message),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #544 Done-when 1: a result over the threshold comes back with its path marker, and the
    /// marker carries a bounded preview rather than the whole payload.
    #[test]
    fn an_oversized_result_is_spilled_with_a_path_and_a_bounded_preview() {
        let dir = std::env::temp_dir().join(format!("jack-544-spill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // 200 KiB of text: well over the threshold, with a recognisable head.
        let big = format!("HEAD-MARKER\n{}", "x".repeat(200 * 1024));

        let marker = spill_to(&dir, "call-1", "Bash", &big).expect("the spill file is written");

        let path = dir.join("call-1.log");
        assert!(
            path.exists(),
            "the full result is on disk at {}",
            path.display()
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            big,
            "the spilled file is the whole result, not the preview"
        );
        assert!(
            marker.contains(&path.display().to_string()),
            "the marker names the file the model can read: {marker}"
        );
        assert!(
            marker.contains("HEAD-MARKER"),
            "the preview keeps the head of the output: {marker}"
        );
        assert!(
            marker.contains(&big.len().to_string()),
            "the marker says how much was captured: {marker}"
        );
        assert!(
            marker.len() < SPILL_THRESHOLD_BYTES,
            "the marker is bounded — it is not the payload: {} bytes",
            marker.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A small result is returned byte-for-byte: no file, no marker, no behaviour change.
    #[test]
    fn a_small_result_is_returned_unchanged() {
        let small = "jack-tool-check\n".to_string();
        assert_eq!(bound("Bash", "call-2", small.clone()), small);
    }

    /// `bound`'s real path, against an explicit directory so the test never touches the operator's
    /// `<config-home>`: over the threshold comes back as the path marker, not the payload.
    #[test]
    fn bound_spills_an_oversized_result_to_the_given_directory() {
        let dir = std::env::temp_dir().join(format!("jack-544-bound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let big = format!("HEAD\n{}", "y".repeat(200 * 1024));

        let marker = bound_into(Some(&dir), "Bash", "call-9", big.clone());

        let path = dir.join("call-9.log");
        assert!(
            path.exists(),
            "the payload is on disk at {}",
            path.display()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), big);
        assert!(
            marker.contains(&path.display().to_string()),
            "the model is told where the rest is: {marker}"
        );
        assert!(
            marker.len() < SPILL_THRESHOLD_BYTES,
            "bounded marker, not the payload: {} bytes",
            marker.len()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With nowhere to write, the result is still CUT and still says so — it does not silently
    /// return everything, and it does not pretend a path exists.
    #[test]
    fn an_unwritable_spill_still_marks_the_cut() {
        let big = format!("HEAD\n{}", "z".repeat(200 * 1024));
        let marker = bound_into(None, "Bash", "call-10", big);
        assert!(marker.contains("could not be written to disk"), "{marker}");
        assert!(marker.contains("HEAD"), "the preview survives: {marker}");
        assert!(marker.len() < SPILL_THRESHOLD_BYTES, "still bounded");
    }

    /// A `call_id` cannot escape the spill directory.
    #[test]
    fn a_hostile_call_id_cannot_escape_the_directory() {
        assert_eq!(safe_stem("../../etc/passwd"), "______etc_passwd");
        assert_eq!(safe_stem(""), "result");
    }
}
