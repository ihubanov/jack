//! #292 witness: `--debug` records every model request status, every retry, and the terminal
//! failure of a failed turn — and never leaks the API key.
//!
//! Drives the SHIPPED binary (`cargo`'s `CARGO_BIN_EXE_jack`) exactly as an operator does:
//! `jack -p … --debug-file <path>` against a local TCP gateway that answers `504` to every
//! request. The turn exhausts the same-model retry ladder (three attempts) and fails, so one run
//! produces all three line kinds in the debug file. A real socket — no external egress.
//!
//! The `live-transport` feature is required for a real provider; the whole file compiles out of
//! the default build (where `-p` has no transport at all).

#![cfg(feature = "live-transport")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// Serve a `504 Gateway Timeout` to every request until the test process exits. Every retry
/// reconnects, so the file has one status line per attempt.
fn serve_504() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            let body = "{\"error\":\"upstream timed out\"}";
            let response = format!(
                "HTTP/1.1 504 Gateway Timeout\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-292-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[test]
fn debug_file_records_status_retries_terminal_and_no_secret() {
    let base_url = serve_504();
    let home = scratch("home");
    let debug_path = home.join("debug.txt");

    // The exact credential the request carries. Nothing in the debug file may repeat it.
    let key = format!("sk-292-witness-{}", std::process::id());

    // A fresh scratch dir is untrusted by design (#188); record it the way a user does.
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args([
            "-p",
            "hello",
            "--model",
            "witness-model",
            "--debug-file",
            debug_path.to_str().expect("debug path is UTF-8"),
        ])
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_MODEL", "witness-model")
        .env("JACK_API_KEY", &key)
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .output()
        .expect("run jack -p");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a failed turn must exit non-zero; stderr: {stderr}"
    );

    let body = std::fs::read_to_string(&debug_path).expect("debug file was written");
    let lines: Vec<&str> = body.lines().collect();

    // 1. One line per model request, carrying the HTTP status AND the attempt number.
    for attempt in 1..=3 {
        let want = format!("model request status=504 attempt={attempt}");
        assert!(
            body.contains(&want),
            "missing `{want}` in the debug log:\n{body}"
        );
    }

    // 2. One line per retry, carrying n/N and the cause.
    for retry in [
        "model retry attempt 2/3 cause HTTP 504",
        "model retry attempt 3/3 cause HTTP 504",
    ] {
        assert!(
            body.contains(retry),
            "missing `{retry}` in the debug log:\n{body}"
        );
    }

    // 3. The full terminal error, in the same spelling the status row/transcript carry.
    let terminal = "provider: model call failed: HTTP 504 after 3 attempts";
    assert!(
        body.contains(terminal),
        "missing the terminal error `{terminal}` in the debug log:\n{body}"
    );

    // 4. No secret material: neither the key nor a header value is in any line.
    assert!(
        !body.contains(&key),
        "the API key leaked into the debug log:\n{body}"
    );
    let lowered = body.to_ascii_lowercase();
    assert!(
        !lowered.contains("authorization") && !lowered.contains("x-api-key"),
        "a credential header name/value leaked into the debug log:\n{body}"
    );
    assert!(
        !stderr.contains(&key),
        "the API key leaked into stderr: {stderr}"
    );

    assert!(
        stderr.contains("error: provider: model call failed: HTTP 504 after 3 attempts"),
        "the failed turn must name the cause on stderr; got: {stderr}"
    );

    // Acceptance is the measured WITNESS line, not a green test.
    let status_line = lines
        .iter()
        .find(|l| l.contains("status=504 attempt=3"))
        .copied()
        .unwrap_or_default();
    writeln!(
        std::io::stderr(),
        "WITNESS #292: request-status=504 attempts=1..3 retries=2/3,3/3 \
         terminal=\"{terminal}\" secrets-absent=PASS (last status line: {status_line})"
    )
    .ok();

    std::fs::remove_dir_all(&home).ok();
}
