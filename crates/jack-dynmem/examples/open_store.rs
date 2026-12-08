//! #574 measurement driver: open the dynmem store through the **real API** and hold it.
//!
//! This is the process the RSS harness (`ops/dynmem-store-rss.py`) samples `/proc/<pid>/smaps` of.
//! It is an `examples/` target on purpose: a separate cargo target that touches no product source,
//! and that calls the production code path by construction rather than by a re-implementation the
//! harness could drift away from.
//!
//! What it does, in order:
//!
//! 1. `open_vector_store(dir)` — the same loader the session uses, so whatever the loader allocates
//!    (the whole-file `String` before #574's streaming fix, or one line at a time after it) is what
//!    gets measured.
//! 2. Runs `--search K` real [`search`] calls over the loaded store, so the reported numbers are
//!    STEADY STATE and not merely "what loading costs before anyone queries it". A store that is
//!    only opened is never queried by a session, so an open-only measurement answers a question no
//!    user asks.
//! 3. Sleeps `--settle` ms, so any transient the search allocated is released before the
//!    post-settle sample the harness takes.
//! 4. Emits ONE machine-readable line to stderr and then HOLDS (sleeps forever) until the harness
//!    kills it. Holding is the point: the harness samples a live process, and peak RSS (`VmHWM` in
//!    `/proc/<pid>/status`) is only exact over a process that is still alive when it is read.
//!
//! Deliberately std-only (no `clap`): `jack-dynmem` has no argument-parsing dependency, and adding
//! one for a measurement target would put harness weight in the product's dependency graph. CI runs
//! `cargo clippy -p jack-dynmem --all-targets -D warnings`, which covers this file.
//!
//! **Integration point for the on-disk-text arm (#574).** [`tally`] sums `chunk.text.len()`, which
//! assumes `Chunk::text` is the text. The concurrent `jack-core/574-lazy-text` branch replaces it
//! with a `ChunkText` enum (`Pending` / `OnDisk { off, len }` / `Resident(String)`). When that lands
//! this must count `Resident` as resident bytes and `OnDisk` as **zero** — the whole claim of that
//! branch is that on-disk text costs no resident bytes, so a tally that kept counting the length
//! would silently reproduce the old number and "prove" the fix changed nothing.
//!
//! USAGE
//!   open_store --store-dir DIR [--search K] [--settle MS] [--query TEXT]...
//!
//! The emitted line is
//!   `STORE-STATUS rows=<n> text_bytes=<n> vec_bytes=<n> vec_rows=<n> file_bytes=<n>
//!    queries=<n> hits=<n>`
//! which is exactly what the harness needs in order to report `bytes_per_row` and to separate
//! retained chunk text from loader buffers.

use std::process::ExitCode;
use std::time::Duration;

use jack_dynmem::{open_vector_store, search, ChunkText, VectorStore};

/// The stderr line prefix the harness anchors on. Everything else this target prints is ignored.
const PREFIX: &str = "STORE-STATUS";

/// Query text used when `--query` is not given. Real prose, several distinct token sets and
/// vocabularies: production stores hold conversation, so the sparse index must see varied terms
/// rather than one string repeated (which would produce a degenerate IDF and hide a ranking bug
/// behind a plausible-looking hit count).
const DEFAULT_QUERIES: [&str; 4] = [
    "how do I make the loader stop allocating the whole file",
    "the sub-agent was killed and memory did not come back",
    "cargo clippy all targets warnings",
    "what does the resident budget measure",
];

struct Args {
    store_dir: String,
    settle_ms: u64,
    search_k: usize,
    queries: Vec<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut store_dir: Option<String> = None;
    let mut settle_ms = 500_u64;
    let mut search_k = 4_usize;
    let mut queries: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--store-dir" => {
                store_dir = Some(it.next().ok_or("--store-dir needs a value")?);
            }
            "--settle" => {
                let v = it.next().ok_or("--settle needs a value")?;
                settle_ms = v
                    .parse()
                    .map_err(|_| format!("--settle: not a number: {v}"))?;
            }
            "--search" => {
                let v = it.next().ok_or("--search needs a value")?;
                search_k = v
                    .parse()
                    .map_err(|_| format!("--search: not a number: {v}"))?;
            }
            "--query" => {
                queries.push(it.next().ok_or("--query needs a value")?);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let store_dir = store_dir.ok_or("--store-dir is required")?;
    if queries.is_empty() {
        queries.extend(DEFAULT_QUERIES.iter().map(|q| (*q).to_string()));
    }
    Ok(Args {
        store_dir,
        settle_ms,
        search_k,
        queries,
    })
}

