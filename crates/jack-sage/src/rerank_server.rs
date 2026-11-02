//! The local reranker tier for Jack's SAGE node (#436 S1) — the **probe** half.
//!
//! SAGE owns the reranker process. Its `rerankd` manager starts one llama.cpp sidecar on loopback
//! port [`MANAGED_PORT`] (8082), adopts a healthy one across node restarts, and re-starts a
//! **managed** sidecar at each node boot (a stored `reranker_managed=1` preference). Jack does not
//! spawn it: Jack asks the node's own setup routes for status, has SAGE install/download/start it on
//! first run, and calls `start` again when the node's probe says the sidecar is down (SAGE never
//! restarts a dead one by itself).
//!
//! This module keeps the one thing worth sharing: a real rerank probe in llama.cpp's dialect
//! (`POST /v1/rerank`). A server that answers HTTP but returns the embedding shape, or a
//! wrong-width result set, is rejected with the reason, so "running" cannot mean "answers
//! something else". The measured latency is reported beside SAGE's `SAGE_RERANK_TIMEOUT_MS` budget
//! so a slow model is visible rather than silently degrading every recall.

use crate::http;
use serde_json::json;
use std::time::Duration;

/// The loopback port SAGE's managed sidecar binds (`internal/rerankd.DefaultPort`).
pub const MANAGED_PORT: u16 = 8082;

/// The sidecar log SAGE writes under its own home (`<SAGE_HOME>/rerankd.log`).
pub const SIDECAR_LOG: &str = "rerankd.log";

/// The model label SAGE's managed sidecar reports (`internal/rerankd.ModelDisplayName`), used when
/// the setup status answers without one.
pub const MANAGED_MODEL: &str = "bge-reranker-v2-m3 (Q8_0)";

/// One probe call's socket budget. Short on purpose: the sidecar either answers a 2-document
/// rerank quickly or is still loading, and the caller decides whether to ask SAGE to start it.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The fixed query the readiness probe scores, constant so every tier is asked the SAME question.
const PROBE_QUERY: &str = "jack rerank tier probe";

/// The fixed documents: one that names the probe, one that cannot match it. A server that swaps
/// query and documents, or returns the embedding shape, cannot produce this result set.
const PROBE_DOCUMENTS: [&str; 2] = [
    "the pinned reranker answered the jack rerank tier probe",
    "an unrelated sentence about weather and trains",
];

/// The candidate list a STEADY-STATE measurement sends: Jack's own hybrid recall asks for
/// `top_k = 5` and SAGE's default oversample is 2 (`internal/embedding/reranker.go`,
/// `defaultRerankerOversample = 2`), so a real call scores 10 documents. The two-document
/// readiness pair says nothing about that cost: measured on the 2 GB laptop the pair answered in
/// ~120 ms on the GPU tier while ten documents took ~1.5 s — the steady cost grows with the
/// candidate list and is the number the node's timeout actually meets.
const PROBE_CANDIDATES: [&str; 10] = [
    "memory record 0 about jack and sage recall pipelines, decisions, and gates",
    "memory record 1 about jack and sage recall pipelines, decisions, and gates",
    "memory record 2 about jack and sage recall pipelines, decisions, and gates",
    "memory record 3 about jack and sage recall pipelines, decisions, and gates",
    "memory record 4 about jack and sage recall pipelines, decisions, and gates",
    "memory record 5 about jack and sage recall pipelines, decisions, and gates",
    "memory record 6 about jack and sage recall pipelines, decisions, and gates",
    "memory record 7 about jack and sage recall pipelines, decisions, and gates",
    "memory record 8 about jack and sage recall pipelines, decisions, and gates",
    "memory record 9 about jack and sage recall pipelines, decisions, and gates",
];

/// One steady-state measurement's socket budget. Deliberately several times SAGE's default
/// 2000 ms rerank timeout: a host slower than THIS is not a candidate, and a value just over the
/// timeout is more useful to the operator than a truncated "timed out".
pub const STEADY_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

