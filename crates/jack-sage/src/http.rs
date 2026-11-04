//! A minimal blocking HTTP/1.1 client for the SAGE node (spec `docs/spec/sage/sage-client.md` §7).
//!
//! The recall wire is a plain REST call (`POST /v1/embed`, then `POST /v1/memory/hybrid`, falling
//! open to `POST /v1/memory/query` on a node without the hybrid route — #436 S1b), but
//! `jack-sage`'s [`SageTransport`](crate::SageTransport) is **synchronous** and is called from
//! within the live turn's async task. A `reqwest` *blocking* client starts its own runtime and
//! panics inside an existing one, and an async client would force an async transport. So this
//! module speaks just enough HTTP/1.1 over [`std::net`] for the node: request line + headers +
//! body in, status + headers + (content-length or chunked) body out. No TLS — the observed
//! endpoint is `http://`, and `https://` is refused explicitly rather than half-supported.
//!
//! This is transport plumbing, not observed behavior: the node's framing
//! (`Transfer-Encoding: chunked`, `Content-Length`, `Content-Type: application/problem+json`) is
//! pinned by the capture (`sage-recall-wire.log`).

use std::io::Write;
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// A parsed response: status code and decoded body bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HttpResponse {
    /// The HTTP status code.
    pub status: u16,
    /// The decoded body (chunked transfer-decoded if needed).
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The body as UTF-8 (lossy), for error details.
    pub(crate) fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A parsed `http://host[:port]/path` URL (no TLS).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Url {
    host: String,
    port: u16,
    /// The request target (`/path[?query]`), never empty.
    path: String,
    host_header: String,
}

fn parse_url(url: &str) -> Result<Url, String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        format!(
            "unsupported URL scheme in `{url}`: only http:// is observed for the SAGE node \
                 (https is held, not half-supported)"
        )
    })?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("URL `{url}` has no host"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|e| format!("bad port in `{url}`: {e}"))?,
        ),
        None => (authority.to_string(), 80),
    };
    Ok(Url {
        host,
        port,
        path: path.to_string(),
        host_header: authority.to_string(),
    })
}

/// Perform one HTTP/1.1 round-trip. `extra_headers` are written after the fixed ones; a
/// `Content-Length` is always derived from `body`.
///
/// # Errors
///
/// A human-readable transport error (connect/read/write/framing). The caller maps it onto the
/// SAGE error taxonomy.
pub(crate) fn request(
    url: &str,
    method: &str,
    extra_headers: &[(String, String)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    request_timeout(url, method, extra_headers, body, Duration::from_secs(60))
}

/// The same round-trip with an explicit deadline. The review surface (#436 S2) is typed into a
/// live TUI, so its calls must not hang the composer on a wedged node; recall and the write path
/// keep the 60 s budget of [`request`]. The reranker readiness poll (#436 S1) uses it too, so a
/// probe does not sit on that budget while a loopback child is still coming up.
///
/// # Errors
///
/// As [`request`], including a read error when the endpoint does not answer within `timeout`.
pub(crate) fn request_timeout(
    url: &str,
    method: &str,
    extra_headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let url = parse_url(url)?;
    let mut stream = TcpStream::connect((url.host.as_str(), url.port))
        .map_err(|e| format!("connect {}:{}: {e}", url.host, url.port))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        url.path, url.host_header
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write request: {e}"))?;

    let raw = read_response(&mut stream, Instant::now() + timeout)?;
    parse_response(&raw)
}

/// Read one HTTP/1.1 response off `stream`, framed by `Content-Length` (or the chunked terminator)
/// rather than by the peer's close.
///
/// `read_to_end` waits for EOF, so a server that writes a complete sized body and then keeps the
/// socket open sat on the read timeout and threw the answer away (`read response: Resource
/// temporarily unavailable`). A timed-out read after a COMPLETE frame is not an error; an
/// incomplete head is.
///
/// `deadline` is an ABSOLUTE bound on the whole read (#433). `SO_RCVTIMEO` only bounds a single
/// `read` call, so a node that dribbles a byte at a time resets it forever: the nominal 60 s budget
/// never elapsed, and a turn-end capture could sit here while the session looked wedged — the
/// operator's "unbounded" write. Checking a wall-clock instant makes the budget aggregate.
fn read_response(stream: &mut std::net::TcpStream, deadline: Instant) -> Result<Vec<u8>, String> {
    use std::io::Read;

    /// How the body's end is known.
    enum Frame {
        /// The head has not arrived yet.
        Unframed,
        /// `sep + 4 + len` bytes total.
        Sized(usize),
        /// Ends at the zero chunk's terminator.
        Chunked,
        /// No length and no chunking: the peer's close is the only terminator.
        Close,
    }

    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut frame = Frame::Unframed;
    loop {
        if matches!(frame, Frame::Unframed) {
            if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
                frame = if head.contains("transfer-encoding: chunked") {
                    Frame::Chunked
                } else if let Some(len) = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                }) {
                    Frame::Sized(sep + 4 + len)
                } else {
                    Frame::Close
                };
            }
        }
        match frame {
            Frame::Sized(total) if raw.len() >= total => break,
            Frame::Chunked if raw.ends_with(b"0\r\n\r\n") => break,
            _ => {}
        }
        // #433: the budget is AGGREGATE, checked before each read. `SO_RCVTIMEO` is reset by every
        // byte a peer delivers, so a dribbling node never tripped the per-read timeout and the
        // nominal 60 s expired again and again instead of once. That is the "unbounded" capture the
        // operator hit: the turn-end write held the thread long after the turn had finished.
        //
        // A timed-out read is only a valid ending for `Frame::Close`, where the peer's close is the
        // terminator. For a sized or chunked frame, stopping now would return a TRUNCATED body that
        // `parse_response` would accept as a complete answer — a silent lie about what the node
        // said — so that case is an error, not a short read.
        if Instant::now() >= deadline {
            // A close-delimited body legitimately ends on the deadline; the caller's parser
            // decides whether what arrived is a usable frame.
            if !matches!(&frame, Frame::Close) {
                return Err(format!(
                    "read response: deadline elapsed before the frame completed ({} byte(s) \
                     received)",
                    raw.len()
                ));
            }
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            // A close-delimited body can end on the deadline; the caller's parser decides whether
            // what arrived is a usable frame.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) => return Err(format!("read response: {e}")),
        }
    }
    if raw.windows(4).any(|w| w == b"\r\n\r\n") {
        Ok(raw)
    } else {
        Err("read response: no header terminator".to_string())
    }
}

