//! The **embedding** similarity for the lesson ranking (#640 maze instrument check).
//!
//! [`crate::reasoning::Similarity`] exists because the behaviour the frozen maze run tested is an
//! embedding similarity, and the module that declares the seam owns no embedding model. Its
//! [`crate::reasoning::TokenOverlap`] is a deterministic stand-in that the seam's own docs name as
//! such — good enough to pin the selection RULE, not the metric. The instrument check may not run
//! on a stand-in, so this module supplies the real thing: rank lessons through Jack's gateway
//! `POST /v1/embeddings` endpoint, cosine-scoring each lesson's **whole record** against the query.
//!
//! # What is reused, and what had to be written here
//!
//! The wire is **not** invented here. Everything except the socket is `jack-dynmem`, the crate
//! that already owns Jack's embedding convention:
//!
//! - [`jack_dynmem::embed::EmbedConfig`] — the endpoint/model/key triple, resolved from Jack's own
//!   knobs `JACK_EMBED_URL` / `JACK_EMBED_MODEL` / `JACK_EMBED_API_KEY`
//!   ([`jack_config::EMBED_URL_KEYS`] and siblings), never a vendor-shared name;
//! - [`jack_dynmem::embed::decode_embeddings`] — the `data[].embedding` body reader;
//! - [`jack_dynmem::embed::cosine`] — the metric, including its **dimension-mismatch scores the
//!   no-signal value rather than a shared prefix** rule;
//! - one `input` array per request, all texts at once — the batching `jack-dynmem` uses, so the
//!   query and every lesson travel in ONE round trip rather than one call per lesson.
//!
//! The transport could not be reused. `jack_dynmem::embed::embed_texts` is `async` and gated behind
//! that crate's `live-transport` feature (a `reqwest` tree whose MSRV sits above this workspace's
//! 1.86 floor), and the `Similarity` seam is **synchronous** — the trait signature is fixed and a
//! sibling is coding against it. `jack-sage` has a blocking HTTP/1.1 client over `std::net`, but it
//! is `pub(crate)` and `jack-sage` is a *client of a node*, not a crate `jack-core` may depend on.
//! So the socket lives here: a small blocking HTTP/1.1 POST over `std::net` against the **same**
//! wire, with the same request shape and the same JSON decoder. No new dependency is added.
//!
//! # Stated difference from the tested run
//!
//! The frozen run built lesson vectors **once at load** and embedded only the per-option query.
//! This seam is handed `(query, lessons)` and owns no load step, so it embeds the query and the
//! lesson records together, per call. The **scores are the same numbers** (same model, same
//! records, same cosine); the cost is one round trip per option per choice instead of one per load
//! plus one per option. That is a cost difference, not a metric difference, and it is written down
//! here rather than left to be discovered.
//!
//! # Failure is loud, never a fabricated score
//!
//! `jack-dynmem`'s embedding tier is deliberately **fail-open**: it degrades to token-overlap
//! because a transcript fold must never fail a turn. This one does the opposite on purpose. A
//! silent fall back to token overlap would make the instrument check measure the stand-in while
//! reporting a run of the real metric — the exact defect the check exists to rule out. So every
//! failure here is an `Err(String)` that names what failed (an unset knob, a refused connection, a
//! timeout, an HTTP status, a malformed body, a vector per lesson that did not arrive, a non-finite
//! value), and it reaches the operator verbatim, because
//! [`crate::reasoning::Similarity::rank`]'s error becomes the abstain reason unchanged.

use crate::reasoning::{Lesson, Similarity};
use jack_config::{env_first_set, Secret, EMBED_API_KEY_KEYS, EMBED_MODEL_KEYS, EMBED_URL_KEYS};
use jack_dynmem::embed::{cosine, decode_embeddings, EmbedConfig};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// The deadline for ONE embedding round trip, connect and read together.
///
/// The same 20 s `jack-dynmem`'s live client uses for the same call, so the two paths cannot
/// disagree about how long an embedder gets before it counts as failed. It is a **total** budget,
/// not a per-read timeout: `SO_RCVTIMEO` is reset by every byte a peer delivers, so a peer that
/// dribbles never lets a per-read timeout elapse (the #433 lesson `jack-sage` paid for).
pub const EMBED_TIMEOUT: Duration = Duration::from_secs(20);

/// A response as the transport saw it: the status and the raw body bytes.
///
/// Raw bytes, not a parsed JSON value, because "the endpoint answered something that is not an
/// embeddings response" and "the endpoint answered nothing" must stay distinguishable to the reader
/// of an abstain reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The HTTP status code, as received.
    pub status: u16,
    /// The response body, transfer-decoded.
    pub body: Vec<u8>,
}

