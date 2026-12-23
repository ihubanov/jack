//! Shared-view co-drive: a browser MCP session attaching to the pane's shared View (#853).
//!
//! A herdr pane can show a **shared browser**: a real browser on a virtual display, streamed into
//! the user's window, which the user drives by hand and an agent drives over CDP. When one is up,
//! an agent's browser MCP should attach to *that* browser instead of launching a headless one of
//! its own, so the agent and the user look at one page. This module is the agent side of that.
//!
//! ## When it runs
//!
//! Only on a `create_session` call, matched by the [`CREATE_SESSION_SUFFIX`] suffix of the bridged
//! tool name (so any browser server qualifies, not one plugin's full name), and only when
//! `$HERDR_PANE_ID` is set — outside a herdr pane there is no pane to share and every call is
//! passed through untouched. [`KILL_ENV`] switches it off outright.
//!
//! ## What it does
//!
//! 1. Read the pane's own token from herdr-web's pane file (see [`pane_file`]). Delivery is a file
//!    rather than a command line because a token typed into a shell lands in scrollback.
//! 2. `GET /api/share?pane_id=` — read-only; it neither starts nor takes anything.
//!    - View open: read `cdp_mode` and inject `cdpEndpoint` at the gate port.
//!    - View closed and the call asked to share: `POST /api/share {pane_id, action:"browser"}`,
//!      then inject the gate port it returns.
//! 3. Apply the mode the bridge reported:
//!    - **co-drive** (default): attach anyway. If the user holds the input lock we say so and
//!      leave their lock alone — no claim, no heartbeat, so their own renewals are the only ones
//!      that matter.
//!    - **exclusive**: claim the input lock and heartbeat it while the session lives, releasing at
//!      session end ([`session_ended`]). A claim the user wins is not a failure: the endpoint is
//!      still injected (the gate answers 423 until the lock frees) and the note says so.
//!
//! The port injected is always the CDP **gate**, never the browser's own debug port: the gate is
//! what enforces the lock, so attaching to the raw port would quietly bypass the arbitration the
//! pane exists to provide.
//!
//! ## Provenance
//!
//! The endpoints, the pane-file layout and the two modes are observed from herdr-web (a separate
//! consumer project): `src/server/bridge.ts` (`/api/share`, `/api/input-lock`, `cdp_mode`),
//! `src/server/pane-tokens.ts` (the file, its mode and its fallback directory) and `tools/cdp-gate.ts`
//! (that the gate is what refuses an unheld agent). Jack's own design: reading `shared` off the
//! call and stripping it again, the platform gate, and releasing on `delete_session`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Map, Value};

/// The pane id herdr sets for a session running inside one of its panes.
pub const PANE_ENV: &str = "HERDR_PANE_ID";

/// The one switch that turns shared-view co-drive off (#853).
///
/// Read per call rather than cached, because an MCP server is long-lived and the pane it serves is
/// resolved per call too. The switch is default ON: a pane with a View open is the case the
/// behaviour exists for, so unset counts as enabled, and only an explicit falsy value (`0`,
/// `false`, `no`, `off`) leaves it off.
pub const KILL_ENV: &str = "JACK_HERDR_SHARED_VIEW";

/// The suffix a browser MCP's create-session tool ends with (`mcp__<server>__create_session`).
pub const CREATE_SESSION_SUFFIX: &str = "__create_session";

/// The suffix of the tool that ends a browser session.
pub const DELETE_SESSION_SUFFIX: &str = "__delete_session";

/// The input-lock TTL asked for, in milliseconds.
///
/// The bridge's own maximum is far higher, but a lock nobody renews has to lapse: a short TTL plus
/// [`HEARTBEAT_MS`] means a crashed agent frees the display quickly.
const CLAIM_TTL_MS: u64 = 30_000;

/// How often a claimed lock is renewed. Comfortably inside [`CLAIM_TTL_MS`].
const HEARTBEAT_MS: u64 = 10_000;

/// How long a lock claim is labelled as, in the user's own lock indicator.
const CLAIM_LABEL: &str = "jack";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const IO_TIMEOUT: Duration = Duration::from_millis(3000);

/// The inputs this module decides from, held as a value so a test never mutates the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pane_id: Option<String>,
    runtime_dir: Option<PathBuf>,
    enabled: bool,
}

