//! `--bridge-fd <n>`: the session stream on a descriptor the launching process passed.
//!
//! These tests start the real program. They cover what a launch accepts and refuses, and the
//! handshake; the closed mark and the connection itself have unit tests beside the code.
#![cfg(unix)]

mod common;
#[path = "common/supervisor.rs"]
mod supervisor;

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::process::Command;
use supervisor::{close_fd, pass_fd, Scratch, BRIDGE_FD, HELD};

/// Run `cmd` to its end and check that it was refused: a non-zero exit, nothing on stdout, one line
/// on stderr that names the flag, and nothing written to the home. Returns that line.
fn refusal(scratch: &Scratch, cmd: Command) -> String {
    let mut run = scratch.start(cmd);
    // So that a launch that was not refused ends too, instead of waiting for a prompt.
    run.close_stdin();
    let status = run.exit();
    let (stdout, stderr) = (run.stdout(), run.stderr());
    assert_eq!(status.code(), Some(1), "stderr: {stderr}");
    assert_eq!(stdout, "", "a refused launch prints nothing on stdout");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr:?}");
    assert!(stderr.contains("--bridge-fd"), "names the flag: {stderr:?}");
    let left: Vec<_> = std::fs::read_dir(scratch.home())
        .expect("read the home")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert!(left.is_empty(), "nothing was started, but found {left:?}");
    stderr
}

/// The refusal of an otherwise right launch whose `--bridge-fd` is `source`.
fn refused_descriptor(source: &impl AsRawFd) -> String {
    let scratch = Scratch::new();
    let mut cmd = scratch.jack();
    cmd.args(HELD).args(["--bridge-fd", "200"]);
    pass_fd(&mut cmd, source.as_raw_fd(), BRIDGE_FD);
    refusal(&scratch, cmd)
}

/// The refusal of a launch with a good socket, `args` and `env`.
fn refused_launch(args: &[&str], env: &[(&str, &str)]) -> String {
    let scratch = Scratch::new();
    let (_ours, theirs) = UnixStream::pair().expect("socketpair");
    let mut cmd = scratch.jack();
    cmd.args(["--bridge-fd", "200"])
        .args(args)
        .envs(env.iter().copied());
    pass_fd(&mut cmd, theirs.as_raw_fd(), BRIDGE_FD);
    refusal(&scratch, cmd)
}

/// The refusal of `value` as the descriptor number, with nothing passed.
fn refused_value(value: &str) -> String {
    let scratch = Scratch::new();
    let mut cmd = scratch.jack();
    cmd.args(HELD).args(["--bridge-fd", value]);
    refusal(&scratch, cmd)
}

#[test]
fn a_closed_descriptor_is_refused() {
    let scratch = Scratch::new();
    let mut cmd = scratch.jack();
    cmd.args(HELD).args(["--bridge-fd", "99"]);
    close_fd(&mut cmd, 99);
    let line = refusal(&scratch, cmd);
    assert!(line.contains("descriptor 99 is not open"), "{line:?}");
}

/// The supervisor passed 3 and named another number. None of Jack's own descriptors may be taken
/// for it, so the check has to come before Jack opens any.
#[test]
fn a_wrong_number_is_refused_when_another_one_was_passed() {
    let (_ours, theirs) = UnixStream::pair().expect("socketpair");
    // Above the numbers below, so that closing one of them cannot close the source.
    // SAFETY: `theirs` is open, and the new descriptor is owned here and nowhere else.
    let source = unsafe {
        let fd = libc::fcntl(theirs.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 100);
        assert!(fd >= 100, "{}", std::io::Error::last_os_error());
        OwnedFd::from_raw_fd(fd)
    };
    for number in 4..=20 {
        let scratch = Scratch::new();
        let mut cmd = scratch.jack();
        cmd.args(HELD).args(["--bridge-fd", &number.to_string()]);
        pass_fd(&mut cmd, source.as_raw_fd(), 3);
        close_fd(&mut cmd, number);
        let line = refusal(&scratch, cmd);
        assert!(line.contains("is not open"), "{number}: {line:?}");
    }
}

