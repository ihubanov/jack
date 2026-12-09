//! The **pane registration envelope** — advertise Jack in herdr's pane metadata (#178, site 1 of 6).
//!
//! Pinned by `docs/spec/herdr/pane-registration.md` §1–§2 and `docs/spec/herdr/pane-protocol.md` §2:
//! an agent is discovered through **herdr's own pane metadata**, written with one operation —
//!
//! ```text
//! pane.report_metadata { pane_id, source, tokens: {…}, ttl_ms }      (pane-registration.md:22)
//! ```
//!
//! — and handed back inside the pane object (`pane get` → `.result.pane.tokens`). There is **no
//! unregister step**: the token carries a TTL, re-report before it expires or the advertisement
//! silently disappears (`pane-registration.md:25-27`).
//!
//! ## One call per refresh, merged token set
//!
//! `pane.report_metadata` takes **one** `tokens` map (`pane-registration.md:22`), so a refresh is
//! exactly **one** `pane report-metadata` invocation carrying every token — scheme A and scheme B
//! together. The two schemes are disjoint key sets in a shared namespace
//! (`pane-registration.md:45-46`): "must not be conflated" governs how a consumer *interprets* a
//! key, not whether the producer may co-emit them.
//!
//! - **Scheme B** (pane attributes, what the observed CLI emits): `attr_fmt`, `pane_tui`,
//!   `pane_session`, `stream_build` (`pane-registration.md:32-37`).
//! - **Scheme A** (stream discovery, `herdr-agent-stream/1`): `stream_proto`, `stream_sock`,
//!   `stream_fmt`, optional `stream_session` (`pane-protocol.md:46-51`).
//!
//! Scheme A is emitted **only when the caller supplies a path that is an existing, non-symlink
//! socket** — herdr-web `lstat`s the advertised path and requires *a socket, not a symlink*
//! (`pane-protocol.md:238-239`), so advertising anything else would send it into a failed
//! connect instead of its clean terminal fallback (`pane-protocol.md:241-242` makes the token the
//! contract). Ownership by the client's uid is not checked here. Existence only: a stale socket
//! with no listener passes, because liveness is not probed. Scheme B alone is what the observed
//! CLI advertises, so a producer with no stream degrades to exactly that.
//!
//! ## Required-ness (do not overstate)
//!
//! Only the four stream keys have a Required column (`pane-protocol.md:46-51`): `stream_proto`,
//! `stream_sock`, `stream_fmt` are required **when scheme A is advertised**, `stream_session` is
//! optional. The four scheme-B keys carry **no** Required column at all — three required, one
//! optional, four unstated. Nothing here asserts or documents otherwise.
//!
//! ## The acceptance witness is ours, not the spec's
//!
//! "Both token sets visible in one `pane get` token object" is **architect-set acceptance**, not a
//! spec clause: the doc never states a merged witness. `pane-registration.md:22` supports the
//! single-call shape; `:45-46` constrains the reading.
//!
//! ## `attr_fmt`'s partner
//!
//! `attr_fmt`'s observed partner is **`pane_session`** (`pane-registration.md:64` gives the value
//! enumeration `json1|prefix|none`; `:66` is the `pane_session` row whose precedence is
//! `stream_session ?? pane_session`). It is never paired with `stream_session` in this module.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Is the path a listening AF_UNIX socket? Unix asks the file type; Windows cannot bind one yet
/// (#365), so nothing there can be a socket.
#[cfg(unix)]
fn is_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

#[cfg(windows)]
fn is_socket(_path: &Path) -> bool {
    false
}

/// The `ttl_ms` a refresh sends by default (the spec's worked example, `pane-protocol.md:43`).
pub const DEFAULT_TTL_MS: u64 = 120_000;

/// The hard ceiling on `ttl_ms` (`pane-protocol.md:53`).
pub const MAX_TTL_MS: u64 = 86_400_000;

/// The refresh interval suggested by the spec (`pane-protocol.md:54`, "~45 s").
pub const DEFAULT_REFRESH_SECS: u64 = 45;