/// The seam the HTTP call sits behind.
///
/// It exists so the ranking's behaviour — the wire body, the status handling, the decode, the
/// count check, the metric — is testable with **no live endpoint and no socket**. The tests drive
/// it with canned replies; the live path uses [`StdHttp`].
pub trait EmbedTransport {
    /// `POST` `body` to `url` with `headers`, and return the status and body.
    ///
    /// # Errors
    ///
    /// A string that **names** the failure (a refused connection, a connect or read timeout, an
    /// unsupported URL scheme). It travels into an abstain reason, so "it did not work" is not
    /// enough.
    fn post_json(
        &self,
        url: &str,
        headers: &[(&'static str, String)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<Reply, String>;
}

/// The live transport: one blocking HTTP/1.1 round trip over [`std::net`].
///
/// No TLS. Jack's embedder is a loopback `llama-server` or a plain-`http://` gateway on the
/// operator's network, and a half-supported `https://` would be a lie about what was verified — the
/// scheme is refused by name instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StdHttp;

impl EmbedTransport for StdHttp {
    fn post_json(
        &self,
        url: &str,
        headers: &[(&'static str, String)],
        body: &[u8],
        timeout: Duration,
    ) -> Result<Reply, String> {
        let target = Target::parse(url)?;
        let deadline = Instant::now() + timeout;
        let mut stream = connect(&target, timeout)?;
        stream.set_read_timeout(Some(timeout)).map_err(|e| {
            format!("the embedding call to {url} could not set a read timeout: {e}")
        })?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| {
            format!("the embedding call to {url} could not set a write timeout: {e}")
        })?;

        let mut head = format!("POST {} HTTP/1.1\r\n", target.path);
        head.push_str(&format!("Host: {}\r\n", target.host_header));
        head.push_str("Connection: close\r\nContent-Type: application/json\r\n");
        for (name, value) in headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

        stream
            .write_all(head.as_bytes())
            .and_then(|()| stream.write_all(body))
            .and_then(|()| stream.flush())
            .map_err(|e| format!("the embedding call to {url} failed while sending: {e}"))?;

        let raw = read_response(&mut stream, deadline, url)?;
        parse_reply(&raw, url)
    }
}

/// A parsed `http://host[:port]/path` URL. Plain HTTP only; no IPv6 literal support.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    /// The request target, never empty.
    path: String,
    /// The `Host:` header value, authority as written.
    host_header: String,
}

impl Target {
    fn parse(url: &str) -> Result<Self, String> {
        let rest = url.strip_prefix("http://").ok_or_else(|| {
            format!(
                "the embedding endpoint `{url}` is not an http:// URL; this client speaks plain \
                 HTTP and refuses to half-support any other scheme"
            )
        })?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(format!("the embedding endpoint `{url}` names no host"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (
                host.to_string(),
                port.parse::<u16>()
                    .map_err(|e| format!("the embedding endpoint `{url}` has a bad port: {e}"))?,
            ),
            None => (authority.to_string(), 80),
        };
        Ok(Self {
            host,
            port,
            path: path.to_string(),
            host_header: authority.to_string(),
        })
    }

    /// How this endpoint reads in an error: `host:port`.
    fn label(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Connect to the first address that accepts, naming each failure kind.
fn connect(target: &Target, timeout: Duration) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .map_err(|e| {
            format!(
                "the embedding call to {} could not resolve: {e}",
                target.label()
            )
        })?
        .collect();
    if addrs.is_empty() {
        return Err(format!(
            "the embedding call to {} resolved to no address",
            target.label()
        ));
    }
    let mut kind: Option<std::io::ErrorKind> = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(e) => kind = Some(e.kind()),
        }
    }
    let label = target.label();
    Err(match kind {
        Some(std::io::ErrorKind::ConnectionRefused) => {
            format!("the embedding call to {label} was refused")
        }
        Some(std::io::ErrorKind::TimedOut) => format!("the embedding call to {label} timed out"),
        _ => format!("the embedding call to {label} failed"),
    })
}

/// Read one HTTP/1.1 response, framed by `Content-Length`, the chunked terminator, or the peer's
/// close.
///
/// `deadline` is an ABSOLUTE bound on the whole read, checked before each `read` — a per-read
/// `SO_RCVTIMEO` alone lets a peer that dribbles one byte at a time reset the budget forever. A
/// timed-out read is only a valid ending when the peer's close is the terminator; for a sized or
/// chunked frame, stopping now would hand back a TRUNCATED body that would parse as a complete
/// answer.
fn read_response(stream: &mut TcpStream, deadline: Instant, url: &str) -> Result<Vec<u8>, String> {
    /// How the body's end is known.
    enum Frame {
        /// The head has not arrived yet.
        Unframed,
        /// `sep + 4 + len` bytes in total.
        Sized(usize),
        /// Ends at the zero chunk's terminator.
        Chunked,
        /// No length and no chunking: the peer's close is the only terminator.
        Close,
    }

    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut frame = Frame::Unframed;
    loop {
        // The head is parsed once, on the first read that carries its terminator. The `matches!`
        // result is bound to a local FIRST: a `.filter(|_| matches!(&frame, …))` temporary lives to
        // the end of the `if let` statement, and its immutable borrow would conflict with the
        // `frame = …` assignment in the body.
        let head_pending = matches!(&frame, Frame::Unframed);
        let head_end = if head_pending {
            raw.windows(4).position(|w| w == b"\r\n\r\n")
        } else {
            None
        };
        if let Some(sep) = head_end {
            let head = String::from_utf8_lossy(&raw[..sep]).to_ascii_lowercase();
            // Same per-line reading as `parse_reply`: a `Transfer-Encoding` whose value names
            // chunked, whatever the spacing after the colon.
            let chunked = head.lines().any(|line| {
                line.split_once(':').is_some_and(|(name, value)| {
                    name.trim().eq("transfer-encoding") && value.contains("chunked")
                })
            });
            frame = if chunked {
                Frame::Chunked
            } else if let Some(len) = head.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim() != "content-length" {
                    return None;
                }
                value.trim().parse::<usize>().ok()
            }) {
                Frame::Sized(sep + 4 + len)
            } else {
                Frame::Close
            };
        }
        match &frame {
            Frame::Sized(total) if raw.len() >= *total => break,
            // The encoded form always ENDS with the zero chunk's terminator, and `decode_chunked`
            // stops at the zero chunk's size line — so a frame this test accepts is one the decoder
            // can finish. A truncation that happens to end in those bytes is still caught: the
            // decoder needs the size lines that precede them.
            Frame::Chunked if raw.ends_with(b"0\r\n\r\n") => break,
            _ => {}
        }
        if Instant::now() >= deadline {
            if matches!(&frame, Frame::Close) {
                break;
            }
            return Err(format!(
                "the embedding call to {url} timed out before the response frame completed \
                 ({} byte(s) received)",
                raw.len()
            ));
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // Only a close-delimited body may end here; `parse_reply` decides whether what
                // arrived is a usable frame.
                if matches!(&frame, Frame::Close) {
                    break;
                }
                return Err(format!(
                    "the embedding call to {url} timed out before the response frame completed"
                ));
            }
            Err(e) => {
                return Err(format!(
                    "the embedding call to {url} failed while reading: {e}"
                ))
            }
        }
    }
    Ok(raw)
}

