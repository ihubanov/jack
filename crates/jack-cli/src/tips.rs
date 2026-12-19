//! Persistence for the one-time status-bar tips (#771).
//!
//! The second status line shows one feature tip at a time, each exactly once. The *list* of tips
//! and its cursor are [`jack_tui::status`]'s (they are presentation, next to the bar that draws
//! them); this module is only the small file that remembers which ids an operator has already been
//! shown, so the hint does not come back in the next session.
//!
//! The ledger lives beside the rest of the operator's Jack state, at
//! `<config-home>/tips-shown.json`, and holds plain ids (`["ctrl-o", …]`) — never the rendered
//! words — so rewording a tip later does not re-show it to someone who has already read it.
//!
//! Every read and write is fail-soft: a missing, unreadable or malformed file reads as "nothing
//! shown yet" (one extra tip is a far smaller fault than a session that will not start), and a
//! write error is returned for the caller to ignore.

use std::path::{Path, PathBuf};

/// `<config-home>/tips-shown.json` — the ids of the tips already drawn, once each.
fn ledger(config_home: &Path) -> PathBuf {
    config_home.join("tips-shown.json")
}

/// The tip ids already shown. A missing or malformed ledger yields an empty list.
#[must_use]
pub(crate) fn load(config_home: &Path) -> Vec<String> {
    let Ok(body) = std::fs::read_to_string(ledger(config_home)) else {
        return Vec::new();
    };
    // A hand-edited or truncated file is still evidence of a session that ran; dropping it would
    // replay every tip. An unparseable body is the one case worth a fresh start.
    serde_json::from_str::<Vec<String>>(&body).unwrap_or_default()
}

/// Persist the tip ids shown so far, creating the config home first. Ids are de-duplicated and
/// sorted so the file is stable (and diffable) across writes.
///
/// # Errors
///
/// The underlying I/O error, for a caller that wants to report it; the ledger is advisory.
pub(crate) fn save(config_home: &Path, shown: &[String]) -> std::io::Result<()> {
    let mut ids = shown.to_vec();
    ids.sort();
    ids.dedup();
    // #386: the config home is created through the ONE choke point, so it is born owner-only.
    let privacy = jack_config::ensure_private_config_home(config_home)?;
    jack_config::report_tightened(privacy, config_home);
    let body = serde_json::to_string_pretty(&ids)?;
    crate::trust::write_atomically(&ledger(config_home), body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh home has shown nothing, a save round-trips, and the ids are normalised.
    #[test]
    fn the_ledger_round_trips_and_normalises() {
        let home = std::env::temp_dir().join(format!("jack-tips-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        assert!(load(&home).is_empty(), "nothing shown on a fresh home");
        save(&home, &["b".into(), "a".into(), "a".into()]).expect("save the ledger");
        assert_eq!(load(&home), vec!["a".to_string(), "b".to_string()]);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A malformed ledger reads as empty rather than wedging the session.
    #[test]
    fn a_malformed_ledger_reads_as_empty() {
        let home = std::env::temp_dir().join(format!("jack-tips-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(ledger(&home), b"{not json").unwrap();
        assert!(load(&home).is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}
