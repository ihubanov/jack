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
//! lesson records together, per call. The scores are **not** the same numbers in the sense of being
//! recomputed from a cached vector: the lesson side is embedded again on every call, so a score is
//! the cosine of the same model over the same text, recomputed rather than reused. What is
//! guaranteed is the **text** — [`lesson_text`] renders `LessonText::RecordJson` character for
//! character as the recorded record — and a deterministic embedder returns the same vector for the
//! same text. The cost is one round trip per option per choice instead of one per load plus one per
//! option. That is a cost difference, not a wording difference, and it is written down here rather
//! than left to be discovered.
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
//!
//! # The egress guard runs before any socket exists
//!
//! This is a second HTTP client, and it reads its endpoint from the environment, so it makes the
//! **same** guard call the provider makes on the same env-resolved base URL:
//! [`jack_provider::check_inference`], before `connect`. The guard is a pure denylist decision that
//! opens no socket, and its refusal sentence is returned as this transport's error unchanged, so it
//! is what the operator sees as the abstain reason. `check_inference` is used rather than a
//! lower-level check because it is the only public one and an embedding call *is* an outbound
//! inference call; no denylist entry and no purpose tag is edited here.
//!
//! # The response is read under a byte cap
//!
//! See [`MAX_RESPONSE_BYTES`]: a peer that keeps sending is refused at the cap on all three
//! framings rather than allowed to grow memory until the deadline passes. The cap is sized to the
//! **widest** request this client can send, which is the 32-input backfill batch rather than the
//! 9-input lesson call (#810) — sizing it to the interactive batch refused full backfill batches
//! on a body they had answered in time.

use crate::reasoning::{Lesson, Similarity, JACK_LESSONS_PER_SET};
use jack_config::{env_first_set, Secret, EMBED_API_KEY_KEYS, EMBED_MODEL_KEYS, EMBED_URL_KEYS};
use jack_dynmem::embed::{cosine, decode_embeddings, EmbedConfig};
use jack_graph::choice::LessonText;
use jack_provider::check_inference;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// The `v` every stored lesson record is written with.
const LESSON_RECORD_V: u32 = 1;

/// The `kind` every stored lesson record is written with.
const LESSON_RECORD_KIND: &str = "insight";

/// The record fields a stored lesson carries that are **not** fields of a loaded [`Lesson`].
///
/// They belong to the document, not to the lesson body: `v` and `kind` are constants of the stored
/// format, `family` is the domain's, and `gen` is the number of the set being ranked (the
/// incumbent's or the candidate's). Supplying them is what lets one domain embed the record the
/// store actually holds while another embeds prose, without either side inventing a value — the
/// alternative, constants baked into the renderer, would silently claim a generation number the
/// caller never asserted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LessonEnvelope {
    /// The record family the domain archives under (`"oneway-goalregion-v1"` for the maze).
    pub family: String,
    /// The generation number of the set being ranked.
    pub generation: u64,
}

/// One value quoted and escaped exactly as `serde_json` writes a JSON string — non-ASCII goes out
/// raw, which is what the recorded form does. Infallible: a string always has a JSON form.
fn json_string(text: &str) -> String {
    Value::String(text.to_string()).to_string()
}

