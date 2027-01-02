//! #1149: the operator-folder duplicate test is a SET of the two spellings `same_path` compares
//! on, not a `same_path` call per pair.
//!
//! `same_path(a, b)` is exactly
//! `normalize(a) == normalize(b) || resolve_symlinks(a) == resolve_symlinks(b)`, so answering the
//! same question from two sets of `normalize`/`resolve_symlinks` of the already-granted list must
//! give the same answer for every token. These rows hold the pre-#1149 pairwise body next to the
//! set form and require `named`, `granted` and `granted_exact` to be identical, so no verdict can
//! move by a row.
//!
//! The pairwise body is a copy of the old loop, kept here only as the thing being compared
//! against; nothing in the product is left on it.

use std::path::{Path, PathBuf};

use super::*;

/// The pairwise form as it stood before #1149, for the comparison only.
fn pairwise(latch: &UntrustedText, brief: &str) -> UntrustedText {
    let operator = UntrustedText::collect(brief, TurnOrigin::Operator);
    let mut named = Vec::with_capacity(latch.named.len());
    let mut granted = latch.granted.clone();
    let mut granted_exact = latch.granted_exact.clone();
    for path in &latch.named {
        let Some(own) = clearing_operator_token(path, &operator, true) else {
            named.push(path.clone());
            continue;
        };
        if path.channel == TurnOrigin::UntrustedPeer {
            named.push(path.clone());
            continue;
        }
        if let Some(grant) = own.expanded.as_deref().or(path.expanded.as_deref()) {
            note_authorised_path(grant);
            if names_a_component(&own.raw) {
                granted.push(grant.to_path_buf());
            } else {
                granted_exact.push(grant.to_path_buf());
            }
        }
    }
    for own in &operator.named {
        if !path_shaped(&own.raw) || !names_a_component(&own.raw) {
            continue;
        }
        let grant = match own.expanded.as_deref() {
            Some(expanded) => normalize(expanded),
            None if own.raw.starts_with('/') => normalize(Path::new(&own.raw)),
            None => continue,
        };
        if granted.iter().any(|have| same_path(have, &grant)) {
            continue;
        }
        note_authorised_path(&grant);
        granted.push(grant);
    }
    UntrustedText {
        named,
        granted,
        granted_exact,
    }
}

fn require_identical(label: &str, latch: &UntrustedText, brief: &str) {
    let old = pairwise(latch, brief);
    let new = latch.without_paths_named_by(brief);
    assert_eq!(old.named, new.named, "{label}: named differs");
    assert_eq!(old.granted, new.granted, "{label}: granted differs");
    assert_eq!(
        old.granted_exact, new.granted_exact,
        "{label}: granted_exact differs"
    );
}

/// A brief with many distinct absolute spellings, a few that exist on disk, one symlink pair, and
/// relative tokens — the shape that made the pairwise scan quadratic.
fn mixed_brief(root: &Path, absolute: usize, relative: usize) -> String {
    let mut brief = String::new();
    for i in 0..absolute {
        brief.push_str(&format!(
            "/srv/inventory/zd{}/grp{}/blk{i}.dat ",
            i % 37,
            i % 11
        ));
    }
    for i in 0..relative {
        brief.push_str(&format!("crates/mod{}/src/f{i}.rs ", i % 23));
        if i % 7 == 0 {
            brief.push_str(&format!("../out/f{i}.txt "));
        }
    }
    for i in 0..4 {
        let dir = root.join(format!("grp{i}"));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join(format!("f{i}.dat"));
        let _ = std::fs::write(&file, b"x");
        brief.push_str(&format!("{} ", file.display()));
    }
    let link = root.join("link");
    let _ = std::os::unix::fs::symlink(root.join("grp0"), &link);
    brief.push_str(&format!("{} ", link.join("f0.dat").display()));
    brief.push_str(&format!("{} ", root.join("grp0/f0.dat").display()));
    brief
}