/// Scheme B: how to wrap an attributed input line (`pane-registration.md:64`).
pub const ATTR_FMT_KEY: &str = "attr_fmt";
/// Scheme B: the pane draws its own TUI; presence only (`pane-registration.md:65`).
pub const PANE_TUI_KEY: &str = "pane_tui";
/// Scheme B: the pane's stated session (`pane-registration.md:66`).
pub const PANE_SESSION_KEY: &str = "pane_session";
/// Scheme B: the agent build string, display only (`pane-registration.md:67`).
pub const STREAM_BUILD_KEY: &str = "stream_build";
/// Scheme A: protocol major, `"1"` (`pane-protocol.md:48`).
pub const STREAM_PROTO_KEY: &str = "stream_proto";
/// Scheme A: absolute path to the listening `AF_UNIX` socket (`pane-protocol.md:49`).
pub const STREAM_SOCK_KEY: &str = "stream_sock";
/// Scheme A: payload format, `"stream-json"` (`pane-protocol.md:50`).
pub const STREAM_FMT_KEY: &str = "stream_fmt";
/// Scheme A: the agent's session id, optional (`pane-protocol.md:51`).
pub const STREAM_SESSION_KEY: &str = "stream_session";

/// A `herdr-agent-stream/1` socket path to advertise as scheme A.
///
/// [`PaneRegistration::argv`] refuses a path that is not an existing socket, so only a socket
/// inode reaches the wire. Existence is all that is checked — a stale socket with no listener
/// passes, since probing liveness would open a connection the stream side never asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamAdvert {
    /// Absolute path to the listening `AF_UNIX` socket (`stream_sock`).
    pub sock: PathBuf,
    /// The agent's session id (`stream_session`), when the caller has one.
    pub session: Option<String>,
}

/// Everything one `pane report-metadata` call carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRegistration {
    /// The herdr pane id (`$HERDR_PANE_ID`), the registration's subject.
    pub pane_id: String,
    /// The agent id sent as `--source`.
    pub source: String,
    /// The pane's stated session/conversation id (`pane_session`), when known.
    pub session: Option<String>,
    /// The agent build string (`stream_build`), when known.
    pub build: Option<String>,
    /// Scheme A, when a stream is being served.
    pub stream: Option<StreamAdvert>,
    /// Token TTL in milliseconds.
    pub ttl_ms: u64,
}