/// The browser `Origin` a request to `url` would carry: `http://<authority>`, exactly the tuple
/// the node compares against its request `Host` (`originMatchesRequest`). `None` for a URL this
/// client will not speak (https, a malformed authority).
pub(crate) fn origin_of(url: &str) -> Option<String> {
    let url = parse_url(url).ok()?;
    Some(format!("http://{}", url.host_header))
}

fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed response: no header terminator".to_string())?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed status line: `{status_line}`"))?;

    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }

    let raw_body = &raw[sep + 4..];
    let body = if chunked {
        decode_chunked(raw_body)?
    } else {
        raw_body.to_vec()
    };
    Ok(HttpResponse { status, body })
}

fn decode_chunked(mut raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let nl = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "malformed chunked body: missing size line".to_string())?;
        let size_line = String::from_utf8_lossy(&raw[..nl]);
        let size_hex = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|e| format!("malformed chunk size `{size_hex}`: {e}"))?;
        let start = nl + 2;
        if size == 0 {
            break;
        }
        if start + size > raw.len() {
            return Err("malformed chunked body: chunk overruns buffer".into());
        }
        out.extend_from_slice(&raw[start..start + size]);
        raw = &raw[start + size..];
        // Trailing CRLF after the chunk data.
        if raw.len() >= 2 && &raw[..2] == b"\r\n" {
            raw = &raw[2..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    fn serve_once(response: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(response.as_bytes());
            }
        });
        format!("http://127.0.0.1:{}/x", addr.port())
    }

    #[test]
    fn parses_content_length_response() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
        );
        let r = request(&url, "GET", &[], b"").unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"{}");
    }

    #[test]
    fn parses_chunked_response() {
        let url = serve_once(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        );
        let r = request(&url, "GET", &[], b"").unwrap();
        assert_eq!(r.body, b"hello");
    }

    /// #433: `SO_RCVTIMEO` bounds ONE `read`, so a peer that dribbles bytes resets it forever and
    /// the nominal budget never elapses — the capture stays "unbounded" while still nominally
    /// having a timeout. The read must be bounded by a single ABSOLUTE deadline.
    ///
    /// This server promises 100 body bytes, then dribbles one byte every 40 ms — always well inside
    /// a 200 ms per-read timeout, but far past a 200 ms budget in aggregate. Before the fix the
    /// loop only stopped when the peer closed, and `parse_response` then accepted the truncated
    /// body as a complete answer (the test's `unwrap_err` panicked on that `Ok`).
    #[test]
    fn a_dribbling_peer_cannot_outlast_the_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(40));
                    if sock.write_all(b"x").is_err() {
                        return;
                    }
                }
            }
        });
        let url = format!("http://127.0.0.1:{}/x", addr.port());
        let err = request_timeout(&url, "GET", &[], b"", Duration::from_millis(200)).unwrap_err();
        assert!(err.contains("deadline elapsed"), "{err}");
    }

    #[test]
    fn https_is_refused_not_half_supported() {
        let err = request("https://127.0.0.1:1/x", "GET", &[], b"").unwrap_err();
        assert!(err.contains("unsupported URL scheme"), "{err}");
    }
}
