//! The **launch** path for the pane registration (#178, site 1 of 6).
//!
//! `jack herdr register` can advertise a pane, but until now nothing called it: a wrapper had to
//! run the verb. This module makes a SESSION advertise itself. When Jack starts inside a herdr
//! pane — `$HERDR_PANE_ID` set — and the herdr binary is known (`$HERDR_BIN_PATH`), the session:
//!
//! 1. **binds its producer** — one `AF_UNIX` `SOCK_STREAM` socket (`jack_herdr::server`), mode
//!    `0600`, under `$XDG_RUNTIME_DIR` (else the temp dir), named for the pid;
//! 2. advertises it with **one** `pane report-metadata` call carrying every token — scheme A
//!    (`stream_proto`/`stream_sock`/`stream_fmt`/`stream_session`) and scheme B (`attr_fmt`/
//!    `pane_tui`/`pane_session`/`stream_build`) — via [`Registrar::refresh_once`];
//! 3. **refreshes before the TTL** (`DEFAULT_REFRESH_SECS` under `DEFAULT_TTL_MS`), and each
//!    refresh re-checks the pane still exists first (`pane-protocol.md:54-55`) — the check lives
//!    in [`Registrar::refresh_once`], so there is exactly one code path.
//!
//! Failure is **never fatal to the session**: absent env, an unbindable socket, or a herdr that
//! cannot be run leaves Jack running exactly as it would outside a herdr pane. The socket is
//! removed when the returned [`Advertisement`] drops (process exit); a killed process leaves the
//! advertisement to expire by its TTL, which is the spec's own teardown.

use jack_herdr::registration::{
    Error as HerdrError, Outcome, PaneRegistration, Registrar, StreamAdvert, DEFAULT_REFRESH_SECS,
    DEFAULT_TTL_MS,
};
use jack_herdr::server::Server;
use jack_herdr::state::{Reporter, StateHandle};
use std::path::PathBuf;
use std::time::Duration;

/// A live pane advertisement. Dropping it stops nothing already spawned, but removes the socket
/// and reports the agent's final `unknown` state (#531).
pub struct Advertisement {
    /// #531: the lifecycle reporter. Dropped first so its final `unknown` is queued before the
    /// socket disappears.
    state: StateHandle,
    /// Kept for its `Drop`: removing the advertised socket file at process exit.
    _server: Server,
}

impl Advertisement {
    /// The lifecycle handle a session reports its turns and dialogs through (#531).
    #[must_use]
    pub fn state(&self) -> &StateHandle {
        &self.state
    }
}

/// Why a launch did not advertise. Every variant is ALSO written to stderr (one line) when herdr is
/// plausibly in play, so a post-mortem can tell "never launched" from "degraded after launch": in
/// the artifact record an absent advertisement is otherwise indistinguishable from a quiet one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// `$HERDR_PANE_ID` is absent or empty.
    NoPane,
    /// `$HERDR_BIN_PATH` is absent or empty.
    NoBin,
    /// The producer socket could not be bound — including a path already in use.
    Bind(String),
    /// herdr could not be **spawned** — a missing or non-executable file, or `ETXTBSY` from a
    /// write handle on its inode. Its own class since #299: folding it into `Advertise` made a
    /// spawn failure and a refusal indistinguishable in the trace.
    Spawn(String),
    /// herdr ran but refused the registration.
    Advertise(String),
    /// herdr no longer knows the pane.
    PaneGone,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPane => write!(f, "no HERDR_PANE_ID"),
            Self::NoBin => write!(f, "no HERDR_BIN_PATH"),
            Self::Bind(msg) => write!(f, "bind: {msg}"),
            Self::Spawn(msg) => write!(f, "spawn: {msg}"),
            Self::Advertise(msg) => write!(f, "advertise: {msg}"),
            Self::PaneGone => write!(f, "pane-gone"),
        }
    }
}

/// Advertise this pane on launch, if we are inside one.
///
/// Outside herdr — neither variable set — this is a silent `None`: a plain launch must not grow a
/// stderr line, whose byte-exact shape is part of the shipped contract. When EITHER variable is
/// present the failure is named on stderr, because that launch was supposed to advertise.
#[must_use]
pub fn attach(session: &str) -> Option<Advertisement> {
    let pane = env_nonempty("HERDR_PANE_ID");
    let bin = env_nonempty("HERDR_BIN_PATH");
    match attach_with(pane, bin, session, socket_path()) {
        Ok(ad) => ad,
        Err(failure) => {
            // The ONLY write to stderr on this path, so "one line" is one call.
            eprint!("{}", announce(&failure));
            None
        }
    }
}