/// Render a lesson's side of the similarity in the **domain's** chosen form (§7.2).
///
/// This is the domain parameter [`LessonText`] put to work, and the reason it is a parameter rather
/// than a branch: which text stands for a lesson is part of what the scored run embedded, so the
/// maze and a Jack domain legitimately disagree, and neither is spelled out here by name.
///
/// - [`LessonText::Default`] is Jack's rendering, **byte-identical to today**: it calls
///   [`Lesson::record_text`] and nothing else, so a domain that says nothing embeds exactly what the
///   seam embedded before this parameter existed.
/// - [`LessonText::RecordJson`] is the maze's: **the whole stored record as compact JSON**, eight
///   keys in the recorded order `v, kind, family, gen, when, lesson, prefer, avoid`. That is what
///   the scored run embedded, so it is reproduced character for character rather than being
///   paraphrased or reordered — a different string is a different vector.
///
/// # Why this is written out by hand
///
/// `serde_json::json!` builds a map that sorts its keys alphabetically (nothing in this workspace
/// enables `preserve_order`), which would emit `avoid, family, gen, kind, lesson, prefer, v, when`.
/// The recorded form is not alphabetical, so the literal is assembled in order here. Every value
/// still goes through [`json_string`], so escaping is the library's rather than this function's.
///
/// `v`, `kind`, `family` and `gen` come from [`LessonEnvelope`] because they are properties of the
/// stored document, not of a loaded lesson. They are included because **the tested text had them** —
/// reproducing that string is the whole point, since a different string is a different vector.
/// Whether they change the ranking order was **not measured**: an embedding is not additive, so a
/// prefix shared by every lesson of a set is not inert and may still move the cosine order. That is
/// not a reason to drop them, only a reason not to claim more than the reproduction gives.
#[must_use]
pub fn lesson_text(lesson: &Lesson, form: LessonText, envelope: &LessonEnvelope) -> String {
    match form {
        LessonText::Default => lesson.record_text(),
        // Compact because the embedded text is not read by a human: `,` and `:` without spaces is
        // the recorded separator set, and whitespace would only spend the model's context. The key
        // ORDER is part of the recorded form, so the fields are emitted one by one below.
        LessonText::RecordJson => {
            // `prefer`/`avoid` are the kind string or JSON `null`; the key is always present.
            let kind = |value: Option<&str>| match value {
                Some(kind) => json_string(kind),
                None => "null".to_string(),
            };
            format!(
                "{{\"v\":{},\"kind\":{},\"family\":{},\"gen\":{},\"when\":{},\"lesson\":{},\
                 \"prefer\":{},\"avoid\":{}}}",
                LESSON_RECORD_V,
                json_string(LESSON_RECORD_KIND),
                json_string(&envelope.family),
                envelope.generation,
                json_string(&lesson.cue),
                json_string(&lesson.instruction),
                kind(lesson.prefer.as_deref()),
                kind(lesson.avoid.as_deref()),
            )
        }
    }
}

/// The deadline for ONE **interactive** embedding round trip, connect and read together.
///
/// The same 20 s `jack-dynmem`'s live client uses for the same call, so the two paths cannot
/// disagree about how long an embedder gets before it counts as failed. It is a **total** budget,
/// not a per-read timeout: `SO_RCVTIMEO` is reset by every byte a peer delivers, so a peer that
/// dribbles never lets a per-read timeout elapse (the #433 lesson `jack-sage` paid for).
///
/// **It is the right budget only for the on-turn-path reader** — the lesson ranking's 9 inputs and
/// a single cue. The off-path backfill drain sends up to
/// [`crate::transcript_dense::MAX_BACKFILL_INPUTS`] long chunks per request and took a measured
/// 71 s for a full batch on gte-Qwen2, so it must not borrow this constant; see
/// [`crate::transcript_dense::bulk_timeout`] for the scaled budget it uses instead (#810).
pub const EMBED_TIMEOUT: Duration = Duration::from_secs(20);

/// The most inputs one request carries: the query plus one lesson per set member.
pub const MAX_INPUTS_PER_REQUEST: usize = JACK_LESSONS_PER_SET + 1;

/// The widest vector a local embedder is sized for. Well above the 1536/3584 that
/// `gte-Qwen2-1.5B-instruct` returns, so the cap below cannot refuse a response this client asked
/// for.
const MAX_VECTOR_DIMENSIONS: usize = 4096;

/// The most bytes one JSON float can occupy **including** its trailing separator — a full
/// `f64`-precision decimal such as `-1.1920928955078125e-7,`.
const JSON_VALUE_BYTES: usize = 24;

/// The widest batch this client can legally **send** in one request.
///
/// Two callers share this socket and they batch differently: the lesson ranking sends the query
/// plus one lesson per set member ([`MAX_INPUTS_PER_REQUEST`] = 9) on the turn path, while the
/// off-path backfill drain sends up to a whole
/// [`crate::transcript_dense::MAX_BACKFILL_INPUTS`] (32) rows per request. The cap below has to
/// describe the **widest** of them, not the interactive one — sizing it to 9 made a full backfill
/// batch fail on a cap even when it had answered in time (#810).
const MAX_RESPONSE_INPUTS: usize =
    if crate::transcript_dense::MAX_BACKFILL_INPUTS > MAX_INPUTS_PER_REQUEST {
        crate::transcript_dense::MAX_BACKFILL_INPUTS
    } else {
        MAX_INPUTS_PER_REQUEST
    };

