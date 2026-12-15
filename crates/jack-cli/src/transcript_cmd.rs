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
//! `0` the backlog is drained (or was already), **including a drain that stepped over poisoned
//! rows** · `1` a batch could not be landed part-way and the cursor is unmoved there · `2` nothing
//! could be attempted (an unarmed dense tier, no store, a bad `--rate`). The split matters: a script
//! retries `1` and fixes the config for `2`.
//!
//! A poisoned row is `0` on purpose (#810): one row that fails even alone used to stall the 1 643
//! rows behind it, so a run that swept past it and drained everything else did the work and must not
//! report failure. The skip is not hidden though — the row is named at the cursor it sat at, counted
//! in the summary, and still sparse, so a `1` from a machine script keeps meaning "retry here".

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
    /// Rewind the cursor to this row first, so rows a previous run skipped are tried again (#811).
    ///
    /// A poisoned row is stepped over and stays sparse; without a rewind it would never be retried.
    /// Re-covering is cheap: a row that already has a vector costs no request.
    #[arg(long = "from", value_name = "ROW")]
    pub from: Option<usize>,
}

/// What the operator asked for, separated from what the store reports.
#[derive(Debug, Clone, Copy)]
struct Options {
    /// Requests per second, already validated as finite and positive.
    rate: f64,
    /// The most rows to cover, if bounded.
    limit: Option<usize>,
    /// A row to rewind the cursor to before draining (#811), so skipped rows are retried.
    from: Option<usize>,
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
    /// Rows stepped over because they failed even alone (#810).
    ///
    /// Counted here rather than read back off the store so the total is this RUN's: the store's own
    /// counter is per-process and would include a trickle's skips.
    poisoned: usize,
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
        from: args.from,
    };
    run_with(&store, &options, &mut out)
}