/// The decision, with the environment already read: `Ok(None)` is a plain launch (silent),
/// `Err` is a launch that meant to advertise and did not (announced).
///
/// Split out from [`attach`] so the arms can be driven without mutating the process environment —
/// `std::env::set_var` is process-global and racy under the parallel test harness.
fn attach_with(
    pane: Option<String>,
    bin: Option<String>,
    session: &str,
    sock: PathBuf,
) -> Result<Option<Advertisement>, Failure> {
    match (pane, bin) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(Failure::NoPane),
        (Some(_), None) => Err(Failure::NoBin),
        (Some(pane), Some(bin)) => launch(pane, PathBuf::from(bin), session, sock).map(Some),
    }
}

/// The exact bytes a failed launch writes to stderr — ONE line, always, so a plain launch's
/// byte-exact stderr is untouched and a degraded one is still greppable.
fn announce(failure: &Failure) -> String {
    format!("jack: herdr: {failure}; not advertising this pane\n")
}

/// The ONE place the launch reads its environment: an absent or empty value is `None`.
fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// The producer's socket path. The path is producer-internal (`pane-protocol.md` §11); consumers
/// only ever read the absolute path advertised in `stream_sock`, never reconstruct one.
fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    dir.join(format!("jack-herdr-{}.sock", std::process::id()))
}