/// Anything that can ask a reranker for scores — the real HTTP call, or a test double.
///
/// Returns one score per document position, or a human-readable reason. The shape/range checks
/// live in the implementation so a probe failure names what was wrong, not just "bad answer".
pub trait RerankProbe {
    /// Score [`PROBE_DOCUMENTS`] against [`PROBE_QUERY`] at `base_url` (e.g.
    /// `http://127.0.0.1:8082`; the probe appends `/v1/rerank`).
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String>;

    /// Score [`PROBE_CANDIDATES`] against [`PROBE_QUERY`] — the shape of a REAL SAGE call, timed
    /// separately from the readiness pair. Only the set's sanity is checked (one finite score per
    /// document); the readiness pair owns the "did it actually rank this query" order check.
    ///
    /// # Errors
    ///
    /// Any transport or protocol failure, as a human-readable string.
    fn rerank_many(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String>;
}

/// The real probe: one blocking `POST /v1/rerank` in llama.cpp's dialect.
#[derive(Debug, Clone, Copy, Default)]
pub struct HttpRerankProbe;

impl RerankProbe for HttpRerankProbe {
    fn rerank(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        let scores = self.score(
            base_url,
            model,
            &PROBE_DOCUMENTS,
            PROBE_TIMEOUT,
            PROBE_DOCUMENTS.len(),
        )?;
        // Structure alone does not prove the server RANKED this query: a server that swaps query
        // and documents, ignores the query, or answers for the wrong model returns the same
        // shape. The probe's two documents are chosen so that only a real ranking orders them —
        // the one naming the probe must outrank the unrelated one.
        // decode_scores guarantees both are finite, so `<=` is exactly "not strictly ordered".
        if scores[0] <= scores[1] {
            return Err(format!(
                "the results do not order the probe documents (the pinned document scored \
                 {:.4}, the unrelated one {:.4})",
                scores[0], scores[1]
            ));
        }
        Ok(scores)
    }

    fn rerank_many(&self, base_url: &str, model: &str) -> Result<Vec<f32>, String> {
        self.score(
            base_url,
            model,
            &PROBE_CANDIDATES,
            STEADY_PROBE_TIMEOUT,
            PROBE_CANDIDATES.len(),
        )
    }
}

impl HttpRerankProbe {
    /// One blocking `POST /v1/rerank` for `documents`, timed by the caller when it needs a
    /// latency. Only the response's SHAPE is checked here; what the scores must MEAN is the
    /// caller's business (the readiness pair requires an ordering, the steady call does not).
    fn score(
        &self,
        base_url: &str,
        model: &str,
        documents: &[&str],
        timeout: Duration,
        expected: usize,
    ) -> Result<Vec<f32>, String> {
        let url = format!("{}/v1/rerank", base_url.trim_end_matches('/'));
        let body = serde_json::to_vec(&json!({
            "model": model,
            "query": PROBE_QUERY,
            "documents": documents,
        }))
        .map_err(|e| format!("encode rerank probe: {e}"))?;
        let headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let response = http::request_timeout(&url, "POST", &headers, &body, timeout)?;
        if response.status != 200 {
            return Err(format!(
                "HTTP {} (a TEI /rerank or an embedding server does not answer this shape)",
                response.status
            ));
        }
        decode_scores(&response.body, expected)
    }
}

/// Read `results[{index, relevance_score}]` from a llama.cpp rerank body and require a sane set:
/// one **finite** score for every document position.
///
/// These values are raw cross-encoder **logits**, not probabilities. Measured on the pinned
/// b11510 + `bge-reranker-v2-m3-Q8_0` (spec page §6): the probe pair scores `-0.083 / -10.64`,
/// and a real candidate list spans about `-11.0 … 10.65`. An earlier `[0, 1]` range check
/// therefore rejected every answer a healthy server gives, and a working reranker read as "did
/// not start". Only finiteness is required here; that the server ranked THIS query is the
/// probe's ordering check, not a value range.
///
/// A server in the wrong dialect tends to answer 200 with an embedding-shaped body; that decodes
/// to "no `results` array" and is rejected here rather than accepted as a zero-scored pass.
///
/// `expected` is the number of documents the caller sent; every one of them must come back once.
fn decode_scores(body: &[u8], expected: usize) -> Result<Vec<f32>, String> {
    let parsed: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("malformed /v1/rerank response: {e}"))?;
    let results = parsed
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "response had no `results` array (wrong rerank dialect?)".to_string())?;
    let mut scores = vec![f32::NAN; expected];
    for item in results {
        let index =
            item.get("index")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| "a result had no integer `index`".to_string())? as usize;
        let score = item
            .get("relevance_score")
            .and_then(serde_json::Value::as_f64)
            .ok_or_else(|| "a result had no numeric `relevance_score`".to_string())?;
        if index >= scores.len() {
            return Err(format!(
                "a result pointed at document {index}, but {} were sent",
                scores.len()
            ));
        }
        if !score.is_finite() {
            return Err(format!("relevance_score {score} is not finite"));
        }
        if !scores[index].is_nan() {
            return Err(format!("document {index} was scored twice"));
        }
        scores[index] = score as f32;
    }
    if let Some(missing) = scores.iter().position(|s| s.is_nan()) {
        return Err(format!("no score was returned for document {missing}"));
    }
    Ok(scores)
}

