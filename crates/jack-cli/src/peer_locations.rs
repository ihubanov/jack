//! #756: where a send target sits relative to the machine boundary, and the surface that answers it.
//!
//! Mostly ungated, on purpose. The launch wiring lives in `peer.rs`, which is `#[cfg(feature =
//! "live-transport")]`; a policy surface defined there would compile to nothing in a bare
//! `cargo test` and a green run would prove nothing (the #570 failure mode this repository has
//! already been bitten by). Everything here depends only on unconditional crates — `jack-peer`,
//! `jack-config`, `jack-core`, `libc` — so the decision is reachable and testable from the binary
//! in every build.
//!
//! **Which parts are gated, and why that is not the #570 trap.** The DECISION — [`classify_in`],
//! [`EgressReport`] and the `jack-core` policy it drives — is ungated and is what the tests and
//! `--dump-egress` exercise, so a bare build genuinely runs it. Only the two AMBIENT wrappers,
//! `kind_of_socket` and `classify_egress`, read the environment and are called from nothing but
//! `live-transport` code; leaving them ungated made them dead code in a bare build, which
//! `-D warnings` rejects (`peer_locations.rs:56`, `:76` in pipeline 12712). Gating them with their
//! only callers keeps the tested surface ungated and the untestable-in-a-bare-build wrappers out.
//!
//! **Jack's own design**; provenance `docs/provenance/peer/756-peer-egress.md`. The rule comes
//! from the operator's item 4 (a per-project policy that refuses project data to targets whose
//! traffic leaves the machine, defaulting to a warning); the encoding is Jack's.

use std::path::PathBuf;

use jack_core::{EgressDecision, EgressPolicy, TargetClass};

/// The foreign peer locations for this host, resolved ONCE at launch (#749).
///
/// The product default is the official runtime's standard per-user socket directory under
/// `$XDG_RUNTIME_DIR` (falling back to `/run/user/<uid>`), which is listed when the runtime's
/// registry home exists. Anything else — a self-hosted runtime's directory — arrives from
/// [`jack_peer::PEER_SOCKET_DIRS_KEYS`], so no such runtime's path is compiled in.
#[must_use]
pub fn peer_locations() -> Vec<jack_peer::PeerLocation> {
    let mut locations = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        if let Some(registry) = jack_peer::official_registry_home(&home) {
            // The standard per-user socket dir is the runtime base plus `cc-socks`; the base is
            // `$XDG_RUNTIME_DIR` when set, else `/run/user/<uid>` (the systemd user layout).
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", current_uid())));
            locations.push(jack_peer::PeerLocation::official(
                jack_peer::official_socket_dir(base),
                Some(registry),
            ));
        }
    }
    for key in jack_peer::PEER_SOCKET_DIRS_KEYS {
        if let Some(spec) = std::env::var_os(key) {
            locations.extend(jack_peer::parse_locations(&spec.to_string_lossy()));
        }
    }
    locations
}

/// The runtime kind whose socket directory contains `socket_path`, if it is one we configure
/// (#749).
///
/// The two runtimes speak different wires, so the address alone cannot tell the transport which
/// frame to write — the DISCOVERED location can. A path under no configured location (Jack's own
/// `/tmp/jack-<uid>`, or a scratch socket in a test) is `None` and gets the self-hosted frame,
/// which is the one Jack's inbox parses.
///
/// Gated with its only caller (`peer.rs`), see the module note: ungated it is dead code in a bare
/// build and `-D warnings` rejects it.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn kind_of_socket(socket_path: &str) -> Option<jack_peer::PeerKind> {
    let target = std::path::Path::new(socket_path);
    peer_locations()
        .into_iter()
        .find(|loc| target.starts_with(&loc.sockets))
        .map(|loc| loc.kind)
}

