//! Test-only support for the #691 remote-node work: a **throwaway** TLS identity and a one-shot
//! TLS server that presents it.
//!
//! This is a SEPARATE crate, not a feature of `jack-sage`, and that is the whole point. Release
//! builds run `cargo build --workspace --all-features` (scripts/release.sh), and `jack-sage` is a
//! workspace member -- so EVERY feature it declares is ON in a release build regardless of what its
//! manifest calls "default". A feature-gated `testkit` therefore shipped the fixture private key in
//! the release library. A crate reachable only as a `[dev-dependencies]` entry cannot be flipped on
//! by any flag: `cargo build` never resolves a dev-dependency, so no release can pull this in.
//!
//! Belt and braces, because "cannot" is a claim and claims get checked: `scripts/release.sh` passes
//! `--exclude jack-sage-testkit`, so this crate is not even a build target of the release path, and
//! `ops/release-testkit-gate.sh` asserts the fixture material is absent from the shipped `jack`
//! binary -- with a mutation proof that the detector REDS when the material is present.
//!
//! The key below is a fixture and nothing else: it exists only in this repository, it signs only
//! tests, and it names no operator's brain. The pin tests prove the SPKI parser and the verifier
//! against a real rustls handshake rather than a mock, which is the only way "the pinned key is
//! enforced" can be a check rather than a claim.

/// Base64 of the fixture's self-signed DER certificate (ed25519, `O=Jack Test, CN=sage-test-node`).
pub const CERT_DER_B64: &str = concat!(
    "MIIBbzCCASGgAwIBAgIUPYrB9cVrfN5lxu7osaoiqv22pwMwBQYDK2VwMC0xEjAQ",
    "BgNVBAoMCUphY2sgVGVzdDEXMBUGA1UEAwwOc2FnZS10ZXN0LW5vZGUwHhcNMjYx",
    "MjAxMDkyMzIxWhcNMzYxMTI4MDkyMzIxWjAtMRIwEAYDVQQKDAlKYWNrIFRlc3Qx",
    "FzAVBgNVBAMMDnNhZ2UtdGVzdC1ub2RlMCowBQYDK2VwAyEAaq1ZC+RsLw1HL6le",
    "e+Cs18QTE1t2+Sf6vpBWpj3O+sujUzBRMB0GA1UdDgQWBBRPqTO7Q23ky1UaBJjW",
    "xMROH6M2nTAfBgNVHSMEGDAWgBRPqTO7Q23ky1UaBJjWxMROH6M2nTAPBgNVHRMB",
    "Af8EBTADAQH/MAUGAytlcANBAJ7HpdrDHjztZF4svxWsYoWG2xmwFAjGvSQ7ciyM",
    "38O1GC5KWap9oSwMbytNvDJktL0FYpcWhkU+aEN6POPGkws=",
);

/// Base64 of the fixture's PKCS#8 private key. Test-only by construction: it signs nothing but
/// this repository's tests.
pub const KEY_DER_B64: &str = "MC4CAQAwBQYDK2VwBCIEIHnTSFN8aYTCZ3JhvEzWMYrfZmgQXyrs7BBYyKNV7LTW";

/// The pin `openssl x509 -pubkey | openssl pkey -pubin -outform DER | sha256sum` prints for
/// [`CERT_DER_B64`] — the value the SPKI walk in `remote.rs` must reproduce. Measured, not assumed.
pub const FIXTURE_PIN: &str = "d5a301df4f7ccba3b742f71506893755dc39e26c8f1303a433d1727680976348";

