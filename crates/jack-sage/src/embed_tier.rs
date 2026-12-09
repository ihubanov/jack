//! Embed-tier selection for the local embedding server (#227 / #357 S4).
//!
//! The operator's tier order is **GPU → CPU → remote**. Each candidate is *probed* with a
//! fixed request; the first candidate that answers `/v1/embeddings` with a vector of exactly
//! [`EMBED_DIM`] wins. A candidate that is unreachable, errors, or answers a different width
//! is skipped **with its reason recorded**, so the report can say which tier is in use *and*
//! why the others are not.
//!
//! That last part is the point, not a nicety. The #217 defect class is a report that cannot
//! say "no": a skipped gate and a passing gate must not read identically. Inside a selector,
//! the same trap is `chosen: None` with no explanation — indistinguishable from "every tier
//! was configured but quietly failed". [`TierChoice::reason`] therefore always enumerates
//! every candidate's outcome.
//!
//! This module is **selection logic only**. Spawning the server, choosing its ports, and
//! stopping it with the node are separate concerns; wiring this into the live recall path is
//! a follow-up so that this slice cannot churn the recall envelope or its fixtures.

use crate::http;
use jack_config::Secret;
use serde_json::json;
use std::time::Duration;

/// The embedding width every tier must produce.
///
/// A different width is a **different embedding space**, not a lesser one: a backend or GGUF
/// swapped behind an unchanged model name keeps the name and changes the vector length (the
/// case `jack-dynmem`'s dimension guard exists for). Prefix-comparing across widths is noise,
/// so a candidate that answers the wrong width is rejected here, never truncated to fit.
pub const EMBED_DIM: usize = 1536;

/// The fixed text every candidate is asked to embed.
///
/// Constant so the probe is the *same question* on every tier; a selector that asked each
/// backend something different could not attribute a failure to the backend.
///
/// It is sent **verbatim**. #475: the remote fleet host embedder appends `<|endoftext|>` in its own
/// tokenizer post-processor (issue note 25004); a client that appended it too would send a DOUBLE
/// EOS and produce a vector from a different input than every other tier. `the_probe_text_is_sent_verbatim`
/// pins that no caller adds a token.
pub const PROBE_TEXT: &str = "jack embed tier probe";

/// The deadline for ONE probe round-trip — connect **and** read.
///
/// #475 makes the remote tier the FIRST candidate, so an unreachable or wedged endpoint must cost
/// a bounded wait before the local embedder takes over: a connect to a black-holed address, or a
/// peer that accepts and never answers, has to give up here rather than hang the node start. Five
/// seconds is generous for one short text (the fleet host answers in tens of milliseconds) while
/// keeping the worst case a few missed local polls.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The hardware/network tier an embedding candidate represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedTier {
    /// A local server on the GPU (Vulkan on Linux, Metal on macOS) — the default tier.
    Gpu,
    /// The same local server restricted to CPU — the first fallback.
    Cpu,
    /// A configured remote endpoint — optional, used only when both local tiers fail.
    Remote,
}

impl EmbedTier {
    /// The tier's stable wire/log spelling (`gpu`, `cpu`, `remote`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
            Self::Remote => "remote",
        }
    }
}

/// One probeable embedding endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Which tier this endpoint represents.
    pub tier: EmbedTier,
    /// The full OpenAI `/v1/embeddings` URL (not a base — the probe posts straight to it).
    pub url: String,
    /// The model name the endpoint expects in the request body.
    pub model: String,
    /// The API key for a remote endpoint ([`jack_config::EMBED_API_KEY_KEYS`], #475), sent as
    /// `Authorization: Bearer <key>`.
    ///
    /// `None` sends no `authorization` header, which is the loopback `llama-server`'s contract: the
    /// installed local tier never needs a key. A [`Secret`] so this struct can keep deriving
    /// `Debug` — a candidate rendered in a report or a test failure prints `<redacted>`.
    pub api_key: Option<Secret>,
}

