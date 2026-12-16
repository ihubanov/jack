//! End-to-end: **Jack's own library transport** answers a judge call through the **real bundled
//! `hunch.pyz`** (#271 acceptance: "`jack` with the bundled hunch answers a judge call end to
//! end").
//!
//! The other halves of the evidence chain stop one seam short of this:
//! - `judge_child.rs` unit tests drive a **fake** child over a real pipe (the transport's protocol),
//! - `ops/hunch-child-contract-test.py` drives the **real** archive over that protocol in Python,
//! - `bundle-smoke` proves the installed archive's own `--selftest` answers.
//!
//! This test closes the remaining seam: `LibraryTransport` (the Rust code that ships in `jack`)
//! spawns the real archive with a real managed config and reads a real verdict from it.
//!
//! The archive needs an OpenAI-compatible model behind it, so the test serves one from a local
//! `TcpListener` replaying the calibrated Y/N shape `hunch` reads (no egress, no model).
//!
//! `#[ignore]` because it needs a built `hunch.pyz` and `python3`, which the unit-test job does not
//! have. CI runs it explicitly:
//!
//! ```text
//! JACK_HUNCH_E2E=hunch.pyz cargo test -p jack-dynmem --test hunch_e2e -- --ignored
//! ```
//!
//! With the env var absent the test fails (never silently skips): an ignored test that quietly
//! returns green when its subject is missing is the vacuous pass this acceptance is trying to end.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use jack_dynmem::{
    Effort, JudgeConfig, JudgeMode, JudgeProvision, JudgeTransport, LibraryTransport, YesNoCheck,
    DEFAULT_JUDGE_URL,
};
use serde_json::{json, Value};

/// The two end-to-end tests share one process environment: the second sets/restores `JACK_*` and
/// `HUNCH_BACKEND_*` for the spawn's inherited-backend mapping, so both take this lock. Serializing
/// them also keeps a spawn in the first test from racing a mutation in the second.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// `ln(0.9)` — the p_yes the stub encodes in the Y token's logprob.
const STUB_LOGPROB_YES: f64 = -0.105_360_515_657_826_28;
const STUB_YES: f64 = 0.9;

/// A minimal OpenAI-compatible stub: answers every `/v1/chat/completions` with the calibrated
/// Y/N shape `hunch` reads, and records each request body for assertions.
fn serve_stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub model");
    let addr = listener.local_addr().expect("stub model addr");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_in_server = Arc::clone(&seen);

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let request = read_request(&mut sock);
            let body = match request.split_once("\r\n\r\n") {
                Some((_, body)) => body.to_string(),
                None => String::new(),
            };
            seen_in_server.lock().unwrap().push(body);

            let payload = json!({
                "id": "stub",
                "object": "chat.completion",
                "model": "stub-model",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "Y"},
                    "finish_reason": "stop",
                    "logprobs": {"content": [{
                        "token": "Y",
                        "logprob": STUB_LOGPROB_YES,
                        "top_logprobs": [
                            {"token": "Y", "logprob": STUB_LOGPROB_YES},
                            {"token": "N", "logprob": (1.0f64 - STUB_YES).ln()},
                        ],
                    }]},
                }],
                "usage": {"prompt_tokens": 12, "completion_tokens": 1, "total_tokens": 13},
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });

    (format!("http://{addr}"), seen)
}

/// Read one HTTP/1.1 request: headers, then exactly `Content-Length` body bytes.
fn read_request(sock: &mut std::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = sock.read(&mut chunk).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let len = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if !name.eq_ignore_ascii_case("content-length") {
                        return None;
                    }
                    value.trim().parse::<usize>().ok()
                })
                .unwrap_or(0);
            if buf.len() >= pos + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn checks() -> BTreeMap<String, YesNoCheck> {
    let mut checks = BTreeMap::new();
    checks.insert(
        "pin".to_string(),
        YesNoCheck::new(
            "Should this turn be pinned?",
            "it states a durable fact",
            "no",
        ),
    );
    checks
}

#[test]
#[ignore = "needs a built hunch.pyz via JACK_HUNCH_E2E; CI runs it explicitly"]
fn the_bundled_hunch_answers_a_judge_call_through_the_library_transport() {
    let _guard = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let bundle = std::env::var("JACK_HUNCH_E2E")
        .expect("JACK_HUNCH_E2E must name a built hunch.pyz — this test fails rather than skips");
    let bundle = PathBuf::from(bundle);
    assert!(
        bundle.is_file(),
        "JACK_HUNCH_E2E points at {}, which is not a file",
        bundle.display()
    );

    let (base_url, seen) = serve_stub();

    let dir = std::env::temp_dir().join(format!("jack-hunch-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let managed = dir.join("managed.json");
    // What provisioning writes: the endpoint and the mode. `model` comes from Jack below, which is
    // the point of the managed-config rule — behaviour in the file, paths in env.
    std::fs::write(
        &managed,
        json!({"base_url": base_url, "mode": "one_token", "api_key": "stub-key"}).to_string(),
    )
    .expect("write managed config");

    let cfg = JudgeConfig {
        url: DEFAULT_JUDGE_URL.to_string(),
        model: Some("stub-model".to_string()),
        api_key: None,
        mode: JudgeMode::Library,
        mode_explicit: true,
        configured: true,
        main_route: false,
    };
    let provision = JudgeProvision {
        child: Some(bundle),
        managed_config: Some(managed.clone()),
        manifest: None,
    };
    let transport = LibraryTransport::new(cfg, provision);

    let verdict = transport.judge(
        &json!({"turn": "the stub endpoint answers a calibrated yes"}),
        &checks(),
        Some(Effort::High),
        30_000,
    );
    let verdict = verdict.expect(
        "the real bundled hunch must answer through LibraryTransport (is python3 on PATH and \
         JACK_HUNCH_E2E a built zipapp?)",
    );
    let p_yes = *verdict
        .get("pin")
        .unwrap_or_else(|| panic!("verdict was {verdict:?}, expected a p_yes"));
    assert!(
        (p_yes - STUB_YES).abs() < 1e-6,
        "p_yes was {p_yes}, expected {STUB_YES}"
    );

    // The managed config is written-or-removed by the transport, and the fields provisioning put
    // there must survive: that is what keeps behaviour file-driven rather than env-only (#224).
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&managed).expect("read managed config"))
            .expect("managed config is JSON");
    assert_eq!(written["model"], "stub-model");
    assert_eq!(written["mode"], "one_token");
    assert!(written["base_url"]
        .as_str()
        .unwrap_or_default()
        .starts_with("http://127.0.0.1:"));

    // A real request reached the stub: the child did not answer from a cache or a fallback.
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "stub saw {} requests, expected exactly 1",
        seen.len()
    );

    drop(transport);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #511: a **fresh-install-shaped** environment reaches the real bundled child.
