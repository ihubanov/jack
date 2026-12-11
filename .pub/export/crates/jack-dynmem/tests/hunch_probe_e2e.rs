//! End-to-end: the **capability-probe cache** against the **real bundled `hunch.pyz`** (#562 piece
//! C).
//!
//! The unit tests in [`jack_dynmem::hunch_probe`] drive the seam with a fake child and with scratch
//! `/bin/sh` executables. This test closes the remaining seam: [`CommandProbe`] spawns a REAL
//! archive, as `judge_child.rs` spawns it (`Command::new(<jack-hunch>)`, no interpreter of its own),
//! and the outcome is classified from what the real CLI actually does.
//!
//! # What it asserts today, and what it will assert at v2.3.0
//!
//! The bundled archive is v2.1.0, which has no `probe`. This test therefore pins the **pre-v2.3.0**
//! contract, which is the one that matters for shipping this scaffold now: a real archive that does
//! not know `probe` must be reported as [`ProbeLookup::Unsupported`] — never `Failed`, never a
//! panic — and the cache must be left untouched so the next turn simply asks again.
//!
//! It deliberately does **not** assert an `Unsupported` verdict unconditionally. At v2.3.0 the same
//! spawn starts answering, and the assertion flips to [`ProbeLookup::Probed`] with the result
//! cached. Both branches are live assertions against the real archive; there is no arm where the
//! test passes without having observed anything.
//!
//! # Running it
//!
//! `#[ignore]` because it needs a built `hunch.pyz`, which the unit-test job does not have. CI runs
//! it explicitly after `scripts/build-hunch-zipapp.sh`:
//!
//! ```text
//! JACK_HUNCH_E2E="$CI_PROJECT_DIR/hunch.pyz" \
//!   cargo test -p jack-dynmem --test hunch_probe_e2e -- --ignored
//! ```
//!
//! With the env var absent the test **fails rather than skips**, matching
//! `tests/hunch_e2e.rs:148,241`: an ignored test that quietly returns green when its subject is
//! missing is exactly the vacuous pass that acceptance ended.

use std::path::PathBuf;

use jack_dynmem::{
    cached_or_probe, CommandProbe, InvalidateReason, ProbeCache, ProbeKey, ProbeLookup,
    ProbeRequest,
};

/// The archive's path from `JACK_HUNCH_E2E`, or a **failure** (never a skip) when it is absent —
/// the same rule as `tests/hunch_e2e.rs:153-160`.
fn bundle() -> PathBuf {
    let bundle = std::env::var("JACK_HUNCH_E2E")
        .expect("JACK_HUNCH_E2E must name a built hunch.pyz — this test fails rather than skips");
    let bundle = PathBuf::from(bundle);
    assert!(
        bundle.is_file(),
        "JACK_HUNCH_E2E points at {}, which is not a file",
        bundle.display()
    );
    bundle
}

/// A scratch cache and key, removed on drop.
struct Scratch {
    dir: PathBuf,
    cache: ProbeCache,
    key: ProbeKey,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("jack-hunch-probe-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self {
            cache: ProbeCache::new(dir.join("hunch-probe")),
            key: ProbeKey::new(
                "http://127.0.0.1:1".to_string(),
                "stub-model".to_string(),
                Some("bundled".to_string()),
            ),
            dir,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The seam against the real archive.
///
/// Pre-v2.3.0 the archive answers an unknown invocation with its help banner and exit 2, so the
/// outcome must be `Unsupported` and the cache must stay empty. At v2.3.0 the same spawn answers
/// JSON, so the outcome must be a cached result. Either way the *seam* — spawn, read stdout,
/// classify, cache — ran against a real zipapp.
#[test]
#[ignore = "needs a built hunch.pyz via JACK_HUNCH_E2E; CI runs it explicitly"]
fn a_real_bundled_hunch_is_probed_and_the_outcome_is_classified_and_cached() {
    let bundle = bundle();
    let scratch = Scratch::new("real");
    let request = ProbeRequest::new(scratch.key.clone(), Some(bundle));

    let first = cached_or_probe(&scratch.cache, &CommandProbe, &request);

    match &first {
        ProbeLookup::Unsupported(why) => {
            // The pre-v2.3.0 contract: a clean, non-fatal "this Hunch cannot be probed".
            assert!(
                cache_is_empty(&scratch),
                "an unsupported probe must not write the cache; reason was {why:?}"
            );
            assert!(
                !why.reason().is_empty(),
                "Unsupported must carry a reason an operator can read"
            );
        }
        ProbeLookup::Probed(result) => {
            // A v2.3.0 archive answered: the result must have been remembered.
            assert_eq!(
                scratch.cache.get(&scratch.key).as_ref(),
                Some(result),
                "a probe that ran must be cached, so the next turn does not spend another round trip"
            );
            let again = cached_or_probe(&scratch.cache, &CommandProbe, &request);
            assert!(
                matches!(again, ProbeLookup::Cached(_)),
                "the second lookup must come from the cache, got {}",
                again.tag()
            );
        }
        other => panic!(
            "the real bundled hunch must be either Unsupported (pre-v2.3.0) or Probable \
             (v2.3.0+), never {}",
            other.tag()
        ),
    }
}

/// The re-probe path, against the real archive: whatever the archive said, invalidating the key
/// leaves nothing behind and the next call asks again.
#[test]
#[ignore = "needs a built hunch.pyz via JACK_HUNCH_E2E; CI runs it explicitly"]
fn invalidating_a_real_probe_forces_the_next_call_to_ask_again() {
    let bundle = bundle();
    let scratch = Scratch::new("real-invalidate");
    let request = ProbeRequest::new(scratch.key.clone(), Some(bundle));

    let first = cached_or_probe(&scratch.cache, &CommandProbe, &request);
    if matches!(first, ProbeLookup::Probed(_)) {
        // Only a probe-capable archive has anything to invalidate.
        assert!(
            scratch
                .cache
                .invalidate(&scratch.key, InvalidateReason::OffLabel),
            "there is a cached entry to drop"
        );
        assert!(
            cache_is_empty(&scratch),
            "invalidating leaves no entry, so the next turn re-probes"
        );
        let again = cached_or_probe(&scratch.cache, &CommandProbe, &request);
        assert!(
            !matches!(again, ProbeLookup::Cached(_)),
            "after invalidation the answer must not come from the cache: {}",
            again.tag()
        );
    } else {
        assert!(
            matches!(first, ProbeLookup::Unsupported(_)),
            "a non-probing archive is Unsupported, got {}",
            first.tag()
        );
        assert!(
            !scratch
                .cache
                .invalidate(&scratch.key, InvalidateReason::RepeatedMissingLogprobs),
            "nothing was cached, so there was nothing to invalidate"
        );
    }
}

fn cache_is_empty(scratch: &Scratch) -> bool {
    scratch.cache.get(&scratch.key).is_none()
}
