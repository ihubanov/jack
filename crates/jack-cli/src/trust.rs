//! Workspace trust (#188).
//!
//! A **first-run trust decision per workspace**, persisted, with a refusal path that EXITS. Until
//! #188 `WorkspaceTrust::Untrusted` was unreachable in the shipped binary — every live path passed
//! `Trusted` unconditionally — so a `jack` launch in a freshly-cloned, untrusted repo would read,
//! edit and execute with nothing asked (capability present, safety surface absent; the fourth such
//! defect in two days, and the first where the missing surface is a *safety* gate).
//!
//! ## The policy: Untrusted REFUSES the session
//!
//! **Ruling (supervisor, under precedent — NOT the operator's):** `Untrusted` means **refuse the
//! session**. Not a reduced tool set, not read-only, not a prompt-per-call: the session exits
//! before a provider or a tool set is built, with a named reason and the one-line command that
//! records trust for that directory. A per-tool "what may an untrusted workspace do" matrix is
//! behaviour nobody observed; inventing it would be parity asserted without measurement. A hard
//! refusal needs no invented table and cannot be made vacuous.
//!
//! ## Ordering: trust resolves STRICTLY BEFORE the bypass flags
//!
//! Trust is a property of the **directory** (may this workspace be live at all); `--no-guardrails`
//! and `--permission-mode bypassPermissions` are properties of the **call**. Different axes, so
//! bypass must **not** lift the trust question: it can allow calls *inside a trusted workspace*, it
//! can never untrust a refusal. This module is consulted by `main` before either flag is used.
//!
//! ## What is observed and what is Jack's own
//!
//! **Observed** (from the reference's behaviour): the *shape* — a per-workspace boolean, a
//! first-run prompt with a default of **no**, and a persisted allow-list. **Jack's own design**:
//! the storage location (`<config-home>/trusted-workspaces.json`, via `jack-config`), the key
//! (`canonical workspace root`), and the prompt/refusal wording. The second does not borrow the
//! first's authority.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use jack_perm::WorkspaceTrust;

/// The per-user trust record: an allow-list of canonical workspace roots under Jack's config home.
#[derive(Debug, Clone)]
pub(crate) struct TrustStore {
    path: PathBuf,
    trusted: Vec<String>,
}

/// The canonical form of a workspace root — the key a trust entry is stored under. Falls back to
/// the path as given when it cannot be canonicalized (a not-yet-existing dir never resolves).
fn canonical(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

impl TrustStore {
    /// Open the record under `config_home` (missing or unreadable → an empty allow-list, which is
    /// **not trusted** — the safe default).
    pub(crate) fn open(config_home: &Path) -> Self {
        let path = config_home.join(jack_config::TRUST_RECORD_NAME);
        let trusted = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<String>>(&text).ok())
            .unwrap_or_default();
        Self { path, trusted }
    }

    /// The resolved posture for `cwd`. `Trusted` iff its canonical root is recorded.
    pub(crate) fn trust_for(&self, cwd: &Path) -> WorkspaceTrust {
        let key = canonical(cwd);
        if self.trusted.iter().any(|t| t == &key) {
            WorkspaceTrust::Trusted
        } else {
            WorkspaceTrust::Untrusted
        }
    }

    /// Record `cwd` as trusted and persist. Returns the record path.
    pub(crate) fn record(&mut self, cwd: &Path) -> std::io::Result<PathBuf> {
        let key = canonical(cwd);
        if !self.trusted.iter().any(|t| t == &key) {
            self.trusted.push(key);
            self.trusted.sort();
            self.trusted.dedup();
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(&self.trusted)?;
        let mut file = std::fs::File::create(&self.path)?;
        file.write_all(body.as_bytes())?;
        file.write_all(b"\n")?;
        Ok(self.path.clone())
    }
}

/// The refusal text for an untrusted workspace: **loud, named, and actionable** — never empty, the
/// #185/#193 lesson (a silent-success path cost a false "the release is broken" reading). It names
/// the directory, says what is refused, and gives the one-line command that records trust.
/// Gated on the features that run a live session, matching `workspace_trust` in `main` — its only
/// caller is behind the same cfg, and `cargo clippy --all-targets -- -D warnings` refuses dead code
/// in the bin target. The `test` arm keeps the property test below compiling with no features on.
#[cfg(any(feature = "live-transport", feature = "tui", test))]
#[must_use]
pub(crate) fn refusal(cwd: &Path) -> String {
    format!(
        "jack: this directory is not recorded as trusted: {}\n\
         jack: refusing to start a session here — no provider or tool set is built until it is trusted.\n\
         jack: to trust it and continue, run: cd {} && jack --trust-workspace",
        cwd.display(),
        cwd.display()
    )
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    /// The refusal's whole value is being loud, named and actionable (#185/#193). That was asserted
    /// by nobody — the function had no test and no caller outside a feature-gated path, which is
    /// how it reached CI as dead code. Assert the PROPERTIES, not the prose, so the wording stays
    /// the author's to change.
    #[test]
    fn the_refusal_names_the_directory_and_the_command_that_fixes_it() {
        let text = refusal(Path::new("/tmp/not-trusted-xyz"));
        assert!(!text.trim().is_empty(), "a silent refusal is a #193");
        assert!(
            text.contains("/tmp/not-trusted-xyz"),
            "the refusal must name the directory it refused:\n{text}"
        );
        assert!(
            text.contains("--trust-workspace"),
            "the refusal must name the one-line command that resolves it:\n{text}"
        );
        assert!(
            text.to_lowercase().contains("refus"),
            "the refusal must say that it refused, not merely describe a state:\n{text}"
        );
    }
}
