//! The embedding client for the dynamic-memory transcript tier (`dynMem/embed.ts`, ported).
//!
//! An OpenAI-compatible `POST /v1/embeddings` with body `{ model, input: [...] }`, reading
//! `data[].embedding`. The endpoint and model are read through Jack's **own** knobs
//! `JACK_EMBED_URL` / `JACK_EMBED_MODEL` (via [`jack_config::env_first_set`]) — never a
//! vendor-shared or tool-shared name (#153 class 2; #207 is what happens when that rule breaks).
//!
//! **Fail-open, deliberately.** Every failure — config absent, endpoint unreachable, a non-2xx, a
//! timeout, or a shape mismatch — returns `None`. The embedding tier *degrades* (the caller falls
//! back to token-overlap scoring); it never fails the turn. The operator supplies the endpoint
//! value; this crate supplies the knob and the degradation path.
//!
//! The config is **absent by default**: there is no baked-in endpoint. A tool- or vendor-shared
//! default is exactly the class-2 defect, so an unset `JACK_EMBED_URL` means "no embedding tier",
//! not "some other service".

#[cfg(feature = "live-transport")]
use std::time::Duration;

use jack_config::{env_first_set, Secret, EMBED_API_KEY_KEYS, EMBED_MODEL_KEYS, EMBED_URL_KEYS};
use serde_json::Value;

/// The ONE canonical namespace for the gte-Qwen2 1.5B embedding space (#475).
///
/// Measured, not assumed: the Jetson serves `Alibaba-NLP/gte-Qwen2-1.5B-instruct` and the laptop's
/// `llama-server` serves the Q8_0 GGUF as `gte-Qwen2-1.5B-instruct`, and the two agree at cosine
/// 0.999+ on plain text (#475 notes 24991/25004). They are the SAME space, so they must share ONE
/// namespace — otherwise a vector written by the remote would never match a locally embedded query
/// and recall would silently split in two.
pub const CANONICAL_GTE_NAMESPACE: &str = "gte-Qwen2-1.5B-instruct";

/// Map a producing model name onto the **canonical namespace** of the embedding space it belongs
/// to (#475).
///
/// Two normalisations, both narrow and named:
/// - a leading org/user segment is dropped (`org/model` → `model`): the Jetson's vLLM serves the
///   HuggingFace id, the laptop's `llama-server` the bare name;
/// - a model whose stem is [`CANONICAL_GTE_NAMESPACE`] maps to it, so a quantization tag
///   (`…-Q8_0`) stays in the same space — only the weights' precision changed, which is the same
///   1536-dim space and the interchangeability this issue measured.
///
/// Every other model is its own namespace, verbatim: this table is the measured-interchangeability
/// list, not a guess, and an unlisted model must never be silently merged with another space.
#[must_use]
pub fn canonical_namespace(model: &str) -> String {
    let model = model.trim();
    let stem = model.rsplit('/').next().unwrap_or(model);
    if stem.starts_with(CANONICAL_GTE_NAMESPACE) {
        return CANONICAL_GTE_NAMESPACE.to_string();
    }
    stem.to_string()
}

/// The embedding endpoint + model, resolved from Jack's knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedConfig {
    /// The endpoint URL (`JACK_EMBED_URL`), e.g. `http://host:9501/v1/embeddings`.
    pub url: String,
    /// The model name (`JACK_EMBED_MODEL`).
    pub model: String,
    /// The endpoint's API key (`JACK_EMBED_API_KEY`, #475), sent as `Authorization: Bearer …`.
    ///
    /// A [`Secret`], so this `Debug`-derived struct prints `<redacted>` — the key cannot leave by
    /// way of a log line, an error, or a test failure. `None` (the loopback `llama-server`) sends
    /// no `authorization` header at all.
    pub api_key: Option<Secret>,
}

/// Resolve the embedding config from the process environment, or `None` if either knob is unset
/// (the fail-open "no embedding tier" state).
#[must_use]
pub fn embed_config() -> Option<EmbedConfig> {
    embed_config_with(env_first_set)
}