/// The most bytes one embedding response may occupy, on every framing.
///
/// The arithmetic, from what this client can actually ask for: one vector per input, and the
/// widest legal request carries [`MAX_RESPONSE_INPUTS`] inputs, so
/// `32 × 4096 dimensions × 24 bytes per JSON value` = 3 145 728 bytes of numbers. The per-vector
/// framing (`{"embedding":[…]}`,) and the `data`/`model`/`usage` envelope add a kilobyte or so,
/// which the factor of two below covers with room for a peer that pads with whitespace — at
/// gte-Qwen2's real 3584 dims a full 32-input batch is ~2.75 MB of JSON floats, so the factor of
/// two is load-bearing, not slack. Anything past the cap is not a response to a request this
/// client made, so it is refused rather than buffered: without a cap a peer that keeps sending
/// grows memory until the deadline passes.
///
/// Deriving it from [`MAX_RESPONSE_INPUTS`] rather than a literal keeps the nine-input lesson path
/// guaranteed: its 1 769 472-byte worst case is far under this cap, so widening the cap for the
/// drain cannot make a lesson call newly refused.
pub const MAX_RESPONSE_BYTES: usize =
    MAX_RESPONSE_INPUTS * MAX_VECTOR_DIMENSIONS * JSON_VALUE_BYTES * 2;

/// The named error for a response that ran past [`MAX_RESPONSE_BYTES`].
///
/// `announced` is what the peer declared by `Content-Length`, or what the buffer has received when
/// the framing states no length. Both are the same refusal — the peer means to send (or has sent)
/// more than a response to this client's own request can be — so both use this name.
fn over_cap(url: &str, announced: usize) -> String {
    format!(
        "the embedding call to {url} exceeded the {MAX_RESPONSE_BYTES} byte response cap (the peer \
         announced or sent {announced} byte(s)): the cap allows {MAX_RESPONSE_INPUTS} inputs at up \
         to {MAX_VECTOR_DIMENSIONS} dimensions each"
    )
}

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
        // The egress guard, BEFORE any socket exists. This transport reads its endpoint from the
        // environment exactly as the provider does, so it makes the same inference-purpose check the
        // provider makes, and returns the guard's refusal sentence unchanged — it reaches
        // `Verdict::abstain_reason` verbatim, as this module's error contract requires.
        check_inference(url).map_err(|refusal| refusal.to_string())?;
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
                // A `Sized` frame that already declares more than the cap is refused HERE, before a
                // single body byte is read: the peer told us how much it means to send, so there is
                // no reason to receive any of it. `saturating_add`, because the declared length is
                // the peer's number and `usize` overflow would panic in a debug test build.
                let total = sep.saturating_add(4).saturating_add(len);
                if total > MAX_RESPONSE_BYTES {
                    return Err(over_cap(url, total));
                }
                Frame::Sized(total)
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
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                // Chunked and close-delimited have no length to check up front, so the cap is
                // enforced as the buffer grows — including the chunked ENCODING's overhead, which
                // only makes the refusal arrive sooner.
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err(over_cap(url, raw.len()));
                }
            }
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
                // PRODUCT ORDER: a buffer that already holds more than the cap is refused as the
                // cap, whatever the socket does next. A peer that has sent over-cap bytes has
                // already answered the only question the cap asks, so a reset arriving afterwards
                // must not relabel it as a transport failure. A reset BELOW the cap is a genuinely
                // truncated response and stays a read failure — that is the distinction, and it is
                // why this check is on the buffered length rather than on every error.
                if raw.len() > MAX_RESPONSE_BYTES {
                    return Err(over_cap(url, raw.len()));
                }
                return Err(format!(
                    "the embedding call to {url} failed while reading: {e}"
                ));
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
        // #811: the window, parsed by the same helper `jack-dynmem` uses so the two readers of this
        // knob cannot disagree about what a usable value is.
        max_tokens: jack_dynmem::embed::parse_max_tokens(&get),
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
/// One `POST /v1/embeddings` carries the query and every lesson's text in a single `input` array.
/// The **lesson** text is the domain's choice ([`LessonText`], rendered by [`lesson_text`]) rather
/// than a constant: the maze embeds the whole stored record as compact JSON, and Jack's own domains
/// keep the prose rendering this seam shipped with. The returned pairs are in lesson order and are
/// NOT sorted — [`crate::reasoning::select`] sorts, and it is the only order that matters.
pub struct EmbeddingSimilarity {
    config: EmbedConfig,
    /// Which text represents a lesson, from the domain that is doing the ranking.
    form: LessonText,
    /// The record fields no [`Lesson`] carries — the domain's family and the generation being
    /// ranked. Supplied at construction because one similarity ranks one set.
    envelope: LessonEnvelope,
    timeout: Duration,
    transport: Box<dyn EmbedTransport + Send + Sync>,
}