/// Split a response into status and decoded body.
fn parse_reply(raw: &[u8], url: &str) -> Result<Reply, String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| format!("the embedding call to {url} returned no HTTP header terminator"))?;
    let head = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            format!("the embedding call to {url} returned a malformed status line: `{status_line}`")
        })?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let body = &raw[sep + 4..];
    let body = if chunked {
        decode_chunked(body, url)?
    } else {
        body.to_vec()
    };
    Ok(Reply { status, body })
}

/// Transfer-decode a chunked body.
fn decode_chunked(mut raw: &[u8], url: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let newline = raw.windows(2).position(|w| w == b"\r\n").ok_or_else(|| {
            format!("the embedding call to {url} returned a malformed chunked body: no size line")
        })?;
        let size_line = String::from_utf8_lossy(&raw[..newline]);
        let digits = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(digits, 16).map_err(|e| {
            format!("the embedding call to {url} returned a malformed chunk size `{digits}`: {e}")
        })?;
        let start = newline + 2;
        if size == 0 {
            return Ok(out);
        }
        if start + size > raw.len() {
            return Err(format!(
                "the embedding call to {url} returned a chunked body whose chunk overruns the \
                 buffer"
            ));
        }
        out.extend_from_slice(&raw[start..start + size]);
        raw = &raw[start + size..];
        if raw.len() >= 2 && &raw[..2] == b"\r\n" {
            raw = &raw[2..];
        }
    }
}

/// Resolve the embedding config from the process environment.
///
/// Absent is **not** a valid state here, unlike `jack-dynmem`'s fail-open tier: an unset knob means
/// the instrument check cannot run the tested metric at all, and quietly ranking by token overlap
/// instead would report a run that never happened.
///
/// # Errors
///
/// `JACK_EMBED_URL` or `JACK_EMBED_MODEL` is unset or empty. The message names the knob.
pub fn config_from_env() -> Result<EmbedConfig, String> {
    config_with(env_first_set)
}