#[test]
fn a_descriptor_that_is_not_a_socket_is_refused() {
    let file = std::fs::File::open(env!("CARGO_BIN_EXE_jack")).expect("open a regular file");
    let line = refused_descriptor(&file);
    assert!(line.contains("is not a socket"), "{line:?}");

    let mut ends: [RawFd; 2] = [0; 2];
    // SAFETY: `ends` has room for the two descriptors `pipe` writes, and each is owned once.
    let (reader, writer) = unsafe {
        assert_eq!(libc::pipe(ends.as_mut_ptr()), 0);
        for fd in ends {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))
    };
    for end in [&reader, &writer] {
        let line = refused_descriptor(end);
        assert!(line.contains("is not a socket"), "{line:?}");
    }
}

#[test]
fn a_socket_of_the_wrong_kind_is_refused() {
    let (datagram, _peer) = UnixDatagram::pair().expect("datagram pair");
    let line = refused_descriptor(&datagram);
    assert!(line.contains("is not a stream socket"), "{line:?}");

    let scratch = Scratch::new();
    let listener = UnixListener::bind(scratch.home().join("l.sock")).expect("bind");
    let line = refused_descriptor(&listener);
    assert!(line.contains("is not connected"), "{line:?}");

    // SAFETY: a new descriptor, checked, and owned here and nowhere else.
    let unconnected = unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        assert!(fd >= 0, "{}", std::io::Error::last_os_error());
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        OwnedFd::from_raw_fd(fd)
    };
    let line = refused_descriptor(&unconnected);
    assert!(line.contains("is not connected"), "{line:?}");

    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let client = std::net::TcpStream::connect(tcp.local_addr().unwrap()).expect("connect");
    let line = refused_descriptor(&client);
    assert!(line.contains("is not a Unix socket"), "{line:?}");
}

#[test]
fn a_standard_stream_is_refused() {
    for number in ["0", "1", "2"] {
        let line = refused_value(number);
        assert!(line.contains("is a standard stream"), "{line:?}");
    }
}

#[test]
fn a_value_that_is_not_a_number_is_refused() {
    for value in ["-1", "+5", "abc", "", "3x", "99999999999"] {
        let line = refused_value(value);
        assert!(line.contains("is not a descriptor number"), "{line:?}");
    }
}

#[test]
fn the_flag_twice_or_without_a_value_is_refused() {
    let line = refused_launch(&[&HELD[..], &["--bridge-fd", "200"]].concat(), &[]);
    assert!(line.contains("more than once"), "{line:?}");

    let scratch = Scratch::new();
    let mut cmd = scratch.jack();
    cmd.args(HELD).arg("--bridge-fd");
    let line = refusal(&scratch, cmd);
    assert!(line.contains("argument missing"), "{line:?}");
}

/// Prompts are routed only in a held session, so every other launch is refused.
#[test]
fn a_launch_that_is_not_a_held_session_is_refused() {
    let launches: [&[&str]; 7] = [
        &[],
        &["-p"],
        &["-p", "--output-format", "text"],
        &["-p", "--output-format", "json"],
        &["-p", "--output-format", "stream-json"],
        &["-p", "--input-format", "stream-json"],
        &["--input-format", "text", "--output-format", "stream-json"],
    ];
    for args in launches {
        let line = refused_launch(args, &[]);
        assert!(line.contains("--input-format stream-json"), "{line:?}");
    }
    for args in [&["hi"][..], &["-p", "hi"], &[&HELD[..], &["hi"]].concat()] {
        let line = refused_launch(args, &[]);
        assert!(line.contains("a prompt argument"), "{line:?}");
    }
}

