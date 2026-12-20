//! A minimal blocking HTTP/1.1 client for the SAGE node (spec `docs/spec/sage/sage-client.md` §7).
//!
//! The recall wire is a plain REST call (`POST /v1/embed`, then `POST /v1/memory/hybrid`, falling
//! open to `POST /v1/memory/query` on a node without the hybrid route — #436 S1b), but
//! `jack-sage`'s [`SageTransport`](crate::SageTransport) is **synchronous** and is called from
//! within the live turn's async task. A `reqwest` *blocking* client starts its own runtime and
//! panics inside an existing one, and an async client would force an async transport. So this
//! module speaks just enough HTTP/1.1 over [`std::net`] for the node: request line + headers +
//! body in, status + headers + (content-length or chunked) body out.
//!
//! TLS is carried, but **only over a pinned identity** (#691). A local node is `http://` on
//! loopback; a remote managed node is `https://`, and a request to one is allowed only once the
//! operator has provisioned its certificate key, because the pin is enforced by the TLS verifier on
//! the *data channel itself* (`crate::remote`). An `https://` host with no matching pin therefore
//! fails closed — it is never downgraded to plaintext, and never trusted unproven. This is the one
//! deliberate change from "https is refused rather than half-supported": https is now fully
//! supported, and the unproven case is the one refused.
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

/// A parsed `http[s]://host[:port]/path` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Url {
    host: String,
    port: u16,
    /// The request target (`/path[?query]`), never empty.
    path: String,
    host_header: String,
    /// Whether this URL is carried over TLS (and therefore requires a pinned identity).
    tls: bool,
    /// The origin (`scheme://authority`) the pin record is looked up by.
    origin: String,
}

fn parse_url(url: &str) -> Result<Url, String> {
    // `https://` is accepted so a REMOTE node can be reached at all; whether it may be dialled is
    // decided by the pinned-identity check in `connect`, not by the parser. `http://` stays the
    // local loopback default.
    let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!(
            "unsupported URL scheme in `{url}`: the SAGE node is reached at http:// (local) or \
             https:// (a pinned remote)"
        ));
    };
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
        None => (authority.to_string(), if tls { 443 } else { 80 }),
    };
    let scheme = if tls { "https" } else { "http" };
    Ok(Url {
        host,
        port,
        path: path.to_string(),
        host_header: authority.to_string(),
        tls,
        origin: format!("{scheme}://{authority}"),
    })
}

