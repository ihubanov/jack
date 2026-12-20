#![cfg(all(unix, feature = "live-transport", feature = "tui"))]
//! #497 — a message submitted while the post-turn SAGE submit runs is queued as mid-turn and must
//! still be delivered once that work ends.
//!
//! The reported shape (0.2.4060, two sessions): the turn's answer had landed and the pane was idle,
//! but `-!- sage-submit: held, retry n/3` was still running. A message sent then was taken as a
//! MID-TURN submit — the pane promised "queued — the model sees it at the next tool call", and no
//! tool call ever came, because the turn had already ended. The message was never delivered.
//!
//! This file is the PROOF, and it is deliberately blind to the mechanism: it stands a SAGE node
//! whose `/v1/memory/submit` HOLDS for [`COMMIT_HOLD_497`] (so the post-turn commit is provably in
//! flight — the stub drops a marker file when the submit arrives and a second marker file when it
//! finally releases its held response), answers the model with one `remember_fact` round followed
//! by a plain answer, then types the follow-up message INTO that window. The assertion is the
//! operator's own: the message reaches the model (some gateway request carries its text) WHILE the
//! commit is in flight — i.e. while the held submit has not yet been released, since a message
//! that only arrives after the commit returned was never the promise the pane made.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the node stub holds `POST /v1/memory/submit`, so the operator's message can be typed
/// while the post-turn commit is provably running AND so a correctly routed turn has time to reach
/// the model gateway inside the same window.
const COMMIT_HOLD_497: &str = "15";

/// How long the node stub has to release its held submit (the hold itself, [`COMMIT_HOLD_497`],
/// plus scheduling slack). This is the second observable edge of the window: a request captured
/// before this marker exists is one the model saw WHILE the commit was still in flight.
const RELEASE_DEADLINE_497: Duration = Duration::from_secs(45);

/// How long the message may take to reach the model at all, so a failure can say WHEN it arrived
/// rather than only that it did not arrive inside the window. The commit holds for
/// [`COMMIT_HOLD_497`] s and the held-fence retry ladder (2/4/6 s) after it, so this is generous.
const DELIVERY_DEADLINE_497: Duration = Duration::from_secs(45);

/// How long the cold start may take before the pane is ready.
const READY_DEADLINE_497: Duration = Duration::from_secs(90);

/// How long the commit's submit may take to arrive at the node.
const COMMIT_DEADLINE_497: Duration = Duration::from_secs(60);

/// The follow-up message typed into the commit window. Distinctive so one assertion can find it.
const FOLLOWUP_497: &str = "PROOF_497_QUEUED_MID_COMMIT";

/// The final answer of the first turn, so the test can see its reply landed.
const ANSWER_497: &str = "DONE_497_FIRST_TURN";

/// A fresh scratch home per test, unique by pid and a counter.
fn scratch_497(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jack497-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch home (497)");
    dir
}

/// One SSE body carrying a single text block — what the model gateway streams back.
fn sse_text_497(text: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{text_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        text_json = serde_json::to_string(text).expect("text is JSON-encodable"),
    )
}

/// One SSE body carrying a text block plus a single tool_use block.
fn sse_tool_497(first_text: &str, tool_id: &str, tool_name: &str, input: &str) -> String {
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{first_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{tool_id}\",\"name\":\"{tool_name}\",\"input\":{{}}}},\"index\":1}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":1}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":1}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n",
        first_json = serde_json::to_string(first_text).expect("first_text is JSON-encodable"),
        input_json = serde_json::to_string(input).expect("input is JSON-encodable"),
    )
}

/// Read a whole HTTP request off `sock` (headers + `Content-Length` body), so the reply never
/// closes with unread bytes (which sends an RST that aborts the client's body read).
fn read_full_request_497(sock: &mut std::net::TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match sock.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
        // A complete request either has no body, or has the whole body already.
        let text = String::from_utf8_lossy(&raw).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let head = &text[..head_end];
            let want = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + want {
                break;
            }
        } else if text.contains("\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&raw).to_string()
}