impl Candidate {
    /// Build a candidate with no API key (every local tier, and a remote that needs none).
    #[must_use]
    pub fn new(tier: EmbedTier, url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            tier,
            url: url.into(),
            model: model.into(),
            api_key: None,
        }
    }

    /// Attach the remote endpoint's API key, if one is configured.
    #[must_use]
    pub fn with_api_key(mut self, api_key: Option<Secret>) -> Self {
        self.api_key = api_key;
        self
    }

    /// Whether a non-empty key will be sent — never the key itself.
    #[must_use]
    pub fn has_api_key(&self) -> bool {
        self.api_key.as_ref().is_some_and(|key| !key.is_empty())
    }
}

/// A candidate that was tried and did not win, with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The tier that was skipped.
    pub tier: EmbedTier,
    /// Why it was skipped (unreachable, error status, or a wrong-width vector).
    pub reason: String,
}

/// The tier spelling when **no** candidate answered. The sentinel carries it as `tier: "none"`,
/// so any consumer reading the record shares this one spelling (#448).
pub const NO_TIER: &str = "none";

/// The outcome of a selection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierChoice {
    /// The winning candidate, if any tier answered with a [`EMBED_DIM`]-wide vector.
    pub chosen: Option<Candidate>,
    /// Every candidate tried before (and after, if none won), with its reason.
    pub skipped: Vec<Skipped>,
}

impl TierChoice {
    /// The chosen tier's spelling, or `"none"` when no candidate won.
    #[must_use]
    pub fn tier(&self) -> &'static str {
        self.chosen.as_ref().map_or(NO_TIER, |c| c.tier.as_str())
    }

    /// A one-line explanation naming the tier in use and why every other candidate lost.
    ///
    /// Always non-empty: with no winner it lists every rejection, so "nothing embedded" is
    /// never reported as a bare empty state.
    #[must_use]
    pub fn reason(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(c) = &self.chosen {
            parts.push(format!(
                "{}: answered a {EMBED_DIM}-dim vector",
                c.tier.as_str()
            ));
        }
        for s in &self.skipped {
            parts.push(format!("{}: {}", s.tier.as_str(), s.reason));
        }
        if parts.is_empty() {
            return "no embedding candidate was configured".to_string();
        }
        parts.join("; ")
    }
}

/// Anything that can ask a candidate for an embedding — real HTTP, or a test double.
///
/// Returns the produced vector on success, or a human-readable reason on failure. The width
/// is checked by the selector, not the probe, so a wrong-width answer is a *rejection with
/// the measured width named*, not an opaque error.
pub trait EmbedProbe {
    /// Ask this candidate to embed [`PROBE_TEXT`].
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String>;
}

/// Try `candidates` in order and return the first that answers a [`EMBED_DIM`]-wide vector.
///
/// The order is the caller's; the operator's order is GPU → CPU → remote, so build the slice
/// in that order and omit any tier that is not configured at all (an unconfigured tier has
/// nothing to probe, and inventing one would be a guessed endpoint — worse than none).
#[must_use]
pub fn select<P: EmbedProbe>(candidates: &[Candidate], probe: &P) -> TierChoice {
    let mut skipped = Vec::new();
    for candidate in candidates {
        match probe.embedding(candidate) {
            Ok(vec) if vec.len() == EMBED_DIM => {
                return TierChoice {
                    chosen: Some(candidate.clone()),
                    skipped,
                };
            }
            Ok(vec) => skipped.push(Skipped {
                tier: candidate.tier,
                reason: format!(
                    "answered a {}-dim vector, expected {EMBED_DIM} (a different embedding space)",
                    vec.len()
                ),
            }),
            Err(e) => skipped.push(Skipped {
                tier: candidate.tier,
                reason: format!("did not answer: {e}"),
            }),
        }
    }
    TierChoice {
        chosen: None,
        skipped,
    }
}

/// The real probe: one blocking `POST /v1/embeddings` per candidate, under [`PROBE_TIMEOUT`].
#[derive(Debug, Clone, Copy)]
pub struct HttpProbe {
    /// Connect **and** read deadline for one probe ([`PROBE_TIMEOUT`] by default). A field so a
    /// stub-backed test can prove the deadline is enforced without waiting the production budget.
    pub timeout: Duration,
}