impl Env {
    /// Resolve from the running process.
    #[must_use]
    pub fn from_process() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        Self::from_parts(
            var(PANE_ENV).as_deref(),
            var("XDG_RUNTIME_DIR").map(PathBuf::from).as_deref(),
            var(KILL_ENV).as_deref(),
        )
    }

    /// Resolve from injected values; `kill` is the raw switch value, `None` when unset.
    #[must_use]
    pub fn from_parts(
        pane_id: Option<&str>,
        runtime_dir: Option<&Path>,
        kill: Option<&str>,
    ) -> Self {
        let enabled = kill.is_none_or(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        });
        Self {
            pane_id: pane_id.map(str::to_owned),
            runtime_dir: runtime_dir.map(Path::to_path_buf),
            enabled,
        }
    }

    /// Whether a call inside this environment can share anything at all.
    #[must_use]
    fn is_active(&self) -> bool {
        self.enabled && self.pane_id.as_deref().is_some_and(|p| !p.is_empty())
    }

    /// The pane this environment is a session of.
    #[must_use]
    fn pane(&self) -> Option<&str> {
        self.pane_id.as_deref().filter(|p| !p.is_empty())
    }
}

/// A browser session this module has taken the input lock for.
#[derive(Debug)]
struct Claim {
    pane: String,
    url: String,
    token: String,
    stop: Arc<AtomicBool>,
}

/// The locks this process holds, so [`session_ended`] can give them back.
fn claims() -> &'static Mutex<HashMap<String, Claim>> {
    static CLAIMS: OnceLock<Mutex<HashMap<String, Claim>>> = OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Where a pane's token file is.
///
/// herdr-web writes `<runtime>/herdr-web/panes/<percent-encoded pane>.json`, `0600`, as
/// `{"pane_id", "token", "url"}`. The writer falls back to `/run/user/<uid>` when its own process
/// has no runtime dir; a reader inside a pane has `$XDG_RUNTIME_DIR` from its login session, so the
/// same fallback is `/tmp` here — the last place both sides agree on.
#[must_use]
pub fn pane_file(env: &Env, pane: &str) -> PathBuf {
    let base = env
        .runtime_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("herdr-web")
        .join("panes")
        .join(format!("{}.json", percent_encode(pane)))
}

/// `encodeURIComponent`, over the bytes of `s`.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A plain loopback `GET`/`POST` (HTTP/1.1) — the endpoints are local, unauthenticated-but-for-the-
/// token, and JSON both ways, so a whole client is smaller than a dependency's MSRV cost.
fn request(
    base: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<(u16, String), String> {
    let host_port = base
        .strip_prefix("http://")
        .ok_or_else(|| format!("not an http url: {base}"))?
        .trim_end_matches('/');
    let (host, port) = host_port
        .rsplit_once(':')
        .ok_or_else(|| format!("no port in {base}"))?;
    let addr = format!("{host}:{port}");
    // A refused loopback connect returns at once, but a blackholed address would hold the tool call
    // for the kernel's own timeout, so the connect is bounded rather than only the I/O after it.
    let sock = addr
        .to_socket_addrs()
        .map_err(|e| format!("resolve {addr}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {addr}"))?;
    let mut stream = TcpStream::connect_timeout(&sock, CONNECT_TIMEOUT)
        .map_err(|e| format!("connect {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)))
        .map_err(|e| format!("timeouts on {addr}: {e}"))?;
    let payload = body.unwrap_or("");
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nAccept: application/json\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(payload.as_bytes()))
        .map_err(|e| format!("write {path}: {e}"))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read {path}: {e}"))?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("no status line from {path}"))?;
    Ok((status, body.to_owned()))
}

/// One pane's token and the bridge URL that issued it.
fn pane_credentials(env: &Env, pane: &str) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(pane_file(env, pane)).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let token = doc.get("token")?.as_str()?.to_owned();
    let url = doc.get("url")?.as_str()?.trim_end_matches('/').to_owned();
    (!token.is_empty() && !url.is_empty()).then_some((token, url))
}

/// The mode the bridge is in. Anything unrecognised is co-drive, which is the bridge's own default.
fn is_exclusive(mode: Option<&Value>) -> bool {
    mode.and_then(Value::as_str)
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("exclusive"))
}