/// One model-gateway request as the mock gateway saw it: the raw HTTP text, and whether the node
/// stub had ALREADY released its held `POST /v1/memory/submit` by the instant this request was
/// read. The flag is taken at arrival — not re-derived afterwards — so the commit window's closing
/// edge is an observable fact of the run, not a wall-clock guess by the test body.
#[derive(Clone, Debug)]
struct GatewayRequest497 {
    raw: String,
    after_release: bool,
}

/// A scripted model gateway: the first request gets `first`, every later one `rest`, and EVERY
/// request body is recorded (with whether the held submit had been released when it arrived) so
/// the assertion can look for the follow-up message INSIDE the commit window.
fn gateway_497(
    first: String,
    rest: String,
    release_marker: PathBuf,
) -> (String, Arc<Mutex<Vec<GatewayRequest497>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway (497)");
    let addr = listener.local_addr().expect("mock gateway addr (497)");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request_497(&mut sock);
            let after_release = release_marker.exists();
            let mut n = sink.lock().unwrap();
            let body = if n.is_empty() {
                first.clone()
            } else {
                rest.clone()
            };
            n.push(GatewayRequest497 { raw, after_release });
            drop(n);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    (format!("http://{addr}"), captured)
}

/// A bounded excerpt around `needle` in `raw` — the full bodies are mostly the system prompt, so a
/// failure message summarizes them instead of dumping megabytes.
fn excerpt_497(raw: &str, needle: &str) -> String {
    let Some(at) = raw.find(needle) else {
        return String::new();
    };
    let before: String = raw[..at]
        .chars()
        .rev()
        .take(80)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    let after: String = raw[at + needle.len()..].chars().take(80).collect();
    format!("{before}[{needle}]{after}")
}

/// A compact one-line-per-request picture of what the model gateway saw, for the failure message.
fn summarize_requests_497(requests: &[GatewayRequest497]) -> String {
    let mut out = String::new();
    for (i, req) in requests.iter().enumerate() {
        let carries = req.raw.contains(FOLLOWUP_497);
        out.push_str(&format!(
            "  request {i}: {} bytes, after_release={}, carries_followup={carries}\n",
            req.raw.len(),
            req.after_release
        ));
        if carries {
            out.push_str(&format!(
                "    excerpt: {}\n",
                excerpt_497(&req.raw, FOLLOWUP_497)
            ));
        }
    }
    out
}