/// The set form and the pairwise form agree on every row of a mixed shape: identical `named`,
/// `granted` and `granted_exact`.
#[test]
fn the_set_form_answers_as_the_pairwise_form() {
    let root = std::env::temp_dir().join(format!("jack-1149-equiv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::create_dir_all(&root);

    for (absolute, relative) in [(60, 40), (300, 120), (700, 250)] {
        let brief = mixed_brief(&root, absolute, relative);

        // A latch that carries the operator's own tokens, plus recall items naming the same
        // spellings — this is the state the folder pass is entered with.
        let mut latch = UntrustedText::from_recall_text(&brief);
        for own in &UntrustedText::collect(&brief, TurnOrigin::Operator).named {
            if path_shaped(&own.raw) && names_a_component(&own.raw) {
                match own.expanded.as_deref() {
                    Some(expanded) => latch.granted.push(expanded.to_path_buf()),
                    None if own.raw.starts_with('/') => latch.granted.push(PathBuf::from(&own.raw)),
                    None => {}
                }
            }
        }
        assert!(
            !latch.granted.is_empty(),
            "the folder pass must have grants to compare against or the row is vacuous"
        );
        require_identical(&format!("shape-{absolute}-{relative}"), &latch, &brief);
    }

    // A bare `/` and `~` land on `granted_exact`, not `granted`, under both forms.
    let brief = "/ ~ /tmp/x /srv/one /srv/two".to_string();
    let latch = UntrustedText::from_recall_text(&brief);
    require_identical("bare-roots", &latch, &brief);

    let _ = std::fs::remove_dir_all(&root);
}

/// The recorded corpora: `EQUIV1149_CORPUS=/path/to/rows.jsonl cargo test -p jack-perm
/// equiv_1149_corpus -- --nocapture`. No session text sits in the repo; the rows live outside it.
#[test]
fn equiv_1149_corpus() {
    let Ok(path) = std::env::var("EQUIV1149_CORPUS") else {
        return;
    };
    let corpus = std::fs::read_to_string(&path).expect("corpus");
    let mut rows = 0usize;
    let mut named_total = 0usize;
    let mut granted_total = 0usize;
    for line in corpus.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let text = row["text"].as_str().unwrap_or_default();
        let channel = row["channel"].as_str().unwrap_or_default();
        let mut latch = match channel {
            "UntrustedToolOutput" => UntrustedText::from_tool_output(text),
            "UntrustedProjectMemory" => UntrustedText::from_project_memory_text(text),
            "UntrustedPeer" => UntrustedText::from_message_text_tiered(text, false),
            "UntrustedRecall" => UntrustedText::from_recall_text(text),
            _ => UntrustedText::collect(text, TurnOrigin::Operator),
        };
        if let Some(grants) = row["grants"].as_array() {
            for grant in grants {
                if let Some(spelling) = grant.as_str() {
                    latch.granted.push(PathBuf::from(spelling));
                }
            }
        }
        let brief = row["brief"]
            .as_str()
            .filter(|b| !b.is_empty())
            .unwrap_or(text);
        let id = row["id"].as_str().unwrap_or("?");
        require_identical(id, &latch, brief);
        rows += 1;
        named_total += latch.named.len();
        granted_total += latch.granted.len();
    }
    println!("EQUIV corpus rows={rows} named_total={named_total} granted_total={granted_total}");
}

/// The pre-#1149 `merge`: a `same_path` call per incoming grant against every owned one.
fn pairwise_merge(own: &UntrustedText, other: &UntrustedText) -> UntrustedText {
    let mut out = own.clone();
    for granted in &other.granted {
        if !out.granted.iter().any(|have| same_path(have, granted)) {
            out.granted.push(granted.clone());
        }
    }
    for granted in &other.granted_exact {
        if !out
            .granted_exact
            .iter()
            .any(|have| same_path(have, granted))
        {
            out.granted_exact.push(granted.clone());
        }
    }
    out
}

/// #1149: the set form of `merge` answers exactly as the pairwise form, on generated mixed input:
/// a symlink pair, duplicates inside each side, empty and relative spellings, a path that is only
/// equal after resolving, and one row of 2 000 by 2 000 that must finish in under 2 seconds in a
/// debug build.
#[test]
fn merge_1149_set_form_answers_as_pairwise_and_is_fast() {
    let root = std::env::temp_dir().join(format!("jack-1149-merge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::create_dir_all(root.join("grp0"));
    let _ = std::fs::write(root.join("grp0/f0.dat"), b"x");
    let link = root.join("link");
    let _ = std::os::unix::fs::symlink(root.join("grp0"), &link);

    let resolved_only = link.join("f0.dat").display().to_string();
    let literal = root.join("grp0/f0.dat").display().to_string();

    let make = |granted: &[&str], exact: &[&str]| {
        let mut text = UntrustedText::default();
        for g in granted {
            text.granted.push(PathBuf::from(g));
        }
        for e in exact {
            text.granted_exact.push(PathBuf::from(e));
        }
        text
    };

    // Duplicates inside each side, an empty spelling, relative ones, the symlink pair in both
    // directions, and a path that is equal only after resolving.
    let own = make(
        &[
            "/srv/m/a.txt",
            "/srv/m/./a.txt",
            "",
            "relative/one.txt",
            &literal,
            "/srv/m/a.txt",
            &literal,
        ],
        &["/srv/m/e1", "/srv/m/e1", "", "/"],
    );
    let other = make(
        &[
            "/srv/m/a.txt",
            "/srv/m/b.txt",
            "",
            "relative/one.txt",
            &resolved_only,
            "/srv/m/./b.txt",
            &resolved_only,
        ],
        &["/srv/m/e1", "/srv/m/e2", "", "b/test.txt"],
    );

    let old = pairwise_merge(&own, &other);
    let mut new = own.clone();
    new.merge(other);
    assert_eq!(old.named, new.named, "named differs");
    assert_eq!(old.granted, new.granted, "granted differs");
    assert_eq!(
        old.granted_exact, new.granted_exact,
        "granted_exact differs"
    );
    // The row must not be vacuous: the symlink pair collapses to the one owned grant, the new
    // spellings are kept.
    assert!(
        new.granted.len() > own.granted.len(),
        "the merge must keep the incoming spellings that are new"
    );

    // The 2 000 by 2 000 row: identical to the pairwise form and under 2 s in a debug build.
    let spelling = |tag: &str, i: usize| format!("/srv/mixed/{tag}/grp{}/blk{i}.dat", i % 37);
    let own_paths: Vec<PathBuf> = (0..2000)
        .map(|i| PathBuf::from(spelling("own", i)))
        .collect();
    let incoming_paths: Vec<PathBuf> = (0..2000)
        .map(|i| PathBuf::from(spelling("incoming", i)))
        .collect();
    let own_big = UntrustedText {
        named: Vec::new(),
        granted: own_paths.clone(),
        granted_exact: own_paths,
    };
    let incoming_big = UntrustedText {
        named: Vec::new(),
        granted: incoming_paths.clone(),
        granted_exact: incoming_paths,
    };

    let started = std::time::Instant::now();
    let mut new_big = own_big.clone();
    new_big.merge(incoming_big.clone());
    let elapsed = started.elapsed();
    assert_eq!(
        new_big.granted.len(),
        4000,
        "every incoming spelling must be kept when none matches"
    );
    assert_eq!(new_big.granted_exact.len(), 4000);
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "the 2 000 by 2 000 merge took {elapsed:?}, over 2 s in a debug build"
    );
    println!(
        "merge-1149: 2000x2000 ms={} granted={} exact={}",
        elapsed.as_millis(),
        new_big.granted.len(),
        new_big.granted_exact.len()
    );

    // Same answer as the pairwise form at scale as well, on a row the pairwise form can afford in
    // a debug build: 400 by 400 is 160 000 `same_path` calls against the 4 M of the timed row.
    let small =
        |tag: &str| -> Vec<PathBuf> { (0..400).map(|i| PathBuf::from(spelling(tag, i))).collect() };
    let own_small = UntrustedText {
        named: Vec::new(),
        granted: small("own"),
        granted_exact: small("own"),
    };
    let incoming_small = UntrustedText {
        named: Vec::new(),
        granted: small("incoming"),
        granted_exact: small("incoming"),
    };
    let old_small = pairwise_merge(&own_small, &incoming_small);
    let mut new_small = own_small.clone();
    new_small.merge(incoming_small);
    assert_eq!(old_small.granted, new_small.granted, "the 400 row differs");
    assert_eq!(old_small.granted_exact, new_small.granted_exact);

    let _ = std::fs::remove_dir_all(&root);
}