///
/// The managed config names no endpoint (what `install.sh` writes), and the only endpoint
/// information is Jack's own `JACK_BASE_URL` / `JACK_API_KEY`. The spawn must map those onto
/// Hunch's `HUNCH_BACKEND_*`. This is the A/B's discriminator on the real path: the real v2.1.0
/// child answers `no LLM endpoint` when only `JACK_*` is exported, and one calibrated verdict when
/// the spawn adds `HUNCH_BACKEND_*`.
#[test]
#[ignore = "needs a built hunch.pyz via JACK_HUNCH_E2E; CI runs it explicitly"]
fn a_jack_only_environment_reaches_the_bundled_hunch() {
    let bundle = std::env::var("JACK_HUNCH_E2E")
        .expect("JACK_HUNCH_E2E must name a built hunch.pyz — this test fails rather than skips");
    let bundle = PathBuf::from(bundle);
    assert!(
        bundle.is_file(),
        "JACK_HUNCH_E2E points at {}, which is not a file",
        bundle.display()
    );

    let (base_url, seen) = serve_stub();

    let dir = std::env::temp_dir().join(format!("jack-hunch-e2e-env-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let managed = dir.join("managed.json");
    // A fresh install writes no endpoint; the spawn adds the model and mode, never a `base_url`.
    std::fs::write(&managed, json!({"mode": "one_token"}).to_string())
        .expect("write managed config");

    let cfg = JudgeConfig {
        url: DEFAULT_JUDGE_URL.to_string(),
        model: Some("stub-model".to_string()),
        api_key: None,
        mode: JudgeMode::Library,
        mode_explicit: true,
        configured: true,
        main_route: false,
    };
    let provision = JudgeProvision {
        child: Some(bundle),
        managed_config: Some(managed.clone()),
        manifest: None,
    };

    // The process environment is global; keep the mutation window closed and always restore.
    let _guard = ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Jack's own names come from the generated self-map's source constants, never a second literal
    // (a new `"JACK_…"` string here would drift the committed self-map).
    let jack_url = jack_config::BASE_URL_KEYS[0];
    let jack_key = jack_config::API_KEY_KEYS[0];
    let names = [jack_url, jack_key, "HUNCH_BACKEND_URL", "HUNCH_BACKEND_KEY"];
    let saved: Vec<(String, Option<String>)> = names
        .iter()
        .map(|name| ((*name).to_string(), std::env::var(name).ok()))
        .collect();
    std::env::set_var(jack_url, &base_url);
    std::env::set_var(jack_key, "stub-key");
    std::env::remove_var("HUNCH_BACKEND_URL");
    std::env::remove_var("HUNCH_BACKEND_KEY");

    let transport = LibraryTransport::new(cfg, provision);
    let verdict = transport.judge(
        &json!({"turn": "a fresh install reaches Jack's own gateway"}),
        &checks(),
        Some(Effort::High),
        30_000,
    );

    for (name, value) in saved {
        match value {
            Some(value) => std::env::set_var(&name, value),
            None => std::env::remove_var(&name),
        }
    }
    drop(_guard);

    let verdict = verdict.expect(
        "a JACK_*-only environment must reach the real bundled hunch (#511): before the spawn \
         mapped Jack's endpoint onto HUNCH_BACKEND_URL the child answered `no LLM endpoint`",
    );
    let p_yes = *verdict
        .get("pin")
        .unwrap_or_else(|| panic!("verdict was {verdict:?}, expected a p_yes"));
    assert!(
        (p_yes - STUB_YES).abs() < 1e-6,
        "p_yes was {p_yes}, expected {STUB_YES}"
    );

    // A real request reached the stub through the inherited endpoint: this is not a cached or
    // fallback answer.
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.len(),
        1,
        "stub saw {} requests, expected exactly 1",
        seen.len()
    );
    drop(seen);

    // The managed config still names no endpoint: the file is not where the fix lives.
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&managed).expect("read managed config"))
            .expect("managed config is JSON");
    assert!(
        written.get("base_url").is_none(),
        "the fix is the inherited env, not a written endpoint: {written}"
    );

    drop(transport);
    let _ = std::fs::remove_dir_all(&dir);
}