/// The python SAGE node stand-in: answers every route Jack asks for, and HOLDS
/// `POST /v1/memory/submit` for `STUB497_SUBMIT_HOLD` seconds. Two markers make the commit window
/// observable at both edges: `STUB497_SUBMIT_MARKER` is dropped when the held submit ARRIVES (the
/// window opens, the commit is in flight) and `STUB497_SUBMIT_RELEASED` when the hold ENDS and the
/// 503 fence answer is finally written (the window closes, the commit is returning).
fn write_node_stub_497(home: &Path) -> PathBuf {
    let py = home.join("node_stub_497.py");
    std::fs::write(
        &py,
        "import json, os, sys, time\n\
         from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer\n\
         \n\
         host, _, port = sys.argv[1].rpartition(\":\")\n\
         marker = os.environ.get(\"STUB497_SUBMIT_MARKER\", \"\")\n\
         released = os.environ.get(\"STUB497_SUBMIT_RELEASED\", \"\")\n\
         hold = float(os.environ.get(\"STUB497_SUBMIT_HOLD\", \"0\"))\n\
         attempts = [0]\n\
         \n\
         class H(BaseHTTPRequestHandler):\n\
         \x20   protocol_version = \"HTTP/1.1\"\n\
         \x20   def log_message(self, *a):\n\
         \x20       pass\n\
         \x20   def _send(self, obj, code=200):\n\
         \x20       body = json.dumps(obj).encode()\n\
         \x20       self.send_response(code)\n\
         \x20       self.send_header(\"Content-Type\", \"application/json\")\n\
         \x20       self.send_header(\"Content-Length\", str(len(body)))\n\
         \x20       self.end_headers()\n\
         \x20       self.wfile.write(body)\n\
         \x20   def do_GET(self):\n\
         \x20       p = self.path.split(\"?\")[0]\n\
         \x20       if p == \"/v1/dashboard/health\":\n\
         \x20           self._send({\"status\": \"healthy\", \"memory_gate\": {\"enabled\": False, \"judges\": 0}})\n\
         \x20       elif p == \"/v1/memory/tasks\":\n\
         \x20           self._send({\"tasks\": [], \"items\": [], \"total_count\": 0})\n\
         \x20       else:\n\
         \x20           self._send({})\n\
         \x20   def do_POST(self):\n\
         \x20       n = int(self.headers.get(\"Content-Length\") or 0)\n\
         \x20       if n:\n\
         \x20           self.rfile.read(n)\n\
         \x20       p = self.path.split(\"?\")[0]\n\
         \x20       if p == \"/v1/memory/submit\":\n\
         \x20           attempts[0] += 1\n\
         \x20           if marker and attempts[0] == 1:\n\
         \x20               open(marker, \"w\").write(\"1\")\n\
         \x20               time.sleep(hold)\n\
         \x20               if released:\n\
         \x20                   open(released, \"w\").write(\"1\")\n\
         \x20           if attempts[0] <= 3:\n\
         \x20               self._send({\"title\": \"Signing key temporarily held\",\n\
         \x20                           \"detail\": \"the signing-key fence is held\",\n\
         \x20                           \"reason_code\": \"held\"}, 503)\n\
         \x20           else:\n\
         \x20               self._send({\"memory_id\": \"stub-497-1\", \"status\": \"committed\", \"committed\": True,\n\
         \x20                            \"ignored_fields\": []})\n\
         \x20       elif p in (\"/v1/memory/hybrid\", \"/v1/memory/query\"):\n\
         \x20           self._send({\"results\": [], \"total_count\": 0, \"filtered\": {}})\n\
         \x20       elif p == \"/v1/memory/pre-validate\":\n\
         \x20           self._send({\"valid\": True, \"accepted\": True, \"action\": \"accept\", \"reason\": \"ok\"})\n\
         \x20       elif p == \"/v1/embed\":\n\
         \x20           self._send({\"embedding\": [0.25] * 1536, \"len\": 1536})\n\
         \x20       elif p == \"/v1/agent/register\":\n\
         \x20           self._send({\"agent_id\": \"jack\", \"ok\": True})\n\
         \x20       else:\n\
         \x20           self._send({})\n\
         \n\
         class S(ThreadingHTTPServer):\n\
         \x20   allow_reuse_address = True\n\
         \x20   daemon_threads = True\n\
         \n\
         S((host, int(port)), H).serve_forever()\n",
    )
    .expect("write node stub (497)");
    let shell = home.join("sage-gui-497.sh");
    std::fs::write(
        &shell,
        "#!/bin/sh\n\
         if [ -z \"${REST_ADDR-}\" ]; then echo \"sage-gui 0.0.0-stub497\"; exit 0; fi\n\
         printf '{\"addr\":\"%s\",\"pid\":%s}' \"$REST_ADDR\" \"$$\" > \"$JACK_CONFIG_DIR/sage/jack-node.json\"\n\
         exec python3 \"$JACK_CONFIG_DIR/node_stub_497.py\" \"$REST_ADDR\"\n",
    )
    .expect("write node shell stub (497)");
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755));
    shell
}

