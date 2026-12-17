#![cfg(all(unix, feature = "live-transport"))]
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
//! flight — the stub drops a marker file when the submit arrives), answers the model with one
//! `remember_fact` round followed by a plain answer, then types the follow-up message INTO that
//! window. The assertion is the operator's own: the message reaches the model (some later gateway
//! request carries its text) before [`DELIVERY_DEADLINE_497`].

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the node stub holds `POST /v1/memory/submit`, so the operator's message can be typed
/// while the post-turn commit is provably running.
const COMMIT_HOLD_497: &str = "6";

/// How long the message may take to reach the model once the commit has been released. The commit
/// holds for [`COMMIT_HOLD_497`] s and the retry/read-back tail after it, so this is generous.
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

/// A scripted model gateway: the first request gets `first`, every later one `rest`, and EVERY
/// request body is recorded so the assertion can look for the follow-up message.
fn gateway_497(first: String, rest: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway (497)");
    let addr = listener.local_addr().expect("mock gateway addr (497)");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&captured);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let raw = read_full_request_497(&mut sock);
            let mut n = sink.lock().unwrap();
            let body = if n.is_empty() {
                first.clone()
            } else {
                rest.clone()
            };
            n.push(raw);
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

/// The python SAGE node stand-in: answers every route Jack asks for, and HOLDS
/// `POST /v1/memory/submit` for `STUB497_SUBMIT_HOLD` seconds after dropping the
/// `STUB497_SUBMIT_MARKER` file — the marker is what makes the commit window observable.
fn write_node_stub_497(home: &Path) -> PathBuf {
    let py = home.join("node_stub_497.py");
    std::fs::write(
        &py,
        "import json, os, sys, time\n\
         from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer\n\
         \n\
         host, _, port = sys.argv[1].rpartition(\":\")\n\
         marker = os.environ.get(\"STUB497_SUBMIT_MARKER\", \"\")\n\
         hold = float(os.environ.get(\"STUB497_SUBMIT_HOLD\", \"0\"))\n\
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
         \x20           if marker:\n\
         \x20               open(marker, \"w\").write(\"1\")\n\
         \x20           time.sleep(hold)\n\
         \x20           self._send({\"memory_id\": \"stub-497-1\", \"status\": \"committed\", \"committed\": True,\n\
         \x20                      \"ignored_fields\": []})\n\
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

/// A live REPL on a pty, driven through `script(1)`: stdin is the keyboard, stdout is the pane.
struct Session497 {
    child: Child,
    pane: Arc<Mutex<String>>,
}

impl Session497 {
    fn start(home: &Path, gateway_url: &str, node_stub: &Path, marker: &Path) -> Self {
        let bin = env!("CARGO_BIN_EXE_jack");
        let mut cmd = Command::new("script");
        cmd.arg("-q")
            .arg("-c")
            .arg(format!("{bin} --debug"))
            .arg("/dev/null");
        cmd.env_clear();
        cmd.env("HOME", home)
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("JACK_CONFIG_DIR", home)
            .env("JACK_SAGE_BIN", node_stub)
            .env("STUB497_SUBMIT_MARKER", marker)
            .env("STUB497_SUBMIT_HOLD", COMMIT_HOLD_497)
            .env("JACK_BASE_URL", gateway_url)
            .env("JACK_API_KEY", "test-key-497")
            .env("JACK_JUDGE_URL", "http://127.0.0.1:9/")
            .env("JACK_EMBED_URL", "http://127.0.0.1:9/v1/embeddings");
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn script(1) session (497)");
        let pane = Arc::new(Mutex::new(String::new()));
        for which in [0usize, 1] {
            let mut stream: Box<dyn Read + Send> = if which == 0 {
                Box::new(child.stdout.take().expect("stdout (497)"))
            } else {
                Box::new(child.stderr.take().expect("stderr (497)"))
            };
            let sink = Arc::clone(&pane);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            });
        }
        Self { child, pane }
    }

    fn pane(&self) -> String {
        self.pane.lock().unwrap().clone()
    }

    fn send(&mut self, bytes: &[u8]) {
        let stdin = self.child.stdin.as_mut().expect("session stdin (497)");
        let _ = stdin.write_all(bytes);
        let _ = stdin.flush();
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
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// gate — ACCEPTANCE (#497): a message sent while the post-turn SAGE submit is running is
/// delivered, not left queued forever.
///
/// The window is made real, not guessed: the node stub drops [`marker`] the instant it receives
/// `POST /v1/memory/submit` and then holds the response for [`COMMIT_HOLD_497`] seconds, so the
/// follow-up is typed while the commit is PROVABLY in flight and the turn's answer has already
/// landed. The assertion is the model gateway's own request log: some request after the commit
/// carries [`FOLLOWUP_497`].
#[test]
fn a_message_sent_while_the_post_turn_commit_runs_is_still_delivered() {
    let home = scratch_497("commit-window");
    std::fs::create_dir_all(home.join("sage")).expect("scratch sage dir (497)");
    let node_stub = write_node_stub_497(&home);
    let marker = home.join("submit_seen_497");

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
    let (gateway_url, requests) = gateway_497(first, rest);

    let mut sess = Session497::start(&home, &gateway_url, &node_stub, &marker);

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
        "the turn never reached its second model request (tool round → answer): requests = {:#?}\n\
         pane:\n{}",
        requests.lock().unwrap(),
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

    // INTO the window: the operator's next message, while the commit is still held.
    sess.submit(FOLLOWUP_497);

    // The assertion: the message reaches the model — some gateway request carries it.
    let delivered = sess.wait_until(DELIVERY_DEADLINE_497, |_| {
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|raw| raw.contains(FOLLOWUP_497))
    });
    let bodies = requests.lock().unwrap().clone();
    assert!(
        delivered,
        "a message sent while the post-turn commit ran was never delivered to the model (#497): \
         {} gateway requests, none carrying {FOLLOWUP_497}:\n{bodies:#?}\n\npane:\n{}",
        bodies.len(),
        sess.pane()
    );
}
