//! Whether a tool's **backend** exists on this machine (#680).
//!
//! The stop-gate corpus (`661-35-A`) measured a defect class of its own: a tool was advertised in
//! the model's tool list while the thing that answers it was absent, so every call failed with the
//! same "not found" error. `WebSearch` without `npx` is the clearest case — two errors in the
//! corpus, and both were the same call retried — so the session should not offer the call at all.
//!
//! This module answers **only** "can this backend be reached"; deciding what to do about an absent
//! backend belongs to the launcher that assembles the advertised surface (`jack-cli`), because
//! `jack-tools` cannot see the SAGE node.
//!
//! The probes take their inputs as arguments rather than reading the process directly, so a test
//! states its own PATH and endpoint instead of depending on the machine running it. The zero-arg
//! [`websearch_backend_available`] is the one place the process is read.

/// The npm launcher names, in the order the bundled Squire's own probe looks for them.
///
/// `npx.cmd`/`npx.exe` are the Windows spellings: `npx` is a shell script there, so a lookup for
/// the bare name would report a present Node as absent on that host.
pub const NPX_NAMES: [&str; 3] = ["npx", "npx.cmd", "npx.exe"];

/// Whether an `npx` exists in `path_var` (a `PATH`-shaped string, `None` when unset).
#[must_use]
pub fn npx_on_path(path_var: Option<&str>) -> bool {
    let Some(path) = path_var else {
        return false;
    };
    std::env::split_paths(path)
        .any(|dir| NPX_NAMES.iter().any(|name| dir.join(name).is_file()))
}

/// Whether `WebSearch` has a backend, given the configured endpoint and `PATH`.
///
/// **Either** answer is enough, and the endpoint half is why this is not just an `npx` lookup: a
/// configured [`SETTING`](crate::websearch::SETTING) names a Squire already running somewhere the
/// operator controls, and reaching it starts no local browser, so `npx` is irrelevant there. Gating
/// on `npx` alone would withdraw a tool that works.
#[must_use]
pub fn websearch_backend_available_in(endpoint: Option<&str>, path_var: Option<&str>) -> bool {
    endpoint.is_some_and(|value| !value.trim().is_empty()) || npx_on_path(path_var)
}

/// [`websearch_backend_available_in`] over the running process.
#[must_use]
pub fn websearch_backend_available() -> bool {
    let endpoint = std::env::var(crate::websearch::SETTING).ok();
    let path = std::env::var("PATH").ok();
    websearch_backend_available_in(endpoint.as_deref(), path.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_endpoint_is_a_backend_without_npx() {
        // The #555 default is a bundled browser, but a remote Squire is a supported option, and it
        // needs no Node at all — so an endpoint must answer `true` on a PATH with no `npx`.
        assert!(websearch_backend_available_in(
            Some("http://127.0.0.1:18401/sse"),
            None
        ));
        assert!(websearch_backend_available_in(
            Some("http://127.0.0.1:18401/sse"),
            Some("/definitely/not/a/real/dir")
        ));
    }

    #[test]
    fn a_blank_endpoint_is_not_a_backend() {
        // A set-but-empty variable is a common shell accident; it must not be read as "configured",
        // or the session would advertise a search that cannot start its browser either.
        assert!(!websearch_backend_available_in(Some("   "), None));
        assert!(!websearch_backend_available_in(Some(""), None));
    }

    #[test]
    fn no_endpoint_and_no_npx_means_no_backend() {
        assert!(!websearch_backend_available_in(None, None));
        assert!(!websearch_backend_available_in(None, Some("")));
        assert!(!websearch_backend_available_in(
            None,
            Some("/definitely/not/a/real/dir")
        ));
    }

    #[test]
    fn npx_is_found_only_when_it_is_really_on_path() {
        let dir = std::env::temp_dir().join(format!(
            "jack-680-npx-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.to_string_lossy().to_string();
        assert!(!npx_on_path(Some(&path)), "an empty dir holds no npx");

        let fake = dir.join(NPX_NAMES[0]);
        std::fs::write(&fake, b"").expect("write a stand-in npx");
        assert!(npx_on_path(Some(&path)), "a real file is found");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