/// Resolve the config through a caller-supplied key getter — the pure, testable core of
/// [`embed_config`] (same shape as [`jack_config::first_set`]). `None` unless **both** keys resolve.
pub fn embed_config_with(get: impl Fn(&[&str]) -> Option<String>) -> Option<EmbedConfig> {
    let url = get(EMBED_URL_KEYS)?;
    let model = get(EMBED_MODEL_KEYS)?;
    let api_key = get(EMBED_API_KEY_KEYS)
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
        .map(Secret::new);
    Some(EmbedConfig {
        url,
        model,
        api_key,
    })
}

/// Cosine similarity of two vectors, `0.0` on a length-0, zero-norm, or **dimension-mismatch** case
/// (never NaN).
///
/// A mismatched pair is *incomparable*, not partially comparable: scoring the shared prefix would
/// return a confident-looking number for two different embedding spaces (the same model name
/// served by a different backend or GGUF), so it scores the no-signal value instead.
#[must_use]
pub fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    let n = a.len();
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..n {
        let x = f64::from(a[i]);
        let y = f64::from(b[i]);
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom > 0.0 {
        dot / denom
    } else {
        0.0
    }
}

/// Decode an embeddings response body into one vector per input. `None` if the shape is wrong
/// (missing `data`, a non-array `embedding`, or a non-number element).
#[must_use]
pub fn decode_embeddings(body: &Value) -> Option<Vec<Vec<f32>>> {
    let data = body.get("data")?.as_array()?;
    let mut out = Vec::with_capacity(data.len());
    for e in data {
        let emb = e.get("embedding")?.as_array()?;
        let v: Option<Vec<f32>> = emb.iter().map(|x| x.as_f64().map(|f| f as f32)).collect();
        out.push(v?);
    }
    Some(out)
}

/// Embed `texts` via the OpenAI-compatible endpoint. `None` on **any** failure (fail-open) —
/// including an empty response, a count mismatch, or a request that cannot even be built.
#[cfg(feature = "live-transport")]
pub async fn embed_texts(texts: &[String], cfg: &EmbedConfig) -> Option<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    let mut request = client
        .post(&cfg.url)
        .json(&serde_json::json!({ "model": cfg.model, "input": texts }));
    // #475: the key is used ONLY on the wire. Nothing below puts it in a returned value, and this
    // function's failures are all `None`, so there is no error string to leak it into.
    if let Some(key) = cfg.api_key.as_ref().filter(|key| !key.is_empty()) {
        request = request.bearer_auth(key.expose());
    }
    let resp = request.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    let out = decode_embeddings(&body)?;
    if out.len() != texts.len() {
        return None;
    }
    Some(out)
}

