//! #227 acceptance: every stored vector records the model that produced it, and a query draws
//! vectors only from its own model's namespace.
//!
//! Cosine similarity between two different embedders' vectors is noise, so a store that mixes
//! them corrupts recall silently. This is the store-level acceptance RUN that a second embedder
//! depends on. No GPU and no network: two **stub embedders** are served from a JSON fixture
//! (`fixtures/model-namespace.json`).
//!
//! The fixture maps the SAME text to the SAME vector under both models on purpose: if the store
//! forgot the namespace, both chunks would score identically and surface together, so the
//! assertions below would go RED. A test that cannot fail on a broken namespace proves nothing.

use std::path::PathBuf;

use jack_dynmem::{add_chunk, open_vector_store, search, size, Chunk, QueryVector};
use serde_json::Value;

const MODEL_A: &str = "gte-Qwen2-1.5B-instruct";
const MODEL_B: &str = "bge-small-en-v1.5";

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/model-namespace.json")).expect("fixture parses")
}

/// One stub embedder: the fixture's vector for `text` in `model`'s own space.
fn embed(fx: &Value, model: &str, text: &str) -> Vec<f32> {
    let embedders = fx["embedders"].as_array().expect("embedders array");
    let entry = embedders
        .iter()
        .find(|e| e["model"] == model)
        .unwrap_or_else(|| panic!("no stub embedder for {model}"));
    entry["vectors"][text]
        .as_array()
        .unwrap_or_else(|| panic!("{model} has no vector for {text:?}"))
        .iter()
        .map(|v| v.as_f64().expect("vector component is a number") as f32)
        .collect()
}

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("jack-dynmem-ns-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn vector_chunk(id: &str, text: &str, model: &str, vec: Vec<f32>) -> Chunk {
    Chunk {
        id: id.into(),
        text: text.into(),
        vec,
        model: Some(model.into()),
        meta: None,
    }
}

fn text_chunk(id: &str, text: &str) -> Chunk {
    Chunk {
        id: id.into(),
        text: text.into(),
        vec: Vec::new(),
        model: None,
        meta: None,
    }
}

/// The acceptance assertion: a query in model X never returns a vector produced by model Y —
/// even when the two vectors are IDENTICAL (the fixture's discriminator).
#[test]
fn a_query_never_hits_another_models_vector() {
    let fx = fixture();
    assert_eq!(
        embed(&fx, MODEL_A, "shared passage"),
        embed(&fx, MODEL_B, "shared passage"),
        "fixture premise: the shared text must map to the same vector under both models, \
         so only the namespace can keep the two chunks apart"
    );

    let dir = tmpdir("cross");
    let mut store = open_vector_store(&dir);
    let qa = embed(&fx, MODEL_A, "shared passage");
    add_chunk(
        &mut store,
        vector_chunk("doc-a", "shared passage from model a", MODEL_A, qa.clone()),
    )
    .expect("write doc-a");
    add_chunk(
        &mut store,
        vector_chunk(
            "doc-b",
            "shared passage from model b",
            MODEL_B,
            embed(&fx, MODEL_B, "shared passage"),
        ),
    )
    .expect("write doc-b");
    assert_eq!(size(&store), 2);

    let hits_a = search(
        &store,
        Some(QueryVector {
            vec: &qa,
            model: MODEL_A,
        }),
        "shared passage",
        5,
    );
    let ids_a: Vec<&str> = hits_a.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids_a,
        vec!["doc-a"],
        "a query in {MODEL_A} must never hit {MODEL_B}'s vector (identical vector, foreign \
         namespace): {ids_a:?}"
    );
    assert!(
        hits_a.iter().all(|c| c.model.as_deref() == Some(MODEL_A)),
        "every returned chunk must belong to the queried namespace"
    );

    let qb = embed(&fx, MODEL_B, "shared passage");
    let hits_b = search(
        &store,
        Some(QueryVector {
            vec: &qb,
            model: MODEL_B,
        }),
        "shared passage",
        5,
    );
    let ids_b: Vec<&str> = hits_b.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids_b,
        vec!["doc-b"],
        "the reverse namespace must be symmetric: {ids_b:?}"
    );
}

/// Control for the test above: the exclusion is the NAMESPACE, not `k` or the fusion returning a
/// single hit — two chunks in ONE namespace are both returned.
#[test]
fn both_chunks_of_one_namespace_rank_together() {
    let fx = fixture();
    let dir = tmpdir("control");
    let mut store = open_vector_store(&dir);
    let qa = embed(&fx, MODEL_A, "shared passage");
    add_chunk(
        &mut store,
        vector_chunk("doc-a", "shared passage from model a", MODEL_A, qa.clone()),
    )
    .expect("write doc-a");
    add_chunk(
        &mut store,
        vector_chunk(
            "doc-a2",
            "shared passage from model a again",
            MODEL_A,
            qa.clone(),
        ),
    )
    .expect("write doc-a2");

    let hits = search(
        &store,
        Some(QueryVector {
            vec: &qa,
            model: MODEL_A,
        }),
        "shared passage",
        5,
    );
    let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids.len(),
        2,
        "two vectors in one namespace must both rank: {ids:?}"
    );
}

