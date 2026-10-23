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
    Outcome, PaneRegistration, Registrar, StreamAdvert, DEFAULT_REFRESH_SECS, DEFAULT_TTL_MS,
};
use jack_herdr::server::Server;
use std::path::PathBuf;
use std::time::Duration;

/// A live pane advertisement. Dropping it stops nothing already spawned, but removes the socket.
pub struct Advertisement {
    /// Kept for its `Drop`: removing the advertised socket file at process exit.
    _server: Server,
}

/// Advertise this pane on launch, if we are inside one. Returns `None` — silently, by design — when
/// the environment, the socket, or herdr itself does not cooperate.
#[must_use]
pub fn attach(session: &str) -> Option<Advertisement> {
    let pane = env_nonempty("HERDR_PANE_ID")?;
    let bin = PathBuf::from(env_nonempty("HERDR_BIN_PATH")?);
    launch(pane, bin, session, socket_path())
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

/// Bind the producer, advertise once, and spawn the refresh loop. Any failure yields `None` (the
/// bound socket is removed by `Server`'s `Drop`) so a launch is never refused for herdr's sake.
fn launch(pane: String, bin: PathBuf, session: &str, sock: PathBuf) -> Option<Advertisement> {
    let server = Server::bind(&sock, "jack", session).ok()?;

    let mut registration = PaneRegistration::new(pane, "jack");
    registration.session = Some(session.to_string());
    registration.build = Some(env!("CARGO_PKG_VERSION").to_string());
    registration.stream = Some(StreamAdvert {
        sock,
        session: Some(session.to_string()),
    });
    registration.ttl_ms = DEFAULT_TTL_MS;

    let registrar = Registrar::new(bin, registration);
    // First refresh synchronously: a refusal (a gone pane, an unrunnable herdr, a rejected socket)
    // stops here, before the session starts, and leaves no half-advertisement behind.
    match registrar.refresh_once() {
        Ok(Outcome::Reported) => {}
        Ok(Outcome::PaneGone) | Err(_) => return None,
    }
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(DEFAULT_REFRESH_SECS));
        // A gone pane or an unrunnable herdr ends the advertisement; the TTL then expires it.
        match registrar.refresh_once() {
            Ok(Outcome::Reported) => {}
            Ok(Outcome::PaneGone) | Err(_) => break,
        }
    });
    Some(Advertisement { _server: server })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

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

    /// A fake herdr: `pane get` succeeds while `alive` exists; every invocation's full argv is
    /// appended to `calls.log` (one line per call), so the test can count tokens per call.
    fn fake_herdr(dir: &PathBuf, alive: bool) -> PathBuf {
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
        let mut f = std::fs::File::create(&bin).unwrap();
        f.write_all(script.as_bytes()).unwrap();
        drop(f);
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn calls(dir: &PathBuf) -> Vec<String> {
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
            2,
            "the first refresh is exactly two calls: {log:?}"
        );
        assert_eq!(log[0], "pane get w1:p2H");
        assert!(
            log[1].starts_with("pane report-metadata"),
            "the report follows the existence check: {log:?}"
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
    fn a_launch_in_a_gone_pane_advertises_nothing_and_leaves_no_socket() {
        let dir = tmp_dir("gone");
        let bin = fake_herdr(&dir, false);
        let sock = dir.join("stream.sock");
        assert!(launch("w1:p2H".into(), bin, "sess-1", sock.clone()).is_none());
        assert_eq!(calls(&dir), vec!["pane get w1:p2H".to_string()]);
        assert!(
            !sock.exists(),
            "the bound socket is removed when the launch refuses"
        );
    }
}