/// Perform one HTTP/1.1 round-trip. `extra_headers` are written after the fixed ones; a
/// `Content-Length` is always derived from `body`.
///
/// # Errors
///
/// A human-readable transport error (connect/read/write/framing). The caller maps it onto the
/// SAGE error taxonomy.
/// The production socket deadline for one request (#556): 60 s, unless a caller passes its own
/// deadline to [`request_timeout`]. The write path takes it from
/// [`crate::HttpSageConfig::commit_timeout`] so a stub can prove the timeout without waiting it.
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) fn request(
    url: &str,
    method: &str,
    extra_headers: &[(String, String)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    request_timeout(url, method, extra_headers, body, DEFAULT_REQUEST_TIMEOUT)
}

/// #556: whether a transport error says the node was **slow**, not gone.
///
/// The distinction is the whole issue: a slow node took the connection and holds the write, so a
/// deadline must DELAY it, never drop it. A node that refused the connection or has no such host
/// is genuinely unreachable. The wording is matched here, at the one module that produces it
/// (`read_response`'s two deadline errors and the `connect`/`write` formatting above), so the
/// classification cannot drift from the text a caller would see.
#[must_use]
pub(crate) fn is_timeout(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    // `connect host:port: Connection refused` is the node being absent — the one case that must
    // NOT be called slow, so it is rejected before any timeout word is looked for.
    if detail.contains("connection refused") || detail.contains("no such host") {
        return false;
    }
    detail.contains("read timeout")
        || detail.contains("timed out")
        || detail.contains("timeout")
        || detail.contains("would block")
        || detail.contains("resource temporarily unavailable")
        || detail.contains("deadline elapsed")
}

/// The same round-trip with an explicit deadline. The review surface (#436 S2) is typed into a
/// live TUI, so its calls must not hang the composer on a wedged node; recall and the write path
/// keep the 60 s budget of [`request`]. The reranker readiness poll (#436 S1) uses it too, so a
/// probe does not sit on that budget while a loopback child is still coming up.
///
/// # Errors
///
/// As [`request`], including a read error when the endpoint does not answer within `timeout`.
/// A connected transport: a local plaintext socket, or a TLS stream whose peer has already proven
/// the pinned identity during the handshake.
///
/// One enum rather than a generic monomorphised twice, so the request framing, the deadline and the
/// response parser have exactly ONE implementation for both channels.
enum Stream {
    /// A local `http://` node on loopback.
    Plain(TcpStream),
    /// A pinned `https://` remote: the handshake completed under `crate::remote`'s verifier, so
    /// this peer proved possession of the pinned key before a single request byte was written.
    /// Boxed because the rustls connection state dwarfs a bare socket (clippy::large_enum_variant).
    Pinned(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl std::io::Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Fully qualified on purpose: `Read` is NOT imported at module scope (the generic bound in
        // `read_response` needs no import), so a bare `.read()` here would be an ambiguity waiting
        // to break on a future import.
        match self {
            Self::Plain(s) => std::io::Read::read(s, buf),
            Self::Pinned(s) => std::io::Read::read(s.as_mut(), buf),
        }
    }
}

impl std::io::Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Pinned(s) => s.as_mut().write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Pinned(s) => s.as_mut().flush(),
        }
    }
}

/// Dial `url`: plaintext for a local node, pinned TLS for a remote one.
///
/// A remote with no pin is refused HERE, by the verifier config, so there is no code path that
/// reaches a remote node over an unproven channel.
fn connect(url: &Url, timeout: Duration) -> Result<Stream, String> {
    if url.tls {
        return crate::remote::tls_stream(&url.host, url.port, &url.origin, timeout)
            .map(|s| Stream::Pinned(Box::new(s)));
    }
    let stream = TcpStream::connect((url.host.as_str(), url.port))
        .map_err(|e| format!("connect {}:{}: {e}", url.host, url.port))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;
    Ok(Stream::Plain(stream))
}

pub(crate) fn request_timeout(
    url: &str,
    method: &str,
    extra_headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let url = parse_url(url)?;
    let mut stream = connect(&url, timeout)?;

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
fn read_response<S: std::io::Read>(stream: &mut S, deadline: Instant) -> Result<Vec<u8>, String> {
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
    // Whether the read stopped on a timeout rather than on the peer's close. The two are told
    // apart in the empty-buffer error below, because they mean opposite things to a caller: a node
    // that is still loading has simply not answered yet, and one that hung up has.
    let mut timed_out = false;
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
                timed_out = true;
                break;
            }
            Err(e) => return Err(format!("read response: {e}")),
        }
    }
    // #857: an INCOMPLETE head is handed back, not thrown away. A node can write a status line and
    // a body and still close before the frame is terminated (a refused dashboard route, an aborted
    // handler). Discarding those bytes replaced the node's own `403 Forbidden: …` with the
    // content-free `read response: no header terminator`, so the reason never reached the operator
    // and reranking was turned off over a node that had in fact answered. Zero bytes is the one case
    // with nothing to parse at all, and WHICH error it is depends on how the read ended:
    //
    // * a timeout means the peer is slow, not gone (a model still loading), and the judge's warm-up
    //   classifies that as "still loading" by looking for the `no header terminator` wording, so
    //   the wording is kept here deliberately;
    // * a close means the node really did hang up without answering.
    if raw.is_empty() {
        return Err(if timed_out {
            "read response: read timeout with no header terminator yet (the peer is still \
             loading?)"
                .to_string()
        } else {
            "read response: the node closed without answering".to_string()
        });
    }
    Ok(raw)
}

