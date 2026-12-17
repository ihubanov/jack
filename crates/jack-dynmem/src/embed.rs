//! The embedding client for the dynamic-memory transcript tier.
//!
//! An OpenAI-compatible `POST /v1/embeddings` with body `{ model, input: [...] }`, reading
//! `data[].embedding`. The endpoint and model are read through Jack's **own** knobs
//! `JACK_EMBED_URL` / `JACK_EMBED_MODEL` (via [`jack_config::env_first_set`]) — never a name
//! another product or tool also reads (#153 class 2; #207 is what happens when that rule breaks).
//!
//! **Fail-open, deliberately.** Every failure — config absent, endpoint unreachable, a non-2xx, a
//! timeout, or a shape mismatch — returns `None`. The embedding tier *degrades* (the caller falls
//! back to token-overlap scoring); it never fails the turn. The operator supplies the endpoint
//! value; this crate supplies the knob and the degradation path.
//!
//! The config is **absent by default**: there is no baked-in endpoint. A default shared with
//! another tool or product is exactly the class-2 defect, so an unset `JACK_EMBED_URL` means
//! "no embedding tier", not "some other service".

#[cfg(feature = "live-transport")]
use std::time::Duration;

use jack_config::{
    env_first_set, Secret, EMBED_API_KEY_KEYS, EMBED_MAX_TOKENS_KEYS, EMBED_MODEL_KEYS,
    EMBED_URL_KEYS,
};
use serde_json::Value;

/// The canonical gte namespace and its mapping, re-exported from `jack-config` (#475).
///
/// They are NOT declared here: `jack-sage` stamps the recall space and cannot depend on this
/// crate, so a second copy would let the writer and the reader drift apart — the exact split the
/// canonical mapping exists to prevent. One declaration, in the crate both sides depend on.
pub use jack_config::{canonical_namespace, CANONICAL_GTE_NAMESPACE};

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
    /// The embedder's context window in tokens (`JACK_EMBED_MAX_TOKENS`, #811), or `None` to learn
    /// it from the endpoint's own 400.
    ///
    /// Text past the window can never be embedded — the endpoint answers
    /// `HTTP 400: maximum context length is 32768 tokens` — so a chunker that emits a longer chunk
    /// strands that row vector-less forever. The fix is to cut the text to this window at the
    /// embed seam, which keeps the full text on the row for BM25.
    pub max_tokens: Option<usize>,
}

/// Resolve the embedding config from the process environment, or `None` if either knob is unset
/// (the fail-open "no embedding tier" state).
#[must_use]
pub fn embed_config() -> Option<EmbedConfig> {
    embed_config_with(env_first_set)
}

/// Read the window knob the one way it is read anywhere (#811): unparsable, zero or absurd all mean
/// "unset", so the window is then learned from the endpoint rather than guessed, and a junk value
/// cannot cut every chunk to nothing.
///
/// Shared rather than copied because `jack-core`'s lesson path resolves an [`EmbedConfig`] of its
/// own, and two inline parses would be free to disagree about what a usable window is.
#[must_use]
pub fn parse_max_tokens(get: impl Fn(&[&str]) -> Option<String>) -> Option<usize> {
    get(EMBED_MAX_TOKENS_KEYS)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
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
    // #811: one parse for the window, shared with `jack-core`'s lesson path so the two cannot
    // disagree about what a usable value is.
    let max_tokens = parse_max_tokens(&get);
    Some(EmbedConfig {
        url,
        model,
        api_key,
        max_tokens,
    })
}

/// The default window assumed BEFORE the endpoint has named its own (#811).
///
/// Only ever used for the very first request of a process, and only until a 400 teaches the real
/// number (or an operator pins `JACK_EMBED_MAX_TOKENS`). It is the recorded value from the #811
/// store (`32768` on gte-Qwen2), not a guess about every embedder: a different endpoint that is
/// tighter simply teaches a tighter window on its first 400.
pub const DEFAULT_EMBED_MAX_TOKENS: usize = 32_768;