/// What SAGE's sidecar log says happened to the calls appended during one recall's window.
///
/// The classification reads ONLY the lines appended after an offset the caller took before issuing
/// the recall, so startup probes and earlier recalls cannot leak in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerankCall {
    /// A task finished (`slot release: … stop processing:`).
    Completed,
    /// The node abandoned its call (`stop: cancel task`) — its deadline fired, recall kept RRF.
    Cancelled,
    /// Both lines appear in the window: two recalls overlapped, so attribution is impossible.
    Mixed,
    /// A task started but has not produced either terminal line yet.
    InFlight,
    /// No task touched the reranker in the window.
    NoCall,
}

/// Classify the lines appended to the sidecar log during one recall.
#[must_use]
pub fn classify_log(tail: &str) -> RerankCall {
    let mut completed = false;
    let mut cancelled = false;
    let mut started = false;
    for line in tail.lines() {
        // Measured b11510 default-verbosity lines (the same llama.cpp in SAGE's sidecar).
        if line.contains("stop: cancel task") {
            cancelled = true;
        } else if line.contains("release:") && line.contains("stop processing:") {
            completed = true;
        } else if line.contains("new prompt") || line.contains("launch_slot_") {
            started = true;
        }
    }
    match (completed, cancelled) {
        (true, true) => RerankCall::Mixed,
        (false, true) => RerankCall::Cancelled,
        (true, false) => RerankCall::Completed,
        (false, false) if started => RerankCall::InFlight,
        (false, false) => RerankCall::NoCall,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn score_decoder_requires_one_finite_score_per_document() {
        let ok = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":0.93},
                            {"index":1,"relevance_score":0.02}]}"#,
            2,
        )
        .expect("sane set");
        assert!((ok[0] - 0.93).abs() < 1e-6);
        assert!((ok[1] - 0.02).abs() < 1e-6);

        let embedding_shape =
            decode_scores(br#"{"data":[{"embedding":[0.1,0.2]}]}"#, 1).unwrap_err();
        assert!(
            embedding_shape.contains("no `results` array"),
            "{embedding_shape}"
        );

        // The measured b11510 answer for the probe pair: raw logits, negative, never a
        // probability. This is the exact shape that used to be rejected as "out of range".
        let measured = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-0.08315254747867584},
                            {"index":1,"relevance_score":-10.643598556518555}]}"#,
            2,
        )
        .expect("raw logits are a sane set");
        assert!(measured[0] > measured[1], "{measured:?}");
        let wide = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":10.65},
                            {"index":1,"relevance_score":-11.04}]}"#,
            2,
        )
        .expect("the measured full-range scores are accepted");
        assert!(wide[0] > wide[1], "{wide:?}");

        let missing =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":0.5}]}"#, 2).unwrap_err();
        assert!(
            missing.contains("no score was returned for document 1"),
            "{missing}"
        );

        let wrong_index =
            decode_scores(br#"{"results":[{"index":2,"relevance_score":0.5}]}"#, 2).unwrap_err();
        assert!(
            wrong_index.contains("pointed at document 2"),
            "{wrong_index}"
        );

        let twice = decode_scores(
            br#"{"results":[{"index":0,"relevance_score":-1.0},
                            {"index":0,"relevance_score":-2.0}]}"#,
            2,
        )
        .unwrap_err();
        assert!(twice.contains("scored twice"), "{twice}");

        let not_numeric =
            decode_scores(br#"{"results":[{"index":0,"relevance_score":"high"}]}"#, 1).unwrap_err();
        assert!(
            not_numeric.contains("no numeric `relevance_score`"),
            "{not_numeric}"
        );
    }

    #[test]
    fn a_probe_that_does_not_rank_the_documents_is_rejected() {
        // Right shape, wrong order: the unrelated sentence outranks the one naming the probe, so
        // the server is not ranking this query (swapped arguments, ignored query, wrong model).
        let url = serve_once(
            r#"{"results":[{"index":0,"relevance_score":-10.64},
                            {"index":1,"relevance_score":-0.083}]}"#,
        );
        let err = HttpRerankProbe
            .rerank(&url, MANAGED_MODEL)
            .expect_err("an unranked pair must not pass the probe");
        assert!(err.contains("do not order the probe documents"), "{err}");

        // Equal scores are not evidence of ranking either.
        let tied = serve_once(
            r#"{"results":[{"index":0,"relevance_score":-3.0},
                            {"index":1,"relevance_score":-3.0}]}"#,
        );
        let err = HttpRerankProbe
            .rerank(&tied, MANAGED_MODEL)
            .expect_err("a tie is not a ranking");
        assert!(err.contains("do not order the probe documents"), "{err}");
    }

    #[test]
    fn the_sidecar_log_says_finished_or_cancelled() {
        // MEASURED b11510 lines, default verbosity 3. A twenty-document call that the node lets
        // run: one release per slot task.
        let finished = "\
0.03.592.154 I slot      release: id  2 | task 1 | stop processing: n_tokens = 41, truncated = 0
0.03.593.354 I slot      release: id  3 | task 0 | stop processing: n_tokens = 190, truncated = 0
";
        assert_eq!(classify_log(finished), RerankCall::Completed);

        // The MEASURED fallback: a twenty-document call the node abandoned at its 2000 ms deadline
        // (proxy wall 2011.6 ms, client_cancelled). llama.cpp logs one cancel per batch task.
        let cancelled = "\
11.17.037.713 I slot   operator(): id  0 | task 20 | new prompt, n_ctx_slot = 2048, n_keep = 0, task.n_tokens = 30
11.19.049.420 W srv          stop: cancel task, id_task = 37
11.19.049.461 W srv          stop: cancel task, id_task = 36
";
        assert_eq!(classify_log(cancelled), RerankCall::Cancelled);

        // A window that holds one of each cannot be attributed to a single recall.
        assert_eq!(
            classify_log(&format!("{finished}{cancelled}")),
            RerankCall::Mixed
        );

        // A task that started and has produced no terminal line yet (a long prompt logs
        // `launch_slot_` rather than `new prompt`), and a window with no call at all.
        assert_eq!(
            classify_log("5.43.808.553 I slot launch_slot_: id  1 | task 512 | processing task\n"),
            RerankCall::InFlight
        );
        assert_eq!(classify_log(""), RerankCall::NoCall);
        assert_eq!(
            classify_log("0.00.100.344 I srv  llama_server: initializing ...\n"),
            RerankCall::NoCall
        );
    }

    #[test]
    fn real_stub_server_answers_the_llamacpp_shape() {
        let url = serve_once(
            r#"{"results":[{"index":0,"relevance_score":0.9},{"index":1,"relevance_score":0.1}]}"#,
        );
        let scores = HttpRerankProbe
            .rerank(&url, MANAGED_MODEL)
            .expect("stub answers");
        assert_eq!(scores.len(), 2);
        assert!(scores[0] > scores[1]);
    }

    /// Serve exactly one JSON response and return the base URL (no path).
    fn serve_once(body: &str) -> String {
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
            let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
            let mut scratch = [0u8; 4096];
            // Drain the request, then write, half-close and drain to EOF (FIN, never RST).
            let mut request = Vec::new();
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
            let _ = sock.shutdown(std::net::Shutdown::Write);
            loop {
                match sock.read(&mut scratch) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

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
}