impl PaneRegistration {
    /// A scheme-B-only registration for `pane_id`, sourced as `source`, with the default TTL.
    ///
    /// No stream is advertised — pass [`PaneRegistration::stream`] a [`StreamAdvert`] to add
    /// scheme A, which is what makes herdr-web switch the pane to message-level chat.
    #[must_use]
    pub fn new(pane_id: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            pane_id: pane_id.into(),
            source: source.into(),
            session: None,
            build: None,
            stream: None,
            ttl_ms: DEFAULT_TTL_MS,
        }
    }

    /// The merged token map — scheme B always, scheme A only when [`Self::stream`] is set.
    ///
    /// Pure: it does not touch the filesystem, so a caller can render the envelope (`--dry-run`)
    /// and then execute it. [`Self::argv`] is the pair that also verifies the socket.
    ///
    /// The socket path is rendered lossily, so it is text here even for a non-UTF-8 [`PathBuf`];
    /// [`Self::verify_stream_socket`] refuses such a path, so a maimed rendering never reaches
    /// the wire through [`Self::argv`].
    pub fn tokens(&self) -> BTreeMap<String, String> {
        let mut tokens = BTreeMap::new();
        // Scheme B (the observed CLI's own set; no Required column in the doc).
        tokens.insert(ATTR_FMT_KEY.to_string(), "json1".to_string());
        tokens.insert(PANE_TUI_KEY.to_string(), "1".to_string());
        if let Some(session) = &self.session {
            tokens.insert(PANE_SESSION_KEY.to_string(), session.clone());
        }
        if let Some(build) = &self.build {
            tokens.insert(STREAM_BUILD_KEY.to_string(), build.clone());
        }
        // Scheme A (stream discovery): only when a stream is actually being served.
        if let Some(stream) = &self.stream {
            tokens.insert(STREAM_PROTO_KEY.to_string(), "1".to_string());
            tokens.insert(
                STREAM_SOCK_KEY.to_string(),
                stream.sock.to_string_lossy().into_owned(),
            );
            tokens.insert(STREAM_FMT_KEY.to_string(), "stream-json".to_string());
            if let Some(session) = &stream.session {
                tokens.insert(STREAM_SESSION_KEY.to_string(), session.clone());
            }
        }
        tokens
    }

    /// Refuse a `stream_sock` that is not an existing, non-symlink socket.
    ///
    /// The token is the contract (`pane-protocol.md:241-242`); advertising a path herdr-web's
    /// `lstat` check rejects would produce a failed connect, not the clean terminal fallback.
    /// This mirrors two of the client's three `lstat` conditions (`pane-protocol.md:238-239`):
    /// *is a socket* and *not a symlink*, checked with `symlink_metadata` so a symlink to a real
    /// socket is refused here rather than advertised and rejected downstream. Ownership by the
    /// client's uid is **not** checked.
    ///
    /// The UTF-8 check is producer-side, not one of `lstat`'s conditions: the token is a string,
    /// so a non-UTF-8 path could only be advertised maimed by [`Self::tokens`]' lossy rendering.
    /// It runs **before** the `symlink_metadata` call, in the order absolute → UTF-8 → `lstat`.
    ///
    /// # Errors
    ///
    /// [`Error::SocketNotAbsolute`] for a relative path, [`Error::SocketNotUtf8`] for a path that
    /// is not valid UTF-8, and [`Error::SocketNotListening`] when the path is missing, is a
    /// symlink, or is not a socket.
    pub fn verify_stream_socket(&self) -> Result<(), Error> {
        let Some(stream) = &self.stream else {
            return Ok(());
        };
        if !stream.sock.is_absolute() {
            return Err(Error::SocketNotAbsolute(stream.sock.clone()));
        }
        if stream.sock.to_str().is_none() {
            return Err(Error::SocketNotUtf8(stream.sock.clone()));
        }
        if is_socket(&stream.sock) {
            Ok(())
        } else {
            Err(Error::SocketNotListening(stream.sock.clone()))
        }
    }

    /// The argv for the **single** `pane report-metadata` call that performs one refresh.
    ///
    /// The shape is the spec's worked example (`pane-protocol.md:37-44`): the binary, the
    /// `pane report-metadata` subcommand, the pane id, `--source`, one `--token k=v` per token,
    /// then `--ttl-ms`. Nothing here emits a second call.
    ///
    /// # Errors
    ///
    /// [`Error::EmptyPane`] / [`Error::EmptySource`] for a blank subject, [`Error::TtlZero`] /
    /// [`Error::TtlTooLarge`] for an out-of-range TTL, and the socket checks of
    /// [`Self::verify_stream_socket`].
    pub fn argv(&self, bin: &Path) -> Result<Vec<OsString>, Error> {
        if self.pane_id.is_empty() {
            return Err(Error::EmptyPane);
        }
        if self.source.is_empty() {
            return Err(Error::EmptySource);
        }
        if self.ttl_ms == 0 {
            return Err(Error::TtlZero);
        }
        if self.ttl_ms > MAX_TTL_MS {
            return Err(Error::TtlTooLarge {
                ttl_ms: self.ttl_ms,
                max: MAX_TTL_MS,
            });
        }
        self.verify_stream_socket()?;

        let mut argv: Vec<OsString> = vec![
            bin.as_os_str().to_owned(),
            "pane".into(),
            "report-metadata".into(),
            self.pane_id.clone().into(),
            "--source".into(),
            self.source.clone().into(),
        ];
        for (key, value) in self.tokens() {
            argv.push("--token".into());
            argv.push(format!("{key}={value}").into());
        }
        argv.push("--ttl-ms".into());
        argv.push(self.ttl_ms.to_string().into());
        Ok(argv)
    }
}

