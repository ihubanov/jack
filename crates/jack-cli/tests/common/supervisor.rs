//! A stand-in for the local supervisor that starts Jack with `--bridge-fd`, and a scripted model.
//!
//! Include it beside `common`:
//!
//! ```ignore
//! mod common;
//! #[path = "common/supervisor.rs"]
//! mod supervisor;
//! ```
//!
//! Every Jack started here gets a cleared environment, a scratch home and no network: a developer's
//! own settings, pane or gateway can neither reach a test nor be reached by one.

// Each test crate uses a part of it.
#![allow(dead_code)]

use crate::common::GroupChild;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a test waits for anything before it fails instead of hanging the suite.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The descriptor number Jack is told. High, so that it is free in the child, and below the usual
/// limit of 256.
pub const BRIDGE_FD: RawFd = 200;

/// The options every launch with `--bridge-fd` needs.
pub const HELD: [&str; 5] = [
    "--print",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
];

/// A scratch directory with a home for Jack and, outside that home, the files its output goes to.
pub struct Scratch {
    root: PathBuf,
}

impl Scratch {
    pub fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // Short: the peer socket below must fit into `sun_path`, 104 bytes on macOS.
        let root = std::env::temp_dir().join(format!(
            "jbf-{}-{}-{:x}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            nanos % 0xff_ffff
        ));
        std::fs::create_dir_all(root.join("home")).expect("scratch home");
        Self { root }
    }

    /// The same, with the home recorded as a trusted workspace, the way a user does it.
    pub fn trusted() -> Self {
        let scratch = Self::new();
        let status = scratch
            .jack()
            .arg("--trust-workspace")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .expect("run jack --trust-workspace");
        assert!(status.success(), "recording trust must succeed");
        scratch
    }

    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// The directory around the home. What a test exchanges with Jack's children goes here.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The Jack binary in this home, with nothing inherited from the environment.
    pub fn jack(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TMPDIR", std::env::temp_dir())
            .env("HOME", self.home())
            .env("JACK_CONFIG_DIR", self.home().join(".jack"))
            .env("JACK_AUTO_UPDATE", "0")
            // Nor may it start a memory node a developer has on `PATH`.
            .env("JACK_SAGE_BIN", self.root.join("no-node"))
            .current_dir(self.home());
        close_the_rest(&mut cmd);
        cmd
    }

    /// A held session against `model`, without `--bridge-fd`.
    pub fn held(&self, model: &Model) -> Command {
        let mut cmd = self.jack();
        cmd.args(HELD)
            .args(["--model", "stub", "--messaging-socket-path"])
            .arg(self.root.join("p.sock"))
            .env("JACK_BASE_URL", &model.url)
            .env("JACK_MODEL", "stub")
            .env("JACK_API_KEY", "sk-stub");
        // Each of these can send model requests of its own, which a script does not expect.
        for switch in [
            "JACK_VERIFY_GATE",
            "JACK_GRAPH",
            "JACK_COMPANION",
            "JACK_COMPANION_MEMORY",
            "JACK_COMPANION_STEER",
            "JACK_COMPANION_INTERRUPT",
            "JACK_MEMORY_PREFETCH",
            "JACK_MEMORY_HOTSET",
        ] {
            cmd.env(switch, "0");
        }
        cmd
    }

    /// Start `cmd` with its output going to files, and its stdin open until
    /// [`Running::close_stdin`].
    pub fn start(&self, mut cmd: Command) -> Running {
        let (stdin, theirs) = UnixStream::pair().expect("stdin");
        cmd.stdin(std::os::fd::OwnedFd::from(theirs));
        let file = |name: &str| std::fs::File::create(self.root.join(name)).expect("output file");
        cmd.stdout(file("stdout")).stderr(file("stderr"));
        Running {
            child: GroupChild::new(cmd),
            stdin: Some(stdin),
            stdout: self.root.join("stdout"),
            stderr: self.root.join("stderr"),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A started Jack. Killed with everything below it when dropped.
pub struct Running {
    child: GroupChild,
    stdin: Option<UnixStream>,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Running {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Type one user turn on Jack's stdin.
    pub fn say(&mut self, text: &str) {
        let turn = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": text }] },
        });
        let mut stdin = self.stdin.as_ref().expect("stdin is still open");
        stdin
            .write_all(format!("{turn}\n").as_bytes())
            .expect("write a turn");
    }

    /// End Jack's stdin, which ends a held session.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    pub fn stdout(&self) -> String {
        read(&self.stdout)
    }

    pub fn stderr(&self) -> String {
        read(&self.stderr)
    }

    /// The `result` messages on stdout so far, one for each finished turn.
    pub fn results(&self) -> Vec<serde_json::Value> {
        self.stdout()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|message| message["type"] == "result")
            .collect()
    }

    /// Wait until `count` turns have finished, and return the last of their results.
    pub fn finished(&self, count: usize) -> serde_json::Value {
        wait_until("the turn to finish", || {
            self.results().get(count - 1).cloned()
        })
    }

    /// Wait for the end of the process.
    pub fn exit(&mut self) -> ExitStatus {
        let end = Instant::now() + DEADLINE;
        loop {
            if let Some(status) = self.child.try_wait() {
                return status;
            }
            assert!(
                Instant::now() < end,
                "jack did not exit; stderr: {}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Poll `ready` until it returns a value, and fail after [`DEADLINE`].
pub fn wait_until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + DEADLINE;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < end, "waited {DEADLINE:?} for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn read(path: &Path) -> String {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// Keep everything but the standard streams out of the child of `cmd`. [`pass_fd`] comes after it.
///
/// Tests run in parallel, and macOS cannot create a socket that is close-on-exec from the start: a
/// child started at that moment gets it, and would hand it to its own children.
fn close_the_rest(cmd: &mut Command) {
    // SAFETY: `fcntl` is async-signal-safe, and fails harmlessly on a number that is not open.
    unsafe {
        cmd.pre_exec(|| {
            // Marked, not closed: the standard library reports a failed exec through one of them.
            for fd in 3..1024 {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

/// Give the child of `cmd` a copy of `source` as `number`.
///
/// Done in the child, between fork and exec: `source` stays close-on-exec in this process, so a
/// child another test starts at the same moment cannot get it.
pub fn pass_fd(cmd: &mut Command, source: RawFd, number: RawFd) {
    // SAFETY: `dup2` and `fcntl` are async-signal-safe, and the closure captures two integers.
    unsafe {
        cmd.pre_exec(move || {
            // `dup2` onto the same number does nothing, and would leave close-on-exec set.
            let rc = if source == number {
                libc::fcntl(number, libc::F_SETFD, 0)
            } else {
                libc::dup2(source, number)
            };
            if rc < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Make sure `number` is closed in the child of `cmd`, whatever this process has there.
pub fn close_fd(cmd: &mut Command, number: RawFd) {
    // SAFETY: `close` is async-signal-safe; closing a number that is not open is harmless.
    unsafe {
        cmd.pre_exec(move || {
            libc::close(number);
            Ok(())
        });
    }
}

/// The supervisor's end of the socketpair.
pub struct Supervisor {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Supervisor {
    /// Add `--bridge-fd` to `cmd` and hand the child one end of a new socketpair. The returned end
    /// for Jack must stay open until the child is started, and be dropped then.
    pub fn attach(cmd: &mut Command) -> (Self, UnixStream) {
        let (ours, theirs) = UnixStream::pair().expect("socketpair");
        cmd.args(["--bridge-fd", &BRIDGE_FD.to_string()]);
        pass_fd(cmd, theirs.as_raw_fd(), BRIDGE_FD);
        ours.set_read_timeout(Some(DEADLINE)).expect("read timeout");
        ours.set_write_timeout(Some(DEADLINE))
            .expect("write timeout");
        let writer = ours.try_clone().expect("clone our end");
        (
            Self {
                reader: BufReader::new(ours),
                writer,
            },
            theirs,
        )
    }

    /// Start `cmd` with a supervisor attached.
    pub fn start(scratch: &Scratch, mut cmd: Command) -> (Self, Running) {
        let (supervisor, theirs) = Self::attach(&mut cmd);
        let running = scratch.start(cmd);
        // With a copy left here, the end of the process would not end the connection.
        drop(theirs);
        (supervisor, running)
    }

    /// Send one frame.
    pub fn send(&mut self, frame: &serde_json::Value) {
        self.writer
            .write_all(format!("{frame}\n").as_bytes())
            .expect("write a frame");
    }

    /// `hello`, asking for everything from the start.
    pub fn hello(&mut self) {
        self.send(&serde_json::json!({
            "type": "hello", "proto": 1, "client": "supervisor", "from_seq": 0,
        }));
    }

    /// The next frame, or `None` at the end of the stream.
    pub fn next(&mut self) -> Option<serde_json::Value> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            // Linux says this instead when Jack hung up without reading everything.
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => None,
            Ok(_) => Some(serde_json::from_str(&line).expect("one JSON object per line")),
            Err(e) => panic!("no frame within {DEADLINE:?}: {e}"),
        }
    }

    /// Skip to the next frame of type `kind`.
    pub fn wait_for(&mut self, kind: &str) -> serde_json::Value {
        loop {
            let frame = self
                .next()
                .unwrap_or_else(|| panic!("the stream ended before a `{kind}`"));
            if frame["type"] == kind {
                return frame;
            }
        }
    }

    /// Answer the permission prompt `request` with `decision`.
    pub fn reply(&mut self, request: &serde_json::Value, decision: &str) {
        self.send(&permission_reply(
            &request["request_id"],
            decision,
            "supervisor",
        ));
    }

    /// Everything Jack sent until it refused an answer to a prompt that does not exist. It handles
    /// answers in order, so by then it has handled every one it got before.
    pub fn settled(&mut self) -> Vec<serde_json::Value> {
        self.send(&permission_reply(&"none".into(), "allow", "supervisor"));
        let mut frames = Vec::new();
        loop {
            let frame = self.next().expect("the stream ended before the refusal");
            if frame["code"] == "not_pending" {
                return frames;
            }
            frames.push(frame);
        }
    }

    /// Everything Jack sent until it ended the connection.
    pub fn rest(&mut self) -> Vec<serde_json::Value> {
        std::iter::from_fn(|| self.next()).collect()
    }

    /// Send bytes that need not be a frame. An error is fine: Jack may have hung up already.
    pub fn send_raw(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
    }

    /// This end of the socket, for a test that shuts it down.
    pub fn socket(&self) -> &UnixStream {
        &self.writer
    }
}

/// An answer to the permission prompt `request_id`.
pub fn permission_reply(
    request_id: &serde_json::Value,
    decision: &str,
    author: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "permission_reply",
        "request_id": request_id,
        "decision": decision,
        "author": author,
    })
}

/// A model on loopback that answers each request with the next turn of its script.
pub struct Model {
    pub url: String,
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Model {
    /// Serve `turns` in order; the last one is repeated for every later request.
    pub fn serve(turns: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the model");
        let url = format!("http://{}", listener.local_addr().expect("model address"));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for sock in listener.incoming().flatten() {
                answer(sock, &turns, &seen);
            }
        });
        Self { url, bodies }
    }

    /// The bodies of the model requests so far.
    pub fn requests(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }

    /// Wait for the model request that carries the result of the tool call `id`, and return that
    /// result as text.
    pub fn tool_result(&self, id: &str) -> String {
        wait_until(&format!("the result of tool call `{id}`"), || {
            self.requests().iter().find_map(|body| result_in(body, id))
        })
    }
}

/// The result of the tool call `id` in the model request `body`.
fn result_in(body: &str, id: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    let blocks = body["messages"]
        .as_array()?
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten();
    blocks
        .filter(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .map(|block| match block["content"].as_str() {
            Some(text) => text.to_string(),
            None => block["content"].to_string(),
        })
        .next()
}

fn answer(mut sock: TcpStream, turns: &[String], seen: &Mutex<Vec<String>>) {
    let _ = sock.set_read_timeout(Some(DEADLINE));
    let Some((head, body)) = read_request(&mut sock) else {
        return;
    };
    // A model listing or a judge call is not a turn of the script.
    let (kind, reply) = if head.starts_with("GET ") {
        let list = serde_json::json!({ "data": [{ "id": "stub" }] });
        ("application/json", list.to_string())
    } else if crate::common::is_judge_request(format!("{head}\n{body}")) {
        ("application/json", "{}".to_string())
    } else {
        let mut seen = seen.lock().unwrap();
        let turn = turns.get(seen.len()).or(turns.last());
        seen.push(body);
        ("text/event-stream", turn.cloned().unwrap_or_default())
    };
    let _ = write!(
        sock,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

/// The head and the body of one HTTP request.
fn read_request(sock: &mut TcpStream) -> Option<(String, String)> {
    let mut reader = BufReader::new(sock);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if reader.read_line(&mut head).ok()? == 0 {
            return None;
        }
    }
    let length = head
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((head, String::from_utf8_lossy(&body).into_owned()))
}

/// A model turn that says `text` and ends.
pub fn text_turn(text: &str) -> String {
    turn(
        &serde_json::json!({ "type": "text", "text": "" }),
        &serde_json::json!({ "type": "text_delta", "text": text }),
        "end_turn",
    )
}

/// A model turn that calls the tool `name`. Every call in one session needs its own `id`.
pub fn tool_turn(id: &str, name: &str, input: &serde_json::Value) -> String {
    turn(
        &serde_json::json!({ "type": "tool_use", "id": id, "name": name, "input": {} }),
        &serde_json::json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
        "tool_use",
    )
}

fn turn(block: &serde_json::Value, delta: &serde_json::Value, stop: &str) -> String {
    [
        serde_json::json!({ "type": "message_start", "message": {
            "id": "t", "type": "message", "role": "assistant", "content": [], "model": "stub",
            "stop_reason": null, "stop_sequence": null,
            "usage": { "input_tokens": 1, "output_tokens": 0 },
        }}),
        serde_json::json!({ "type": "content_block_start", "index": 0, "content_block": block }),
        serde_json::json!({ "type": "content_block_delta", "index": 0, "delta": delta }),
        serde_json::json!({ "type": "content_block_stop", "index": 0 }),
        serde_json::json!({ "type": "message_delta", "delta": { "stop_reason": stop },
            "usage": { "input_tokens": 1, "output_tokens": 1 } }),
        serde_json::json!({ "type": "message_stop" }),
    ]
    .iter()
    .map(|event| {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    })
    .collect()
}