/// #756: does sending to `socket_path` send data OFF this machine?
///
/// Reuses the #749 clearance rule rather than inventing a second classification: a peer whose
/// runtime sends its conversation to a hosted model API is [`TargetClass::Uncleared`], and Jack's
/// own sessions plus a self-hosted runtime reaching the operator's gateway are
/// [`TargetClass::Cleared`].
///
/// A path under **no** configured location is `Cleared`. That is the same default the transport
/// already takes for the wire choice (it treats such a path as a local Jack socket), and it is the
/// safe one here: an unknown scratch socket is not a cloud target, and treating every unknown path
/// as uncleared would refuse sends the operator never asked to refuse.
///
/// Gated with its only callers (`turn.rs`, `interactive.rs`); the decision itself stays testable
/// through [`classify_in`], which is ungated.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn classify_egress(socket_path: &str) -> TargetClass {
    // One lookup path: the same `kind_of_socket` the wire choice uses, so classification and
    // transport selection can never disagree about which runtime a socket belongs to.
    match kind_of_socket(socket_path) {
        Some(kind) => clear_for(kind),
        None => TargetClass::Cleared,
    }
}

/// `classify_egress` against an explicit location list.
///
/// The ambient wrapper above reads the environment; this one is pure, so its tests do not change
/// meaning when the developer's own `HOME` or `JACK_PEER_SOCKET_DIRS` happens to be set.
#[must_use]
pub fn classify_in(socket_path: &str, locations: &[jack_peer::PeerLocation]) -> TargetClass {
    let target = std::path::Path::new(socket_path);
    match locations
        .iter()
        .find(|loc| target.starts_with(&loc.sockets))
        .map(|loc| loc.kind)
    {
        Some(kind) => clear_for(kind),
        None => TargetClass::Cleared,
    }
}

/// The #749 clearance rule, mapped onto the egress target class.
fn clear_for(kind: jack_peer::PeerKind) -> TargetClass {
    match jack_peer::clearance_of(kind) {
        jack_peer::Clearance::UnclearedOfficial => TargetClass::Uncleared,
        jack_peer::Clearance::Local => TargetClass::Cleared,
    }
}

/// #74: the socket-path classifier a `PreToolUse` hook is fed through.
///
/// Gated on `live-transport` because every caller arms a hook observer and every one of those
/// modules (`turn`, `subagents`, `interactive`) is gated — `tui` implies `live-transport`, so the
/// two features together cover the set. Ungated it had no caller in a default build and was
/// `-D dead-code` in clippy. The decision itself stays [`classify_in`]'s and stays ungated: it is
/// not a policy, it only says which class a path is.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn clearance_resolver(
    locations: Vec<jack_peer::PeerLocation>,
) -> jack_core::hooks::ClearanceFn {
    std::sync::Arc::new(move |socket: &str| classify_in(socket, &locations))
}

/// One line of the `--dump-egress` report: the address, how it classifies, and what Jack decides.
#[derive(Debug, Clone)]
pub struct EgressReport {
    /// The `uds:<path>` address as the model would write it.
    pub address: String,
    /// `uncleared` (traffic leaves the machine) or `cleared`.
    pub class: &'static str,
    /// The resolved policy token (`allow`/`warn`/`deny`).
    pub policy: &'static str,
    /// The decision token: `allow`, `warn`, or `deny`.
    pub decision: &'static str,
    /// The sentence the model would read back; empty for a plain allow.
    pub reason: String,
}

impl EgressReport {
    /// The report for `address` under `policy`, against `locations`.
    #[must_use]
    pub fn resolve(
        address: &str,
        policy: EgressPolicy,
        locations: &[jack_peer::PeerLocation],
    ) -> Self {
        // The socket path is what classification reads; the address keeps the `uds:` prefix the
        // model writes.
        let socket = address.strip_prefix("uds:").unwrap_or(address);
        let class = classify_in(socket, locations);
        let decision = jack_core::egress_decide(policy, class, address);
        let (decision_token, reason) = match decision {
            EgressDecision::Allow => ("allow", String::new()),
            EgressDecision::Warn { reason } => ("warn", reason),
            EgressDecision::Deny { reason } => ("deny", reason),
        };
        Self {
            address: address.to_string(),
            class: match class {
                TargetClass::Uncleared => "uncleared",
                TargetClass::Cleared => "cleared",
            },
            policy: policy.label(),
            decision: decision_token,
            reason,
        }
    }