/// Retained bytes held as chunk text, as vectors, and how many rows carry a vector at all.
///
/// Split out from the report so the numbers are computed once from the loaded store rather than
/// recounted per line — and so `vec_rows` makes explicit whether the store under test is the
/// sparse-only production shape (`vec: []` on every row) or a dense fixture.
fn tally(store: &VectorStore) -> (usize, usize, usize) {
    let mut text_bytes = 0_usize;
    let mut vec_bytes = 0_usize;
    let mut vec_rows = 0_usize;
    for chunk in &store.chunks {
        // #574: only text actually held in memory counts as resident. `OnDisk` is an (offset, len)
        // locator for the same bytes — counting its length here would reproduce the pre-fix number
        // and "prove" the fix changed nothing, which is the trap this line exists to avoid.
        text_bytes += match &chunk.text {
            ChunkText::Resident(s) | ChunkText::Pending(s) => s.len(),
            // #861: a `rowid` is a locator too — the text is on disk, held by neither.
            ChunkText::OnDisk { .. } | ChunkText::Rowid(_) => 0,
        };
        if !chunk.vec.is_empty() {
            vec_rows += 1;
            vec_bytes += chunk.vec.len() * std::mem::size_of::<f32>();
        }
    }
    (text_bytes, vec_bytes, vec_rows)
}

/// Run every query through the real store-wide search, returning the total number of hits and the
/// first hit's id (so a caller can see the queries actually ranked something rather than each
/// returning an empty vector, which would be a silent no-op measurement).
fn run_queries(store: &VectorStore, queries: &[String], k: usize) -> (usize, Option<String>) {
    let mut hits = 0_usize;
    let mut first: Option<String> = None;
    for query in queries {
        // `None` for the dense term is the production shape: rows carry no vector, so recall
        // degrades to the sparse signal alone (`Chunk::vec` is empty on every production row).
        let found = search(store, None, query, k);
        hits += found.len();
        if first.is_none() {
            first = found.first().map(|h| h.id().to_string());
        }
    }
    (hits, first)
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{PREFIX}-ERROR {e}");
            return ExitCode::from(3);
        }
    };

    let store = open_vector_store(&args.store_dir);
    let rows = store.chunks.len();
    let (text_bytes, vec_bytes, vec_rows) = tally(&store);
    let file_bytes = std::fs::metadata(&store.file).map_or(0, |m| m.len());

    let (hits, first_id) = if args.search_k == 0 {
        // `--search 0` means LOAD ONLY, and it must not stage a query at all.
        //
        // `search_scoped` builds a BM25 index over the whole corpus on EVERY call — `texts` is a
        // `Vec<String>` cloning every chunk's text, then `build_index` over it — regardless of `k`.
        // Calling it with `k=0` therefore still pays the full index cost, so a "k=0" arm measured
        // load+index and looked identical to a real query arm. That is the measured artefact this
        // branch exists to remove: only by not calling `search` at all can the load be separated
        // from the query.
        (0, None)
    } else {
        run_queries(&store, &args.queries, args.search_k)
    };

    std::thread::sleep(Duration::from_millis(args.settle_ms));

    eprintln!(
        "{PREFIX} rows={rows} text_bytes={text_bytes} vec_bytes={vec_bytes} \
         vec_rows={vec_rows} file_bytes={file_bytes} queries={} hits={hits} first_id={}",
        args.queries.len(),
        first_id.as_deref().unwrap_or("-"),
    );

    // HOLD. The harness samples this process's `/proc/<pid>/smaps` and reads `VmHWM` from its
    // status file; both require the process to be alive. A busy loop would perturb the very RSS
    // being measured, so this sleeps rather than spins.
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
