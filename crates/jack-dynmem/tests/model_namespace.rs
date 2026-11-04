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
//!
//! Four arms, all required:
//! 1. a query in model M **hits** rows written under M;
//! 2. a query in model M **misses** rows written under another model (in a store that also has a
//!    same-model row, so the arm is not vacuous);
//! 3. a **legacy** store written with no namespace field still answers a scoped query — its rows
//!    are wildcards, never invisible, never backfilled (the migration arm);
//! 4. a row with an **explicit, non-NULL** namespace M2 **misses** a query in M — the negative
//!    control a permissive `namespace = M OR NULL OR everything` predicate cannot pass, in a
//!    store of its own so no same-model row can mask a match-all bug.

use std::path::PathBuf;

use jack_dynmem::{
    add_chunk, open_vector_store, search, size, unnamespaced_rows, Chunk, QueryVector,
};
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
        producer: None,
        meta: None,
    }
}

fn text_chunk(id: &str, text: &str) -> Chunk {
    Chunk {
        id: id.into(),
        text: text.into(),
        vec: Vec::new(),
        model: None,
        producer: None,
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

/// **Arm 4 — the negative control a permissive predicate cannot pass.** This store was written
/// AFTER the namespace field existed and holds exactly ONE row, explicitly scoped to another
/// model. Its text AND its vector match a query in M perfectly, so the only reason to return it is
/// a predicate that also admits foreign namespaces (`namespace = M OR NULL OR everything`).
///
/// Distinct from arm 2 by construction: arm 2's store also holds a same-model row, so it proves
/// *selection*; this store has no same-model row, so an empty result is the only correct answer and
/// "return everything" cannot look right.
#[test]
fn an_explicit_foreign_namespace_row_misses_a_scoped_query() {
    let dir = tmpdir("foreign-only");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let q = [1.0f32, 0.0, 0.0];
    let row = serde_json::json!({
        "id": "other", "text": "shared passage", "vec": [1.0, 0.0, 0.0], "model": MODEL_B
    });
    std::fs::write(dir.join("chunks.jsonl"), format!("{row}\n")).expect("write row");

    let store = open_vector_store(&dir);
    assert_eq!(
        unnamespaced_rows(&store),
        0,
        "the row carries an EXPLICIT namespace, so it is not a legacy wildcard"
    );
    assert_eq!(store.chunks.len(), 1);

    let miss = search(
        &store,
        Some(QueryVector {
            vec: &q,
            model: MODEL_A,
        }),
        "shared passage",
        5,
    );
    assert!(
        miss.is_empty(),
        "a row explicitly scoped to {MODEL_B} must MISS {MODEL_A}'s query even though its text \
         and vector match — a match-all predicate returns it here: {miss:?}"
    );

    // The same row IS found under its own model: the miss above is scoping, not absence.
    let hit = search(
        &store,
        Some(QueryVector {
            vec: &q,
            model: MODEL_B,
        }),
        "shared passage",
        5,
    );
    let ids: Vec<&str> = hit.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["other"],
        "the row is present and matchable under {MODEL_B}"
    );
}

/// Control for the same-model/cross-model pair: the exclusion is the NAMESPACE, not `k` or the
/// fusion returning a single hit — two chunks in ONE namespace are both returned.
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

    // A BLANK model is "no namespace" too — a vector under it is just as unattributable.
    let blank = vector_chunk(
        "blank",
        "a blank model names no model",
        "",
        vec![1.0, 0.0, 0.0],
    );
    let err = add_chunk(&mut store, blank).expect_err("a vector with a blank model is refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

    assert_eq!(
        size(&store),
        0,
        "nothing may be persisted from a refused write"
    );

    // A blank namespace on a row with NO vector is normalized to NULL (one representation).
    let mut blank_note = text_chunk("note", "text only, blank namespace");
    blank_note.model = Some(String::new());
    add_chunk(&mut store, blank_note).expect("a text-only row is accepted");
    assert!(
        store.chunks[0].model.is_none(),
        "a blank namespace is stored as NULL, not as a model named \"\""
    );
}

/// A chunk the sparse tier wrote (no embedder ran) has no namespace; it stays recallable in every
/// model's query on its text. The sparse signal is model-independent.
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
    assert_eq!(
        unnamespaced_rows(&store),
        1,
        "the text-only row has no namespace"
    );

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
            "a NULL-namespace row is a wildcard, so it must stay eligible in {model}: {ids:?}"
        );
    }
}