/// The model is recorded **with the vector on disk**, so a reopened store still namespaces.
#[test]
fn the_namespace_is_persisted_with_the_vector() {
    let fx = fixture();
    let dir = tmpdir("persist");
    let mut store = open_vector_store(&dir);
    let qa = embed(&fx, MODEL_A, "shared passage");
    add_chunk(
        &mut store,
        vector_chunk("doc-a", "shared passage from model a", MODEL_A, qa.clone()),
    )
    .expect("write doc-a");
    add_chunk(
        &mut store,
        vector_chunk(
            "doc-b",
            "shared passage from model b",
            MODEL_B,
            embed(&fx, MODEL_B, "shared passage"),
        ),
    )
    .expect("write doc-b");

    let on_disk = std::fs::read_to_string(&store.file).expect("read the JSONL store");
    assert!(
        on_disk.contains(MODEL_A) && on_disk.contains(MODEL_B),
        "the producing model must be recorded on disk with the vector, not only in config: \
         {on_disk}"
    );

    let reopened = open_vector_store(&dir);
    let models: Vec<Option<&str>> = reopened.chunks.iter().map(|c| c.model.as_deref()).collect();
    assert_eq!(models, vec![Some(MODEL_A), Some(MODEL_B)]);

    let hits = search(
        &reopened,
        Some(QueryVector {
            vec: &qa,
            model: MODEL_A,
        }),
        "shared passage",
        5,
    );
    let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["doc-a"],
        "the reopened store still namespaces: {ids:?}"
    );
}

/// A vector with no producing model is refused at the write seam — an unattributable vector is
/// exactly the silent corruption the store must never accept.
#[test]
fn a_vector_without_a_model_is_refused() {
    let dir = tmpdir("refuse");
    let mut store = open_vector_store(&dir);
    let mut orphan = vector_chunk(
        "orphan",
        "no one knows which model wrote this",
        MODEL_A,
        vec![1.0, 0.0, 0.0],
    );
    orphan.model = None;

    let err = add_chunk(&mut store, orphan).expect_err("a vector with no model must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        size(&store),
        0,
        "nothing may be persisted from a refused write"
    );
}

/// A chunk the sparse tier wrote (no embedder ran) belongs to no model's space; it stays
/// recallable in every namespace on its text. The sparse signal is model-independent.
#[test]
fn a_text_only_chunk_is_visible_in_every_namespace() {
    let fx = fixture();
    let dir = tmpdir("text-only");
    let mut store = open_vector_store(&dir);
    add_chunk(
        &mut store,
        vector_chunk(
            "doc-a",
            "shared passage from model a",
            MODEL_A,
            embed(&fx, MODEL_A, "shared passage"),
        ),
    )
    .expect("write doc-a");
    add_chunk(
        &mut store,
        text_chunk("note", "shared passage keyword note"),
    )
    .expect("write the text-only chunk");

    for model in [MODEL_A, MODEL_B] {
        let hits = search(
            &store,
            Some(QueryVector {
                vec: &[1.0, 0.0, 0.0],
                model,
            }),
            "shared passage",
            5,
        );
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
        assert!(
            ids.contains(&"note"),
            "a text-only chunk has no vector to be incomparable, so it must stay eligible in \
             {model}: {ids:?}"
        );
    }
}

/// A pre-#227 line (a vector with no recorded model) still LOADS fail-open but is never
/// dense-scored against a named model — unknown provenance must not corrupt a query. Its text
/// stays recallable on the degraded (no-embedding) path.
#[test]
fn a_legacy_vector_with_no_model_is_never_dense_scored() {
    let dir = tmpdir("legacy");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let line = r#"{"id":"old","text":"shared passage legacy","vec":[1.0,0.0,0.0]}"#;
    std::fs::write(dir.join("chunks.jsonl"), format!("{line}\n")).expect("write legacy line");

    let store = open_vector_store(&dir);
    assert_eq!(store.chunks.len(), 1, "an old line still loads fail-open");
    assert!(
        store.chunks[0].model.is_none(),
        "an old line carries no producing model"
    );

    let q = [1.0f32, 0.0, 0.0];
    let dense = search(
        &store,
        Some(QueryVector {
            vec: &q,
            model: MODEL_A,
        }),
        "shared passage",
        5,
    );
    assert!(
        dense.is_empty(),
        "an unattributable vector must never be dense-scored against a named model: {dense:?}"
    );

    let degraded = search(&store, None, "shared passage", 5);
    let ids: Vec<&str> = degraded.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["old"],
        "the degraded (no-embedding) path still recalls on text: {ids:?}"
    );
}