/// A live REPL on a REAL sized pseudo-terminal: stdin is the keyboard, stdout is the pane.
///
/// #497: `script(1)` under a non-tty exec gave the TUI a 0x0 area, ratatui panicked on its first
/// draw (`Rect { x: 0, y: 0, width: 0, height: 0 }`) and the session never started. `forkpty` with
/// the winsize below is what makes the frame real, the same way `crates/jack-cli/tests/tui_pty.rs`
/// drives the shipped binary.
struct Session497 {
    master: std::os::unix::io::RawFd,
    pid: libc::pid_t,
    pane: Arc<Mutex<Vec<u8>>>,
}

/// The pty viewport: wide enough that no transcript row wraps out of the pane.
const COLS_497: u16 = 120;
const ROWS_497: u16 = 40;

/// Record workspace trust for `dir` under `home`, so no trust dialog greets the session (#202).
fn trust_dir_497(home: &Path, dir: &Path) {
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .current_dir(dir)
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .status()
        .expect("run jack --trust-workspace (497)");
    assert!(
        status.success(),
        "recording trust for {} must succeed",
        dir.display()
    );
}

impl Session497 {
    fn start(
        home: &Path,
        gateway_url: &str,
        node_stub: &Path,
        marker: &Path,
        released: &Path,
    ) -> Self {
        trust_dir_497(home, Path::new("."));
        let bin = env!("CARGO_BIN_EXE_jack");
        // The environment and argv are built HERE, in the parent: nothing between `forkpty` and
        // `execve` may allocate or take a lock (#442) — `forkpty` forks a multi-threaded test
        // process, and a std lock held by a sibling thread would arrive in the child held.
        let overrides: Vec<(std::ffi::OsString, std::ffi::OsString)> = vec![
            ("TERM".into(), "xterm-256color".into()),
            ("JACK_BASE_URL".into(), gateway_url.into()),
            ("JACK_MODEL".into(), "org/DeepSeek-V4.1-Flash".into()),
            ("JACK_API_KEY".into(), "test-key-497".into()),
            ("JACK_CONFIG_DIR".into(), home.as_os_str().to_owned()),
            ("HOME".into(), home.as_os_str().to_owned()),
            (
                "PATH".into(),
                std::env::var_os("PATH").unwrap_or_default().into(),
            ),
            ("JACK_SAGE_BIN".into(), node_stub.as_os_str().to_owned()),
            (
                "STUB497_SUBMIT_MARKER".into(),
                marker.as_os_str().to_owned(),
            ),
            (
                "STUB497_SUBMIT_RELEASED".into(),
                released.as_os_str().to_owned(),
            ),
            ("STUB497_SUBMIT_HOLD".into(), COMMIT_HOLD_497.into()),
            ("JACK_JUDGE_URL".into(), "http://127.0.0.1:9/".into()),
            (
                "JACK_EMBED_URL".into(),
                "http://127.0.0.1:9/v1/embeddings".into(),
            ),
            ("JACK_RETRY_WAIT_CAP_MS".into(), "1".into()),
            ("JACK_VERIFY_GATE".into(), "0".into()),
            ("JACK_THEME".into(), "dark".into()),
        ];
        let mut child_vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
            .filter(|(k, _)| !overrides.iter().any(|(own, _)| own == k))
            .collect();
        child_vars.extend(overrides);
        let envp: Vec<std::ffi::CString> = child_vars
            .into_iter()
            .map(|(k, v)| {
                let mut entry = k;
                entry.push("=");
                entry.push(v);
                std::ffi::CString::new(entry.into_vec()).expect("an env entry carries a NUL")
            })
            .collect();
        let mut envp_ptrs: Vec<*const std::ffi::c_char> = envp.iter().map(|c| c.as_ptr()).collect();
        envp_ptrs.push(std::ptr::null());
        let argv: Vec<std::ffi::CString> = [bin, "--debug", "--no-guardrails"]
            .iter()
            .map(|a| std::ffi::CString::new(*a).unwrap())
            .collect();
        let mut argv_ptrs: Vec<*const std::ffi::c_char> = argv.iter().map(|c| c.as_ptr()).collect();
        argv_ptrs.push(std::ptr::null());

        let mut master: libc::c_int = 0;
        let mut ws = libc::winsize {
            ws_row: ROWS_497,
            ws_col: COLS_497,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut ws as *mut libc::winsize,
            )
        };
        assert!(pid >= 0, "forkpty failed (497)");
        if pid == 0 {
            // Post-fork: syscalls only (#442).
            unsafe {
                libc::execve(argv[0].as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        let pane = Arc::new(Mutex::new(Vec::<u8>::new()));
        {
            let pane = Arc::clone(&pane);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    let n = unsafe {
                        libc::read(master, buf.as_mut_ptr() as *mut std::ffi::c_void, buf.len())
                    };
                    if n <= 0 {
                        break;
                    }
                    pane.lock().unwrap().extend_from_slice(&buf[..n as usize]);
                }
            });
        }
        Self { master, pid, pane }
    }

    fn pane(&self) -> String {
        String::from_utf8_lossy(&self.pane.lock().unwrap()).into_owned()
    }

    fn send(&mut self, bytes: &[u8]) {
        let mut off = 0;
        while off < bytes.len() {
            let n = unsafe {
                libc::write(
                    self.master,
                    bytes[off..].as_ptr() as *const std::ffi::c_void,
                    bytes.len() - off,
                )
            };
            if n > 0 {
                off += n as usize;
                continue;
            }
            if n == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            match err.kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
                _ => panic!("pty write failed after {off} bytes: {err} (497)"),
            }
        }
    }

    /// Type `text` and press Enter, with the short gap the dispatch reader needs.
    fn submit(&mut self, text: &str) {
        self.send(text.as_bytes());
        std::thread::sleep(Duration::from_millis(80));
        self.send(b"\r");
    }

    fn wait_until<F: Fn(&Self) -> bool>(&self, deadline: Duration, pred: F) -> bool {
        let started = Instant::now();
        while started.elapsed() < deadline {
            if pred(self) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        pred(self)
    }
}