/// Base64-decode `text`, ignoring padding and any non-alphabet byte.
///
/// Hand-rolled so the fixture carries no extra dependency into the test build.
#[must_use]
pub fn b64(text: &str) -> Vec<u8> {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for c in text.bytes() {
        if c == b'=' {
            continue;
        }
        let Some(pos) = TBL.iter().position(|t| *t == c) else {
            continue;
        };
        acc = (acc << 6) | pos as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// The fixture certificate as DER.
#[must_use]
pub fn cert_der() -> Vec<u8> {
    b64(CERT_DER_B64)
}

/// The fixture key as PKCS#8 DER.
#[must_use]
pub fn key_der() -> Vec<u8> {
    b64(KEY_DER_B64)
}

/// A rustls server config carrying the fixture identity.
///
/// # Errors
///
/// A detail string if rustls refuses the fixture (it will not; this exists so a caller never
/// unwraps inside a test helper).
pub fn server_config() -> Result<std::sync::Arc<rustls::ServerConfig>, String> {
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cert = rustls::pki_types::CertificateDer::from(cert_der());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key_der());
    let cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.into())
        .map_err(|e| format!("fixture cert: {e}"))?;
    Ok(std::sync::Arc::new(cfg))
}

/// A stream that records every byte the server WRITES, so a handshake flight can be captured.
///
/// Only the server's writes are logged: those are the bytes an attacker would replay.
struct Recorder<S> {
    inner: S,
    log: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

impl<S: std::io::Read> std::io::Read for Recorder<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<S: std::io::Write> std::io::Write for Recorder<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        if let Ok(mut log) = self.log.lock() {
            log.extend_from_slice(&buf[..n]);
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Capture the exact bytes a server writes during one handshake with the fixture identity.
///
/// Returns the server's flight, which [`serve_replaying`] then replays verbatim to a *different*
/// client connection. That is the replay attack: the bytes are genuine, but they answer a
/// ClientHello the replayed client never sent.
///
/// # Errors
///
/// A detail string if the fixture config or the bind fails.
pub fn capture_server_flight() -> Result<Vec<u8>, String> {
    let cfg = server_config()?;
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local addr: {e}"))?
        .port();
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_for_thread = std::sync::Arc::clone(&log);
    let handle = std::thread::spawn(move || {
        let Ok((sock, _)) = listener.accept() else {
            return;
        };
        let Ok(conn) = rustls::ServerConnection::new(std::sync::Arc::clone(&cfg)) else {
            return;
        };
        let rec = Recorder {
            inner: sock,
            log: log_for_thread,
        };
        let mut stream = rustls::StreamOwned::new(conn, rec);
        // The fixture client below completes the handshake; a partial flight is still the bytes an
        // attacker would have, so the error is not propagated.
        let _ = stream.conn.complete_io(&mut stream.sock);
    });
    // Drive the handshake from the client side so the server has something to answer.
    if let Ok(()) = drive_fixture_client(port) {
        let _ = handle.join();
    }
    let captured = log
        .lock()
        .map_err(|_| "capture lock poisoned".to_string())?
        .clone();
    Ok(captured)
}

/// Complete one handshake to `port` as a client that accepts the fixture identity.
fn drive_fixture_client(port: u16) -> Result<(), String> {
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("protocol versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(AcceptAny))
        .with_no_client_auth();
    let sock =
        std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("connect: {e}"))?;
    let name = rustls::pki_types::ServerName::try_from("localhost".to_string())
        .map_err(|e| format!("server name: {e}"))?;
    let conn = rustls::ClientConnection::new(std::sync::Arc::new(cfg), name)
        .map_err(|e| format!("client conn: {e}"))?;
    let mut stream = rustls::StreamOwned::new(conn, sock);
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|e| format!("handshake: {e}"))?;
    Ok(())
}

/// Accepts any certificate: used ONLY to drive a capture, never to read data.
#[derive(Debug)]
struct AcceptAny;

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _e: &rustls::pki_types::CertificateDer<'_>,
        _i: &[rustls::pki_types::CertificateDer<'_>],
        _n: &rustls::pki_types::ServerName<'_>,
        _o: &[u8],
        _t: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &rustls::pki_types::CertificateDer<'_>,
        _d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _m: &[u8],
        _c: &rustls::pki_types::CertificateDer<'_>,
        _d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Serve `accepts` connections by writing a captured flight verbatim, then closing.
///
/// No rustls server state: the bytes are replayed exactly as recorded, which is what an attacker
/// who recorded a handshake can do.
///
/// # Errors
///
/// A detail string if the bind fails.
pub fn serve_replaying(flight: Vec<u8>) -> Result<(u16, std::thread::JoinHandle<()>), String> {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local addr: {e}"))?
        .port();
    let handle = std::thread::spawn(move || {
        use std::io::Write as _;
        let deadline = std::time::Instant::now() + SERVE_WINDOW;
        while let Some(mut sock) = accept_until(&listener, deadline) {
            // Read whatever the client offers, then replay the recorded server flight.
            let mut scratch = [0u8; 4096];
            let _ = std::io::Read::read(&mut sock, &mut scratch);
            let _ = sock.write_all(&flight);
            let _ = sock.flush();
        }
    });
    Ok((port, handle))
}

/// Accept connections until `deadline`, yielding each one. A test server must never wait for a
/// connection count it guessed wrong: the shipped binary's number of dials is an implementation
/// detail, and a server blocked in `accept` on a missing one hangs the whole test binary.
fn accept_until(
    listener: &std::net::TcpListener,
    deadline: std::time::Instant,
) -> Option<std::net::TcpStream> {
    listener.set_nonblocking(true).ok()?;
    loop {
        if std::time::Instant::now() >= deadline {
            return None;
        }
        match listener.accept() {
            Ok((sock, _)) => {
                let _ = sock.set_nonblocking(false);
                return Some(sock);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// How long a test server keeps answering: generous for a debug build, short enough not to wedge a
/// stuck test binary.
const SERVE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// Bind a TLS server on an ephemeral loopback port that serves `accepts` handshakes, then exits.
///
/// Bounded rather than `incoming()`-forever: the thread owns its listener, so an unbounded accept
/// loop could never be closed by dropping anything a test holds, and every test would leak it.
///
/// # Errors
///
/// A detail string if the fixture config or the bind fails.
pub fn serve() -> Result<(u16, std::thread::JoinHandle<()>), String> {
    let cfg = server_config()?;
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local addr: {e}"))?
        .port();
    let handle = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + SERVE_WINDOW;
        while let Some(sock) = accept_until(&listener, deadline) {
            let Ok(conn) = rustls::ServerConnection::new(std::sync::Arc::clone(&cfg)) else {
                return;
            };
            let mut stream = rustls::StreamOwned::new(conn, sock);
            // A test that only wants the certificate exchange closes without sending; a failed
            // handshake is the expected outcome there, so the result is deliberately ignored.
            let _ = stream.conn.complete_io(&mut stream.sock);
        }
    });
    Ok((port, handle))
}

/// Serve `accepts` connections that complete the handshake **and** answer one HTTP request each
/// with `body` (status 200). Lets a test drive the whole attach path — pin, admit, request, parse —
/// against a node that provably holds the fixture key, so "a pinned remote passes" is observed
/// rather than asserted.
///
/// # Errors
///
/// A detail string if the fixture config or the bind fails.
pub fn serve_tls_http(body: &str) -> Result<(u16, std::thread::JoinHandle<()>), String> {
    let cfg = server_config()?;
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind loopback: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("local addr: {e}"))?
        .port();
    let body = body.to_string();
    let handle = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let deadline = std::time::Instant::now() + SERVE_WINDOW;
        while let Some(sock) = accept_until(&listener, deadline) {
            let Ok(conn) = rustls::ServerConnection::new(std::sync::Arc::clone(&cfg)) else {
                return;
            };
            let mut stream = rustls::StreamOwned::new(conn, sock);
            if stream.conn.complete_io(&mut stream.sock).is_err() {
                // A probe that hangs up right after the handshake lands here; keep serving.
                continue;
            }
            // Read the request head (the attach path's GET carries no body).
            let mut scratch = [0u8; 8192];
            let _ = stream.read(&mut scratch);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            stream.conn.send_close_notify();
        }
    });
    Ok((port, handle))
}