/// Cut `text` to at most `max_tokens` of prose, on a char boundary (#811).
///
/// The estimate is [`jack_context`]'s own `DEFAULT_BYTES_PER_TOKEN`, the same rate the fold uses, so
/// the two cannot disagree about what fits. Cutting is done by chars, never bytes, because a chunk
/// that ends mid-UTF-8 is not a valid request body.
///
/// A truncation never grows the text: text already inside the window is returned unchanged, so a
/// caller can apply this to every input unconditionally and only over-length rows change.
#[must_use]
pub fn truncate_to_window(text: &str, max_tokens: usize) -> &str {
    let budget = max_tokens.saturating_mul(jack_context::DEFAULT_BYTES_PER_TOKEN as usize);
    if text.len() <= budget {
        return text;
    }
    // `floor` to a char boundary at or below the byte budget. `get` returns `None` off a boundary,
    // so walk back at most three bytes rather than re-slicing on a panic.
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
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
    // #468: refuse BEFORE the request is built when the key would go out in cleartext to a host
    // that is neither loopback nor private. `jack vitals` already refuses this on its probe path
    // (#434); the live embedder did not, so `JACK_EMBED_URL=http://public.example` put the key on
    // the wire in the clear. The same classifier decides both, so the two cannot disagree.
    //
    // A refused key FAILS the embed (`None`) rather than downgrading to an unkeyed request: the
    // endpoint would answer, and a vector obtained without the credential the operator configured
    // would look like a healthy embedding tier.
    let has_key = cfg.api_key.as_ref().is_some_and(|key| !key.is_empty());
    if has_key && !jack_config::url_may_receive_bearer_key(&cfg.url) {
        let host = jack_config::host_of_url(&cfg.url).unwrap_or_else(|| "<no host>".to_string());
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!(
                "[dynmem] embed key withheld: {host} is neither loopback nor a private address and \
                 the request is cleartext http://; nothing was sent\n"
            ),
        );
        return None;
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
                api_key: None,
                max_tokens: None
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
        // The knobs are Jack's own names — never one shared with another tool or product.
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
        // A different fine-tune whose name merely BEGINS with the canonical one is its own space:
        // only a dash-separated tag (a quantization) is the same space. Merging it would score
        // incomparable vectors — the silent corruption #227 exists to refuse.
        assert_eq!(
            canonical_namespace("gte-Qwen2-1.5B-instruct-v2-chat"),
            "gte-Qwen2-1.5B-instruct-v2-chat"
        );
        assert_eq!(
            canonical_namespace("org/gte-Qwen2-1.5B-instructual"),
            "gte-Qwen2-1.5B-instructual"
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
            max_tokens: None,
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
            max_tokens: None,
        };
        assert_eq!(embed_texts(&["hi".into()], &cfg).await, None);
    }

    /// #811: text past the window is cut, at a char boundary, and inside it is untouched.
    #[test]
    fn truncate_cuts_to_the_window_and_leaves_short_text_alone() {
        // 4 tokens is a 16-byte budget.
        assert_eq!(truncate_to_window("abcdefghij", 4), "abcdefghij");
        assert_eq!(truncate_to_window(&"x".repeat(100), 4).len(), 16);
    }

    /// A multi-byte char straddling the budget must not be cut in half — a chunk that ends mid-UTF-8
    /// is not a valid request body.
    #[test]
    fn truncate_lands_on_a_char_boundary() {
        // 100 tokens is a 400-byte budget, and "€" is 3 bytes, so 400 falls INSIDE the 134th char.
        // The cut must back up to 399, never sit mid-byte at 400.
        let text = "€".repeat(500);
        let cut = truncate_to_window(&text, 100);
        assert_eq!(cut.len(), 399, "backed up to the whole char");
        assert!(text.starts_with(cut));
        assert!(std::str::from_utf8(cut.as_bytes()).is_ok());
    }

    /// Zero and a tiny budget cut nothing rather than panicking on a slice.
    #[test]
    fn truncate_handles_a_zero_budget() {
        assert_eq!(truncate_to_window("abc", 0), "");
        assert_eq!(truncate_to_window("", 10), "");
    }

    /// The window knob resolves when set, and a junk value is treated as unset.
    #[test]
    fn the_window_knob_parses_or_falls_back_to_learning() {
        let resolved = |value: Option<&str>| {
            embed_config_with(|keys| {
                if keys == EMBED_URL_KEYS {
                    Some("http://e".into())
                } else if keys == EMBED_MODEL_KEYS {
                    Some("m".into())
                } else if keys == EMBED_MAX_TOKENS_KEYS {
                    value.map(str::to_string)
                } else {
                    None
                }
            })
            .expect("the two required knobs resolve")
            .max_tokens
        };
        assert_eq!(resolved(Some("1024")), Some(1024));
        // Unset, junk and zero all mean "learn it from the endpoint".
        assert_eq!(resolved(None), None);
        assert_eq!(resolved(Some("wide")), None);
        assert_eq!(resolved(Some("0")), None);
    }
}