impl Drop for Session497 {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
    }
}

/// gate — ACCEPTANCE (#497): a message sent while the post-turn SAGE submit is running is
/// delivered, not left queued forever — and delivered WHILE the commit is still in flight.
///
/// The window is made real at BOTH edges, not guessed: the node stub drops [`marker`] the instant
/// it receives `POST /v1/memory/submit`, holds the answer for [`COMMIT_HOLD_497`] seconds, and
/// drops [`released`] the moment the hold ends and the 503 fence answer is written. The follow-up
/// is typed while the first marker exists and the second does not, so the commit is PROVABLY in
/// flight and the turn's answer has already landed. The assertion is the model gateway's own
/// request log: some request carrying [`FOLLOWUP_497`] arrived BEFORE [`released`] existed — the
/// gateway stamps `after_release` at arrival, so this is an observed fact, not a wall-clock race.
#[test]
fn a_message_sent_while_the_post_turn_commit_runs_is_still_delivered() {
    let home = scratch_497("commit-window");
    std::fs::create_dir_all(home.join("sage")).expect("scratch sage dir (497)");
    let node_stub = write_node_stub_497(&home);
    let marker = home.join("submit_seen_497");
    let released = home.join("submit_released_497");

    // Turn 1: one `remember_fact` round (so the turn stages a durable record and the post-turn
    // commit has something to submit), then a plain answer.
    let first = sse_tool_497(
        "MEMCHECK_497 ",
        "call_497",
        "remember_fact",
        &serde_json::json!({
            "fact": "PROOF_497 a durable fact staged by the turn whose commit is held",
        })
        .to_string(),
    );
    let rest = sse_text_497(ANSWER_497);
    let (gateway_url, requests) = gateway_497(first, rest, released.clone());

    let mut sess = Session497::start(&home, &gateway_url, &node_stub, &marker, &released);

    let ready = sess.wait_until(READY_DEADLINE_497, |s| s.pane().contains("ready"));
    assert!(
        ready,
        "the session never became ready within {READY_DEADLINE_497:?}:\n{}",
        sess.pane()
    );

    // The turn: submit the first prompt and wait for the gateway to have answered it.
    sess.submit("go");
    let answered = sess.wait_until(COMMIT_DEADLINE_497, |_| requests.lock().unwrap().len() >= 2);
    assert!(
        answered,
        "the turn never reached its second model request (tool round → answer):\n{}\npane:\n{}",
        summarize_requests_497(&requests.lock().unwrap()),
        sess.pane()
    );

    // The post-turn commit must be IN FLIGHT before the follow-up is typed — the marker is the
    // stub's own evidence that `POST /v1/memory/submit` has arrived and is being held.
    let commit_started = sess.wait_until(COMMIT_DEADLINE_497, |_| marker.exists());
    assert!(
        commit_started,
        "the post-turn commit never submitted to SAGE within {COMMIT_DEADLINE_497:?}, so this test \
         never opened its window (#497): marker = {:?}, pane:\n{}",
        marker.exists(),
        sess.pane()
    );

    // INTO the window: the operator's next message, while the commit is still held. The window
    // must still be open at the instant it is typed, or the test proves nothing about #497.
    assert!(
        !released.exists(),
        "the commit window closed before the follow-up could be typed (#497): the stub already \
         released its held submit at {released:?}\npane:\n{}",
        sess.pane()
    );
    sess.submit(FOLLOWUP_497);

    // Stop as soon as either the window closes (the stub released its held answer, so no further
    // in-window request can ever arrive) or an in-window request carrying the follow-up is seen.
    let window_bounded = sess.wait_until(RELEASE_DEADLINE_497, |_| {
        released.exists()
            || requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.raw.contains(FOLLOWUP_497) && !r.after_release)
    });
    assert!(
        window_bounded,
        "neither the follow-up arrived nor the stub released its submit within \
         {RELEASE_DEADLINE_497:?} (#497): released = {:?}\n{}\npane:\n{}",
        released.exists(),
        summarize_requests_497(&requests.lock().unwrap()),
        sess.pane()
    );

    // Diagnostic wait: did the follow-up reach the model at all, even too late?
    let delivered_any = sess.wait_until(DELIVERY_DEADLINE_497, |_| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.raw.contains(FOLLOWUP_497))
    });

    // THE ASSERTION: the follow-up reached the model WHILE the commit was still held. The gateway
    // stamps `after_release` at arrival, so this is an observed ordering, not a clock race: the
    // request arrived before the `released` marker existed, i.e. before the stub answered the held
    // submit. A message that only arrives after the commit returned is exactly the #497 loss the
    // pane promised would not happen ("queued — the model sees it at the next tool call").
    let snapshot = requests.lock().unwrap().clone();
    let hits: Vec<&GatewayRequest497> = snapshot
        .iter()
        .filter(|r| r.raw.contains(FOLLOWUP_497))
        .collect();
    let in_window = hits.iter().any(|r| !r.after_release);
    assert!(
        in_window,
        "a message sent while the post-turn commit was held did NOT reach the model until the \
         commit had returned (#497): no gateway request carrying {FOLLOWUP_497} arrived before \
         the stub released its held POST /v1/memory/submit.\n\
         window opened when {marker:?} appeared and closed when {released:?} appeared \
         (released={}).\n\
         delivered at all: {delivered_any}; requests carrying the follow-up: {} \
         (after_release flags: {:?}).\n\
         gateway log:\n{}\npane:\n{}",
        released.exists(),
        hits.len(),
        hits.iter().map(|h| h.after_release).collect::<Vec<_>>(),
        summarize_requests_497(&snapshot),
        sess.pane()
    );
}
