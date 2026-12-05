//! `jack transcript backfill` — drain the sparse-vector backlog in bulk (#801 follow-up).
//!
//! Issue #801's follow-up asks for one explicit bulk path: an operator who has just installed a
//! build where the dense tier works should be able to drain the store once, rather than waiting for
//! the turn-counted idle sweep to reach the end of it. `IDLE_BACKFILL_EVERY = 3` and
//! `IDLE_BACKFILL_ROWS = 16` mean a 4.8k-row backlog needs hundreds of turns — weeks of ordinary
//! work — before recall stops being BM25-only. This command does the same work in one run.
//!
//! ## What it reuses, and what it does not duplicate
//!
//! * The **persisted cursor** (`<store>/backfill.cursor`) is the same one the idle sweep uses, so a
//!   bulk run and a session's trickle never disagree about where the backlog has reached, and an
//!   interrupted run resumes rather than re-embedding the prefix.
//! * The batch itself is [`jack_core::dynmem::DynmemStore::backfill_batch`], which embeds one
//!   `embed_batch` and lands the vectors through the store's own `set_vector` path, advancing the
//!   cursor only past rows that really landed.
//! * The **per-turn trickle is untouched**: this command adds a path, it changes none.
//!
//! ## Rate limiting
//!
//! The embedder is a shared `:9501` endpoint that a live session's reader also uses. `--rate` caps
//! the requests per second (one `embed_batch` is one request) by pacing **between** batches rather
//! than by shrinking them, so the default run is polite to the endpoint without becoming slower
//! than it needs to be per row.
//!
//! ## Exit codes
//!
//! `0` the backlog is drained (or was already) · `1` an embed failed part-way · `2` nothing could be
//! attempted (an unarmed dense tier, no store, a bad `--rate`). The split matters: a script retries
//! `1` and fixes the config for `2`.

use std::io::Write;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use jack_core::dynmem::{BatchOutcome, DynmemStore};

/// The shipped pace. The endpoint is shared with a live session's reader, so a run that is fast
/// enough to finish a backlog in minutes but slow enough not to monopolise it is the default; the
/// flag exists for an operator draining a store while nothing else is running.
const DEFAULT_RATE: f64 = 4.0;

/// `jack transcript <verb>`. One verb today; a command rather than a flag so a later verb has
/// somewhere to go without reshaping the surface.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum TranscriptCommand {
    // Drain the sparse-vector backlog in bulk. Hidden, like `gc`/`worktree-gc`: transcript
    // maintenance is an internal control surface, so it stays out of `--help` and the surface
    // gate's command list is unchanged.
    /// Drain the sparse-vector backlog (resumable, rate-limited)
    #[command(hide = true)]
    Backfill(TranscriptBackfillArgs),
}

/// The arguments of `transcript backfill`.
#[derive(Debug, clap::Args)]
pub(crate) struct TranscriptBackfillArgs {
    /// Embed requests per second, as a cap. Pacing happens between batches, never inside one.
    #[arg(long = "rate", value_name = "N/s", default_value_t = DEFAULT_RATE)]
    pub rate: f64,
    /// Stop after covering this many sparse rows. Unset drains to the end of the store.
    #[arg(long = "limit", value_name = "N")]
    pub limit: Option<usize>,
    /// Report the backlog and the cursor, and touch nothing: no embeds, no cursor write.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

/// What the operator asked for, separated from what the store reports.
#[derive(Debug, Clone, Copy)]
struct Options {
    /// Requests per second, already validated as finite and positive.
    rate: f64,
    /// The most rows to cover, if bounded.
    limit: Option<usize>,
}

/// Running totals, so the caller prints one summary and picks an exit code.
#[derive(Debug, Default)]
struct Summary {
    /// Rows this run persisted a vector for.
    covered: usize,
    /// Sparse rows the store held when the run started — the M of N/M.
    sparse: usize,
    /// Rows in the store when the run started (the "already dense" half of the empty case).
    chunks: usize,
    /// Embed requests made.
    requests: usize,
}

/// A pacer that keeps successive requests at least `1 / rate` apart.
///
/// Deadline arithmetic rather than a fixed `sleep(interval)` after each batch: an embed that took
/// 300 ms already spends part of the interval, so the pacer only waits out the remainder and the
/// achieved rate is a cap rather than a cap plus the endpoint's own latency.
struct Pacer {
    interval: Option<Duration>,
    next: Instant,
}

impl Pacer {
    fn new(rate: f64) -> Self {
        // A rate so high the interval rounds to zero is no pacing at all; `None` says so plainly.
        let interval = Duration::from_secs_f64(1.0 / rate);
        Self {
            interval: (!interval.is_zero()).then_some(interval),
            next: Instant::now(),
        }
    }