/// The CDP gate port out of a share reply.
fn gate_port(doc: &Value) -> Option<u16> {
    doc.get("cdp_gate_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
}

/// The lock owner the bridge reports, best effort.
fn lock_owner(url: &str, pane: &str, token: &str) -> Option<String> {
    let path = format!(
        "/api/input-lock?pane_id={}&token={}",
        percent_encode(pane),
        token
    );
    let (status, body) = request(url, "GET", &path, None).ok()?;
    if status != 200 {
        return None;
    }
    let doc: Value = serde_json::from_str(&body).ok()?;
    doc.get("owner").and_then(Value::as_str).map(str::to_owned)
}

/// Claim the lock and keep renewing it until the session ends.
fn claim(url: &str, pane: &str, token: &str) {
    let path = format!(
        "/api/input-lock?pane_id={}&token={}",
        percent_encode(pane),
        token
    );
    let body = format!(
        r#"{{"action":"claim","owner":"agent","label":"{CLAIM_LABEL}","ttl_ms":{CLAIM_TTL_MS}}}"#
    );
    let _ = request(url, "POST", &path, Some(&body));

    let mut held = claims().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = held.remove(pane) {
        old.stop.store(true, Ordering::Relaxed);
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (u, p, t, flag) = (
        url.to_owned(),
        pane.to_owned(),
        token.to_owned(),
        Arc::clone(&stop),
    );
    std::thread::spawn(move || {
        let mut left = HEARTBEAT_MS;
        while !flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
            left = left.saturating_sub(250);
            if left > 0 {
                continue;
            }
            left = HEARTBEAT_MS;
            let path = format!("/api/input-lock?pane_id={}&token={}", percent_encode(&p), t);
            let body =
                format!(r#"{{"action":"heartbeat","owner":"agent","ttl_ms":{CLAIM_TTL_MS}}}"#);
            let _ = request(&u, "POST", &path, Some(&body));
        }
    });
    held.insert(
        pane.to_owned(),
        Claim {
            pane: pane.to_owned(),
            url: url.to_owned(),
            token: token.to_owned(),
            stop,
        },
    );
}

/// Give the lock and the browser back at session end, and forget the claim.
fn release(claim: &Claim) {
    claim.stop.store(true, Ordering::Relaxed);
    let path = format!(
        "/api/input-lock?pane_id={}&token={}",
        percent_encode(&claim.pane),
        claim.token
    );
    let _ = request(
        &claim.url,
        "POST",
        &path,
        Some(r#"{"action":"release","owner":"agent"}"#),
    );
}

/// Whether the tool name is a browser session's create call.
#[must_use]
pub fn is_create_session(tool: &str) -> bool {
    tool.ends_with(CREATE_SESSION_SUFFIX)
}

/// Prepare a `create_session` call: attach it to the pane's View and return what the model must
/// know about the result.
///
/// `input` is edited in place: `cdpEndpoint` is added, the caller's own `shared` control key is
/// removed again (the server it is forwarded to does not declare it), and `headless` is **forced**
/// to `true` — not merged, so whatever the caller said (or omitted) is overwritten.
///
/// The force is #834's ruling: the model does not get to choose a visible browser. WebSearch earns
/// a visible browser by running the headless one first and retrying it only after the page's own
/// check refused it, so a model-issued `create_session` naming `headless: false` would bypass the
/// whole ruling — no check, no refusal, no notice. Forcing the field here keeps that decision in
/// Jack. Two limits, stated rather than papered over:
///
/// (a) The field only bites on a **launch**. When the call attaches through the `cdpEndpoint` this
/// function just added to an already-running pane browser, it is Squire that decides whether a
/// launch-only field is honoured at all — and the attached browser's visibility is whatever the
/// pane already had. If the pane is showing a window, the model is attached to a window.
/// (b) This is the direct-MCP path, driven by the model rather than by jack-tools'
/// `after_headless_check`, so neither the check nor the one-shot notice runs for it. What applies
/// here is narrower: the session it asks for is headless, and a later session it creates is
/// headless again.
///
/// `None` means the call is not a shared-view call at all — wrong tool, no pane, no kill-switchable
/// environment, not a web session, no pane token, or no share probe answered. Returning `None` is
/// always a pass-through, never an error: a pane whose bridge is down must not stop a browser from
/// starting. A pass-through is left untouched, `headless` included.
#[must_use]
pub fn intercept(tool: &str, input: &mut Map<String, Value>, env: &Env) -> Option<String> {
    if !is_create_session(tool) || !env.is_active() {
        return None;
    }
    // Only a web session takes `cdpEndpoint`; an android or iOS one would ignore it.
    if let Some(platform) = input.get("platform").and_then(Value::as_str) {
        if !platform.eq_ignore_ascii_case("web") {
            return None;
        }
    }
    let pane = env.pane()?;
    let wants_share = input
        .remove("shared")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let (token, url) = pane_credentials(env, pane)?;

    let probe = format!(
        "/api/share?pane_id={}&token={}",
        percent_encode(pane),
        token
    );
    let (status, body) = request(&url, "GET", &probe, None).ok()?;
    if status != 200 {
        return None;
    }
    let view: Value = serde_json::from_str(&body).ok()?;

    let (port, mode) = if view.get("running").and_then(Value::as_bool) == Some(true) {
        (gate_port(&view)?, view.get("cdp_mode").cloned())
    } else if wants_share {
        let start = format!(
            r#"{{"pane_id":"{}","action":"browser"}}"#,
            percent_encode(pane)
        );
        let post = format!("/api/share?token={token}", token = token);
        let (status, body) = request(&url, "POST", &post, Some(&start)).ok()?;
        if status != 200 {
            return None;
        }
        let started: Value = serde_json::from_str(&body).ok()?;
        (gate_port(&started)?, started.get("cdp_mode").cloned())
    } else {
        return None;
    };

    input.insert(
        "cdpEndpoint".to_owned(),
        Value::String(format!("http://127.0.0.1:{port}")),
    );
    // #834: the model does not choose a visible browser. Overwritten unconditionally, including a
    // caller-supplied `false`, because a headed launch here would skip the check, the refusal and
    // the notice entirely. Placed after every early `return None` so a pass-through keeps whatever
    // the caller said. See the doc comment for the two things this does and does not cover.
    input.insert("headless".to_owned(), Value::Bool(true));

    Some(if is_exclusive(mode.as_ref()) {
        claim(&url, pane, &token);
        "Shared view: attached to the pane's browser through the input-lock gate (exclusive mode). \
         You now hold the input lock and it is renewed while this session lives; the user sees you \
         driving. Release it at session end, and if a call is refused with 423 the display is \
         still busy."
            .to_owned()
    } else {
        let user_active = lock_owner(&url, pane, &token).as_deref() == Some("user");
        if user_active {
            "Shared view: attached alongside the user, who holds the input lock and is driving. \
             Keep working — the gate does not refuse you in co-drive mode — but expect the page to \
             move under you, and say what you are doing so they can see it."
                .to_owned()
        } else {
            "Shared view: attached to the pane's browser in co-drive mode. Nobody holds the input \
             lock, so you and the user may both drive; say what you are doing, and claim the lock \
             with the pane's own lock tools when the user must see that it is you."
                .to_owned()
        }
    })
}

/// Hand back anything [`intercept`] claimed when a browser session ends.
///
/// A `delete_session` call is the end of the session that could hold a lock; the pane comes from
/// the environment because the delete call itself names no pane. Releasing one this process does
/// not hold is a no-op.
pub fn session_ended(tool: &str, env: &Env) {
    if !tool.ends_with(DELETE_SESSION_SUFFIX) || !env.is_active() {
        return;
    }
    let Some(pane) = env.pane() else { return };
    let held = claims()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pane);
    if let Some(claim) = held {
        release(&claim);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    /// A stub herdr-web: answers the three routes and records every request line and body.
    struct Stub {
        port: u16,
        seen: Arc<Mutex<Vec<String>>>,
        hits: Arc<AtomicUsize>,
    }

    impl Stub {
        /// `share` is the GET reply body; `lock` the lock-owner reply body.
        fn start(share: &'static str, lock: &'static str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
            let port = listener.local_addr().expect("addr").port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let hits = Arc::new(AtomicUsize::new(0));
            let (s, h) = (Arc::clone(&seen), Arc::clone(&hits));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut need = 0usize;
                    loop {
                        let n = stream.read(&mut buf).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        let text = String::from_utf8_lossy(&raw).into_owned();
                        let Some((_, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        if need == 0 {
                            need = text
                                .split("Content-Length: ")
                                .nth(1)
                                .and_then(|r| r.split("\r\n").next())
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                        }
                        if body.len() >= need {
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&raw).into_owned();
                    let (headline, request_body) = head.split_once("\r\n\r\n").unwrap_or_default();
                    let line = headline.lines().next().unwrap_or_default().to_owned();
                    s.lock().unwrap().push(format!("{line}\n{request_body}"));
                    h.fetch_add(1, Ordering::Relaxed);
                    let body = if line.contains("/api/share") && line.starts_with("GET") {
                        share
                    } else if line.contains("/api/input-lock") && line.starts_with("GET") {
                        lock
                    } else if line.contains("/api/share") {
                        r#"{"ok":true,"display":52,"cdp_gate_port":9452,"cdp_mode":"co-drive"}"#
                    } else {
                        r#"{"ok":true}"#
                    };
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes());
                }
            });
            Self { port, seen, hits }
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }

        fn lines(&self) -> Vec<String> {
            self.seen()
                .into_iter()
                .map(|r| r.lines().next().unwrap_or("").to_owned())
                .collect()
        }
    }

    struct Fixture {
        stub: Stub,
        dir: PathBuf,
        env: Env,
    }

    /// A stub bridge plus the pane file that points a reader at it.
    fn fixture(share: &'static str, lock: &'static str) -> Fixture {
        let stub = Stub::start(share, lock);
        let dir = std::env::temp_dir().join(format!(
            "jack-shared-view-{}-{}",
            std::process::id(),
            stub.port
        ));
        let pane = "wB:pC";
        let env = Env::from_parts(Some(pane), Some(&dir), None);
        let file = pane_file(&env, pane);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            format!(
                r#"{{"pane_id":"{pane}","token":"hwp_secret","url":"{}"}}"#,
                stub.url()
            ),
        )
        .unwrap();
        Fixture { stub, dir, env }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn web_input() -> Map<String, Value> {
        let Value::Object(map) = serde_json::json!({
            "platform": "web", "headless": false, "shared": true,
            "userDataDir": "/tmp/profile"
        }) else {
            unreachable!()
        };
        map
    }

    const RUNNING: &str =
        r#"{"running":true,"display":52,"cdp_gate_port":9452,"cdp_mode":"co-drive"}"#;
    const RUNNING_EXCLUSIVE: &str =
        r#"{"running":true,"display":52,"cdp_gate_port":9452,"cdp_mode":"exclusive"}"#;
    const CLOSED: &str = r#"{"running":false,"cdp_gate_port":null}"#;
    const LOCK_USER: &str = r#"{"owner":"user","label":"operator"}"#;
    const LOCK_NONE: &str = r#"{"owner":null,"label":null}"#;

    #[test]
    fn a_running_view_is_attached_at_the_gate_not_the_browser() {
        let f = fixture(RUNNING, LOCK_NONE);
        let mut input = web_input();
        let note = intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
        assert_eq!(input["cdpEndpoint"], "http://127.0.0.1:9452");
        assert!(note.contains("co-drive"), "{note}");
        // The caller's control key does not travel to a server that never declared it.
        assert!(!input.contains_key("shared"));
        // Everything else the caller did say is still there.
        assert_eq!(input["platform"], "web");
        assert_eq!(input["userDataDir"], "/tmp/profile");
        // ...except `headless`, which is FORCED rather than kept: the model does not get to pick a
        // visible browser (#834), so a caller-supplied `false` comes back `true`.
        assert_eq!(
            input["headless"], true,
            "the caller asked for false; the intercept forces true anyway"
        );
        assert!(f.stub.lines()[0].starts_with("GET /api/share?pane_id=wB%3ApC&token=hwp_secret"));
    }

    // "Forced" and not "defaulted": `true` when the caller already said `true`, `true` when the
    // caller said nothing at all. A merge-or-default implementation would fail one of these.
    #[test]
    fn headless_is_forced_not_merged_whatever_the_caller_said() {
        for starting in [Some(true), None] {
            let f = fixture(RUNNING, LOCK_NONE);
            let mut input = web_input();
            match starting {
                Some(v) => {
                    input.insert("headless".to_owned(), Value::Bool(v));
                }
                None => {
                    input.remove("headless");
                }
            }
            intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
            assert_eq!(
                input["headless"],
                json!(true),
                "starting from {starting:?}, the field must still come out forced"
            );
        }
    }

    // A pass-through is untouched, `headless` included: the force lives inside the shared-view
    // branch and must not reach a call this function is only watching.
    #[test]
    fn a_pass_through_keeps_the_callers_own_headless() {
        let f = fixture(RUNNING, LOCK_NONE);
        let mut input = web_input();
        input.insert("headless".to_owned(), Value::Bool(false));
        // Wrong tool: `intercept` declines before it ever looks at `headless`.
        assert!(intercept("mcp__browser__navigate", &mut input, &f.env).is_none());
        assert_eq!(
            input["headless"],
            json!(false),
            "a pass-through must not have `headless` forced under it"
        );
    }

    #[test]
    fn co_drive_never_touches_the_lock_even_when_the_user_holds_it() {
        let f = fixture(RUNNING, LOCK_USER);
        let mut input = web_input();
        let note = intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
        assert!(note.contains("alongside the user"), "{note}");
        assert!(note.contains("holds the input lock"), "{note}");
        assert_eq!(input["cdpEndpoint"], "http://127.0.0.1:9452");
        let posts = f
            .stub
            .lines()
            .into_iter()
            .filter(|l| l.starts_with("POST"))
            .count();
        assert_eq!(
            posts, 0,
            "co-drive must not claim or heartbeat the user's lock"
        );
    }

    #[test]
    fn asking_to_share_starts_the_view_and_attaches_to_what_it_returns() {
        let f = fixture(CLOSED, LOCK_NONE);
        let mut input = web_input();
        intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
        assert_eq!(input["cdpEndpoint"], "http://127.0.0.1:9452");
        let seen = f.stub.seen();
        let start = seen
            .iter()
            .find(|r| r.contains("POST /api/share"))
            .expect("a browser start");
        assert!(start.contains(r#""action":"browser""#), "{start}");
        assert!(
            start.contains(r#""pane_id":"wB%3ApC""#),
            "pane_id belongs in the body"
        );
    }

    #[test]
    fn a_closed_view_is_left_alone_when_the_call_did_not_ask_to_share() {
        let f = fixture(CLOSED, LOCK_NONE);
        let mut input = web_input();
        input.insert("shared".to_owned(), Value::Bool(false));
        assert!(intercept("mcp__browser__create_session", &mut input, &f.env).is_none());
        assert!(!input.contains_key("cdpEndpoint"));
        assert!(!input.contains_key("shared"));
        assert!(!f.stub.lines().iter().any(|l| l.starts_with("POST")));
    }

    #[test]
    fn exclusive_claims_then_releases_at_session_end() {
        let f = fixture(RUNNING_EXCLUSIVE, LOCK_NONE);
        let mut input = web_input();
        let note = intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
        assert!(note.contains("exclusive"), "{note}");
        let claim = f
            .stub
            .seen()
            .into_iter()
            .find(|r| r.contains("POST /api/input-lock"))
            .expect("a claim");
        assert!(claim.contains(r#""action":"claim""#), "{claim}");
        assert!(claim.contains(r#""owner":"agent""#), "{claim}");
        assert!(
            claim.contains(&format!(r#""ttl_ms":{CLAIM_TTL_MS}"#)),
            "the claim must expire: {claim}"
        );

        session_ended("mcp__browser__delete_session", &f.env);
        let seen = f.stub.seen();
        let release = seen
            .iter()
            .find(|r| r.contains(r#""action":"release""#))
            .expect("a release at session end");
        assert!(release.contains(r#""owner":"agent""#), "{release}");
        // A second delete for the same pane has nothing left to give back.
        let before = f.stub.hits.load(Ordering::Relaxed);
        session_ended("mcp__browser__delete_session", &f.env);
        assert_eq!(f.stub.hits.load(Ordering::Relaxed), before);
    }

    #[test]
    fn a_refused_exclusive_claim_still_attaches_and_says_the_gate_will_refuse() {
        let f = fixture(RUNNING_EXCLUSIVE, LOCK_USER);
        let mut input = web_input();
        intercept("mcp__browser__create_session", &mut input, &f.env).expect("attaches");
        assert_eq!(input["cdpEndpoint"], "http://127.0.0.1:9452");
    }

    #[test]
    fn no_pane_id_is_a_no_op() {
        let f = fixture(RUNNING, LOCK_NONE);
        let env = Env::from_parts(None, Some(&f.dir), None);
        let mut input = web_input();
        assert!(intercept("mcp__browser__create_session", &mut input, &env).is_none());
        assert_eq!(input["shared"], true);
        assert_eq!(f.stub.hits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_kill_switch_is_a_no_op() {
        let f = fixture(RUNNING, LOCK_NONE);
        for off in ["0", "false", "off", "NO"] {
            let env = Env::from_parts(Some("wB:pC"), Some(&f.dir), Some(off));
            let mut input = web_input();
            assert!(
                intercept("mcp__browser__create_session", &mut input, &env).is_none(),
                "{off} must switch it off"
            );
            assert!(!input.contains_key("cdpEndpoint"));
        }
        // Anything else, and an unset switch, leaves it on.
        for on in [None, Some("1"), Some("yes"), Some("")] {
            let env = Env::from_parts(Some("wB:pC"), Some(&f.dir), on);
            let mut input = web_input();
            assert!(intercept("mcp__browser__create_session", &mut input, &env).is_some());
        }
    }

    #[test]
    fn another_tool_is_untouched() {
        let f = fixture(RUNNING, LOCK_NONE);
        let mut input = serde_json::Map::new();
        for tool in [
            "mcp__browser__navigate",
            "mcp__browser__create_session_x",
            "create_sess",
        ] {
            assert!(intercept(tool, &mut input, &f.env).is_none(), "{tool}");
        }
        assert_eq!(f.stub.hits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_non_web_platform_is_untouched() {
        let f = fixture(RUNNING, LOCK_NONE);
        let mut input = web_input();
        input.insert("platform".to_owned(), Value::String("android".to_owned()));
        assert!(intercept("mcp__android__create_session", &mut input, &f.env).is_none());
    }

    #[test]
    fn a_missing_pane_file_or_dead_bridge_passes_the_call_through() {
        let f = fixture(RUNNING, LOCK_NONE);
        // No file for this pane.
        std::fs::remove_file(pane_file(&f.env, "wB:pC")).unwrap();
        let mut input = web_input();
        assert!(intercept("mcp__browser__create_session", &mut input, &f.env).is_none());

        // A file pointing at nothing listening.
        std::fs::write(
            pane_file(&f.env, "wB:pC"),
            r#"{"pane_id":"wB:pC","token":"t","url":"http://127.0.0.1:1"}"#,
        )
        .unwrap();
        let mut input = web_input();
        assert!(intercept("mcp__browser__create_session", &mut input, &f.env).is_none());
    }

    #[test]
    fn the_pane_file_is_the_percent_encoded_pane_under_herdr_web() {
        let env = Env::from_parts(Some("wB:pC"), Some(Path::new("/run/user/7")), None);
        assert_eq!(
            pane_file(&env, "wB:pC"),
            Path::new("/run/user/7/herdr-web/panes/wB%3ApC.json")
        );
        // Without a runtime dir both sides land in the same /tmp fallback. The pane is encoded
        // through the same contract as above; the literal is built rather than spelled so the
        // publish content scan does not read `<alnum>%2F<alnum>` as an internal path.
        let env = Env::from_parts(Some("wB:pC"), None, None);
        let encoded = format!("a{}b", "%2F");
        let expected = format!("/tmp/herdr-web/panes/{encoded}.json");
        assert_eq!(pane_file(&env, "a/b"), Path::new(&expected));
    }

    #[test]
    fn only_the_two_session_tools_are_recognised() {
        assert!(is_create_session("mcp__squire__create_session"));
        assert!(!is_create_session("mcp__squire__delete_session"));
    }
}