    /// The machine-readable form (one JSON object).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "address": self.address,
            "class": self.class,
            "policy": self.policy,
            "decision": self.decision,
            "reason": self.reason,
        })
    }

    /// The human line.
    #[must_use]
    pub fn to_line(&self) -> String {
        if self.reason.is_empty() {
            format!("{} {} {}", self.decision, self.class, self.address)
        } else {
            format!(
                "{} {} {} — {}",
                self.decision, self.class, self.address, self.reason
            )
        }
    }
}

/// `geteuid(2)` works on every unix (#357 S3). The `/proc/self` read this used to do is
/// Linux-only and fell back to `0` elsewhere, which put every macOS session in `/tmp/jack-0`.
#[cfg(unix)]
pub(crate) fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Windows has no uid. The per-uid socket dir is a unix convention and the peer inbox is not
/// available on Windows yet (#365); this only keeps the path computation total.
#[cfg(windows)]
pub(crate) fn current_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A synthetic location list: an `official` directory and Jack's own. Pure — no dependence on
    /// the developer's `HOME` or `JACK_PEER_SOCKET_DIRS`, so the test means the same thing on CI
    /// and on a workstation that has those set.
    fn locations() -> Vec<jack_peer::PeerLocation> {
        vec![
            jack_peer::PeerLocation {
                sockets: PathBuf::from("/run/user/1000/cc-socks"),
                registry: None,
                kind: jack_peer::PeerKind::Official,
            },
            jack_peer::PeerLocation {
                sockets: PathBuf::from("/tmp/jack-1000"),
                registry: None,
                kind: jack_peer::PeerKind::Jack,
            },
        ]
    }

    #[test]
    fn an_official_session_is_uncleared_and_a_jack_session_is_cleared() {
        // The #749 clearance rule reused, not re-derived: an official session's conversation
        // reaches a hosted model API, so what is sent to it leaves the machine.
        assert_eq!(
            classify_in("/run/user/1000/cc-socks/42.sock", &locations()),
            TargetClass::Uncleared
        );
        assert_eq!(
            classify_in("/tmp/jack-1000/42.sock", &locations()),
            TargetClass::Cleared
        );
    }

    #[test]
    fn an_unknown_scratch_socket_is_cleared_not_uncleared() {
        // The safe default: a path under no configured location is a local Jack socket, so the
        // egress policy has no subject and must not refuse the send.
        assert_eq!(
            classify_in("/tmp/jack-0/12345.sock", &[]),
            TargetClass::Cleared
        );
    }

    #[test]
    fn a_deny_on_a_cleared_target_allows_it() {
        let report = EgressReport::resolve(
            "uds:/tmp/jack-1000/42.sock",
            EgressPolicy::Deny,
            &locations(),
        );
        assert_eq!(report.class, "cleared");
        assert_eq!(report.decision, "allow");
        assert!(report.reason.is_empty());
    }

    #[test]
    fn a_deny_on_an_uncleared_target_refuses_it() {
        let report = EgressReport::resolve(
            "uds:/run/user/1000/cc-socks/42.sock",
            EgressPolicy::Deny,
            &locations(),
        );
        assert_eq!(report.class, "uncleared");
        assert_eq!(report.decision, "deny");
        assert!(
            report.reason.contains("Nothing was sent"),
            "{}",
            report.reason
        );
    }

    #[test]
    fn the_default_policy_warns_on_an_uncleared_target() {
        let report = EgressReport::resolve(
            "uds:/run/user/1000/cc-socks/42.sock",
            EgressPolicy::default(),
            &locations(),
        );
        assert_eq!(report.policy, "warn", "operator item 4: cloud targets warn");
        assert_eq!(report.decision, "warn");
        assert!(
            report.reason.contains("LEAVES this machine"),
            "{}",
            report.reason
        );
    }
}