/// Why a herdr pane report could not be built or sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The pane id is blank.
    EmptyPane,
    /// The `--source` agent id is blank.
    EmptySource,
    /// The `--agent` label is blank.
    EmptyAgent,
    /// `ttl_ms` was `0`; the advertisement would expire before it was read.
    TtlZero,
    /// `ttl_ms` exceeded the spec ceiling (`pane-protocol.md:53`).
    TtlTooLarge {
        /// The requested TTL.
        ttl_ms: u64,
        /// The ceiling.
        max: u64,
    },
    /// `stream_sock` was not an absolute path.
    SocketNotAbsolute(PathBuf),
    /// `stream_sock` was not valid UTF-8, so the `stream_sock` token could not carry it intact.
    SocketNotUtf8(PathBuf),
    /// `stream_sock` was not an existing socket — refusing to advertise a path herdr-web cannot
    /// use. Existence only: a stale socket with no listener passes (liveness is not probed).
    SocketNotListening(PathBuf),
    /// The herdr binary could not be **spawned** — a missing or non-executable file, or `ETXTBSY`
    /// from a write handle on its inode. Distinct from [`Self::Herdr`], which names a herdr that
    /// RAN and failed: folding both into one variant made an `ETXTBSY`-class spawn failure
    /// indistinguishable from a refusal in a post-mortem (#299).
    Spawn(String),
    /// The herdr binary ran but the call failed.
    Herdr(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyPane => write!(f, "a pane id is required to register"),
            Self::EmptySource => write!(f, "an agent id (`--source`) is required to register"),
            Self::EmptyAgent => write!(f, "an agent label (`--agent`) is required to report"),
            Self::TtlZero => write!(f, "`ttl_ms` must be greater than zero"),
            Self::TtlTooLarge { ttl_ms, max } => {
                write!(f, "`ttl_ms` {ttl_ms} exceeds the {max} ms ceiling")
            }
            Self::SocketNotAbsolute(path) => {
                write!(
                    f,
                    "`stream_sock` must be an absolute path: {}",
                    path.display()
                )
            }
            Self::SocketNotUtf8(path) => write!(
                f,
                "`stream_sock` must be valid UTF-8 to be advertised as a token: {}",
                path.display()
            ),
            Self::SocketNotListening(path) => write!(
                f,
                "refusing to advertise `stream_sock`: {} is not an existing socket (liveness is not probed)",
                path.display()
            ),
            // One rendering for both: the variant is the classification the trace gains, and the
            // human-readable line stays byte-identical to what earlier post-mortems quoted.
            Self::Spawn(msg) | Self::Herdr(msg) => write!(f, "herdr: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// The result of one refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The pane still exists and the tokens were reported.
    Reported,
    /// `pane get` did not find the pane; stop refreshing (the spec's detached-agent failure mode,
    /// `pane-protocol.md:54-55`).
    PaneGone,
}

/// Run ONE fully-built herdr CLI invocation, classifying a spawn failure apart from a refusal.
///
/// Shared by the metadata refresh and the lifecycle reporter (#531) so both keep the
/// spawn-versus-refused distinction a post-mortem reads (#299). The herdr subcommand is taken
/// from `argv`, so a refusal names the call that failed.
pub(crate) fn run_argv(argv: &[OsString]) -> Result<(), Error> {
    let (bin, args) = argv
        .split_first()
        .ok_or_else(|| Error::Herdr("empty command".to_string()))?;
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| Error::Spawn(format!("cannot run {}: {e}", Path::new(bin).display())))?;
    if out.status.success() {
        return Ok(());
    }
    let call = argv
        .iter()
        .skip(1)
        .take(2)
        .map(|word| word.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(Error::Herdr(format!(
        "{call} exited {}: {}",
        out.status,
        stderr.trim()
    )))
}

/// Drives the registration: check the pane, then send **one** `pane report-metadata` call.
#[derive(Debug, Clone)]
pub struct Registrar {
    bin: PathBuf,
    registration: PaneRegistration,
}

impl Registrar {
    /// A registrar that runs `bin` for a given registration.
    #[must_use]
    pub fn new(bin: impl Into<PathBuf>, registration: PaneRegistration) -> Self {
        Self {
            bin: bin.into(),
            registration,
        }
    }

    /// The registration this registrar sends.
    #[must_use]
    pub fn registration(&self) -> &PaneRegistration {
        &self.registration
    }

    /// Does the pane still exist? Runs `herdr pane get <pane_id>` and reads its exit status.
    ///
    /// A pane that cannot be confirmed (any non-zero exit) counts as gone: the spec's rule is to
    /// **re-check the pane still exists on each refresh** (`pane-protocol.md:54-55`), and an agent
    /// that cannot confirm it must not keep advertising into a detached pane.
    ///
    /// A binary that cannot be **run at all** is not a gone pane: folding a spawn failure into
    /// "gone" would stop the refresh silently on a broken install. It is named as
    /// [`Error::Spawn`] instead, which exits non-zero.
    ///
    /// # Errors
    ///
    /// [`Error::Spawn`] when `herdr` cannot be spawned.
    pub fn pane_exists(&self) -> Result<bool, Error> {
        let out = Command::new(&self.bin)
            .arg("pane")
            .arg("get")
            .arg(&self.registration.pane_id)
            .output()
            .map_err(|e| Error::Spawn(format!("cannot run {}: {e}", self.bin.display())))?;
        Ok(out.status.success())
    }

    /// Send exactly one `pane report-metadata` call with the merged token set.
    ///
    /// # Errors
    ///
    /// The [`PaneRegistration::argv`] validation errors, [`Error::Spawn`] when the binary cannot be
    /// spawned, or [`Error::Herdr`] when it runs and exits non-zero (herdr's stderr is carried into
    /// the message).
    pub fn report_once(&self) -> Result<(), Error> {
        let argv = self.registration.argv(&self.bin)?;
        run_argv(&argv)
    }

    /// One refresh cycle: confirm the pane, then report **once**.
    ///
    /// # Errors
    ///
    /// [`PaneRegistration::argv`] validation errors, [`Error::Spawn`] when `herdr` cannot be run,
    /// or [`Error::Herdr`] when the report call fails.
    pub fn refresh_once(&self) -> Result<Outcome, Error> {
        if !self.pane_exists()? {
            return Ok(Outcome::PaneGone);
        }
        self.report_once()?;
        Ok(Outcome::Reported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp_dir(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jack-herdr-reg-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn listen(dir: &Path) -> PathBuf {
        let path = dir.join("stream.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        // Keep the listener alive for the test's duration by leaking it.
        std::mem::forget(_listener);
        path
    }

    /// A fake herdr: `pane get` succeeds while `alive` exists; every invocation is appended to
    /// `calls.log` as `<sub> <verb>` so the test can count report-metadata calls.
    fn fake_herdr(dir: &Path, alive: bool) -> PathBuf {
        let bin = dir.join("herdr");
        let log = dir.join("calls.log");
        let marker = dir.join("alive");
        if alive {
            std::fs::write(&marker, b"").unwrap();
        }
        let script = format!(
            "#!/bin/sh\nprintf '%s %s\\n' \"$1\" \"$2\" >> '{}'\n\
             if [ \"$1\" = pane ] && [ \"$2\" = get ]; then\n\
               [ -f '{}' ] && exit 0 || exit 1\n\
             fi\n\
             exit 0\n",
            log.display(),
            marker.display()
        );
        // Install through a short-lived child, the same shape as
        // `crates/jack-cli/tests/sage_wipe_empties.rs::write_executable`. Writing the executable
        // in place leaves a window where this process holds a write fd for the inode; `cargo
        // test` forks on parallel threads, a child inherits that fd, and its `execve` of this
        // path then fails with ETXTBSY ("Text file busy", os error 26).
        //
        // A staging inode plus `rename` is NOT enough: the rename makes the staging inode the
        // executable, and the still-open write fd follows it across the rename (measured in job
        // 73289). The child exits before this function returns, so no write fd for the installed
        // inode survives for a sibling fork to copy.
        let staging = bin.with_extension("tmp-herdr");
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(&script)
            .arg(&bin)
            .status()
            .expect("install fake herdr");
        assert!(
            status.success(),
            "the fake herdr installer failed: {status}"
        );
        bin
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn stream_registration(sock: PathBuf) -> PaneRegistration {
        PaneRegistration {
            stream: Some(StreamAdvert {
                sock,
                session: Some("stream-s1".into()),
            }),
            session: Some("pane-s1".into()),
            build: Some("0.2.0".into()),
            ..PaneRegistration::new("w1:p2H", "jack")
        }
    }

    #[test]
    fn scheme_b_alone_matches_the_observed_cli() {
        let mut reg = PaneRegistration::new("w1:p2H", "jack");
        reg.session = Some("uuid-1".into());
        reg.build = Some("1.0.0-local+abc".into());
        let tokens = reg.tokens();
        assert_eq!(tokens.get(ATTR_FMT_KEY).map(String::as_str), Some("json1"));
        assert_eq!(tokens.get(PANE_TUI_KEY).map(String::as_str), Some("1"));
        assert_eq!(
            tokens.get(PANE_SESSION_KEY).map(String::as_str),
            Some("uuid-1")
        );
        assert_eq!(
            tokens.get(STREAM_BUILD_KEY).map(String::as_str),
            Some("1.0.0-local+abc")
        );
        for key in [
            STREAM_PROTO_KEY,
            STREAM_SOCK_KEY,
            STREAM_FMT_KEY,
            STREAM_SESSION_KEY,
        ] {
            assert!(
                !tokens.contains_key(key),
                "no stream, no scheme A: {key} present"
            );
        }
        assert_eq!(tokens.len(), 4, "four scheme-B tokens");
    }

    #[test]
    fn one_token_map_carries_both_schemes() {
        let dir = tmp_dir("merged");
        let reg = stream_registration(listen(&dir));
        let tokens = reg.tokens();
        // Both schemes in the SAME map — the architect-set acceptance, one call.
        for key in [
            ATTR_FMT_KEY,
            PANE_TUI_KEY,
            PANE_SESSION_KEY,
            STREAM_BUILD_KEY,
            STREAM_PROTO_KEY,
            STREAM_SOCK_KEY,
            STREAM_FMT_KEY,
            STREAM_SESSION_KEY,
        ] {
            assert!(tokens.contains_key(key), "missing {key}");
        }
        assert_eq!(tokens.len(), 8, "four scheme-B + four scheme-A keys");
        // `attr_fmt`'s partner is `pane_session`, never `stream_session`.
        assert_eq!(
            tokens.get(PANE_SESSION_KEY).map(String::as_str),
            Some("pane-s1")
        );
        assert_eq!(
            tokens.get(STREAM_SESSION_KEY).map(String::as_str),
            Some("stream-s1")
        );
        assert_eq!(tokens.get(STREAM_PROTO_KEY).map(String::as_str), Some("1"));
        assert_eq!(
            tokens.get(STREAM_FMT_KEY).map(String::as_str),
            Some("stream-json")
        );
    }

    #[test]
    fn argv_is_one_report_metadata_call_with_every_token() {
        let dir = tmp_dir("argv");
        let reg = stream_registration(listen(&dir));
        let argv = reg.argv(Path::new("/opt/herdr")).unwrap();
        let words: Vec<String> = argv
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            words[..3].to_vec(),
            vec![
                "/opt/herdr".to_string(),
                "pane".to_string(),
                "report-metadata".to_string()
            ]
        );
        assert_eq!(words[3], "w1:p2H");
        assert_eq!(words[4], "--source");
        assert_eq!(words[5], "jack");
        let token_pairs = words.iter().filter(|w| *w == "--token").count();
        assert_eq!(token_pairs, 8, "one --token per merged key: {words:?}");
        assert_eq!(
            words.iter().filter(|w| *w == "report-metadata").count(),
            1,
            "exactly one call: {words:?}"
        );
        assert_eq!(words[words.len() - 2], "--ttl-ms");
        assert_eq!(words[words.len() - 1], DEFAULT_TTL_MS.to_string());
        assert!(words.iter().any(|w| w == "attr_fmt=json1"), "{words:?}");
        assert!(
            words.iter().any(|w| w == "stream_fmt=stream-json"),
            "{words:?}"
        );
    }

    #[test]
    fn a_refresh_is_one_report_call_after_the_pane_check() {
        let dir = tmp_dir("refresh");
        let bin = fake_herdr(&dir, true);
        let reg = stream_registration(listen(&dir));
        let registrar = Registrar::new(&bin, reg);
        assert_eq!(registrar.refresh_once().unwrap(), Outcome::Reported);
        assert_eq!(registrar.refresh_once().unwrap(), Outcome::Reported);
        let log = calls(&dir);
        // Two refreshes, in order: get → report-metadata, get → report-metadata.
        assert_eq!(
            log,
            vec![
                "pane get".to_string(),
                "pane report-metadata".to_string(),
                "pane get".to_string(),
                "pane report-metadata".to_string()
            ],
            "one report per refresh, always after the existence check"
        );
    }

    #[test]
    fn a_gone_pane_stops_the_refresh_without_reporting() {
        let dir = tmp_dir("gone");
        let bin = fake_herdr(&dir, false);
        let reg = PaneRegistration::new("w1:p2H", "jack");
        let registrar = Registrar::new(&bin, reg);
        assert_eq!(registrar.refresh_once().unwrap(), Outcome::PaneGone);
        assert_eq!(
            calls(&dir),
            vec!["pane get".to_string()],
            "no advertisement was sent"
        );
    }

    #[test]
    fn a_non_socket_path_is_refused_before_any_call() {
        let dir = tmp_dir("non-sock");
        let bin = fake_herdr(&dir, true);
        let not_a_socket = dir.join("plain-file");
        std::fs::write(&not_a_socket, b"").unwrap();
        let reg = stream_registration(not_a_socket.clone());
        let registrar = Registrar::new(&bin, reg);
        assert_eq!(
            registrar.refresh_once(),
            Err(Error::SocketNotListening(not_a_socket))
        );
        assert!(
            calls(&dir).iter().all(|c| c != "pane report-metadata"),
            "refused before advertising: {:?}",
            calls(&dir)
        );
    }

    #[test]
    fn a_symlink_to_a_socket_is_refused_but_the_target_is_accepted() {
        let dir = tmp_dir("symlink");
        let bin = fake_herdr(&dir, true);
        let target = listen(&dir);
        let link = dir.join("link.sock");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // Positive control in the same test: the real socket passes the guard, so the refusal
        // below cannot be vacuous (a guard that refuses everything would fail this line).
        assert_eq!(
            stream_registration(target.clone()).verify_stream_socket(),
            Ok(())
        );

        let reg = stream_registration(link.clone());
        let registrar = Registrar::new(&bin, reg);
        assert_eq!(
            registrar.refresh_once(),
            Err(Error::SocketNotListening(link))
        );
        assert!(
            calls(&dir).iter().all(|c| c != "pane report-metadata"),
            "refused before advertising: {:?}",
            calls(&dir)
        );
    }

    #[test]
    fn a_non_utf8_socket_path_is_refused_by_its_own_variant() {
        use std::os::unix::ffi::OsStrExt;

        let dir = tmp_dir("non-utf8");
        // Deliberately never created: the stat arm would refuse it too, so only the *variant*
        // proves the UTF-8 check ran before `symlink_metadata`.
        let path = dir.join(std::ffi::OsStr::from_bytes(b"str\xffeam.sock"));
        assert_eq!(
            stream_registration(path.clone()).verify_stream_socket(),
            Err(Error::SocketNotUtf8(path))
        );
    }

    /// Negative control: the failure [`fake_herdr`]'s child installer prevents is reachable here,
    /// and it surfaces as [`Error::Spawn`] rather than a silent "pane gone".
    ///
    /// Same planted shape as `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`
    /// in `crates/jack-cli/tests/sage_wipe_empties.rs` (`:699 @ 2b1a41f0`): hold a write handle on
    /// the executable's own inode — what an in-place install leaves — then spawn. Without this
    /// control the suite could pass vacuously on a kernel or filesystem that never reports
    /// `ETXTBSY`, and the installer fix would be unmeasured.
    ///
    /// That sibling control's post-`drop` tail ("the very next exec succeeds") is deliberately
    /// NOT copied. It is only deterministic behind that file's `FORK_EXEC` lock, which serializes
    /// every fork against the open-writer window; this module has no such seam (the production
    /// forks live inside [`Registrar::pane_exists`] / [`Registrar::report_once`]). Without the
    /// lock a sibling test's `fork()` can copy the write fd and hold the inode open past `drop` —
    /// the flake jobs 76722/76724 measured — so a tail here would be a probabilistic assertion,
    /// and a probabilistic control is worse than none.
    ///
    /// **Linux/Android only.** The open-for-write `ETXTBSY` rule is a Linux kernel contract that
    /// darwin does not implement — measured, not assumed: on the macos-arm64 census (job 114659)
    /// darwin's own exec with the writer held returned `Ok`. There is no darwin arm here: the
    /// control carries no darwin expectation to invert, so on darwin it is simply not compiled.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_write_handle_on_the_herdr_binary_fails_the_spawn_with_executable_file_busy() {
        /// `ETXTBSY` from `execve` — the write fd reaching the exec.
        const ETXTBSY: i32 = 26;

        let dir = tmp_dir("etxtbsy");
        let bin = fake_herdr(&dir, true);
        let registrar = Registrar::new(&bin, PaneRegistration::new("w1:p2H", "jack"));

        // In place: this handle is for the executable's own inode, not a staging path.
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&bin)
            .expect("open the fake herdr for writing");

        // The raw errno first, so the control cannot pass on a spawn that failed for some other
        // reason (a missing interpreter, a bad shebang, a permissions error).
        let err = Command::new(&bin)
            .arg("pane")
            .arg("get")
            .arg("w1:p2H")
            .output()
            .expect_err("exec while a write handle is open must fail with ETXTBSY");
        assert_eq!(
            err.raw_os_error(),
            Some(ETXTBSY),
            "the spawn failed for a reason other than ETXTBSY: {err:?}"
        );
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::ExecutableFileBusy,
            "code 26 must NAME ExecutableFileBusy, not just be non-zero: {err:?}"
        );

        // Then the production surface: a spawn failure must be *named*, never folded into
        // `Ok(false)` ("gone pane"), which would stop the refresh silently on a broken install.
        // #299: the variant itself must say "spawn", not the generic "ran and failed" — that
        // distinction is the whole classification the trace gains.
        match registrar.pane_exists() {
            Err(Error::Spawn(msg)) => {
                assert!(
                    msg.contains("Text file busy") && msg.contains("os error 26"),
                    "the Spawn error must carry the ETXTBSY cause: {msg}"
                );
            }
            other => panic!("a write handle on the binary must not read as a gone pane: {other:?}"),
        }

        drop(writer);
    }

    #[test]
    fn an_unrunnable_herdr_is_an_error_not_a_gone_pane() {
        let dir = tmp_dir("no-bin");
        let missing = dir.join("no-such-herdr");
        let registrar = Registrar::new(&missing, PaneRegistration::new("w1:p2H", "jack"));
        match registrar.refresh_once() {
            Err(Error::Spawn(msg)) => assert!(
                msg.contains("cannot run") && msg.contains("no-such-herdr"),
                "names the binary and the failure: {msg}"
            ),
            other => panic!("a spawn failure is not a gone pane: {other:?}"),
        }
    }

    #[test]
    fn ttl_is_bounded_by_the_spec_ceiling() {
        let mut reg = PaneRegistration::new("w1:p2H", "jack");
        reg.ttl_ms = MAX_TTL_MS + 1;
        assert_eq!(
            reg.argv(Path::new("/opt/herdr")),
            Err(Error::TtlTooLarge {
                ttl_ms: MAX_TTL_MS + 1,
                max: MAX_TTL_MS
            })
        );
        reg.ttl_ms = MAX_TTL_MS;
        assert!(reg.argv(Path::new("/opt/herdr")).is_ok());
        reg.ttl_ms = 0;
        assert_eq!(reg.argv(Path::new("/opt/herdr")), Err(Error::TtlZero));
    }
}