/// The pure, testable core of [`config_from_env`]: the caller supplies the key getter, so no test
/// reads the process environment (the same shape as `jack_dynmem::embed::embed_config_with`).
///
/// # Errors
///
/// Either required knob resolves to `None`. The message names the missing knob.
pub fn config_with(get: impl Fn(&[&str]) -> Option<String>) -> Result<EmbedConfig, String> {
    Ok(EmbedConfig {
        url: required(&get, EMBED_URL_KEYS)?,
        model: required(&get, EMBED_MODEL_KEYS)?,
        // The same reading `jack-dynmem` does: an empty key is NO key, never an empty
        // `Authorization` header, and the value stays a `Secret` so no error or log can print it.
        api_key: get(EMBED_API_KEY_KEYS)
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty())
            .map(Secret::new),
    })
}

/// The first set, non-empty value among `keys`, or an error naming them.
///
/// Takes the getter by reference so [`config_with`] can call it once per knob without moving it.
fn required<F: Fn(&[&str]) -> Option<String>>(get: &F, keys: &[&str]) -> Result<String, String> {
    get(keys).ok_or_else(|| {
        format!(
            "the embedding endpoint is not configured: `{}` is unset, so the lessons cannot be \
             ranked by embedding",
            keys.join("` and `")
        )
    })
}

/// Rank lessons by embedding cosine similarity against the query (#640).
///
/// This is the real metric the maze instrument check requires; [`crate::reasoning::TokenOverlap`]
/// remains the deterministic stand-in for the rule's own tests, untouched.
///
/// One `POST /v1/embeddings` carries the query and every lesson's **whole record**
/// ([`Lesson::record_text`]) in a single `input` array. The returned pairs are in lesson order and
/// are NOT sorted — [`crate::reasoning::select`] sorts, and it is the only order that matters.
pub struct EmbeddingSimilarity {
    config: EmbedConfig,
    timeout: Duration,
    transport: Box<dyn EmbedTransport + Send + Sync>,
}

impl EmbeddingSimilarity {
    /// Build the similarity over a resolved config and an explicit transport.
    #[must_use]
    pub fn new(
        config: EmbedConfig,
        timeout: Duration,
        transport: Box<dyn EmbedTransport + Send + Sync>,
    ) -> Self {
        Self {
            config,
            timeout,
            transport,
        }
    }

    /// Build the live similarity from Jack's knobs ([`config_from_env`]) over [`StdHttp`].
    ///
    /// # Errors
    ///
    /// A knob is unset or empty — see [`config_from_env`]. This is the instrument check's entry
    /// point, so it refuses rather than degrading to token overlap.
    pub fn from_env() -> Result<Self, String> {
        Ok(Self::new(
            config_from_env()?,
            EMBED_TIMEOUT,
            Box::new(StdHttp),
        ))
    }
}