/// The drain and the exit-code decision, split from [`backfill_cmd`] so a test can supply its own
/// store and its own sink.
///
/// The tests that care about the exit CODE need this half: `backfill_cmd` builds the store from the
/// process config home, and a store built that way carries no stub transport of its own.
fn run_with(store: &DynmemStore, options: &Options, out: &mut dyn Write) -> ExitCode {
    match backfill(store, options, out) {
        Ok(summary) => {
            // A skip count is appended only when non-zero, so a clean run's summary is unchanged and
            // a skipping one cannot have its skips read past: the suffix is the only difference
            // between the two lines, and it repeats the fact that the row is still sparse.
            let skipped = if summary.poisoned == 0 {
                String::new()
            } else {
                format!(
                    ", {} row(s) skipped as poisoned and still sparse",
                    summary.poisoned
                )
            };
            let _ = writeln!(
                out,
                "transcript backfill: done — {} row(s) covered this run, {} of {} row(s) sparse \
                 when it started, {} request(s){skipped}",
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

/// Redact a cause for the operator line.
///
/// The cause arrives from jack-core already redacted — `embed_many` scrubs the transport text and
/// redacts the body excerpt, and [`jack_core::dynmem`] documents the field as redacted — so this is
/// defence in depth, not the primary pass. It runs anyway because the CLI is the last surface before
/// a terminal, a log file and a screenshot, and a future transport that forgets to scrub must not be
/// able to leak an `Authorization` value here. [`jack_core::redact::redact_for_log`] is the right
/// one of the two: it also folds control characters (a body excerpt can carry newlines and would
/// otherwise split the one-line diagnosis) and bounds the length of a huge body.
fn redacted(cause: &str) -> String {
    jack_core::redact::redact_for_log(cause)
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
    // #811: `--from` rewinds BEFORE the snapshot is taken, so the run's N/M counts the rows it can
    // now actually reach. A row that already carries a vector is passed over for free.
    if let Some(row) = options.from {
        store.rewind_backfill(row);
        let _ = writeln!(
            out,
            "transcript backfill: cursor rewound to row {row} first"
        );
    }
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
            BatchOutcome::Poisoned { cursor, cause } => {
                // The row failed even ALONE, after the batch was halved down to it, and the store
                // has already stepped the cursor past it (#810). That is progress, not a stop: the
                // rest of the backlog is still drainable in this run, so record the skip, tell the
                // operator where the row was, and carry on rather than returning here.
                //
                // The cursor is named because the row is still sparse and a later run can only find
                // it again by index; without it the skip count would be a number with no locator.
                summary.poisoned += 1;
                let _ = writeln!(
                    out,
                    "transcript backfill: row at cursor {} skipped as poisoned — stepped over, the \
                     drain continues; cause: {}",
                    cursor.saturating_sub(1),
                    redacted(&cause)
                );
            }
            BatchOutcome::Failed { cursor, cause } => {
                // The cursor is unmoved at the failed batch and a re-run resumes there, so the
                // summary's covered/persisted counts stand — but the cause has to LEAD, because it
                // is the only part an operator can act on. The old line said only "the embedder
                // failed" and left a 20 s timeout indistinguishable from a 500.
                summary.requests += 1;
                return Err(format!(
                    "transcript backfill: {} row(s) covered before the failure, cursor unmoved at \
                     row {cursor} and a re-run resumes there — cause: {}",
                    summary.covered,
                    redacted(&cause)
                ));
            }
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use jack_core::dynmem::DynmemStore;
    use jack_dynmem::{add_chunk, open_vector_store_with, Chunk};

    /// The store backend every fixture here is seeded and opened on: the FLAT one, stated.
    ///
    /// `DynmemStore::open` and `open_vector_store` take `Backend::from_env()`, which defaults to
    /// sqlite. These cases are written against the flat store — they unlink `dynmem/chunks.jsonl`
    /// to break a write, and the sqlite arm may not even have that file (`open_vector_store_with`
    /// removes it once the index is verified) while its writes go to `index.sqlite` as `UPDATE`s.
    /// Read through the environment, the premise was a process-global the fixtures did not own, so
    /// a run that set `JACK_DYNMEM_STORE` flipped them; `a_failed_batch_prints_its_cause_and_exits_one`
    /// came back exit 0 where 1 was expected for exactly that reason (#343).
    const PINNED: jack_dynmem::sqlite::Backend = jack_dynmem::sqlite::Backend::Jsonl;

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

    /// The body one reply's `data` array carries: one unit vector per input.
    ///
    /// The same shape [`Counting`] answers with, factored out so a test transport can serve it
    /// without depending on row ORDER inside a batch — only the count is honoured.
    fn data_body(inputs: usize) -> Vec<u8> {
        let data: Vec<serde_json::Value> = (0..inputs)
            .map(|_| serde_json::json!({ "embedding": [1.0, 0.0, 0.0, 0.0] }))
            .collect();
        serde_json::json!({ "data": data }).to_string().into_bytes()
    }

    /// A 200 reply over `inputs` unit vectors.
    fn ok(inputs: usize) -> Result<jack_core::lesson_embed::Reply, String> {
        Ok(jack_core::lesson_embed::Reply {
            status: 200,
            body: data_body(inputs),
        })
    }

    /// Drive a transport in place of [`stub_dense`]: the store still gets the scratch tier
    /// shape, only the transport is the test's own.
    fn serve(
        transport: Arc<dyn jack_core::lesson_embed::EmbedTransport + Send + Sync>,
    ) -> Arc<jack_core::transcript_dense::TranscriptDense> {
        Arc::new(jack_core::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            transport,
        ))
    }

    /// A transport that fails whenever its batch CONTAINS `poison`'s text.
    ///
    /// Failing while it is anywhere in the batch is what forces the halving: every wider batch keeps
    /// failing, the rows ahead of the poison land once they are split off, and the poison is only
    /// ever handed over alone — at which point jack-core steps the cursor past it (#810). A
    /// transport that failed only on the one-row batch would let the first wide batch succeed and
    /// never exercise the halving at all.
    struct Poisons {
        /// The poisoned row's text.
        poison: String,
    }

    impl Poisons {
        fn new(poison: &str) -> Self {
            Self {
                poison: poison.to_string(),
            }
        }
    }

    impl jack_core::lesson_embed::EmbedTransport for Poisons {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(&'static str, String)],
            body: &[u8],
            _timeout: std::time::Duration,
        ) -> Result<jack_core::lesson_embed::Reply, String> {
            let request: serde_json::Value =
                serde_json::from_slice(body).map_err(|err| err.to_string())?;
            let inputs: Vec<&str> = request["input"]
                .as_array()
                .map(|items| items.iter().filter_map(|item| item.as_str()).collect())
                .unwrap_or_default();
            if inputs.contains(&self.poison.as_str()) {
                return Err("the endpoint answered 500 on this row".to_string());
            }
            ok(inputs.len())
        }
    }

    fn stub_dense(counter: &Arc<Counting>) -> Arc<jack_core::transcript_dense::TranscriptDense> {
        Arc::new(jack_core::transcript_dense::TranscriptDense::new(
            jack_dynmem::embed::EmbedConfig {
                url: "http://embed.test/v1/embeddings".into(),
                model: "m".into(),
                api_key: None,
                max_tokens: None,
            },
            Arc::clone(counter) as Arc<dyn jack_core::lesson_embed::EmbedTransport + Send + Sync>,
        ))
    }

    /// A scratch config home with a store of `rows` sparse chunks, and the store opened over it
    /// with a stub tier. Never the network, never the process environment — and never the
    /// environment's STORE BACKEND either; see [`PINNED`].
    fn seeded(
        tag: &str,
        rows: usize,
        counter: &Arc<Counting>,
    ) -> (std::path::PathBuf, DynmemStore) {
        let home =
            std::env::temp_dir().join(format!("jack-transcript-801-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("scratch home");
        let mut raw = open_vector_store_with(home.join("dynmem"), PINNED);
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
        let store = DynmemStore::open_with(&home, PINNED).with_dense(stub_dense(counter));
        (home, store)
    }

    /// Like [`seeded`], but each row gets its own text, and no tier is attached.
    ///
    /// Distinct texts are what let a transport fail on ONE row; `seeded` gives every row the same
    /// text, which no per-row transport could tell apart. The caller attaches the tier with
    /// [`store_over`], because the transport has to exist before the store does.
    fn seeded_texts(tag: &str, texts: &[String]) -> std::path::PathBuf {
        let home =
            std::env::temp_dir().join(format!("jack-transcript-801-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("scratch home");
        let mut raw = open_vector_store_with(home.join("dynmem"), PINNED);
        for (i, text) in texts.iter().enumerate() {
            add_chunk(
                &mut raw,
                Chunk::new(format!("c{i}"), text.clone(), Vec::new(), None, None, None),
            )
            .expect("seed row");
        }
        drop(raw);
        home
    }

    /// The store over a home seeded by [`seeded_texts`], with `dense` attached.
    fn store_over(
        home: &std::path::Path,
        dense: Arc<jack_core::transcript_dense::TranscriptDense>,
    ) -> DynmemStore {
        DynmemStore::open_with(home, PINNED).with_dense(dense)
    }

    /// `rows` distinguishable texts.
    fn texts(rows: usize) -> Vec<String> {
        (0..rows)
            .map(|i| format!("chunk {i}, long enough to be embedded"))
            .collect()
    }

    fn options(rate: f64, limit: Option<usize>) -> super::Options {
        super::Options {
            rate,
            limit,
            from: None,
        }
    }

    /// The same, rewinding to `row` first (#811).
    fn options_from(rate: f64, from: usize) -> super::Options {
        super::Options {
            rate,
            limit: None,
            from: Some(from),
        }
    }

    fn quiet() -> std::io::Sink {
        std::io::sink()
    }

    /// Arm the two knobs `backfill_cmd` refuses without, and point the config home at `home`.
    ///
    /// Only [`super::backfill_cmd`] (not [`super::backfill`]) reads the process environment. The
    /// exit-code tests drive [`super::run_with`] instead, precisely so they are independent of it —
    /// but a test that ever reaches the command must arm the tier and the embedder first.
    #[allow(dead_code)]
    fn arm(home: &std::path::Path) {
        // SAFETY: test setup; `set_var` is `unsafe` from the 2024 edition on.
        unsafe {
            std::env::set_var("JACK_TRANSCRIPT_DENSE", "1");
            std::env::set_var("JACK_EMBED_URL", "http://embed.test/v1/embeddings");
            std::env::set_var("JACK_EMBED_MODEL", "m");
            std::env::set_var("JACK_CONFIG_DIR", home);
        }
    }

    fn cursor(store: &DynmemStore) -> usize {
        store.backfill_cursor()
    }

    /// #811: a row a previous run had to skip is re-covered by a later `--from`, and the rows that
    /// already carry a vector cost no request.
    ///
    /// Without the rewind the cursor never returns to a skipped row, so those rows would stay sparse
    /// forever even once they are embeddable. The second run here succeeds on the row because the
    /// fix is what makes it embeddable — modelled by swapping the failing transport for a working one.
    #[test]
    fn a_rewind_re_covers_a_skipped_row_without_re_embedding_the_rest() {
        let mut rows = texts(5);
        rows[2] = "the once-unembeddable chunk".to_string();
        let home = seeded_texts("rewind", &rows);

        // First run: the row fails even alone, so it is skipped and the cursor walks past it.
        {
            let store = store_over(&home, serve(Arc::new(Poisons::new(&rows[2])) as Arc<_>));
            let mut out = Vec::new();
            let summary = super::backfill(&store, &options(1000.0, None), &mut out)
                .expect("a skip is progress");
            assert_eq!(summary.poisoned, 1);
            assert_eq!(store.backfill_progress().vectors, 4, "row 2 stayed sparse");
            assert_eq!(cursor(&store), 5, "the cursor is past the whole store");
        }

        // Second run over the SAME store: it now works, and the rewind is what reaches the row.
        let counter = Arc::new(Counting::default());
        let store = store_over(&home, stub_dense(&counter));
        let mut out = Vec::new();
        let summary = super::backfill(&store, &options_from(1000.0, 0), &mut out)
            .expect("the retry succeeds");
        let printed = String::from_utf8_lossy(&out);

        assert_eq!(summary.covered, 1, "exactly the one sparse row is covered");
        assert_eq!(summary.poisoned, 0, "nothing fails this time");
        assert_eq!(
            store.backfill_progress().vectors,
            5,
            "every row is now dense, the skipped one included"
        );
        assert!(
            printed.contains("cursor rewound to row 0"),
            "the rewind is announced: {printed:?}"
        );
        assert_eq!(
            counter.0.load(Ordering::Relaxed),
            1,
            "the four already-dense rows were passed over, not re-embedded"
        );
    }

    /// The rewind only ever moves BACK: a forward `--from` must not skip the rows before it.
    #[test]
    fn a_rewind_past_the_cursor_still_reaches_the_earlier_row() {
        let road = texts(4);
        let home = seeded_texts("rewind-back", &road);
        let counter = Arc::new(Counting::default());
        let store = store_over(&home, stub_dense(&counter));

        // Drain it so the cursor genuinely sits ahead of both rewinds.
        let mut out = Vec::new();
        super::backfill(&store, &options(1000.0, None), &mut out).expect("the drain succeeds");
        assert_eq!(cursor(&store), 4);

        store.rewind_backfill(2);
        assert_eq!(cursor(&store), 2);
        store.rewind_backfill(0);
        assert_eq!(cursor(&store), 0, "an earlier row wins over a later one");
        // And a forward value is ignored rather than skipping rows.
        store.rewind_backfill(3);
        assert_eq!(cursor(&store), 0);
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

    /// A failed batch prints the CAUSE, not just "the embedder failed" (#810, defect 2).
    ///
    /// Induced with a real write failure — the store file is moved out and a directory stood in its
    /// place, so every `set_vector` gets `EISDIR` — rather than a bad status. Since #810 a failing
    /// ENDPOINT halves down to a single row and comes back `Poisoned` (a skip, exit 0), so `Failed`
    /// and exit 1 are only reachable when a batch cannot be LANDED. The text carries a quote so the
    /// row stays readable resident and only the write fails.
    #[test]
    fn a_failed_batch_prints_its_cause_and_exits_one() {
        let counter = counting();
        let rows = vec![
            "a \"chunk\" long enough to be a real row".to_string(),
            "another \"chunk\" long enough too".to_string(),
        ];
        let home = seeded_texts("failed", &rows);
        let store = store_over(&home, stub_dense(&counter));
        let file = home.join("dynmem/chunks.jsonl");
        let _saved = std::fs::read(&file).expect("read the store file");
        std::fs::remove_file(&file).expect("unlink the store file");
        std::fs::create_dir(&file).expect("stand a directory in its place");

        // Exit FIRST: the write failure is one-way in this scratch store, and the exit path is the
        // half of the requirement a message assertion alone would miss.
        assert_eq!(
            super::run_with(&store, &options(1000.0, None), &mut quiet()),
            ExitCode::from(1),
        );

        let Err(message) = super::backfill(&store, &options(1000.0, None), &mut quiet()) else {
            panic!("a failed write is a failure, not a succession of poisons");
        };
        println!("{message}");
        assert!(
            message.contains("could not be written"),
            "the cause must reach the operator, not be replaced by prose: {message:?}"
        );
        assert!(
            !message.contains("the embedder failed"),
            "the old bare wording must be gone: {message:?}"
        );
        assert!(
            message.contains("cursor unmoved at row 0"),
            "the resume point must stay on the line: {message:?}"
        );
        assert!(
            message.contains("row(s) covered before the failure"),
            "the rows covered so far must stay on the line: {message:?}"
        );
    }

    /// A row that fails even ALONE is skipped AND counted, and the run continues past it (#810,
    /// defect 3: one row blocked 1 643 behind it forever).
    ///
    /// The batch walk is: 5 rows fails, halves to 2 and lands the two rows ahead; the next batch
    /// [poison, …] halves to the poison alone, which fails and is stepped over; the rows behind it
    /// then land in the same run. Without the skip the cursor would stop at row 2 forever.
    #[test]
    fn a_poisoned_row_is_skipped_counted_and_the_run_continues() {
        let mut rows = texts(5);
        // The poisoned one sits in the middle; the rows behind it are what used to wedge.
        rows[2] = "the poisoned chunk".to_string();
        let transport = Poisons::new(&rows[2]);
        let home = seeded_texts("poison", &rows);
        let store = store_over(&home, serve(Arc::new(transport) as Arc<_>));

        let mut out = Vec::new();
        let summary = super::backfill(&store, &options(1000.0, None), &mut out)
            .expect("a poisoned row is progress, not a stop");
        let printed = String::from_utf8_lossy(&out);
        println!("{printed}");

        assert_eq!(summary.poisoned, 1, "exactly the one bad row is skipped");
        assert_eq!(summary.covered, 4, "every other row is covered");
        assert_eq!(cursor(&store), 5, "the drain reaches the end of the store");
        assert_eq!(
            store.backfill_progress().vectors,
            4,
            "only the poisoned row is still sparse"
        );
        assert!(
            printed.contains("row at cursor 2 skipped as poisoned"),
            "the note names the row at the cursor it sat at, so it can be found again: {printed:?}"
        );
        assert!(
            printed.contains("cause: the endpoint answered 500 on this row"),
            "the skip carries the cause too: {printed:?}"
        );
        // The rows BEHIND the poison were covered after it: the wedge is what this asserts past.
        assert!(
            printed.contains("4/5 row(s) covered"),
            "the drain continued past the poisoned row: {printed:?}"
        );
    }

    /// A drain that skipped a row still exits 0, and the skip is on the final line, not buried.
    #[test]
    fn a_summary_with_a_skip_is_a_success_that_names_the_skip() {
        let mut rows = texts(4);
        rows[1] = "the poisoned chunk".to_string();
        let transport = Poisons::new(&rows[1]);
        let home = seeded_texts("poison-exit", &rows);
        let store = store_over(&home, serve(Arc::new(transport) as Arc<_>));

        let mut out = Vec::new();
        assert_eq!(
            super::run_with(&store, &options(1000.0, None), &mut out),
            ExitCode::SUCCESS,
            "a drain that covered everything else is a success, skips included"
        );
        let finished = String::from_utf8_lossy(&out);
        println!("{finished}");
        assert!(
            finished.contains("1 row(s) skipped as poisoned"),
            "the final line counts the skip rather than burying it: {finished:?}"
        );
        assert!(
            finished.contains("done — 3 row(s) covered this run"),
            "the covered total is still stated plainly: {finished:?}"
        );
    }
}