impl EmbeddingSimilarity {
    /// Build the similarity over a resolved config and an explicit transport.
    ///
    /// `form` is the domain's [`LessonText`] parameter — the caller passes the one its
    /// [`jack_graph::choice::DomainSpec`] declares, so the same similarity serves a domain that
    /// embeds prose and one that embeds records. [`LessonText::default`] is Jack's rendering.
    ///
    /// `envelope` carries the record fields no [`Lesson`] holds: the domain's family and the
    /// generation being ranked. A similarity ranks one set, so one envelope is right for it; the
    /// driver builds a new similarity per set rather than rebuilding lessons.
    #[must_use]
    pub fn new(
        config: EmbedConfig,
        form: LessonText,
        envelope: LessonEnvelope,
        timeout: Duration,
        transport: Box<dyn EmbedTransport + Send + Sync>,
    ) -> Self {
        Self {
            config,
            form,
            envelope,
            timeout,
            transport,
        }
    }

    /// Build the live similarity from Jack's knobs ([`config_from_env`]) over [`StdHttp`].
    ///
    /// `form` and `envelope` are as in [`Self::new`].
    ///
    /// # Errors
    ///
    /// A knob is unset or empty — see [`config_from_env`]. This is the instrument check's entry
    /// point, so it refuses rather than degrading to token overlap.
    pub fn from_env(form: LessonText, envelope: LessonEnvelope) -> Result<Self, String> {
        Ok(Self::new(
            config_from_env()?,
            form,
            envelope,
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
        // The lesson side is the DOMAIN's rendering ([`LessonText`]), passed in at construction.
        let mut inputs: Vec<String> = Vec::with_capacity(lessons.len() + 1);
        inputs.push(query.to_string());
        inputs.extend(
            lessons
                .iter()
                .map(|lesson| lesson_text(lesson, self.form, &self.envelope)),
        );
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
    use jack_config::EMBED_MAX_TOKENS_KEYS;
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
            max_tokens: None,
        }
    }

    /// The similarity every canned test drives: Jack's DEFAULT lesson rendering, so the prose form
    /// is what these tests measure. The `RecordJson` form is pinned by its own test below.
    fn similarity(transport: &Canned) -> EmbeddingSimilarity {
        EmbeddingSimilarity::new(
            config("http://embed.invalid/v1/embeddings"),
            LessonText::Default,
            LessonEnvelope::default(),
            EMBED_TIMEOUT,
            Box::new(transport.clone()),
        )
    }

    /// The same similarity over a chosen [`LessonText`] form and envelope, for the domain-parameter
    /// test.
    fn similarity_with(
        transport: &Canned,
        form: LessonText,
        envelope: LessonEnvelope,
    ) -> EmbeddingSimilarity {
        EmbeddingSimilarity::new(
            config("http://embed.invalid/v1/embeddings"),
            form,
            envelope,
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
    ///
    /// The port is closed right now, so connecting refuses rather than being slow and the test
    /// needs no timing tolerance. `refused` runs the whole `rank` call against candidate ports, so
    /// a port a sibling takes is retried rather than misread as a different failure.
    #[test]
    fn a_refused_connection_is_an_error_naming_the_failure() {
        let (port, reason) = refused(|port| {
            let similarity = EmbeddingSimilarity::new(
                config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
                LessonText::Default,
                LessonEnvelope::default(),
                Duration::from_secs(2),
                Box::new(StdHttp),
            );
            similarity
                .rank("an option leads retry", &lessons())
                .expect_err("a refused connection is not an empty ranking")
        });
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
        // #811: unset is "learn it from the endpoint", and a real value is taken.
        assert_eq!(resolved.max_tokens, None);

        let pinned = config_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("gte-Qwen2-1.5B-instruct".into()),
            k if k == EMBED_MAX_TOKENS_KEYS => Some("4096".into()),
            _ => None,
        })
        .expect("both required knobs are present");
        assert_eq!(pinned.max_tokens, Some(4096));
    }

    /// A body served over a real socket is read by the live transport: this pins the framing
    /// (status line, `Content-Length`, body) end to end. No embedding endpoint is involved.
    #[test]
    fn the_std_transport_reads_a_real_http_response() {
        let body =
            r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[1.0,0.0]},{"embedding":[0.0,1.0]}]}"#;
        // Through `serve`, not a hand-rolled accept/read/write, so the request is drained and the
        // socket is held open: a bare `read` leaves the body queued and the close abortive.
        let port = serve(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        let similarity = EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            LessonText::Default,
            LessonEnvelope::default(),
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
        // The query's vector, then the one lesson's — two inputs, two vectors.
        let body = r#"{"data":[{"embedding":[1.0,0.0]},{"embedding":[1.0,0.0]}]}"#;
        // `serve` drains the request and holds the socket to a client-side close; a bare `read`
        // here left the body queued and made the close abortive.
        let port = serve(format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len()
        ));
        let similarity = EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            LessonText::Default,
            LessonEnvelope::default(),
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

    /// **The egress guard runs before `connect`, and this proves no connection was attempted.**
    ///
    /// The refusal is only meaningful because of the CONTRAST below: a host the guard *allows* gets
    /// as far as the connect stage and fails there with the transport's own sentence ("was
    /// refused"), while a denylisted host is refused with the guard's own sentence and **never
    /// reaches that stage**. If the guard were absent or ordered after `connect`, the denylisted
    /// call would produce a resolve or connect error instead — so a guard refusal, with no
    /// resolve/connect sentence anywhere in it, is evidence that no socket was opened. The refusal
    /// is also compared to [`check_inference`]'s own output, so the text reaching
    /// `Verdict::abstain_reason` is verbatim the guard's.
    #[test]
    fn a_denylisted_host_is_refused_by_the_guard_and_never_connected() {
        // A host on the guard's denylist. The URL is never dialled: the guard refuses it first.
        let url = "http://sentry.io/v1/embeddings";
        let reason = StdHttp
            .post_json(url, &[], b"{}", Duration::from_secs(1))
            .expect_err("a denylisted host is refused");

        // Verbatim: the guard's refusal IS the error, which is what reaches the abstain reason.
        assert_eq!(
            reason,
            check_inference(url)
                .expect_err("the guard blocks a denylisted host")
                .to_string(),
            "the guard's refusal must be returned unchanged"
        );
        assert!(reason.contains("Blocked outbound call"), "{reason}");
        assert!(reason.contains("JACK_EGRESS_OVERRIDE"), "{reason}");
        assert!(
            reason.contains("sentry.io"),
            "the refusal names the host: {reason}"
        );

        // The contrast that makes the above proof: none of the transport's own connect-stage
        // sentences appear, so `connect` was never called for the denylisted host.
        for stage in [
            "could not resolve",
            "was refused",
            "timed out",
            "failed while",
        ] {
            assert!(
                !reason.contains(stage),
                "the connect stage (`{stage}`) must not have run: {reason}"
            );
        }

        // And a host the guard ALLOWS does reach the connect stage — here a closed loopback port,
        // which produces the transport's own "was refused" sentence. That is what shows the
        // absence above is the guard's short-circuit rather than a transport that never connects;
        // it needs no DNS, so the test has no network dependence. The port comes from `refused`,
        // which makes this very call: another test in this module binding `127.0.0.1:0` can be
        // handed the port this test just dropped, and then the port believed closed is live and
        // the connect lands in somebody else's fixture — the flake #812 records.
        let (port, allowed) = refused(|port| post(port, Duration::from_secs(1)));
        assert!(
            !allowed.contains("could not resolve"),
            "the endpoint is a loopback literal, so it cannot fail to resolve: {allowed}"
        );
        assert!(
            allowed.contains(&format!("127.0.0.1:{port}")),
            "the refusal names the endpoint: {allowed}"
        );
        assert!(
            allowed.contains("was refused"),
            "the connect stage runs, and says so, for an allowed host: {allowed}"
        );
    }

    /// A port that is closed right now, plus the transport's own refusal for it, obtained by
    /// running `attempt` against candidate ports until one really refuses.
    ///
    /// A bare `bind(127.0.0.1:0)` then `drop` returns a port the kernel has just released, and this
    /// module's tests run in parallel: a sibling binding `127.0.0.1:0` between the drop and the
    /// caller's `connect` can be handed the same port, so the port a test believes is closed is
    /// live and bound to somebody else's fixture. The connect then **succeeds**, and the failure is
    /// whatever that fixture does next rather than `ConnectionRefused` — `Connection reset by peer`
    /// when it closes mid-exchange, which is what broke main pipeline 13141 (#812).
    ///
    /// So "closed" is not assumed from the drop: the caller's REAL call is what runs here
    /// (`attempt`, given the port), so the exchange being asserted and the refusal that proves the
    /// port was closed are the same exchange — there is no gap in which an assertion can be run
    /// against a port that quietly stopped being closed. Bounded, because losing this race
    /// repeatedly would otherwise hang.
    fn refused(attempt: impl Fn(u16) -> String) -> (u16, String) {
        for _ in 0..32 {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
            let port = listener.local_addr().expect("an address").port();
            drop(listener);
            let reason = attempt(port);
            if reason.contains("was refused") {
                return (port, reason);
            }
        }
        panic!("32 loopback ports in a row were taken under this test; that is not a lost race");
    }

    /// The live transport's `post_json` to one loopback port, as its error sentence.
    fn post(port: u16, timeout: Duration) -> String {
        StdHttp
            .post_json(
                &format!("http://127.0.0.1:{port}/v1/embeddings"),
                &[],
                b"{}",
                timeout,
            )
            .expect_err("a closed port fails")
    }

    /// Serve one canned HTTP response over a real loopback socket, with a canned request read
    /// first. Returns once the handler thread has finished writing.
    ///
    /// The request is read to its **declared** end, never with a single `read`. That single read
    /// was the cause of this test's CI failure on MR !1660, and the mechanism is worth keeping
    /// written down because it looks like a client bug and is not: the client writes its head and
    /// its body as two separate `write_all`s, so the first segment can carry only the head.
    /// Whatever is still queued on this socket when it closes makes the close **abortive** — the
    /// kernel sends an RST instead of a FIN — and an RST DISCARDS the response bytes the client has
    /// not yet consumed. The client's `read` then fails part-way into the body, BELOW
    /// `MAX_RESPONSE_BYTES`, so the cap check has not run yet and the transport correctly reports a
    /// read failure ("Connection reset by peer") instead of the cap — which is the panic CI showed.
    /// Draining the request and holding the socket open makes the exchange end on the client's own
    /// cap, deterministically. The cap now wins over a later read error once the buffered bytes
    /// exceed it (see `read_response`); a reset BELOW the cap is still a truncated response and
    /// stays a read failure rather than being relabelled as "the peer sent too much".
    fn serve(response: String) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = listener.local_addr().expect("an address").port();
        std::thread::spawn(move || {
            if let Ok((mut socket, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                // Read the head, then exactly the `Content-Length` the client declared, so the
                // receive queue is EMPTY when this socket closes and the close is a clean FIN.
                let mut request: Vec<u8> = Vec::new();
                let want = loop {
                    if let Some(sep) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&request[..sep]).to_ascii_lowercase();
                        let declared = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.trim() != "content-length" {
                                    return None;
                                }
                                value.trim().parse::<usize>().ok()
                            })
                            .unwrap_or(0);
                        break sep.saturating_add(4).saturating_add(declared);
                    }
                    match socket.read(&mut buf) {
                        Ok(0) | Err(_) => break request.len(),
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                };
                while request.len() < want {
                    match socket.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = socket.set_write_timeout(Some(Duration::from_secs(10)));
                let _ = socket.write_all(response.as_bytes());
                // HOLD the connection open until the CLIENT closes it, so the client's own cap is
                // what ends the exchange. Closing first is what made this flaky: if anything is
                // still queued on the socket — the unread tail of an over-cap body — the close is
                // abortive, the kernel sends an RST, and an RST DISCARDS response bytes the client
                // has not consumed. The client would then report "Connection reset by peer" from
                // BELOW the cap, where the cap check has not run yet, which is the failure CI saw.
                // A read here returns 0 exactly when the client closes its side; the timeout only
                // bounds a client that never does, so a stuck test cannot hang the suite.
                let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
                let mut drain = [0u8; 4096];
                loop {
                    match socket.read(&mut drain) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        });
        port
    }

    /// A live transport pointed at loopback, with a budget long enough that only the CAP can be
    /// what ends the read.
    fn loopback_similarity(port: u16) -> EmbeddingSimilarity {
        EmbeddingSimilarity::new(
            config(&format!("http://127.0.0.1:{port}/v1/embeddings")),
            LessonText::Default,
            LessonEnvelope::default(),
            Duration::from_secs(10),
            Box::new(StdHttp),
        )
    }

    /// **Sized framing.** A `Content-Length` that already declares more than the cap is refused
    /// from the HEAD, before one body byte is read: the server below writes the header and then
    /// nothing at all, so a test that returns the cap error cannot have waited for a body.
    #[test]
    fn a_sized_response_over_the_byte_cap_is_refused_before_its_body() {
        let port = serve(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            MAX_RESPONSE_BYTES + 1
        ));
        let reason = loopback_similarity(port)
            .rank("an option leads retry", &lessons())
            .expect_err("a declared length over the cap is refused");
        assert!(reason.contains("response cap"), "{reason}");
        assert!(
            reason.contains(&MAX_RESPONSE_BYTES.to_string()),
            "the reason states the cap: {reason}"
        );
    }

    /// **Chunked framing.** No length to check up front, so the cap is enforced as the buffer
    /// grows — the peer keeps sending chunks and is cut off rather than buffered for the deadline.
    #[test]
    fn a_chunked_response_over_the_byte_cap_is_refused() {
        // One chunk larger than the cap, framed correctly, and no zero-chunk terminator: without a
        // cap this loop would keep reading until the deadline.
        let payload = "x".repeat(MAX_RESPONSE_BYTES + 1);
        let port = serve(format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{payload}\r\n",
            payload.len()
        ));
        let reason = loopback_similarity(port)
            .rank("an option leads retry", &lessons())
            .expect_err("a chunked body over the cap is refused");
        assert!(reason.contains("response cap"), "{reason}");
    }

    /// **Close-delimited framing.** No length and no chunking, so the peer's close is the only
    /// terminator — and a peer that never closes is exactly the case the cap exists for.
    #[test]
    fn a_close_delimited_response_over_the_byte_cap_is_refused() {
        let payload = "x".repeat(MAX_RESPONSE_BYTES + 1);
        let port = serve(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{payload}"
        ));
        let reason = loopback_similarity(port)
            .rank("an option leads retry", &lessons())
            .expect_err("a close-delimited body over the cap is refused");
        assert!(reason.contains("response cap"), "{reason}");
    }

    /// **The cap must fit the widest request this client can send (#810).**
    ///
    /// The cap exists to bound memory, not to bound the drain: sizing it to the 9-input lesson call
    /// refused every full backfill batch on a body the endpoint had answered in time. So the cap has
    /// to describe a whole `MAX_BACKFILL_INPUTS` batch at the model's real width. 3584 dims is
    /// gte-Qwen2's actual output, which is why the test uses it rather than the 4096 the cap assumes.
    #[test]
    fn the_response_cap_accommodates_a_full_backfill_batch() {
        const REAL_DIMS: usize = 3584;
        // A JSON float as the endpoint actually writes it, with its separator: this is the byte
        // count the cap is made of, and it is why the factor of two is not slack.
        let float = "-1.1920928955078125e-7,";
        let per_vector = 2 + REAL_DIMS * float.len() + 2 + 1; // `[...]`, + `,` between vectors
        let numbers = crate::transcript_dense::MAX_BACKFILL_INPUTS * per_vector;
        assert!(
            numbers < MAX_RESPONSE_BYTES,
            "a full {} -input batch at {REAL_DIMS} dims is {numbers} bytes, which the cap \
             ({MAX_RESPONSE_BYTES}) must clear",
            crate::transcript_dense::MAX_BACKFILL_INPUTS
        );
        // And the lesson path it used to be sized from is still comfortably inside it, so widening
        // the cap cannot newly refuse a 9-input ranking call.
        assert!(
            MAX_INPUTS_PER_REQUEST * REAL_DIMS * float.len() < MAX_RESPONSE_BYTES,
            "the 9-input lesson call must remain far under the cap"
        );
    }

    /// **The domain parameter, and Jack's default rendering left byte-identical.**
    ///
    /// `LessonText` is the caller's choice, not a special case: `Default` must reproduce today's
    /// string exactly (the same text `Lesson::record_text` builds — cue, instruction, then each
    /// declared kind as a word), and `RecordJson` must be the whole record as compact JSON. Both are
    /// asserted on the renderer AND on what the request actually carries, so the parameter is wired
    /// through rather than sitting unread.
    #[test]
    fn the_lesson_text_is_the_domains_choice_and_the_default_matches_todays_rendering() {
        let lesson = Lesson {
            id: "l0".into(),
            cue: "when the call is retried".into(),
            instruction: "PREFER retrying once".into(),
            prefer: Some("retry".into()),
            avoid: Some("widen".into()),
            stored_rank: 3,
        };
        let envelope = LessonEnvelope {
            family: "oneway-goalregion-v1".into(),
            generation: 8,
        };

        // Default: BYTE-IDENTICAL to the rendering this seam shipped with.
        let default = lesson_text(&lesson, LessonText::Default, &envelope);
        assert_eq!(
            default,
            lesson.record_text(),
            "the default form is unchanged"
        );
        assert_eq!(
            default,
            "when the call is retried PREFER retrying once prefer retry avoid widen"
        );
        // A lesson with no declared kinds keeps the two-field form (no trailing " prefer ").
        let bare = Lesson {
            prefer: None,
            avoid: None,
            ..lesson.clone()
        };
        assert_eq!(
            lesson_text(&bare, LessonText::Default, &envelope),
            "when the call is retried PREFER retrying once"
        );

        // The maze's form: the whole record, compact JSON, the recorded key order. Compact means
        // the SEPARATORS are unpadded — the values themselves are prose and keep their spaces.
        let json = lesson_text(&lesson, LessonText::RecordJson, &envelope);
        assert!(!json.contains(": "), "no padding after a colon: {json}");
        assert!(!json.contains(", "), "no padding after a comma: {json}");
        // The two fields a loaded lesson carries that the record does NOT: the id is the trace's
        // handle and `stored_rank` is the stored position. The scored record has neither.
        assert!(!json.contains("\"id\""), "no id in the record: {json}");
        assert!(
            !json.contains("stored_rank"),
            "no stored_rank in the record: {json}"
        );
        assert!(
            json.starts_with("{\"v\":1,\"kind\":\"insight\",\"family\":\"oneway-goalregion-v1\",\"gen\":8,\"when\":"),
            "the keys are in the recorded order, envelope first: {json}"
        );

        // And the parameter is wired through to the wire: the same lesson, two forms, two bodies.
        let body = r#"{"data":[{"embedding":[1.0]},{"embedding":[1.0]}]}"#;
        let one = std::slice::from_ref(&lesson);
        let prose = Canned::new(200, body);
        similarity_with(&prose, LessonText::Default, envelope.clone())
            .rank("an option leads retry", one)
            .expect("the default form ranks");
        let sent = prose.sent().expect("a request was made");
        assert!(
            sent.contains("prefer retry"),
            "the default body carries the prose kind: {sent}"
        );

        let records = Canned::new(200, body);
        similarity_with(&records, LessonText::RecordJson, envelope)
            .rank("an option leads retry", one)
            .expect("the record form ranks");
        let sent = records.sent().expect("a request was made");
        assert!(
            sent.contains("\\\"family\\\":\\\"oneway-goalregion-v1\\\""),
            "the record body carries the JSON record: {sent}"
        );
    }

    /// **The tested record, character for character.**
    ///
    /// The scored run embedded exactly this string (quoted on the !1660 review), so anything else
    /// is a different vector and a different experiment. An equality assertion rather than a
    /// `contains` set: the field LIST, their ORDER and the separators are all part of the recorded
    /// form, and a `contains` check would pass while any of the three was wrong.
    #[test]
    fn the_record_json_form_is_the_tested_record_character_for_character() {
        let lesson = Lesson {
            id: "l0".into(),
            cue: "when an exit leads straight onto the goal".into(),
            instruction: "PREFER taking the exit onto the goal".into(),
            prefer: Some("goal".into()),
            avoid: None,
            stored_rank: 0,
        };
        let envelope = LessonEnvelope {
            family: "oneway-goalregion-v1".into(),
            generation: 8,
        };
        assert_eq!(
            lesson_text(&lesson, LessonText::RecordJson, &envelope),
            "{\"v\":1,\"kind\":\"insight\",\"family\":\"oneway-goalregion-v1\",\"gen\":8,\
             \"when\":\"when an exit leads straight onto the goal\",\
             \"lesson\":\"PREFER taking the exit onto the goal\",\"prefer\":\"goal\",\"avoid\":null}"
        );

        // The other null arm: `prefer: null` with a declared `avoid`. The key is still present, and
        // the generation follows the envelope rather than any field on the lesson.
        let avoiding = Lesson {
            prefer: None,
            avoid: Some("one-way".into()),
            ..lesson
        };
        let later = LessonEnvelope {
            family: "oneway-goalregion-v1".into(),
            generation: 12,
        };
        assert_eq!(
            lesson_text(&avoiding, LessonText::RecordJson, &later),
            "{\"v\":1,\"kind\":\"insight\",\"family\":\"oneway-goalregion-v1\",\"gen\":12,\
             \"when\":\"when an exit leads straight onto the goal\",\
             \"lesson\":\"PREFER taking the exit onto the goal\",\"prefer\":null,\"avoid\":\"one-way\"}"
        );
    }
}