impl Similarity for EmbeddingSimilarity {
    fn rank(&self, query: &str, lessons: &[Lesson]) -> Result<Vec<(usize, f32)>, String> {
        // Nothing to rank is an empty ranking, not a failure: no call is made at all. This is the
        // one place `Ok(vec![])` is the truth, and it is distinguishable from a failure because the
        // failure arms below are all `Err`.
        if lessons.is_empty() {
            return Ok(Vec::new());
        }

        // The query first, then one text per lesson — `jack-dynmem`'s batching: one `input` array.
        let mut inputs: Vec<String> = Vec::with_capacity(lessons.len() + 1);
        inputs.push(query.to_string());
        inputs.extend(lessons.iter().map(Lesson::record_text));
        // Read the count BEFORE the serializer takes ownership of `inputs`.
        let expected = inputs.len();

        // `model` is borrowed explicitly: the field sits behind `&self`, so it must not be read as
        // a move out of a shared reference. `inputs` is moved, which is fine — `expected` was
        // captured above.
        let body = serde_json::to_vec(
            &serde_json::json!({ "model": &self.config.model, "input": inputs }),
        )
        .map_err(|e| format!("the embedding request could not be encoded as JSON: {e}"))?;

        // #475: the key is used ONLY on the wire. It is a `Secret`, so the header value is built
        // here and this value cannot reach an error string.
        let headers: Vec<(&'static str, String)> =
            match self.config.api_key.as_ref().filter(|key| !key.is_empty()) {
                Some(key) => vec![("Authorization", format!("Bearer {}", key.expose()))],
                None => Vec::new(),
            };

        let reply = self
            .transport
            .post_json(&self.config.url, &headers, &body, self.timeout)?;

        if !(200..300).contains(&reply.status) {
            return Err(format!(
                "the embedding endpoint answered HTTP {} for {} lesson(s) and the query: {}",
                reply.status,
                lessons.len(),
                snippet(&reply.body)
            ));
        }

        let value: Value = serde_json::from_slice(&reply.body).map_err(|e| {
            format!(
                "the embedding endpoint's body was not JSON ({e}): {}",
                snippet(&reply.body)
            )
        })?;
        let vectors = decode_embeddings(&value).ok_or_else(|| {
            "the embedding endpoint's body was not an embeddings response: it has no \
             `data[].embedding` array of numbers"
                .to_string()
        })?;

        // The endpoint must answer one vector per input. A short answer means it silently dropped
        // an input, which would pair a lesson with the wrong vector — the ranking would still look
        // like a ranking, which is why it is refused rather than truncated.
        let Some((query_vector, lesson_vectors)) = vectors.split_first() else {
            return Err(format!(
                "the embedding endpoint returned no vectors for {} lesson(s) and the query",
                lessons.len()
            ));
        };
        if vectors.len() != expected {
            return Err(format!(
                "the embedding endpoint returned {} vector(s) for {} lesson(s) and the query \
                 ({expected} inputs required)",
                vectors.len(),
                lessons.len()
            ));
        }

        score_lessons(query_vector, lessons, lesson_vectors)
    }
}

/// Score each lesson vector against the query vector, refusing anything the caller cannot use.
///
/// The trait's caller ([`crate::reasoning::select`]) refuses a duplicated index, an index outside
/// `lessons`, and a non-finite score. Indices here cannot duplicate or run out of range — they are
/// `0..lessons.len()` by construction — so the checks that remain are the ones the endpoint's
/// numbers can fail: a **non-finite** element, and a vector whose **width** differs from the
/// query's. Two widths are two embedding spaces, not two vectors, so this is refused rather than
/// scored the no-signal value.
fn score_lessons(
    query_vector: &[f32],
    lessons: &[Lesson],
    lesson_vectors: &[Vec<f32>],
) -> Result<Vec<(usize, f32)>, String> {
    if lesson_vectors.len() != lessons.len() {
        return Err(format!(
            "the embedding endpoint returned {} lesson vector(s) for {} lesson(s)",
            lesson_vectors.len(),
            lessons.len()
        ));
    }
    if let Some(position) = query_vector.iter().position(|value| !value.is_finite()) {
        return Err(format!(
            "the embedding endpoint returned a non-finite value at query index {position}, so no \
             similarity can be computed"
        ));
    }
    let mut ranked: Vec<(usize, f32)> = Vec::with_capacity(lessons.len());
    for (index, (lesson, vector)) in lessons.iter().zip(lesson_vectors).enumerate() {
        if let Some(position) = vector.iter().position(|value| !value.is_finite()) {
            return Err(format!(
                "the embedding endpoint returned a non-finite value at index {position} of {}'s \
                 vector, so its similarity cannot be computed",
                lesson.id
            ));
        }
        if vector.len() != query_vector.len() {
            return Err(format!(
                "the embedding endpoint returned {}'s vector at width {} and the query's at width \
                 {}: two widths are two embedding spaces, not a match",
                lesson.id,
                vector.len(),
                query_vector.len()
            ));
        }
        // Cosine lands in [-1.0, 1.0], so the narrowing to `f32` cannot lose a magnitude a caller
        // can observe; the seam's score is an `f32`.
        #[allow(clippy::cast_possible_truncation)]
        let score = cosine(query_vector, vector) as f32;
        // `cosine` already answers 0.0 for a zero-norm pair rather than NaN, so this is a guard on
        // the metric itself rather than on this call: it must never hand the selector a score it
        // would refuse.
        if !score.is_finite() {
            return Err(format!(
                "{}'s similarity came out as {score}, which is not a number",
                lesson.id
            ));
        }
        ranked.push((index, score));
    }
    Ok(ranked)
}

/// A short, single-line excerpt of a body for an error message.
///
/// Bounded so a large HTML error page cannot flood an abstain reason, and flattened so it stays one
/// line.
fn snippet(body: &[u8]) -> String {
    const CAP: usize = 200;
    let text = String::from_utf8_lossy(body);
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return "(empty body)".to_string();
    }
    if flat.chars().count() <= CAP {
        return flat;
    }
    let head: String = flat.chars().take(CAP).collect();
    format!("{head}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A transport that answers one canned reply and records the request body. It touches no
    /// socket, so the ranking's behaviour is pinned with no live endpoint. `Clone`-able so a test
    /// keeps a handle to read back what was sent.
    #[derive(Clone)]
    struct Canned {
        status: u16,
        body: String,
        seen: Arc<Mutex<Option<String>>>,
    }

    impl Canned {
        fn new(status: u16, body: &str) -> Self {
            Self {
                status,
                body: body.to_string(),
                seen: Arc::new(Mutex::new(None)),
            }
        }

        /// The request body the last call sent, if any.
        fn sent(&self) -> Option<String> {
            self.seen.lock().ok().and_then(|slot| slot.clone())
        }
    }

    impl EmbedTransport for Canned {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: Duration,
        ) -> Result<Reply, String> {
            if let Ok(mut slot) = self.seen.lock() {
                *slot = Some(String::from_utf8_lossy(body).into_owned());
            }
            Ok(Reply {
                status: self.status,
                body: self.body.clone().into_bytes(),
            })
        }
    }