    /// Wait out the current interval, then open the next one. The FIRST call is free: nothing has
    /// been sent yet, so there is nothing to pace away from.
    fn wait(&mut self) {
        let Some(interval) = self.interval else {
            return;
        };
        let now = Instant::now();
        if now < self.next {
            std::thread::sleep(self.next - now);
        }
        let now = Instant::now();
        self.next = now + interval;
    }
}

/// Reject a rate that cannot be paced by.
///
/// A zero or negative rate would divide by zero or sleep an unbounded time, and a NaN would fail
/// both comparisons silently; all three are refused by name rather than coerced, because a `--rate`
/// Jack quietly ignored is worse than one Jack complains about.
fn validate_rate(rate: f64) -> Result<f64, String> {
    if !rate.is_finite() || rate <= 0.0 {
        return Err(format!(
            "transcript backfill: --rate must be a positive number of requests per second, got {rate}"
        ));
    }
    Ok(rate)
}

/// Dispatch `jack transcript <verb>`.
pub(crate) fn run(command: &TranscriptCommand) -> ExitCode {
    match command {
        TranscriptCommand::Backfill(args) => backfill_cmd(args),
    }
}

/// Entry point for the hidden `jack transcript backfill` subcommand.
fn backfill_cmd(args: &TranscriptBackfillArgs) -> ExitCode {
    let rate = match validate_rate(args.rate) {
        Ok(rate) => rate,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    // #801: name the real reason first. With either half of the dense tier unarmed no row can be
    // embedded, so a run would walk the store and change nothing — say which half is missing.
    if !jack_core::transcript_dense::dense_enabled() {
        eprintln!(
            "transcript backfill: no dense tier — set JACK_TRANSCRIPT_DENSE=1 so the store can \
             hold vectors, then re-run"
        );
        return ExitCode::from(2);
    }
    if jack_dynmem::embed::embed_config().is_none() {
        eprintln!(
            "transcript backfill: no embedder configured — the dense tier is on but the embedder \
             knobs do not resolve; set the embed URL and model, then re-run"
        );
        return ExitCode::from(2);
    }
    let home = crate::config_home();
    let dir = home.join("dynmem");
    if !dir.is_dir() {
        eprintln!(
            "transcript backfill: no transcript store at {} — a session that has run once creates it",
            dir.display()
        );
        return ExitCode::from(2);
    }
    let store = DynmemStore::open(&home);
    let progress = store.backfill_progress();
    let mut out = std::io::stdout();
    if args.dry_run {
        let sparse = progress.chunks.saturating_sub(progress.vectors);
        let _ = writeln!(
            out,
            "transcript backfill: dry run — {sparse} sparse row(s) of {} in the store, cursor at \
             row {}; nothing embedded and no cursor written",
            progress.chunks,
            store.backfill_cursor()
        );
        return ExitCode::SUCCESS;
    }
    let options = Options {
        rate,
        limit: args.limit,
    };
    match backfill(&store, &options, &mut out) {
        Ok(summary) => {
            let _ = writeln!(
                out,
                "transcript backfill: done — {} row(s) covered this run, {} of {} row(s) sparse \
                 when it started, {} request(s)",
                summary.covered, summary.sparse, summary.chunks, summary.requests
            );
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(1)
        }
    }
}

/// Drain the backlog, reporting N/M as it goes.
///
/// Split from [`run`] so the tests drive it with a scratch store and a stub embedder: no config
/// home, no network and no process environment are consulted here.
fn backfill(
    store: &DynmemStore,
    options: &Options,
    out: &mut dyn Write,
) -> Result<Summary, String> {
    let progress = store.backfill_progress();
    let sparse = progress.chunks.saturating_sub(progress.vectors);
    let mut summary = Summary {
        sparse,
        chunks: progress.chunks,
        ..Summary::default()
    };
    if sparse == 0 {
        // Nothing to do is a SUCCESS and is said plainly: "already dense" is an answer, and a
        // command that reported an error for it would read as a failure of the fix.
        let _ = writeln!(
            out,
            "transcript backfill: {} of {} row(s) are already dense — nothing to backfill",
            progress.vectors, progress.chunks
        );
        return Ok(summary);
    }
    let mut pacer = Pacer::new(options.rate);
    let mut sent = 0usize;
    loop {
        if options.limit.is_some_and(|limit| summary.covered >= limit) {
            break;
        }
        let take =
            options
                .limit
                .map_or(jack_core::transcript_dense::MAX_BACKFILL_INPUTS, |limit| {
                    limit
                        .saturating_sub(summary.covered)
                        .min(jack_core::transcript_dense::MAX_BACKFILL_INPUTS)
                });
        if sent > 0 {
            pacer.wait();
        }
        match store.backfill_batch(take) {
            BatchOutcome::Unarmed => {
                return Err(
                    "transcript backfill: the store resolved no dense tier — set \
                     JACK_TRANSCRIPT_DENSE=1 and the embedder knobs, then re-run"
                        .to_string(),
                )
            }
            BatchOutcome::Exhausted => break,
            BatchOutcome::Skipped { .. } => {
                // A range with nothing embeddable in it still moved the cursor, so this is progress
                // even though it covered nothing — and it cost no request, so no pace is owed.
                continue;
            }
            BatchOutcome::Covered { covered, .. } => {
                sent += 1;
                summary.requests += 1;
                summary.covered += covered;
                let _ = writeln!(
                    out,
                    "transcript backfill: {}/{} row(s) covered",
                    summary.covered, sparse
                );
            }
            BatchOutcome::Failed { .. } => {
                // Nothing more is paced after a failure — the loop returns here — so `sent` is not
                // advanced; the request itself is still counted in the summary's totals.
                summary.requests += 1;
                return Err(format!(
                    "transcript backfill: the embedder failed — {} row(s) covered before it, the \
                     cursor is unmoved at the failed batch and a re-run resumes there",
                    summary.covered
                ));
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use jack_core::dynmem::DynmemStore;
    use jack_dynmem::{add_chunk, open_vector_store, Chunk};

    /// A transport that embeds every input and counts the INPUTS it was sent.
    ///
    /// Inputs rather than requests, because "no row is embedded twice" is a statement about rows:
    /// counting requests would let a batch that redid the prefix look identical to one that did
    /// not. Total inputs against row count is the assertion.
    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl jack_core::lesson_embed::EmbedTransport for Counting {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: std::time::Duration,
        ) -> Result<jack_core::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs = request["input"].as_array().map_or(0, Vec::len);
            self.0.fetch_add(inputs, Ordering::Relaxed);
            let data: Vec<serde_json::Value> = (0..inputs)
                .map(|i| {
                    let mut vector = vec![0.0_f64; 4];
                    vector[i % 4] = 1.0;
                    serde_json::json!({ "embedding": vector })
                })
                .collect();
            Ok(jack_core::lesson_embed::Reply {
                status: 200,
                body: serde_json::json!({ "data": data }).to_string().into_bytes(),
            })
        }
    }

    fn counting() -> Arc<Counting> {
        Arc::new(Counting::default())
    }

    fn stub_dense(counter: &Arc<Counting>) -> Arc<jack_core::transcript_dense::TranscriptDense> {
        Arc::new(jack_core::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
            },
            Arc::clone(counter) as Arc<dyn jack_core::lesson_embed::EmbedTransport + Send + Sync>,
        ))
    }

    /// A scratch config home with a store of `rows` sparse chunks, and the store opened over it
    /// with a stub tier. Never the network, never the process environment.
    fn seeded(
        tag: &str,
        rows: usize,
        counter: &Arc<Counting>,
    ) -> (std::path::PathBuf, DynmemStore) {
        let home =
            std::env::temp_dir().join(format!("jack-transcript-801-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("scratch home");
        let mut raw = open_vector_store(home.join("dynmem"));
        for i in 0..rows {
            let chunk = Chunk::new(
                format!("c{i}"),
                "a chunk long enough to be a real row",
                Vec::new(),
                None,
                None,
                None,
            );
            add_chunk(&mut raw, chunk).expect("seed row");
        }
        drop(raw);
        let store = DynmemStore::open(&home).with_dense(stub_dense(counter));
        (home, store)
    }

    fn options(rate: f64, limit: Option<usize>) -> super::Options {
        super::Options { rate, limit }
    }

    fn quiet() -> std::io::Sink {
        std::io::sink()
    }

    fn cursor(store: &DynmemStore) -> usize {
        store.backfill_cursor()
    }

    /// The command advances the store's PERSISTED cursor, not merely its in-memory copy: the file is
    /// what a later process resumes from.
    #[test]
    fn the_run_advances_the_persisted_cursor() {
        let counter = counting();
        let (home, store) = seeded("advance", 6, &counter);
        assert_eq!(cursor(&store), 0);
        let summary =
            super::backfill(&store, &options(1000.0, None), &mut quiet()).expect("a clean run");
        assert_eq!(summary.covered, 6, "every sparse row must be covered");
        assert_eq!(cursor(&store), 6, "the in-memory cursor must reach the end");
        let persisted: usize = std::fs::read_to_string(home.join("dynmem/backfill.cursor"))
            .expect("the cursor file")
            .trim()
            .parse()
            .expect("a row index");
        assert_eq!(persisted, 6, "the cursor must be PERSISTED, not just held");
    }

    /// A re-run resumes from the persisted cursor: the prefix is not re-embedded.
    #[test]
    fn a_second_run_resumes_from_the_cursor() {
        let counter = counting();
        let (_home, store) = seeded("resume", 10, &counter);
        super::backfill(&store, &options(1000.0, Some(4)), &mut quiet()).expect("first run");
        assert_eq!(cursor(&store), 4, "the bounded run stops at the limit");
        let after_first = counter.0.load(Ordering::Relaxed);
        let summary =
            super::backfill(&store, &options(1000.0, None), &mut quiet()).expect("second run");
        assert_eq!(
            summary.covered, 6,
            "only the SIX rows past the cursor are covered"
        );
        assert_eq!(cursor(&store), 10);
        assert!(
            counter.0.load(Ordering::Relaxed) > after_first,
            "the second run must have embedded the remainder"
        );
    }

    /// The rate cap holds: K batches are paced at least the interval asked for, between them.
    ///
    /// Three requests are forced (70 rows at the maximum batch of 32), so two paced gaps are owed.
    /// The lower bound is deliberately loose — 60% of the nominal pacing — so a loaded CI box does
    /// not fail the test for being slow, while a run that never paced at all (0 ms) still does.
    #[test]
    fn the_rate_cap_paces_the_batches() {
        let counter = counting();
        let (_home, store) = seeded("pace", 70, &counter);
        let rate = 10.0_f64;
        let started = std::time::Instant::now();
        let summary = super::backfill(&store, &options(rate, None), &mut quiet()).expect("the run");
        let elapsed = started.elapsed();
        assert_eq!(
            summary.requests, 3,
            "70 rows at 32 per batch is three requests"
        );
        let owed = std::time::Duration::from_secs_f64(2.0 / rate);
        assert!(
            elapsed >= owed.mul_f64(0.6),
            "two paced gaps at {rate}/s owe at least {:?}, measured {elapsed:?}",
            owed.mul_f64(0.6)
        );
    }

    /// No duplicate work: a row already carrying a vector is never re-embedded by a later run.
    #[test]
    fn no_row_is_embedded_twice() {
        let counter = counting();
        let (_home, store) = seeded("dupes", 8, &counter);
        super::backfill(&store, &options(1000.0, Some(3)), &mut quiet()).expect("first run");
        let first = counter.0.load(Ordering::Relaxed);
        super::backfill(&store, &options(1000.0, None), &mut quiet()).expect("second run");
        super::backfill(&store, &options(1000.0, None), &mut quiet()).expect("third run");
        assert_eq!(
            first, 3,
            "the first three-row run embeds three inputs and no more"
        );
        assert_eq!(
            counter.0.load(Ordering::Relaxed),
            8,
            "later runs must embed only the five rows the first one never reached, so eight              inputs is eight rows and no row was sent twice"
        );
        let progress = store.backfill_progress();
        assert_eq!(
            progress.vectors, progress.chunks,
            "every row ends dense and none is duplicated"
        );
    }
}
