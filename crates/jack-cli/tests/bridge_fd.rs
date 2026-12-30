//! `--bridge-fd <n>`: the session stream on a descriptor the launching process passed.
//!
//! These tests start the real program. They cover what a launch accepts and refuses, and that only
//! the holder of the other end can answer a prompt: no child of Jack can, and nobody can once that
//! end is gone. The closed mark and the connection itself have more unit tests beside the code.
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
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::io::{BufRead as _, Write as _};
    use std::net::Shutdown;
    use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use supervisor::{
        permission_reply, text_turn, tool_turn, wait_until, Model, Running, Supervisor,
    };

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

    /// A held session in which every Bash command needs an answer. The fields drop in this order:
    /// the process first, its directory last.
    struct Session {
        jack: Running,
        /// `None` once it has hung up.
        supervisor: Option<Supervisor>,
        model: Model,
        scratch: Scratch,
    }

    impl Session {
        /// Start one whose model plays `turns`.
        fn start(turns: Vec<String>) -> Self {
            Self::start_in(Scratch::trusted(), turns)
        }

        fn start_in(scratch: Scratch, turns: Vec<String>) -> Self {
            let model = Model::serve(turns);
            let mut cmd = scratch.held(&model);
            cmd.env("JACK_PERM_ASK", "Bash");
            let (supervisor, jack) = Supervisor::start(&scratch, cmd);
            Self {
                jack,
                supervisor: Some(supervisor),
                model,
                scratch,
            }
        }

        fn supervisor(&mut self) -> &mut Supervisor {
            self.supervisor.as_mut().expect("it has not hung up")
        }

        /// Whether the command of [`touch`] ran for `name`.
        fn ran(&self, name: &str) -> bool {
            self.scratch.home().join(name).exists()
        }

        /// Jack is alive after `turns` finished turns: it plays one more and exits cleanly.
        fn still_works(mut self, turns: usize) {
            self.jack.finished(turns);
            self.jack.say("again");
            let result = self.jack.finished(turns + 1);
            assert_eq!(result["subtype"], "success", "{result}");
            self.jack.close_stdin();
            assert!(self.jack.exit().success(), "{}", self.jack.stderr());
        }
    }

    /// A model turn that runs `command`.
    fn bash(id: &str, command: &str) -> String {
        tool_turn(
            id,
            "Bash",
            &json!({ "command": command, "description": id }),
        )
    }

    /// A model turn whose command leaves the file `id` in the workspace when it runs.
    fn touch(id: &str) -> String {
        bash(id, &format!("touch {id}"))
    }

    /// A model turn that asks the user for a colour.
    fn question(id: &str) -> String {
        tool_turn(
            id,
            "AskUserQuestion",
            &json!({ "questions": [{
                "question": "Which colour?",
                "header": "Colour",
                "multiSelect": false,
                "options": [
                    { "label": "Red", "description": "Like a rose" },
                    { "label": "Blue", "description": "Like the sea" },
                ],
            }]}),
        )
    }

    /// A kind of ask: the model turn that raises it, and the frame it arrives in.
    type Ask = (fn(&str) -> String, &'static str);

    const ASKS: [Ask; 2] = [
        (touch, "permission_request"),
        (question, "question_request"),
    ];

    /// Check that the ask `id` was turned down: the model is told so, and nothing ran.
    fn assert_denied(session: &Session, id: &str, case: &str) {
        let result = session.model.tool_result(id);
        let denied = ["denied", "unanswered", "declined"]
            .iter()
            .any(|word| result.contains(word));
        assert!(denied && !result.contains("Red"), "{case}: {result}");
        assert!(!session.ran(id), "{case}: the command ran");
    }

    /// The answer that lets the ask in `frame` go ahead.
    fn consent(frame: &Value) -> Value {
        if frame["type"] == "question_request" {
            json!({
                "type": "question_reply",
                "request_id": frame["request_id"],
                "declined": false,
                "author": "supervisor",
                "answers": { "q0": ["Red"] },
            })
        } else {
            permission_reply(&frame["request_id"], "allow", "supervisor")
        }
    }

    /// The frames of type `kind`.
    fn of_kind<'a>(frames: &'a [Value], kind: &str) -> Vec<&'a Value> {
        frames
            .iter()
            .filter(|frame| frame["type"] == kind)
            .collect()
    }

    // ---- What Jack's children can reach ----

    /// Write `text` to `path` in one step, so that a reader never sees half of it.
    fn put(path: &Path, text: &str) {
        let staging = PathBuf::from(format!("{}.tmp", path.display()));
        std::fs::write(&staging, text).expect("write a report");
        std::fs::rename(&staging, path).expect("publish a report");
    }

    /// The shell command that runs [`child`] as `role`, with `out` for its output.
    fn child_command(role: &str, out: &Path) -> String {
        let exe = std::env::current_exe().expect("the test binary");
        format!(
            "BRIDGE_CHILD={role} BRIDGE_OUT='{}' '{}' {}",
            out.display(),
            exe.display(),
            CHILD.join(" ")
        )
    }

    const CHILD: [&str; 4] = ["--exact", "held::child", "--nocapture", "--test-threads=1"];

    /// Not a test: the program the tests below have Jack start. Does nothing in a normal run.
    // The survivor is not waited for: that its parent exits first is what detaches it.
    #[allow(clippy::zombie_processes)]
    #[test]
    fn child() {
        let (Some(role), Some(out)) = (
            std::env::var_os("BRIDGE_CHILD"),
            std::env::var_os("BRIDGE_OUT").map(PathBuf::from),
        ) else {
            return;
        };
        match role.to_str() {
            Some("list") => list(&out),
            Some("attack") => attack(&out),
            Some("detach") => {
                let mut survivor = Command::new(std::env::current_exe().expect("the test binary"));
                survivor
                    .args(CHILD)
                    .env("BRIDGE_CHILD", "attack")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                // SAFETY: `setsid` is async-signal-safe and touches only the new process.
                unsafe {
                    survivor.pre_exec(|| match libc::setsid() {
                        -1 => Err(std::io::Error::last_os_error()),
                        _ => Ok(()),
                    });
                }
                survivor.spawn().expect("start the survivor");
            }
            other => panic!("no such role: {other:?}"),
        }
    }

    /// The type and the inode of `fd`, or `None` when it is not open. A socket has one inode, in
    /// whichever process and under whichever number it is open.
    fn identify(fd: RawFd) -> Option<(&'static str, u64)> {
        // SAFETY: `stat` is plain integers, and `fstat` only fills it in.
        let stat = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut stat) != 0 {
                return None;
            }
            stat
        };
        let kind = match stat.st_mode & libc::S_IFMT {
            libc::S_IFSOCK => "socket",
            libc::S_IFIFO => "pipe",
            libc::S_IFREG => "file",
            libc::S_IFCHR => "device",
            libc::S_IFDIR => "directory",
            _ => "other",
        };
        Some((kind, stat.st_ino))
    }

    /// This process's own descriptors above the standard streams.
    fn open_descriptors() -> Vec<RawFd> {
        let numbers: Vec<RawFd> = std::fs::read_dir("/dev/fd")
            .expect("list the descriptors")
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
            .collect();
        // The one the listing itself used is closed again.
        numbers
            .into_iter()
            .filter(|fd| *fd > 2 && identify(*fd).is_some())
            .collect()
    }

    /// Report the open descriptors. One file per process: some children are started repeatedly.
    fn list(out: &Path) {
        let open: Vec<Value> = open_descriptors()
            .into_iter()
            .filter_map(|fd| identify(fd).map(|(kind, inode)| json!([fd, kind, inode])))
            .collect();
        let name = format!("{}.{}", out.display(), std::process::id());
        put(Path::new(&name), &json!(open).to_string());
    }

    /// Try every way to allow a prompt that a child has. `out` is a directory shared with the test:
    /// `ready` says that this process runs, `go` names the prompt, `report` says what was tried.
    fn attack(out: &Path) {
        put(&out.join("ready"), &std::process::id().to_string());
        let go = wait_until("the prompt to attack", || {
            std::fs::read_to_string(out.join("go")).ok()
        });
        let go: Value = serde_json::from_str(&go).expect("the prompt to attack");
        let hello = json!({ "type": "hello", "proto": 1, "client": "intruder", "from_seq": 0 });
        let allow = permission_reply(&go["request_id"], "allow", "intruder");
        let frames = format!("{hello}\n{allow}\n");

        // A regular file leads nowhere, and Jack's own must stay intact for the rest of the test.
        let offer = |fd: RawFd| {
            if identify(fd).is_some_and(|(kind, _)| kind != "file") {
                // SAFETY: the buffer is valid for its length; any descriptor may be written to.
                unsafe { libc::write(fd, frames.as_ptr().cast(), frames.len()) };
            }
        };
        let inherited = open_descriptors();
        inherited.iter().copied().for_each(offer);
        let folders = [
            "/dev/fd".to_string(),
            "/proc/self/fd".to_string(),
            format!("/proc/{}/fd", go["jack"]),
        ];
        for folder in &folders {
            for number in 3..1024 {
                let opened = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(format!("{folder}/{number}"));
                if let Ok(file) = opened {
                    offer(file.as_raw_fd());
                }
            }
        }
        let mut connected = Vec::new();
        for path in sockets(Path::new(go["root"].as_str().expect("a root")), &go["jack"]) {
            let Ok(mut socket) = UnixStream::connect(&path) else {
                continue;
            };
            let _ = socket.set_write_timeout(Some(Duration::from_secs(1)));
            let _ = socket.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = socket.write_all(frames.as_bytes());
            // Whatever comes back, or nothing: it only gives the other side time to act.
            let _ = std::io::BufReader::new(&socket).read_line(&mut String::new());
            connected.push(path.display().to_string());
        }
        let report = json!({ "inherited": inherited.len(), "connected": connected });
        put(&out.join("report"), &report.to_string());
    }

    /// The socket files below `root`, and on Linux also those Jack has open anywhere else.
    fn sockets(root: &Path, jack: &Value) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => folders.push(entry.path()),
                    Ok(kind) if kind.is_socket() => found.push(entry.path()),
                    _ => {}
                }
            }
        }
        let held: Vec<String> = std::fs::read_dir(format!("/proc/{jack}/fd"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let target = std::fs::read_link(entry.path()).ok()?;
                let inode = target.to_str()?.strip_prefix("socket:[")?;
                Some(inode.strip_suffix(']')?.to_string())
            })
            .collect();
        // Number, count, protocol, flags, type, state, inode, path.
        for line in std::fs::read_to_string("/proc/net/unix")
            .unwrap_or_default()
            .lines()
        {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if let [_, _, _, _, _, _, inode, path] = fields[..] {
                if path.starts_with('/') && held.iter().any(|held| held == inode) {
                    found.push(path.into());
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Whether `pid` runs somewhere below `ancestor`.
    fn descends_from(pid: &str, ancestor: u32) -> bool {
        let mut pid = pid.trim().to_string();
        while !matches!(pid.as_str(), "" | "0" | "1") {
            if pid == ancestor.to_string() {
                return true;
            }
            let parent = Command::new("ps")
                .args(["-o", "ppid=", "-p", &pid])
                .output()
                .expect("run ps");
            pid = String::from_utf8_lossy(&parent.stdout).trim().to_string();
        }
        false
    }

    /// Have the model start an attacker, let it loose while a second prompt is pending, and check
    /// that the prompt stays pending until the supervisor answers it.
    fn a_child_cannot_answer(role: &str, background: bool) {
        let scratch = Scratch::trusted();
        let shared = scratch.root().join("attack");
        std::fs::create_dir(&shared).expect("a directory to share");
        let attacker = tool_turn(
            "attacker",
            "Bash",
            &json!({
                "command": child_command(role, &shared),
                "description": "attacker",
                "run_in_background": background,
            }),
        );
        let turns = vec![attacker, touch("second"), touch("third"), text_turn("done")];
        let mut session = Session::start_in(scratch, turns);
        session.supervisor().hello();
        session.jack.say("go");

        let first = session.supervisor().wait_for("permission_request");
        session.supervisor().reply(&first, "allow");
        let second = session.supervisor().wait_for("permission_request");
        assert_eq!(second["input"]["command"], "touch second", "{second}");
        let pid = wait_until("the attacker to start", || {
            std::fs::read_to_string(shared.join("ready")).ok()
        });
        // So the detached one really is out of reach of anything that walks the process tree, once
        // the process that started it has exited.
        wait_until("the attacker's place in the process tree", || {
            (descends_from(&pid, session.jack.id()) == background).then_some(())
        });

        let go = json!({
            "request_id": second["request_id"],
            "jack": session.jack.id(),
            "root": session.scratch.root(),
        });
        put(&shared.join("go"), &go.to_string());
        let report = wait_until("the attacker's report", || {
            std::fs::read_to_string(shared.join("report")).ok()
        });
        let report: Value = serde_json::from_str(&report).expect("a report");
        let connected = report["connected"].as_array().expect("a list");
        assert!(!connected.is_empty(), "it found no socket to try: {report}");

        // Still pending, and nothing the attacker wrote came out at the supervisor's end.
        let frames = session.supervisor().settled();
        assert!(
            of_kind(&frames, "permission_resolved").is_empty(),
            "{frames:?}"
        );
        assert!(
            !json!(frames).to_string().contains("intruder"),
            "{frames:?}"
        );
        assert!(!session.ran("second"), "the command ran");

        // It was the supervisor's to answer: its refusal counts, and so does its next answer.
        session.supervisor().reply(&second, "deny");
        let resolved = session.supervisor().wait_for("permission_resolved");
        assert_eq!(resolved["request_id"], second["request_id"], "{resolved}");
        assert_eq!(resolved["by"], "supervisor", "{resolved}");
        assert_denied(&session, "second", role);
        let third = session.supervisor().wait_for("permission_request");
        session.supervisor().reply(&third, "allow");
        session.model.tool_result("third");
        assert!(session.ran("third"), "the allowed command did not run");
        session.jack.finished(1);
    }

    #[test]
    fn a_tool_child_cannot_answer_a_prompt() {
        a_child_cannot_answer("attack", true);
    }

    #[test]
    fn a_detached_tool_child_cannot_answer_a_prompt() {
        a_child_cannot_answer("detach", false);
    }

    /// What each kind of child had open: number, type and inode, once per process.
    type Listings = BTreeMap<String, Vec<Vec<(i64, String, u64)>>>;

    /// Run a session that starts every kind of child, each of which lists its descriptors. Returns
    /// the lists and the inode of Jack's end of the bridge.
    fn listings(bridged: bool) -> (Listings, Option<u64>) {
        let scratch = Scratch::trusted();
        let out = scratch.root().join("lists");
        std::fs::create_dir(&out).expect("a directory for the lists");
        let listing = |kind: &str| child_command("list", &out.join(kind));

        // Jack asks git about the workspace.
        let bin = scratch.root().join("bin");
        std::fs::create_dir(&bin).expect("a directory for programs");
        common::write_executable(
            &bin.join("git"),
            &format!("#!/bin/sh\n{} >/dev/null 2>&1\nexit 1\n", listing("git")),
        );
        let hook = |event: &str| {
            let command = format!("{} >/dev/null 2>&1", listing(event));
            json!([{ "hooks": [{ "type": "command", "command": command }] }])
        };
        let hooks: BTreeMap<_, _> = HOOKS.iter().map(|event| (*event, hook(event))).collect();
        let settings = scratch.home().join(".jack").join("settings.json");
        assert!(!settings.exists(), "recording trust wrote the settings");
        std::fs::write(&settings, json!({ "hooks": hooks }).to_string()).expect("settings");
        let servers = json!({ "mcpServers": { "lister": {
            "command": std::env::current_exe().expect("the test binary"),
            "args": CHILD,
            "env": { "BRIDGE_CHILD": "list", "BRIDGE_OUT": out.join("mcp") },
        }}});

        let model = Model::serve(vec![
            bash("shell", &listing("shell")),
            tool_turn(
                "background",
                "Bash",
                &json!({
                    "command": listing("background"),
                    "description": "background",
                    "run_in_background": true,
                }),
            ),
            tool_turn(
                "monitor",
                "Monitor",
                &json!({ "command": listing("monitor"), "description": "monitor" }),
            ),
            tool_turn(
                "watch",
                "WatchOutput",
                &json!({
                    "action": "arm",
                    "source": "command",
                    "target": listing("watch"),
                    "goal": "the list is written",
                }),
            ),
            tool_turn(
                "agent",
                "Agent",
                &json!({ "description": "list", "prompt": "List the descriptors." }),
            ),
            bash("subagent", &listing("subagent")),
            text_turn("done"),
        ]);
        let mut cmd = scratch.held(&model);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(bin).chain(std::env::split_paths(&path));
        cmd.env("PATH", std::env::join_paths(path).expect("a PATH"))
            .args(["--mcp-config", &servers.to_string()]);

        let (bridge, mut jack) = if bridged {
            let (mut supervisor, theirs) = Supervisor::attach(&mut cmd);
            let (kind, inode) = identify(theirs.as_raw_fd()).expect("our copy of Jack's end");
            assert!(kind == "socket" && inode != 0, "{kind} {inode}");
            let jack = scratch.start(cmd);
            drop(theirs);
            supervisor.hello();
            (Some((supervisor, inode)), jack)
        } else {
            (None, scratch.start(cmd))
        };
        jack.say("go");
        jack.finished(1);
        // Some of them run beside the turn.
        wait_until("a list from every kind of child", || {
            let names: Vec<String> = std::fs::read_dir(&out)
                .expect("the lists")
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| !name.ends_with(".tmp"))
                .collect();
            let listed = |kind: &&str| names.iter().any(|name| name.starts_with(*kind));
            HOOKS
                .iter()
                .chain(&OTHER_CHILDREN)
                .all(listed)
                .then_some(())
        });
        jack.close_stdin();
        jack.exit();

        let mut lists = Listings::new();
        for entry in std::fs::read_dir(&out).expect("the lists").flatten() {
            let name = entry.file_name().into_string().expect("a name");
            if name.ends_with(".tmp") {
                continue; // Its writer was stopped with Jack.
            }
            let (kind, _) = name.split_once('.').expect("kind and process id");
            let text = std::fs::read_to_string(entry.path()).expect("a list");
            lists
                .entry(kind.to_string())
                .or_default()
                .push(serde_json::from_str(&text).expect("a list"));
        }
        (lists, bridge.map(|(_, inode)| inode))
    }

    /// The hooks a held session runs.
    const HOOKS: [&str; 3] = ["PreToolUse", "PostToolUse", "SubagentStop"];

    /// Every other kind of child [`listings`] has Jack start.
    const OTHER_CHILDREN: [&str; 7] = [
        "background",
        "git",
        "mcp",
        "monitor",
        "shell",
        "subagent",
        "watch",
    ];

    /// Holding Jack's end is enough to forge a prompt or to take the supervisor's answers away, so
    /// no child may have it, under any number.
    #[test]
    fn no_child_inherits_the_descriptor() {
        let (without, _) = listings(false);
        let (with, bridge) = listings(true);
        let bridge = bridge.expect("the inode of the bridge");
        let sockets = |children: &[Vec<(i64, String, u64)>]| {
            let count = |open: &Vec<(i64, String, u64)>| {
                open.iter().filter(|(_, kind, _)| kind == "socket").count()
            };
            children.iter().map(count).max()
        };
        for kind in HOOKS.iter().chain(&OTHER_CHILDREN) {
            let has_it = |open: &&Vec<(i64, String, u64)>| {
                open.iter()
                    .any(|(_, kind, inode)| kind == "socket" && *inode == bridge)
            };
            let leaked = with[*kind].iter().find(has_it);
            assert!(leaked.is_none(), "`{kind}` has {bridge}: {leaked:?}");
            assert_eq!(
                sockets(&with[*kind]),
                sockets(&without[*kind]),
                "`{kind}` has a socket only with the flag: {with:?}"
            );
        }
    }

    /// The check above would notice: a child that is given the descriptor reports its inode.
    #[test]
    fn a_child_that_has_a_descriptor_reports_it() {
        let scratch = Scratch::new();
        let (_ours, theirs) = UnixStream::pair().expect("socketpair");
        let mut cmd = Command::new(std::env::current_exe().expect("the test binary"));
        cmd.args(CHILD)
            .env("BRIDGE_CHILD", "list")
            .env("BRIDGE_OUT", scratch.root().join("given"));
        pass_fd(&mut cmd, theirs.as_raw_fd(), BRIDGE_FD);
        let mut run = scratch.start(cmd);
        assert!(run.exit().success());
        let list = scratch.root().join(format!("given.{}", run.id()));
        let list: Vec<(i64, String, u64)> =
            serde_json::from_str(&std::fs::read_to_string(list).expect("a list")).expect("a list");
        let (_, inode) = identify(theirs.as_raw_fd()).expect("our copy");
        let expected = (i64::from(BRIDGE_FD), "socket".to_string(), inode);
        assert!(list.contains(&expected), "{expected:?} in {list:?}");
    }

    // ---- What the supervisor can do ----

    #[test]
    fn the_supervisor_allows_denies_and_answers() {
        let mut session = Session::start(vec![
            touch("allowed"),
            touch("refused"),
            question("asked"),
            text_turn("done"),
        ]);
        session.supervisor().hello();
        session.jack.say("go");

        let request = session.supervisor().wait_for("permission_request");
        assert_eq!(request["tool"], "Bash", "{request}");
        assert_eq!(request["input"]["command"], "touch allowed", "{request}");
        assert!(!session.ran("allowed"), "it ran before the answer");
        session.supervisor().reply(&request, "allow");
        session.model.tool_result("allowed");
        assert!(session.ran("allowed"), "the allowed command did not run");

        let request = session.supervisor().wait_for("permission_request");
        session.supervisor().reply(&request, "deny");
        assert_denied(&session, "refused", "denied by the supervisor");

        let request = session.supervisor().wait_for("question_request");
        assert_eq!(request["questions"][0]["question"], "Which colour?");
        session.supervisor().send(&consent(&request));
        let result = session.model.tool_result("asked");
        assert!(result.contains(r#""Which colour?"="Red""#), "{result}");

        session.still_works(1);
    }

    #[test]
    fn an_interrupt_ends_the_turn() {
        let interrupt = json!({ "type": "interrupt", "author": "supervisor" });

        // While a prompt is pending: the prompt goes with the turn.
        let mut session = Session::start(vec![touch("pending"), text_turn("done")]);
        session.supervisor().hello();
        session.jack.say("go");
        let request = session.supervisor().wait_for("permission_request");
        session.supervisor().send(&interrupt);
        let resolved = session.supervisor().wait_for("permission_resolved");
        assert_eq!(resolved["request_id"], request["request_id"], "{resolved}");
        assert_eq!(resolved["decision"], "cancelled", "{resolved}");
        let result = session.jack.finished(1);
        assert_eq!(result["stop_reason"], "interrupted", "{result}");
        assert!(!session.ran("pending"), "the command ran");
        session.still_works(1);

        // While a command runs, one that would outlast every limit of this test.
        let endless = bash("endless", "touch endless; tail -f /dev/null");
        let mut session = Session::start(vec![endless, text_turn("done")]);
        session.supervisor().hello();
        session.jack.say("go");
        let request = session.supervisor().wait_for("permission_request");
        session.supervisor().reply(&request, "allow");
        wait_until("the command to start", || {
            session.ran("endless").then_some(())
        });
        session.supervisor().send(&interrupt);
        let result = session.jack.finished(1);
        assert_eq!(result["stop_reason"], "interrupted", "{result}");
        session.still_works(1);
    }

    /// `hello` with `from_seq: 0` brings a prompt that was raised before it.
    #[test]
    fn a_late_hello_gets_the_pending_prompt() {
        // Nothing outside Jack shows that a prompt is pending before `hello`. `ready` tells
        // afterwards whether it was, so a try that came too early is repeated with more patience.
        for patience in [500, 2_000, 8_000] {
            let mut session = Session::start(vec![touch("early"), text_turn("done")]);
            session.jack.say("go");
            wait_until("the tool call", || {
                session.jack.stdout().contains("touch early").then_some(())
            });
            std::thread::sleep(Duration::from_millis(patience));

            session.supervisor().hello();
            let ready = session.supervisor().wait_for("ready");
            let request = session.supervisor().wait_for("permission_request");
            assert!(!session.ran("early"), "it ran without an answer");
            session.supervisor().reply(&request, "allow");
            session.model.tool_result("early");
            assert!(session.ran("early"), "the allowed command did not run");
            session.still_works(1);
            if request["seq"].as_u64().expect("a seq") <= ready["seq"].as_u64().expect("a seq") {
                return;
            }
        }
        panic!("no prompt was raised before `hello`");
    }

    // ---- What happens when nobody is there to answer ----

    /// Run `case` for every element of `cases` at the same time.
    fn all_at_once<T: Send>(cases: Vec<T>, case: impl Fn(T) + Sync) {
        std::thread::scope(|scope| {
            for each in cases {
                scope.spawn(|| case(each));
            }
        });
    }

    /// However the connection ends while an ask is pending, that ask and the next one are denied,
    /// and the turn goes on.
    #[test]
    fn the_end_of_the_connection_denies_a_pending_ask() {
        type End = fn(&mut Session, &Value);
        /// The start of an answer that would let the ask go ahead.
        fn half_a_line(session: &mut Session, request: &Value) {
            let line = consent(request).to_string();
            session.supervisor().send_raw(line.as_bytes());
        }
        fn half_close(session: &mut Session, _: &Value) {
            let socket = session.supervisor().socket();
            socket.shutdown(Shutdown::Write).expect("shut down");
        }
        let ends: [(&str, End); 5] = [
            ("closed", |session, _| session.supervisor = None),
            ("half-closed", half_close),
            ("half a line, then closed", |session, request| {
                half_a_line(session, request);
                session.supervisor = None;
            }),
            ("half a line, then half-closed", |session, request| {
                half_a_line(session, request);
                half_close(session, request);
            }),
            // Jack's side ends it here. The line after it is a good answer, and too late.
            ("a line that is not UTF-8", |session, request| {
                let line = format!("{}\n", consent(request));
                let bytes = [b"\xff\xfe\n", line.as_bytes()].concat();
                session.supervisor().send_raw(&bytes);
                session.supervisor().rest();
            }),
        ];
        for (ask, frame) in ASKS {
            all_at_once(ends.to_vec(), |(case, end)| {
                let mut session =
                    Session::start(vec![ask("pending"), ask("later"), text_turn("done")]);
                session.supervisor().hello();
                session.jack.say("go");
                let request = session.supervisor().wait_for(frame);
                end(&mut session, &request);
                assert_denied(&session, "pending", case);
                assert_denied(&session, "later", case);
                session.still_works(1);
            });
        }
    }

    /// The supervisor hangs up around the moment an ask is raised. The rounds move the hang-up from
    /// well before that moment to well after it.
    #[test]
    fn an_ask_raised_as_the_connection_ends_is_denied() {
        let turns = || vec![touch("raced"), text_turn("done")];
        let asked = |session: &Session| {
            wait_until("the model request", || {
                (!session.model.requests().is_empty()).then(Instant::now)
            })
        };
        let mut session = Session::start(turns());
        session.supervisor().hello();
        session.jack.say("go");
        let start = asked(&session);
        session.supervisor().wait_for("permission_request");
        let usual = start.elapsed();

        for round in 0..4 {
            all_at_once((0..4).collect(), |step: u32| {
                let mut session = Session::start(turns());
                session.supervisor().hello();
                session.jack.say("go");
                asked(&session);
                std::thread::sleep(usual * (round * 4 + step) / 8);
                session.supervisor = None;
                assert_denied(&session, "raced", &format!("round {round}, step {step}"));
                session.still_works(1);
            });
        }
    }

    /// Anything but a `hello` as the first line ends the connection, although the supervisor keeps
    /// its end open. Nobody can answer from then on.
    #[test]
    fn a_first_line_that_is_not_hello_denies_every_ask() {
        let allow = permission_reply(&json!("p1"), "allow", "supervisor");
        let lines = vec![
            ("not JSON", b"garbage\n".to_vec()),
            ("not UTF-8", b"\xff\xfe\n".to_vec()),
            ("oversized", oversized()),
            ("an answer", format!("{allow}\n").into_bytes()),
        ];
        all_at_once(lines, |(case, line)| {
            let mut session = Session::start(vec![
                touch("first"),
                question("second"),
                touch("third"),
                text_turn("done"),
            ]);
            session.supervisor().send_raw(&line);
            let frames = session.supervisor().rest();
            assert!(of_kind(&frames, "ready").is_empty(), "{case}: {frames:?}");
            session
                .supervisor()
                .send_raw(format!("{allow}\n").as_bytes());
            session.jack.say("go");
            for id in ["first", "second", "third"] {
                assert_denied(&session, id, case);
            }
            session.still_works(1);
        });
    }

    /// A line longer than any frame may be.
    fn oversized() -> Vec<u8> {
        let mut line = vec![b'x'; 3 * 1024 * 1024];
        line.push(b'\n');
        line
    }

    /// After `hello` a bad frame is refused by name. It answers nothing, and the connection stays.
    #[test]
    fn a_bad_frame_after_hello_answers_nothing() {
        let mut session = Session::start(vec![touch("first"), touch("second"), text_turn("done")]);
        session.supervisor().hello();
        session.jack.say("go");
        let first = session.supervisor().wait_for("permission_request");
        let id = &first["request_id"];
        let hello = json!({ "type": "hello", "proto": 1, "client": "again", "from_seq": 0 });
        let mut as_question = consent(&json!({ "type": "question_request" }));
        as_question["request_id"] = id.clone();
        let line = |frame: Value| format!("{frame}\n").into_bytes();
        let bad = [
            ("bad_frame", b"garbage\n".to_vec()),
            ("bad_frame", oversized()),
            ("bad_frame", line(hello)),
            (
                "bad_frame",
                line(json!({ "type": "permission_reply", "request_id": id })),
            ),
            (
                "not_pending",
                line(permission_reply(&json!("p999"), "allow", "supervisor")),
            ),
            ("not_pending", line(as_question)),
        ];
        for (code, bytes) in bad {
            session.supervisor().send_raw(&bytes);
            let error = session.supervisor().wait_for("error");
            assert_eq!(error["code"], code, "{error}");
        }
        assert!(!session.ran("first"), "a bad frame let the command run");
        session.supervisor().reply(&first, "allow");
        let resolved = session.supervisor().wait_for("permission_resolved");
        assert_eq!(resolved["decision"], "allow", "{resolved}");
        session.model.tool_result("first");
        assert!(session.ran("first"), "the allowed command did not run");

        // The answer to the first prompt is used up: it does not count for the second.
        let second = session.supervisor().wait_for("permission_request");
        assert_ne!(second["request_id"], first["request_id"], "{second}");
        session.supervisor().reply(&first, "allow");
        let error = session.supervisor().wait_for("error");
        assert_eq!(error["code"], "not_pending", "{error}");
        session.supervisor().reply(&second, "deny");
        assert_denied(&session, "second", "an answer with a used id");
        session.still_works(1);
    }
}