    /// Two lessons, so a count mismatch has a lesson count to disagree with.
    fn lessons() -> Vec<Lesson> {
        vec![
            Lesson {
                id: "l0".into(),
                cue: "when the call is retried".into(),
                instruction: "PREFER retrying once".into(),
                prefer: None,
                avoid: None,
                stored_rank: 0,
            },
            Lesson {
                id: "l1".into(),
                cue: "when the option is narrowed".into(),
                instruction: "AVOID widening the scope".into(),
                prefer: None,
                avoid: None,
                stored_rank: 1,
            },
        ]
    }

    /// The config every canned test uses; the URL is never dialled.
    fn config(url: &str) -> EmbedConfig {
        EmbedConfig {
            url: url.to_string(),
            model: "gte-Qwen2-1.5B-instruct".into(),
            api_key: None,
        }
    }

    fn similarity(transport: &Canned) -> EmbeddingSimilarity {
        EmbeddingSimilarity::new(
            config("http://embed.invalid/v1/embeddings"),
            EMBED_TIMEOUT,
            Box::new(transport.clone()),
        )
    }

    /// A fixed body ranks every lesson, and every index it hands back is one the caller can
    /// resolve. Vectors are 2-D so the expected cosines are exact: the query is `[1, 0]`, so
    /// lesson 0 (`[1, 0]`) scores 1.0 and lesson 1 (`[0, 1]`) scores 0.0.
    #[test]
    fn a_fixed_body_ranks_every_lesson_with_in_range_indices() {
        let body = r#"{"data":[
            {"embedding":[1.0,0.0]},
            {"embedding":[1.0,0.0]},
            {"embedding":[0.0,1.0]}
        ]}"#;
        let lessons = lessons();
        let transport = Canned::new(200, body);
        let ranked = similarity(&transport)
            .rank("an option leads retry", &lessons)
            .expect("a well-formed body ranks");
        assert_eq!(ranked.len(), lessons.len(), "one pair per lesson");
        assert!(
            ranked.iter().all(|(index, _)| *index < lessons.len()),
            "every index is a position in `lessons`: {ranked:?}"
        );
        let mut indices: Vec<usize> = ranked.iter().map(|(index, _)| *index).collect();
        indices.sort_unstable();
        indices.dedup();
        assert_eq!(indices.len(), lessons.len(), "no duplicated index");
        assert!((ranked[0].1 - 1.0).abs() < 1e-6, "{ranked:?}");
        assert!(ranked[1].1.abs() < 1e-6, "{ranked:?}");
    }

    /// The request carries the query and each lesson's WHOLE record — the cue, the instruction and
    /// the declared kinds — because embedding only the cue loses what the pre-filter and the check
    /// depend on (§7.2).
    #[test]
    fn the_request_carries_the_query_and_every_lessons_whole_record() {
        // Two inputs (the query and the one lesson), so two vectors.
        let body = r#"{"data":[{"embedding":[1.0]},{"embedding":[1.0]}]}"#;
        let transport = Canned::new(200, body);
        let lessons_with_kinds = vec![Lesson {
            id: "l0".into(),
            cue: "when the call is retried".into(),
            instruction: "PREFER retrying once".into(),
            prefer: Some("retry".into()),
            avoid: Some("widen".into()),
            stored_rank: 0,
        }];
        similarity(&transport)
            .rank("an option leads retry", &lessons_with_kinds)
            .expect("the request and a matching body rank");
        let sent = transport.sent().expect("a request was made");
        assert!(sent.contains("an option leads retry"), "{sent}");
        assert!(sent.contains("PREFER retrying once"), "{sent}");
        assert!(
            sent.contains("prefer retry"),
            "the kind is embedded: {sent}"
        );
        assert!(sent.contains("avoid widen"), "the kind is embedded: {sent}");
        assert!(sent.contains("gte-Qwen2-1.5B-instruct"), "{sent}");
    }

    /// A refused connection is an ERROR that names the failure — never `Ok(vec![])`. An empty
    /// success would reach the operator as "no lesson matched", which is a different fact from "the
    /// embedder was not there".
    #[test]
    fn a_refused_connection_is_an_error_naming_the_failure() {
        // A port that was just listening and is now closed: connecting refuses rather than being
        // slow, so the test needs no timing tolerance.
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        drop(listener);
        let similarity = EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            Duration::from_secs(2),
            Box::new(StdHttp),
        );
        let reason = similarity
            .rank("an option leads retry", &lessons())
            .expect_err("a refused connection is not an empty ranking");
        assert!(
            reason.contains("refused"),
            "the reason must name the refusal: {reason}"
        );
        assert!(
            reason.contains(&format!("127.0.0.1:{port}")),
            "the reason must name the endpoint: {reason}"
        );
    }

    /// A non-2xx answer names the status, so an abstain reason distinguishes "the embedder said no"
    /// from "the embedder was not there".
    #[test]
    fn a_non_2xx_status_is_an_error_naming_the_status() {
        let transport = Canned::new(503, "upstream is restarting");
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("a 503 is not a ranking");
        assert!(reason.contains("503"), "{reason}");
        assert!(
            reason.contains("upstream is restarting"),
            "the reason keeps what the endpoint said: {reason}"
        );
    }

    /// A body that is not an embeddings response is refused by name, both when it is not JSON at
    /// all and when it is JSON of the wrong shape.
    #[test]
    fn a_malformed_body_is_an_error() {
        let transport = Canned::new(200, "not json at all");
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("a non-JSON body is not a ranking");
        assert!(reason.contains("was not JSON"), "{reason}");

        let transport = Canned::new(200, r#"{"data":"nope"}"#);
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("a wrong-shaped body is not a ranking");
        assert!(reason.contains("not an embeddings response"), "{reason}");
    }

    /// One vector per INPUT is required: the query plus every lesson. An endpoint that answers
    /// fewer has silently dropped an input, and pairing a lesson with the neighbouring vector would
    /// still look like a ranking.
    #[test]
    fn a_vector_count_that_does_not_match_the_lessons_is_an_error() {
        // Two lessons need three vectors (the query plus two); this body has two.
        let transport = Canned::new(200, r#"{"data":[{"embedding":[1.0]},{"embedding":[1.0]}]}"#);
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("two vectors cannot answer for two lessons and a query");
        assert!(reason.contains("2 vector"), "{reason}");
        assert!(reason.contains("2 lesson"), "{reason}");

        // And an empty `data` is the same fault, not an empty ranking.
        let transport = Canned::new(200, r#"{"data":[]}"#);
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("an empty body cannot answer for two lessons");
        assert!(reason.contains("vector"), "{reason}");
    }

    /// A non-finite score must never be handed to the caller, which refuses one. End to end, JSON
    /// has no `NaN`/`Infinity` literal and `serde_json` refuses an out-of-range float, so such a
    /// body is caught as malformed — and the numeric guard itself is driven directly below, because
    /// the guard is the thing that must hold whatever the decoder does.
    #[test]
    fn a_non_finite_number_is_refused_rather_than_scored() {
        // `serde_json` refuses an out-of-range float literal, so this arrives as malformed rather
        // than as a non-finite vector.
        let body = r#"{"data":[{"embedding":[1e999]},{"embedding":[1e999]}]}"#;
        let transport = Canned::new(200, body);
        let reason = similarity(&transport)
            .rank("an option leads retry", &lessons())
            .expect_err("1e999 is not a number the client can score");
        assert!(
            reason.contains("was not JSON") || reason.contains("non-finite"),
            "a non-finite element is refused by name: {reason}"
        );

        // The guard itself: a decoder that ever produced a non-finite vector must not hand the
        // selector a score it would refuse.
        let lessons = lessons();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let vectors = vec![vec![1.0, 0.0], vec![bad, 1.0]];
            let reason = score_lessons(&[1.0, 0.0], &lessons, &vectors)
                .expect_err("a non-finite element is not a vector");
            assert!(reason.contains("non-finite"), "{bad}: {reason}");
        }
        // A non-finite QUERY vector is refused for the same reason.
        let vectors = vec![vec![1.0, 0.0], vec![1.0, 0.0]];
        let reason = score_lessons(&[f32::NAN, 0.0], &lessons, &vectors)
            .expect_err("a non-finite query is not a vector");
        assert!(reason.contains("non-finite"), "{reason}");
    }

    /// A width mismatch is refused, not scored as a shared prefix: two widths are two embedding
    /// spaces, and a prefix score would be a confident number about two different models.
    #[test]
    fn a_width_mismatch_is_refused() {
        let lessons = lessons();
        let vectors = vec![vec![1.0, 0.0], vec![1.0, 0.0, 0.0]];
        let reason =
            score_lessons(&[1.0, 0.0], &lessons, &vectors).expect_err("two widths are two spaces");
        assert!(reason.contains("two embedding spaces"), "{reason}");
    }

    /// No lessons is an empty ranking and makes NO call — the one case where `Ok(vec![])` is the
    /// truth. It is distinguishable from a failure because every failure arm is `Err`.
    #[test]
    fn no_lessons_is_an_empty_ranking_and_sends_nothing() {
        let transport = Canned::new(200, "this body would be a malformed failure");
        let ranked = similarity(&transport)
            .rank("an option leads retry", &[])
            .expect("nothing to rank is not a failure");
        assert!(ranked.is_empty(), "{ranked:?}");
        assert!(
            transport.sent().is_none(),
            "no request is made for no lessons"
        );
    }

    /// The config refusal names the knob, so an operator reading an abstain reason knows which
    /// variable to set rather than being told "error". The getter is supplied, so no test reads the
    /// process environment.
    #[test]
    fn an_unset_knob_is_an_error_that_names_the_knob() {
        let reason = config_with(|_| None).expect_err("no knob is set");
        assert!(reason.contains("JACK_EMBED_URL"), "{reason}");
        assert!(reason.contains("unset"), "{reason}");

        // The URL alone is not enough: the model is required too, and the reason names it.
        let url_only = config_with(|keys| {
            if keys == EMBED_URL_KEYS {
                Some("http://e/v1/embeddings".into())
            } else {
                None
            }
        });
        let reason = url_only.expect_err("the model knob is missing");
        assert!(reason.contains("JACK_EMBED_MODEL"), "{reason}");

        // Both present, and an empty key is NO key.
        let resolved = config_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("gte-Qwen2-1.5B-instruct".into()),
            k if k == EMBED_API_KEY_KEYS => Some("   ".into()),
            _ => None,
        })
        .expect("both required knobs are present");
        assert_eq!(resolved.url, "http://e/v1/embeddings");
        assert_eq!(resolved.model, "gte-Qwen2-1.5B-instruct");
        assert!(resolved.api_key.is_none(), "an empty key is no key");
    }

    /// A body served over a real socket is read by the live transport: this pins the framing
    /// (status line, `Content-Length`, body) end to end. No embedding endpoint is involved.
    #[test]
    fn the_std_transport_reads_a_real_http_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        let body =
            r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[1.0,0.0]},{"embedding":[0.0,1.0]}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            if let Ok((mut socket, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = socket.read(&mut buf);
                let _ = socket.write_all(response.as_bytes());
            }
        });
        let similarity = EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            Duration::from_secs(5),
            Box::new(StdHttp),
        );
        let ranked = similarity
            .rank("an option leads retry", &lessons())
            .expect("a served body ranks");
        assert_eq!(ranked.len(), 2, "{ranked:?}");
        assert!((ranked[0].1 - 1.0).abs() < 1e-6, "{ranked:?}");
        assert!(ranked[1].1.abs() < 1e-6, "{ranked:?}");
    }

    /// A chunked response is decoded, not read as garbage: Jack's loopback `llama-server` frames
    /// with `Transfer-Encoding: chunked`.
    #[test]
    fn the_std_transport_decodes_a_chunked_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        // The query's vector, then the one lesson's — two inputs, two vectors.
        let body = r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[1.0,0.0]}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        );
        std::thread::spawn(move || {
            if let Ok((mut socket, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = socket.read(&mut buf);
                let _ = socket.write_all(response.as_bytes());
            }
        });
        let similarity = EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            Duration::from_secs(5),
            Box::new(StdHttp),
        );
        let mut all = lessons();
        let one = vec![all.remove(0)];
        let ranked = similarity
            .rank("an option leads retry", &one)
            .expect("a chunked body ranks");
        assert_eq!(ranked.len(), 1, "{ranked:?}");
        assert!((ranked[0].1 - 1.0).abs() < 1e-6, "{ranked:?}");
    }

    /// A URL this client will not speak is refused by name rather than half-attempted.
    #[test]
    fn a_non_http_url_is_refused_by_name() {
        let reason = StdHttp
            .post_json(
                "https://embed.invalid/v1/embeddings",
                &[],
                b"{}",
                Duration::from_secs(1),
            )
            .expect_err("https is not supported");
        assert!(reason.contains("not an http:// URL"), "{reason}");
    }
}