/// The browser `Origin` a request to `url` would carry: `<scheme>://<authority>`, exactly the tuple
/// the node compares against its request `Host` (`originMatchesRequest`). `None` for a URL this
/// client will not speak (an unsupported scheme, a malformed authority).
pub(crate) fn origin_of(url: &str) -> Option<String> {
    let url = parse_url(url).ok()?;
    let scheme = if url.tls { "https" } else { "http" };
    Some(format!("{scheme}://{}", url.host_header))
}

/// Split a raw answer into its status and decoded body.
///
/// #857: the head terminator is OPTIONAL. A truncated answer still carries a status line and often
/// the node's own reason, so the caller gets a status back and can report what the node said. The
/// header block ends at the first blank line when there is one, and at end-of-buffer when there is
/// not — an unterminated head simply has no body. A first line that is not a status line is still a
/// named error, because a caller cannot act on a status it could not read.
fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let (head, raw_body) = match raw.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(sep) => (&raw[..sep], &raw[sep + 4..]),
        None => (raw, &raw[raw.len()..]),
    };
    let head = String::from_utf8_lossy(head);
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

    /// #857: a node can answer with a status line and a refusal body and still close before the
    /// frame is terminated. Those bytes ARE the answer: dropping them replaced the node's own
    /// refusal with the content-free `read response: no header terminator`, which is the client
    /// error the rerank save printed while turning reranking off over a node that had answered.
    ///
    /// Non-vacuous: before the fix `request` returned `Err` and the `expect` panics. An
    /// unterminated head has no body, so the body is empty by construction.
    #[test]
    fn an_unterminated_refusal_keeps_its_status() {
        let url = serve_once("HTTP/1.1 403 Forbidden: operator authority required\r\n");
        let r = request(&url, "GET", &[], b"").expect("an unterminated refusal is still an answer");
        assert_eq!(r.status, 403);
        assert!(
            r.body.is_empty(),
            "an unterminated head has no body: {:?}",
            r.body
        );
    }

    /// The ONE case with nothing to parse at all. A timeout means the peer is SLOW, not gone (a
    /// model still loading), and the judge's warm-up classifies "still loading" on exactly this
    /// wording — so it must keep saying `no header terminator` rather than becoming a hard failure.
    #[test]
    fn an_empty_timeout_still_says_no_header_terminator() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            // Accept and answer nothing at all: a node whose model is still loading.
            if let Ok((sock, _)) = listener.accept() {
                std::thread::sleep(Duration::from_millis(3000));
                drop(sock);
            }
        });
        let url = format!("http://127.0.0.1:{}/x", addr.port());
        let err = request_timeout(&url, "GET", &[], b"", Duration::from_millis(200)).unwrap_err();
        assert!(err.contains("no header terminator"), "{err}");
    }

    /// `https://` is a channel this client now speaks, so the scheme refusal must be reserved for
    /// schemes NEITHER channel carries. (That an `https://` host with no pin fails closed is
    /// `remote.rs`'s test, where the pin record can be made hermetic.)
    #[test]
    fn an_unsupported_scheme_is_refused() {
        let err = request("ftp://127.0.0.1:1/x", "GET", &[], b"").unwrap_err();
        assert!(err.contains("unsupported URL scheme"), "{err}");
    }

    /// The parsed origin is what the pin record is looked up by, so a path must not leak into it.
    #[test]
    fn https_urls_parse_to_an_origin_without_their_path() {
        let url = parse_url("https://fleet:45245/v1/memory/query?x=1").unwrap();
        assert!(url.tls);
        assert_eq!(url.port, 45245);
        assert_eq!(url.origin, "https://fleet:45245");
        assert_eq!(url.path, "/v1/memory/query?x=1");

        let local = parse_url("http://127.0.0.1:37607/v1/memory/query").unwrap();
        assert!(!local.tls);
        assert_eq!(local.origin, "http://127.0.0.1:37607");
    }
}