/// Bind the producer, advertise once, and spawn the refresh loop. Every failure is named so the
/// caller can log it; the bound socket is removed by `Server`'s `Drop` either way.
fn launch(
    pane: String,
    bin: PathBuf,
    session: &str,
    sock: PathBuf,
) -> Result<Advertisement, Failure> {
    let server = Server::bind(&sock, "jack", session).map_err(|e| Failure::Bind(e.to_string()))?;

    let pane_id = pane.clone();
    let mut registration = PaneRegistration::new(pane, "jack");
    registration.session = Some(session.to_string());
    registration.build = Some(env!("CARGO_PKG_VERSION").to_string());
    registration.stream = Some(StreamAdvert {
        sock,
        session: Some(session.to_string()),
    });
    registration.ttl_ms = DEFAULT_TTL_MS;

    let registrar = Registrar::new(bin.clone(), registration);
    // First refresh synchronously: a refusal (a gone pane, an unrunnable herdr, a rejected socket)
    // stops here, before the session starts, and leaves no half-advertisement behind.
    match registrar.refresh_once() {
        Ok(Outcome::Reported) => {}
        Ok(Outcome::PaneGone) => return Err(Failure::PaneGone),
        Err(e) => {
            // #299: classify on the typed cause, never on the message. `Spawn` means herdr never
            // started (missing binary, `ETXTBSY`); every other variant means it ran and the
            // registration was refused. The match is exhaustive with no `_` arm on purpose: a
            // future spawn-class variant must decide its class here, rather than silently
            // rendering as a refusal the way both classes did before this change.
            return Err(match &e {
                HerdrError::Spawn(_) => Failure::Spawn(e.to_string()),
                HerdrError::EmptyPane
                | HerdrError::EmptySource
                | HerdrError::EmptyAgent
                | HerdrError::TtlZero
                | HerdrError::TtlTooLarge { .. }
                | HerdrError::SocketNotAbsolute(_)
                | HerdrError::SocketNotUtf8(_)
                | HerdrError::SocketNotListening(_)
                | HerdrError::Herdr(_) => Failure::Advertise(e.to_string()),
            });
        }
    }
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(DEFAULT_REFRESH_SECS));
        // A gone pane or an unrunnable herdr ends the advertisement; the TTL then expires it.
        match registrar.refresh_once() {
            Ok(Outcome::Reported) => {}
            Ok(Outcome::PaneGone) | Err(_) => break,
        }
    });

    // #531: identity once, then lifecycle transitions through the worker. Both are best effort:
    // a herdr that accepted the metadata but refuses the state report must not refuse the launch.
    let reporter = Reporter::new(bin, pane_id, session);
    let _ = reporter.report_identity();
    let state = StateHandle::spawn(reporter);

    Ok(Advertisement {
        state,
        _server: server,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-herdr-launch-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Install `body` at `path` as an executable without ever holding a write fd for the inode
    /// this process execs (#300 / #166). Writing `path` in place leaves a window where a
    /// concurrent `fork()` inherits the write fd, and the child's `execve` then fails with
    /// ETXTBSY ("Text file busy"). The write runs in a short-lived `sh` child (stage, chmod,
    /// rename) that has exited before this returns; see `sage_wipe_empties.rs::write_executable`
    /// for the measurements behind this shape.
    fn write_executable(path: &Path, body: &str) -> PathBuf {
        let staging = path.with_extension("tmp-install");
        // Paths and body travel as positional args, never interpolated into the script.
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(path)
            .status()
            .expect("install fake herdr");
        assert!(
            status.success(),
            "the fake-herdr installer failed: {status}"
        );
        path.to_path_buf()
    }

    /// A fake herdr: `pane get` succeeds while `alive` exists; every invocation's full argv is
    /// appended to `calls.log` (one line per call), so the test can count tokens per call.
    fn fake_herdr(dir: &Path, alive: bool) -> PathBuf {
        let bin = dir.join("herdr");
        let log = dir.join("calls.log");
        let marker = dir.join("alive");
        if alive {
            std::fs::write(&marker, b"").unwrap();
        }
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
             if [ \"$1\" = pane ] && [ \"$2\" = get ]; then\n\
               [ -f '{}' ] && exit 0 || exit 1\n\
             fi\n\
             exit 0\n",
            log.display(),
            marker.display()
        );
        write_executable(&bin, &script)
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_launch_binds_a_producer_and_advertises_both_schemes_in_one_call() {
        let dir = tmp_dir("both");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        let ad = launch("w1:p2H".into(), bin, "sess-1", sock.clone())
            .expect("a live pane with a runnable herdr must advertise");
        let log = calls(&dir);
        assert_eq!(
            log.len(),
            3,
            "the first refresh is two calls, then the #531 identity: {log:?}"
        );
        assert_eq!(log[0], "pane get w1:p2H");
        assert!(
            log[1].starts_with("pane report-metadata"),
            "the report follows the existence check: {log:?}"
        );
        assert!(
            log[2].starts_with("pane report-agent-session w1:p2H")
                && log[2].contains("--source jack")
                && log[2].contains("--agent jack")
                && log[2].contains("--agent-session-id sess-1"),
            "the launch reports the session identity once, sourced as jack: {log:?}"
        );
        let report = &log[1];
        assert_eq!(
            report.matches("--token").count(),
            8,
            "one report-metadata call carries all eight tokens: {report}"
        );
        for token in [
            "stream_proto",
            "stream_sock",
            "stream_fmt",
            "attr_fmt",
            "pane_tui",
        ] {
            assert!(report.contains(token), "missing {token} in: {report}");
        }
        assert_eq!(
            report.matches(sock.to_str().unwrap()).count(),
            1,
            "the advertised stream_sock is the socket this session bound"
        );
        assert!(sock.exists(), "the producer socket is listening");
        drop(ad);
        assert!(
            !sock.exists(),
            "dropping the advertisement removes the socket"
        );
    }

    #[test]
    fn a_launch_in_a_gone_pane_reports_pane_gone_and_leaves_no_socket() {
        let dir = tmp_dir("gone");
        let bin = fake_herdr(&dir, false);
        let sock = dir.join("stream.sock");
        // `matches!`, not `assert_eq!`: the `Ok` arm carries an `Advertisement` (a live `Server`),
        // so comparing the whole `Result` does not compile. The value is bound and mapped to `()`
        // first so the failure message can PRINT it — without that, a non-`PaneGone` cause (a
        // spawn error arrives as `Spawn`, a refusal as `Advertise`) is swallowed and the red cannot
        // self-classify.
        let got = launch("w1:p2H".into(), bin, "sess-1", sock.clone()).map(|_advertised| ());
        assert!(
            matches!(got, Err(Failure::PaneGone)),
            "a launch in a gone pane names the pane: {got:?}"
        );
        assert_eq!(calls(&dir), vec!["pane get w1:p2H".to_string()]);
        assert!(
            !sock.exists(),
            "the bound socket is removed when the launch refuses"
        );
    }

    /// #299: the next red must name its class. An unrunnable herdr is a SPAWN failure; it must not
    /// arrive as `Advertise`, or the gone-pane assert above cannot tell a broken install from a
    /// refusal. The socket bound before the first refresh must still be removed.
    #[test]
    fn an_unrunnable_herdr_is_a_spawn_failure_not_an_advertisement_refusal() {
        let dir = tmp_dir("spawn");
        let missing = dir.join("no-such-herdr");
        let sock = dir.join("stream.sock");
        let got = launch("w1:p2H".into(), missing, "sess-1", sock.clone()).map(|_advertised| ());
        assert!(
            matches!(got, Err(Failure::Spawn(_))),
            "an unrunnable herdr is a spawn failure, not a refusal: {got:?}"
        );
        assert!(
            !sock.exists(),
            "the bound socket is removed when herdr cannot be spawned"
        );
    }

    /// A failed launch says WHY, in exactly one line — the line is the whole announcement, not a
    /// substring of it, and it carries no embedded newline that would make it count as two.
    #[test]
    fn a_failed_launch_announces_exactly_one_line_naming_the_reason() {
        assert_eq!(
            announce(&Failure::NoBin),
            "jack: herdr: no HERDR_BIN_PATH; not advertising this pane\n"
        );
        assert_eq!(
            announce(&Failure::NoPane),
            "jack: herdr: no HERDR_PANE_ID; not advertising this pane\n"
        );
        for failure in [
            Failure::NoBin,
            Failure::PaneGone,
            Failure::Bind("x".into()),
            Failure::Spawn("x".into()),
            Failure::Advertise("x".into()),
        ] {
            let line = announce(&failure);
            assert_eq!(
                line.lines().count(),
                1,
                "one announcement is one line: {line:?}"
            );
            assert!(line.ends_with('\n'), "the line is newline-terminated");
        }
    }

    /// The two env arms that decide whether ANY line is written: pane without bin is a failure to
    /// announce (herdr was plausibly in play), neither variable is silence (a plain launch must
    /// not grow a stderr line). Also pins the precedence when only the bin is set.
    #[test]
    fn only_the_pane_var_set_is_announced_and_neither_var_is_silent() {
        let dir = tmp_dir("stderr");
        let sock = dir.join("stream.sock");
        // `matches!`, not `assert_eq!`: the Ok type carries `Advertisement`, which is not `PartialEq`
        // (it owns a live `Server`), so comparing the whole `Result` would not compile.
        assert!(
            matches!(
                attach_with(Some("w1:p2H".into()), None, "sess-1", sock.clone()),
                Err(Failure::NoBin)
            ),
            "a pane with no herdr binary is announced, and names the binary"
        );
        assert!(
            matches!(
                attach_with(None, Some("/bin/true".into()), "sess-1", sock.clone()),
                Err(Failure::NoPane)
            ),
            "a binary with no pane names the pane"
        );
        assert!(
            attach_with(None, None, "sess-1", sock.clone())
                .unwrap()
                .is_none(),
            "neither variable set: nothing is announced"
        );
        assert!(
            !sock.exists(),
            "a refused launch binds no socket and leaves nothing behind"
        );
    }

    /// The negative arm for the socket: a path that is already a file must refuse, and must refuse
    /// BEFORE herdr is executed — a bind failure that still ran `pane get` would leave the pane
    /// believing it was checked.
    #[test]
    fn a_launch_on_a_socket_path_already_in_use_refuses_before_calling_herdr() {
        let dir = tmp_dir("busy");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        std::fs::write(&sock, b"not-a-socket").unwrap();
        let err = match launch("w1:p2H".into(), bin, "sess-1", sock.clone()) {
            Err(e) => e,
            Ok(_) => panic!("a socket path already in use must refuse"),
        };
        assert!(
            matches!(err, Failure::Bind(_)),
            "the refusal names the bind: {err:?}"
        );
        assert!(
            calls(&dir).is_empty(),
            "herdr is not run when the producer cannot bind: {:?}",
            calls(&dir)
        );
        assert_eq!(
            std::fs::read(&sock).unwrap(),
            b"not-a-socket",
            "a refused bind leaves the pre-existing file untouched"
        );
    }
}