#[test]
fn a_subcommand_or_a_one_shot_flag_is_refused() {
    let others: [&[&str]; 40] = [
        &["agents"],
        &["sage", "stop"],
        &["update", "--check"],
        &["doctor"],
        &["--version"],
        &["--trust-workspace"],
        &["--invoke-tool", "Bash"],
        &["--invoke-tool-commit"],
        &["--invoke-tool-script", "f"],
        &["--input", "{}"],
        &["--check-permission", "Bash"],
        &["--redact-stdin"],
        &["--fire-schedules"],
        &["--schedule-owner", "s"],
        &["--sage-recall", "q"],
        &["--sage-response", "{}"],
        &["--sage-review", "list"],
        &["--sage-board"],
        &["--tasks-sage-wins"],
        &["--retire-lifecycle-noise"],
        &["--replay-provider", "f"],
        &["--dump-provider"],
        &["--dump-max-turns"],
        &["--dump-config", "model"],
        &["--dump-mcp"],
        &["--dump-skills"],
        &["--dump-hooks"],
        &["--dump-commands"],
        &["--dump-orchestrate", "x"],
        &["--dump-output-styles"],
        &["--dump-session"],
        &["--dump-tools"],
        &["--dump-self-map"],
        &["--dump-trust"],
        &["--dump-system-prompt"],
        &["--dump-agents"],
        &["--dump-effort"],
        &["--dump-tasks"],
        &["--dump-egress", "uds:/x"],
        &["--json"],
    ];
    for other in others {
        let line = refused_launch(&[&HELD[..], other].concat(), &[]);
        assert!(line.contains("cannot be used with"), "{other:?}: {line:?}");
    }
}

#[cfg(not(feature = "live-transport"))]
#[test]
fn a_build_without_the_live_transport_refuses() {
    let line = refused_launch(&HELD, &[]);
    assert!(line.contains("live provider transport"), "{line:?}");
}

#[cfg(feature = "live-transport")]
mod held {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use supervisor::{text_turn, Model, Supervisor};

    #[test]
    fn a_launch_inside_a_pane_is_refused() {
        for key in ["HERDR_PANE_ID", "HERDR_BIN_PATH"] {
            let line = refused_launch(&HELD, &[(key, "x")]);
            assert!(line.contains(key), "{line:?}");
        }
    }

    #[test]
    fn hello_gets_ready_without_a_pane() {
        let scratch = Scratch::trusted();
        let model = Model::serve(vec![text_turn("done")]);
        let mut cmd = scratch.held(&model);
        // Empty counts as absent, as it does for the pane itself.
        cmd.env("HERDR_PANE_ID", "").env("HERDR_BIN_PATH", "");
        let (mut supervisor, mut jack) = Supervisor::start(&scratch, cmd);

        supervisor.hello();
        let ready = supervisor.next().expect("a first frame");
        assert_eq!(ready["type"], "ready", "{ready}");
        assert_eq!(ready["proto"], 1, "{ready}");
        assert_eq!(ready["replay"], true, "{ready}");

        jack.close_stdin();
        assert!(jack.exit().success(), "stderr: {}", jack.stderr());
        while supervisor.next().is_some() {}
    }

    /// A listener that counts connections and answers 404.
    fn counting_mirror() -> (String, Arc<AtomicUsize>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the mirror");
        let url = format!("http://{}/jack-update.json", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        std::thread::spawn(move || {
            for mut sock in listener.incoming().flatten() {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = sock.read(&mut [0u8; 4096]);
                let _ = sock.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (url, hits)
    }

    /// The launch check replaces the running program, and the descriptor would not survive that.
    /// The launch without the flag shows that the check would have run.
    #[test]
    fn the_launch_does_not_check_for_an_update() {
        for bridged in [false, true] {
            let scratch = Scratch::trusted();
            let model = Model::serve(vec![text_turn("done")]);
            let (url, hits) = counting_mirror();
            let mut cmd = scratch.held(&model);
            cmd.env_remove("JACK_AUTO_UPDATE")
                .env("JACK_UPDATE_URL", &url);
            // Kept to the end: a supervisor that hangs up is another test.
            let (_supervisor, mut jack) = if bridged {
                let (supervisor, jack) = Supervisor::start(&scratch, cmd);
                (Some(supervisor), jack)
            } else {
                (None, scratch.start(cmd))
            };
            jack.close_stdin();
            assert!(jack.exit().success(), "stderr: {}", jack.stderr());
            assert_eq!(hits.load(Ordering::SeqCst) == 0, bridged, "{bridged}");
        }
    }
}