/// Without the `live-transport` feature there is no HTTP client, so the embedding tier is simply
/// **absent** — and absence is fail-open: `None`, the caller degrades to token overlap. (An empty
/// input is still a successful empty result, matching the live path.)
#[cfg(not(feature = "live-transport"))]
pub async fn embed_texts(texts: &[String], cfg: &EmbedConfig) -> Option<Vec<Vec<f32>>> {
    let _ = cfg;
    if texts.is_empty() {
        return Some(Vec::new());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cosine_is_one_for_identical_and_zero_on_a_zero_norm() {
        assert!((cosine(&[1.0, 2.0], &[1.0, 2.0]) - 1.0).abs() < 1e-9);
        assert!((cosine(&[1.0, 0.0], &[0.0, 1.0])).abs() < 1e-9);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        assert_eq!(cosine(&[], &[]), 0.0);
    }

    #[test]
    fn cosine_is_zero_on_a_dimension_mismatch_not_a_prefix_score() {
        // The shared prefix here is identical, so a min(len) comparison scored this 1.0 — two
        // different embedding spaces read as a perfect match.
        assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0, 0.0]), 0.0);
        assert_eq!(cosine(&[0.0, 1.0, 0.0], &[0.0, 1.0]), 0.0);
    }

    #[test]
    fn config_requires_both_knobs_and_reads_jack_names() {
        // Both present.
        let cfg = embed_config_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("gte-Qwen2-1.5B-instruct".into()),
            _ => None,
        });
        assert_eq!(
            cfg,
            Some(EmbedConfig {
                url: "http://e/v1/embeddings".into(),
                model: "gte-Qwen2-1.5B-instruct".into(),
                api_key: None
            })
        );
        // Missing the model ⇒ absent (fail-open "no embedding tier").
        assert!(embed_config_with(|keys| {
            if keys == EMBED_URL_KEYS {
                Some("http://e".into())
            } else {
                None
            }
        })
        .is_none());
        // The knobs are Jack's own names — never a vendor/tool-shared one.
        assert_eq!(EMBED_URL_KEYS, &["JACK_EMBED_URL"]);
        assert_eq!(EMBED_MODEL_KEYS, &["JACK_EMBED_MODEL"]);
    }

    /// #475: the key knob is read, and the resolved struct's `Debug` never prints it. A redaction
    /// test, not a comment: the literal value is searched for in the rendered form.
    #[test]
    fn the_api_key_is_read_and_never_debug_printed() {
        const KEY: &str = "sk-embed-canary-9f3a";
        let cfg = embed_config_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e/v1/embeddings".into()),
            k if k == EMBED_MODEL_KEYS => Some("gte-Qwen2-1.5B-instruct".into()),
            k if k == EMBED_API_KEY_KEYS => Some(KEY.into()),
            _ => None,
        })
        .expect("all three knobs present");
        assert_eq!(
            cfg.api_key.as_ref().map(Secret::expose),
            Some(KEY),
            "the key is held for the wire"
        );
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains(KEY),
            "the key must never be printable: {rendered}"
        );
        assert!(rendered.contains("<redacted>"), "{rendered}");
        // An empty key is NO key: never an empty `Bearer ` header.
        let empty = embed_config_with(|keys| match keys {
            k if k == EMBED_URL_KEYS => Some("http://e".into()),
            k if k == EMBED_MODEL_KEYS => Some("m".into()),
            k if k == EMBED_API_KEY_KEYS => Some("   ".into()),
            _ => None,
        })
        .expect("url and model present");
        assert_eq!(empty.api_key, None);
        // The knob is Jack's own name (#153 class 2).
        assert_eq!(EMBED_API_KEY_KEYS, &["JACK_EMBED_API_KEY"]);
    }

    /// #475: the two model SPELLINGS of one space collapse to one namespace, so a remote-written
    /// vector and a locally embedded query land in the same namespace; a different model does not.
    #[test]
    fn both_gte_spellings_share_one_canonical_namespace() {
        for spelling in [
            "Alibaba-NLP/gte-Qwen2-1.5B-instruct",
            "gte-Qwen2-1.5B-instruct",
            "gte-Qwen2-1.5B-instruct-Q8_0",
            " gte-Qwen2-1.5B-instruct ",
        ] {
            assert_eq!(
                canonical_namespace(spelling),
                CANONICAL_GTE_NAMESPACE,
                "{spelling}"
            );
        }
        // A genuinely different embedding space is NOT merged, and no org is silently dropped.
        assert_eq!(
            canonical_namespace("bge-small-en-v1.5"),
            "bge-small-en-v1.5"
        );
        assert_eq!(
            canonical_namespace("Alibaba-NLP/gte-Qwen2-7B-instruct"),
            "gte-Qwen2-7B-instruct"
        );
        assert_eq!(canonical_namespace(""), "");
    }

    #[test]
    fn decode_reads_data_embeddings_and_rejects_bad_shapes() {
        let ok = json!({ "data": [ { "embedding": [0.1, 0.2] }, { "embedding": [0.3] } ] });
        assert_eq!(
            decode_embeddings(&ok),
            Some(vec![vec![0.1, 0.2], vec![0.3]])
        );
        // No `data`, or an embedding that is not an array of numbers -> None (fail-open).
        assert!(decode_embeddings(&json!({})).is_none());
        assert!(decode_embeddings(&json!({ "data": [ { "embedding": "nope" } ] })).is_none());
        assert!(decode_embeddings(&json!({ "data": [ { "embedding": [1, "x"] } ] })).is_none());
    }

    #[tokio::test]
    async fn empty_input_is_an_empty_success() {
        let cfg = EmbedConfig {
            url: "http://unused".into(),
            model: "m".into(),
            api_key: None,
        };
        assert_eq!(embed_texts(&[], &cfg).await, Some(Vec::new()));
    }

    #[cfg(not(feature = "live-transport"))]
    #[tokio::test]
    async fn without_live_transport_embedding_is_absent_and_fail_open() {
        let cfg = EmbedConfig {
            url: "http://unused".into(),
            model: "m".into(),
            api_key: None,
        };
        assert_eq!(embed_texts(&["hi".into()], &cfg).await, None);
    }
}