impl Default for HttpProbe {
    fn default() -> Self {
        Self {
            timeout: PROBE_TIMEOUT,
        }
    }
}

impl EmbedProbe for HttpProbe {
    fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
        // #475: the probe text goes out UNCHANGED. The remote tier appends its own EOS token; a
        // client that appended one here would double it and produce a vector from other input.
        let body = serde_json::to_vec(&json!({
            "model": candidate.model,
            "input": [PROBE_TEXT],
        }))
        .map_err(|e| format!("encode probe request: {e}"))?;
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        // #475: the key is used ONLY here, on the wire, and is never put in a reason string: the
        // error paths below carry the URL and the status, never the headers.
        if let Some(key) = candidate.api_key.as_ref().filter(|key| !key.is_empty()) {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", key.expose()),
            ));
        }
        let response =
            http::request_timeout(&candidate.url, "POST", &headers, &body, self.timeout)?;
        if response.status != 200 {
            return Err(format!("HTTP {}", response.status));
        }
        decode_first_embedding(&response.body)
    }
}

/// Read `data[0].embedding` from an OpenAI `/v1/embeddings` body as `f32`.
fn decode_first_embedding(body: &[u8]) -> Result<Vec<f32>, String> {
    let parsed: serde_json::Value = serde_json::from_slice(body)
        .map_err(|e| format!("malformed /v1/embeddings response: {e}"))?;
    let array = parsed
        .get("data")
        .and_then(|d| d.get(0))
        .and_then(|d| d.get("embedding"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "response had no `data[0].embedding`".to_string())?;
    array
        .iter()
        .map(|x| {
            x.as_f64()
                .map(|f| f as f32)
                .ok_or_else(|| "embedding contained a non-numeric value".to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// A probe backed by a fixed script, keyed by tier.
    struct Scripted {
        answers: Vec<(EmbedTier, Result<usize, &'static str>)>,
    }

    impl EmbedProbe for Scripted {
        fn embedding(&self, candidate: &Candidate) -> Result<Vec<f32>, String> {
            for (tier, answer) in &self.answers {
                if *tier == candidate.tier {
                    return match answer {
                        Ok(dim) => Ok(vec![0.0; *dim]),
                        Err(e) => Err((*e).to_string()),
                    };
                }
            }
            Err("not scripted".to_string())
        }
    }

    fn gpu() -> Candidate {
        Candidate::new(
            EmbedTier::Gpu,
            "http://127.0.0.1:1/v1/embeddings",
            "stub-model",
        )
    }
    fn cpu() -> Candidate {
        Candidate::new(
            EmbedTier::Cpu,
            "http://127.0.0.1:2/v1/embeddings",
            "stub-model",
        )
    }
    fn remote() -> Candidate {
        Candidate::new(
            EmbedTier::Remote,
            "http://127.0.0.1:3/v1/embeddings",
            "stub-model",
        )
    }

    #[test]
    fn wrong_width_gpu_falls_through_to_cpu() {
        let probe = Scripted {
            answers: vec![(EmbedTier::Gpu, Ok(768)), (EmbedTier::Cpu, Ok(EMBED_DIM))],
        };
        let choice = select(&[gpu(), cpu(), remote()], &probe);
        assert_eq!(choice.chosen.as_ref().map(|c| c.tier), Some(EmbedTier::Cpu));
        assert_eq!(choice.tier(), "cpu");
        assert_eq!(choice.skipped.len(), 1);
        assert_eq!(choice.skipped[0].tier, EmbedTier::Gpu);
        assert!(
            choice.skipped[0].reason.contains("768"),
            "{}",
            choice.reason()
        );
    }

    #[test]
    fn unreachable_local_tiers_fall_through_to_remote() {
        let probe = Scripted {
            answers: vec![
                (EmbedTier::Gpu, Err("connect refused")),
                (EmbedTier::Cpu, Err("connect refused")),
                (EmbedTier::Remote, Ok(EMBED_DIM)),
            ],
        };
        let choice = select(&[gpu(), cpu(), remote()], &probe);
        assert_eq!(
            choice.chosen.as_ref().map(|c| c.tier),
            Some(EmbedTier::Remote)
        );
        assert_eq!(choice.skipped.len(), 2);
        assert!(
            choice.reason().contains("gpu: did not answer"),
            "{}",
            choice.reason()
        );
    }

    #[test]
    fn nothing_answering_is_none_with_every_reason_named() {
        let probe = Scripted {
            answers: vec![
                (EmbedTier::Gpu, Err("connect refused")),
                (EmbedTier::Cpu, Ok(512)),
                (EmbedTier::Remote, Err("HTTP 503")),
            ],
        };
        let choice = select(&[gpu(), cpu(), remote()], &probe);
        assert!(choice.chosen.is_none());
        assert_eq!(choice.tier(), "none");
        let reason = choice.reason();
        // A bare "none" is the #217 trap; every rejection must be named.
        assert!(reason.contains("gpu"), "{reason}");
        assert!(reason.contains("512"), "{reason}");
        assert!(reason.contains("HTTP 503"), "{reason}");
    }

    #[test]
    fn empty_candidate_list_says_so_instead_of_empty_string() {
        let probe = Scripted { answers: vec![] };
        let choice = select(&[], &probe);
        assert!(choice.chosen.is_none());
        assert_eq!(choice.reason(), "no embedding candidate was configured");
    }

    fn embedding_json(dim: usize) -> String {
        let vector = vec![0.1_f32; dim];
        json!({ "data": [{ "embedding": vector }] }).to_string()
    }

    /// The `Content-Length` of a request head, or `0` when absent/unparsable.
    fn content_length(head: &[u8]) -> usize {
        let head = String::from_utf8_lossy(head);
        for line in head.split("\r\n").skip(1) {
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    return value.trim().parse().unwrap_or(0);
                }
            }
        }
        0
    }

    /// Serve exactly one HTTP response with `body`, and return the URL to POST to.
    ///
    /// The stub must consume the *whole* request before closing. Closing a socket that still
    /// has unread bytes in its receive buffer makes the kernel send RST, and the client then
    /// discards the reply it already buffered (`Connection reset by peer`, os error 104). So we
    /// read until the header terminator **and** the declared body are in, write the answer, then
    /// half-close and drain to EOF — zero unread bytes at close ⇒ FIN, never RST.
    fn serve_once(body: String) -> String {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            let _ = sock.set_write_timeout(Some(std::time::Duration::from_secs(2)));

            // Drain the request: headers (up to `\r\n\r\n`) then the declared body.
            let mut request = Vec::new();
            let mut scratch = [0u8; 4096];
            let mut head_end = None;
            let mut body_len = 0usize;
            while request.len() < 64 * 1024 {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&scratch[..n]),
                }
                if head_end.is_none() {
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        head_end = Some(pos + 4);
                        body_len = content_length(&request[..pos]);
                    }
                }
                if let Some(end) = head_end {
                    if request.len() >= end + body_len {
                        break;
                    }
                }
            }

            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
            // Half-close, then read to EOF so the close is a FIN with nothing left unread.
            let _ = sock.shutdown(std::net::Shutdown::Write);
            loop {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        format!("http://127.0.0.1:{}/v1/embeddings", addr.port())
    }

    #[test]
    fn real_stub_server_with_1536_dims_is_chosen() {
        let url = serve_once(embedding_json(EMBED_DIM));
        let candidate = Candidate::new(EmbedTier::Gpu, url, "stub-model");
        let choice = select(&[candidate], &HttpProbe::default());
        assert_eq!(choice.tier(), "gpu", "{}", choice.reason());
    }

    #[test]
    fn real_stub_server_with_wrong_width_is_skipped_not_truncated() {
        let url = serve_once(embedding_json(3));
        let candidate = Candidate::new(EmbedTier::Gpu, url, "stub-model");
        let choice = select(&[candidate], &HttpProbe::default());
        assert!(choice.chosen.is_none());
        assert_eq!(choice.skipped.len(), 1);
        assert!(
            choice.skipped[0].reason.contains("3-dim"),
            "{}",
            choice.reason()
        );
    }
}