/// **Arm 3 — the migration arm.** A store written BEFORE the namespace field existed still answers
/// a scoped query: its rows are wildcards, visible to every model, and are never backfilled to the
/// configured model (that relabel is the corruption #227 stops). Without this arm the first run
/// after this ships reads as "recall broke" — the same silent-corruption class, reversed.
#[test]
fn a_legacy_null_namespace_store_still_answers_a_scoped_query() {
    let dir = tmpdir("legacy-wildcard");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let old_1 = serde_json::json!({
        "id": "old-1", "text": "shared passage legacy one", "vec": [1.0, 0.0, 0.0]
    });
    let old_2 = serde_json::json!({
        "id": "old-2", "text": "shared passage legacy two", "vec": [0.0, 1.0, 0.0]
    });
    std::fs::write(dir.join("chunks.jsonl"), format!("{old_1}\n{old_2}\n"))
        .expect("write legacy lines");

    let store = open_vector_store(&dir);
    assert_eq!(store.chunks.len(), 2, "old lines still load fail-open");
    assert_eq!(
        unnamespaced_rows(&store),
        2,
        "both legacy rows are reported as having no namespace"
    );

    let q = [1.0f32, 0.0, 0.0];
    for model in [MODEL_A, MODEL_B] {
        let hits = search(
            &store,
            Some(QueryVector { vec: &q, model }),
            "shared passage",
            5,
        );
        let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids.len(),
            2,
            "a legacy row is a wildcard in {model}'s scoped query, never invisible: {ids:?}"
        );
        assert!(ids.contains(&"old-1") && ids.contains(&"old-2"));
    }

    // The degraded (no-embedding) path is unchanged — it returns them too.
    assert_eq!(search(&store, None, "shared passage", 5).len(), 2);
}

/// A legacy row's vector is **never** dense-scored: it is recalled on its text only. This is the
/// discriminator — the legacy vector is exactly the query vector, so scoring it would put it first.
#[test]
fn a_legacy_rows_vector_is_never_dense_scored() {
    let dir = tmpdir("legacy-dense");
    std::fs::create_dir_all(&dir).expect("mkdir");
    // The legacy row is written FIRST (candidate index 0) with the QUERY's own vector but text that
    // does not match; the namespaced row matches on text with an orthogonal vector.
    // Written as raw JSON lines: a legacy row has no `model` key at all.
    let wild = serde_json::json!({
        "id": "wild", "text": "unrelated filler zzz", "vec": [1.0, 0.0, 0.0]
    });
    let own = serde_json::json!({
        "id": "own", "text": "shared passage", "vec": [0.0, 1.0, 0.0], "model": MODEL_A
    });
    std::fs::write(dir.join("chunks.jsonl"), format!("{wild}\n{own}\n")).expect("write lines");

    let store = open_vector_store(&dir);
    assert_eq!(unnamespaced_rows(&store), 1);

    let q = [1.0f32, 0.0, 0.0];
    let hits = search(
        &store,
        Some(QueryVector {
            vec: &q,
            model: MODEL_A,
        }),
        "shared passage",
        2,
    );
    let ids: Vec<&str> = hits.iter().map(|c| c.id.as_str()).collect();
    // If the legacy row's vector were scored it would take the dense rank 0, tie the text-strong
    // row on RRF, and (being first) sort ahead of it — so this order fails on that bug.
    assert_eq!(
        ids,
        vec!["own", "wild"],
        "a wildcard's vector must not be scored; it may only rank on its text: {ids:?}"
    );
}
