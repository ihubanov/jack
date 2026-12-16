//! # The dynmem debug sink (#225) — a diagnostic channel the TUI cannot swallow.
//!
//! In an interactive session the TUI owns the terminal, so a diagnostic written to stdout or
//! stderr is either swallowed or painted into the alternate screen. An env-gated debug channel was a
//! **silent no-op in every interactive session** for exactly this reason, and a whole
//! wrong conclusion ("stderr was silent, therefore no folds happened") was drawn from it. Jack has
//! the same hazard — a ratatui TUI owning the terminal — so the fix is the same: **the sink is a
//! file from the start.** When a debug-file path is set, every line is appended to it through the
//! sink's own handle and the (owned, and possibly patched) stdout/stderr streams are never touched.
//!
//! ## One gate, and it is the file (#225)
//!
//! gating pin **count** and pin **text** on two different flags let a session
//! log counts while the contents stayed dark — making a diluted, stale pin set look identical
//! to a healthy one. Here there is **one** gate: a sink exists iff a non-empty debug-file path
//! resolves. The master switch (`JACK_DYN_MEM_DEBUG`) is accepted for compatibility but is
//! **inert without a file** — see [`sink_from`]. Nothing is ever written to stdout/stderr.
//!
//! ## Fail-open, by construction
//!
//! Diagnostics never affect the turn. [`emit`] ignores every I/O error (an unwritable path, a
//! missing parent directory, a full disk) and returns `()`. A caller that never resolves a sink
//! ([`emit`] with `None`) does no I/O at all.
//!
//! ## Line shapes
//!
//! The record shapes are part of the contract, so a Jack debug file reads the same way every time:
//!
//! * `[thread] sid=<sid> tid=<tid> <msg>` — every thread-tier line starts `[thread] ` and carries
//!   the session id (#225 note), with Jack's **thread id** beside it (#220).
//! * `recalled: total=N pins=M done=D inject=I qexpand=K sid=<sid> tid=<tid>` (under the fold tag).
//! * `sufficiency: p=0.NN recalled=N sid=<sid> tid=<tid>` (or `p=null` when the judge is
//!   unreachable).
//! * `FOLD #<n>: sid=<sid> tid=<tid> older=<o> tail=<t> recalled=<r> cap=<c>`.
//! * `[store] unnamespaced_rows=N` — emitted once when a store opens and it holds rows written
//!   before the vector-namespace field existed (#227). Those rows are wildcards in every model's
//!   query and are never backfilled; the line makes their presence reported, not inferred.
//!
//! `sid`/`tid` are passed in by the caller: the sink carries no session state.
//!
//! ## The sequence number (#504)
//!
//! Every record [`emit`] writes ends with a **trailing** `seq=<n>` field — per sink file, 1-based,
//! monotonic, restarting with the process. It is appended HERE, in `emit`, the single place every
//! dynmem line passes through, so no call site can double-prefix it. It is trailing rather than
//! leading because the shapes above are read positionally (`starts_with("[thread]")` in
//! `crates/jack-cli/tests/tui_pty.rs`, and this file's own `starts_with` contract test).
//!
//! What it shows: a dropped line leaves a GAP, a reordering runs backwards, a spliced line repeats
//! or skips. What it does NOT show: it is not a MAC or a hash chain, so a rewrite that regenerates
//! every number consistently is invisible to it.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use jack_config::{env_first_set, DYN_MEM_DEBUG_FILE_KEYS};

/// The tag every fold/recall diagnostic carries — Jack's own name for the tier it instruments.
pub const TAG: &str = "dynmem";

/// Is `value` an explicit truthy value — the set `{1,true,yes,on}` (case-insensitive, trimmed)?
/// `None`, an empty string, and anything else are `false`.
#[must_use]
pub fn truthy(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// Resolve the debug sink through a caller-supplied key getter — the pure, testable core of
/// [`sink`] (same shape as [`jack_config::first_set`]).
///
/// A sink exists **iff a non-empty debug-file path resolves**. An empty value is treated as unset,
/// and the master switch alone yields `None`: the sink is a file or nothing, never stdout/stderr.
#[must_use]
pub fn sink_from(get: impl Fn(&[&str]) -> Option<String>) -> Option<PathBuf> {
    let file = get(DYN_MEM_DEBUG_FILE_KEYS)?;
    if file.is_empty() {
        return None;
    }
    Some(PathBuf::from(file))
}

/// Resolve the debug sink from the process environment, or `None` when debug is off.
#[must_use]
pub fn sink() -> Option<PathBuf> {
    sink_from(env_first_set)
}

/// Per-target-path line counters (#504), the dynmem half of the write-guard pair.
///
/// The debug file is the evidence a session is graded on, and the same session can rewrite it
/// (`crates/jack-tools/src/debug_sink.rs` refuses the obvious routes; this is the after-the-fact
/// half). A monotonic per-line sequence number makes an edit **visible in the file itself**: a
/// rewrite that drops lines leaves a gap, a reordering shows out-of-order, and a spliced line
/// repeats a number.
///
/// Keyed by PATH so two sinks in one process each count from 1, and per PROCESS like the pid-keyed
/// session log. A poisoned lock is RECOVERED, never unwrapped: `emit` is fail-open by contract, and
/// a panic here would break the one channel that must never affect the turn.
fn next_sequence(path: &Path) -> u64 {
    static COUNTS: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    let counts = COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
    // Held ONLY across the increment, never across the write.
    let mut guard = counts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let seen = guard.entry(path.to_path_buf()).or_insert(0);
    *seen += 1;
    *seen
}

/// Append one line to `sink`, **fail-open**: every I/O error is swallowed and `()` returned, so a
/// diagnostic can never affect the turn. A `None` sink (debug off) does no I/O at all.
///
/// The file is opened `create + append` — its own handle, never the process's stdout/stderr — which
/// is the TUI-immune property: the TUI's terminal is untouched.
///
/// **#504: `emit` is the SINGLE stamping point.** Every dynmem sink line goes through here, and the
/// callers (`thread_judge`, `judge_child`, …) hand in whole pre-formatted lines — so the sequence
/// number is added HERE, once, and no call site can double-prefix it. The stamp is a **trailing**
/// `seq=<n>` field (see [`stamped`]), which leaves the existing `[thread] `/`[dynmem] ` prefixes
/// exactly where they were — their shapes are pinned by `line_shapes_match_the_contract`, and
/// `starts_with("[thread]")` selectors in other tests keep matching.
///
/// The number is taken only once the file opens: a write that fails takes none, so an unrelated
/// ENOSPC cannot be mistaken later for a hole punched in the record.
pub fn emit(sink: Option<&Path>, line: &str) {
    let Some(path) = sink else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let seq = next_sequence(path);
        let _ = file.write_all(stamped(line, seq).as_bytes());
    }
}

/// Stamp one whole line with its #504 sequence number: `<caller line> seq=<n>\n`.
///
/// **TRAILING, not leading, on purpose.** The dynmem line prefixes are contracts other code reads
/// positionally: `crates/jack-dynmem/src/thread.rs` asserts a sink file starts with
/// `[thread] sid=… tid=… `, and `crates/jack-cli/tests/tui_pty.rs::thread_lines` selects the tier's
/// records out of a mixed sink with `starts_with("[thread]")`. A leading token would make that
/// selector match nothing and read as "the tier never judged a turn". The number goes after the
/// caller's record instead, where it is still a fixed column — the line's LAST field — for anyone
/// scanning for a hole.
///
/// A caller line without a trailing newline (`vector.rs`'s `[store] …`) gets one, so the file stays
/// one record per line instead of the next write being glued onto its tail.
fn stamped(line: &str, seq: u64) -> String {
    format!("{} seq={seq}\n", line.strip_suffix('\n').unwrap_or(line))
}

/// A thread-tier diagnostic line: `[thread] sid=<sid> tid=<tid> <msg>` (with a trailing newline).
///
/// The `[thread] sid=` prefix is the #225 contract; `tid` is Jack's thread id beside it (#220).
#[must_use]
pub fn thread_line(sid: &str, tid: &str, msg: &str) -> String {
    format!("[thread] sid={sid} tid={tid} {msg}\n")
}

/// The fold-tag prefix for a line: `[<TAG>] <body>\n`.
fn tagged(body: &str) -> String {
    format!("[{TAG}] {body}\n")
}

/// The per-fold recall record: which tiers contributed and how much, so a fold that recalled
/// nothing is legible as a recall MISS rather than an invisible no-op.
///
/// #270: `hits` is the raw store answer before pins/standing are merged in, `backend` names the
/// store that answered (`jsonl` or `sqlite`) and `ms` is the recall's own elapsed time — so a store
/// A/B is readable from this one bounded line instead of needing a proxy measurement.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn recalled_line(
    sid: &str,
    tid: &str,
    total: usize,
    hits: usize,
    backend: &str,
    ms: u128,
    pins: usize,
    done: usize,
    inject: usize,
    qexpand: usize,
) -> String {
    tagged(&format!(
        "recalled: total={total} hits={hits} backend={backend} ms={ms} pins={pins} done={done} \
         inject={inject} qexpand={qexpand} sid={sid} tid={tid}"
    ))
}

/// The sufficiency record (#225 part 2): `p` is the judge's yes-probability that the recalled
/// context was enough to address the cue, or `None` when the judge was unreachable (`p=null`, the
/// fail-open case — never silently a `0.0`).
#[must_use]
pub fn sufficiency_line(sid: &str, tid: &str, p: Option<f64>, recalled: usize) -> String {
    let p = match p {
        Some(v) => format!("{v:.2}"),
        None => "null".to_string(),
    };
    tagged(&format!(
        "sufficiency: p={p} recalled={recalled} sid={sid} tid={tid}"
    ))
}

/// The fold record: index `n` (1-based), how the history split, and how many memories were
/// recalled to replace the folded middle. `tail_tokens` is the kept tail measured with the fold's
/// own ruler (#434), so the record shows the tail sitting **near** `cap` instead of at a fixed
/// 16-17 messages — the acceptance evidence is read from this line.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn fold_line(
    sid: &str,
    tid: &str,
    n: usize,
    older: usize,
    tail: usize,
    tail_tokens: usize,
    recalled: usize,
    cap: usize,
) -> String {
    tagged(&format!(
        "FOLD #{n}: sid={sid} tid={tid} older={older} tail={tail} tail_tokens={tail_tokens} \
         recalled={recalled} cap={cap}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// A unique scratch dir under the system temp dir (no `tempfile` dep), mirroring the other
    /// dynmem tests.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-dynmem-debug-{name}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn truthy_matches_the_expected_set() {
        for v in ["1", "true", "TRUE", "yes", " Yes ", "on", "ON"] {
            assert!(truthy(Some(v)), "{v:?} is truthy");
        }
        for v in ["0", "false", "no", "off", "", "x", "2"] {
            assert!(!truthy(Some(v)), "{v:?} is not truthy");
        }
        assert!(!truthy(None));
    }

    #[test]
    fn a_sink_exists_iff_a_nonempty_file_resolves() {
        // file set -> Some(path)
        let got = sink_from(|_| Some("/tmp/x.log".into()));
        assert_eq!(got.as_deref(), Some(Path::new("/tmp/x.log")));
        // empty file value is treated as unset -> no sink
        assert!(sink_from(|_| Some(String::new())).is_none());
        // nothing set -> no sink
        assert!(sink_from(|_| None).is_none());
        // the master switch alone is inert: only the FILE key is consulted
        let only_master = |keys: &[&str]| {
            (keys == DYN_MEM_DEBUG_FILE_KEYS).then(String::new) // the file key resolves to empty
        };
        assert!(
            sink_from(only_master).is_none(),
            "the master switch without a file must not create a sink"
        );
    }

    #[test]
    fn absent_sink_does_no_io_and_never_panics() {
        // No sink -> no file to read, no panic.
        emit(None, "whatever\n");
    }

    #[test]
    fn emit_appends_and_creates_the_file() {
        let dir = scratch("append");
        let path = dir.join("d.log");
        emit(Some(&path), &thread_line("s1", "t1", "pinned: +\"do X\""));
        emit(Some(&path), &fold_line("s1", "t1", 1, 4, 16, 5_000, 3, 8));
        let body = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2, "append, not truncate: {body:?}");
        // #504: `emit` appends ` seq=<n>`; the caller's own line is untouched in front of it.
        assert_eq!(lines[0], "[thread] sid=s1 tid=t1 pinned: +\"do X\" seq=1");
        assert_eq!(
            lines[1],
            "[dynmem] FOLD #1: sid=s1 tid=t1 older=4 tail=16 \
             tail_tokens=5000 recalled=3 cap=8 seq=2"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- #504: the per-line sequence number ------------------------------------------------

    /// The `seq=` field of every line in `body`, in file order.
    fn seq_column(body: &str) -> Vec<u64> {
        body.lines()
            .map(|l| {
                l.rsplit_once("seq=")
                    .unwrap_or_else(|| panic!("no seq= field on line {l:?}"))
                    .1
                    .trim()
                    .parse()
                    .unwrap_or_else(|e| panic!("bad seq field on line {l:?}: {e}"))
            })
            .collect()
    }

    #[test]
    fn every_line_carries_a_monotonic_sequence_number() {
        let dir = scratch("seq");
        let path = dir.join("d.log");
        for i in 0..3 {
            emit(Some(&path), &thread_line("s1", "t1", &format!("line {i}")));
        }
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            seq_column(&body),
            [1, 2, 3],
            "1-based and ascending: {body:?}"
        );
        // The caller's shape is intact in front of the stamp.
        assert!(body
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("[thread] sid=s1 tid=t1 line 1"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn two_sinks_count_independently() {
        // A second file starts again at 1 — a global counter would make a healthy file look full
        // of holes the moment two sinks shared a process.
        let dir = scratch("two-sinks");
        let a = dir.join("a.log");
        let b = dir.join("b.log");
        emit(Some(&a), "first\n");
        emit(Some(&a), "second\n");
        emit(Some(&b), "only\n");
        let first_b = std::fs::read_to_string(&b).unwrap();
        assert_eq!(first_b, "only seq=1\n", "b starts at 1: {first_b:?}");
        let body_a = std::fs::read_to_string(&a).unwrap();
        assert_eq!(
            body_a, "first seq=1\nsecond seq=2\n",
            "a keeps its own count: {body_a:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_caller_line_without_a_newline_is_still_one_record_per_line() {
        // `vector.rs` emits `[store] unnamespaced_rows=N` with NO trailing newline; the stamp must
        // not glue two records together.
        let dir = scratch("no-newline");
        let path = dir.join("d.log");
        emit(Some(&path), "[store] unnamespaced_rows=1");
        emit(Some(&path), &thread_line("s1", "t1", "after"));
        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(body.lines().count(), 2, "two records: {body:?}");
        assert_eq!(seq_column(&body), [1, 2]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_none_sink_takes_no_number_and_does_no_io() {
        // Fail-open, and the counter must not advance for a line that was never written.
        let dir = scratch("none-sink");
        let path = dir.join("d.log");
        emit(None, "never written\n");
        emit(None, "never written either\n");
        assert!(!path.exists(), "a None sink must not create the file");
        // The first REAL write to this path is therefore still number 1.
        emit(Some(&path), "real\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "real seq=1\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_rewritten_record_shows_its_hole() {
        // THE POINT OF #504's SEQUENCE FIELD: truncate the tail and splice a later line in, and the
        // gap is visible in the file itself with no external state.
        let dir = scratch("tamper");
        let path = dir.join("d.log");
        for i in 0..3 {
            emit(Some(&path), &thread_line("s1", "t1", &format!("line {i}")));
        }
        // A session TRUNCATES the file to its first two lines, then appends a fabricated line
        // claiming to be number 5 — the shape of a casually cleaned log.
        let body = std::fs::read_to_string(&path).unwrap();
        let kept: Vec<&str> = body.lines().take(2).collect();
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n[thread] sid=s1 tid=t1 line 2 seq=5\n",
                kept[0], kept[1]
            ),
        )
        .unwrap();

        let edited = std::fs::read_to_string(&path).unwrap();
        let numbers = seq_column(&edited);
        assert_eq!(numbers, [1, 2, 5], "the gap is visible: {edited:?}");
        assert!(
            !numbers.windows(2).all(|w| w[1] == w[0] + 1),
            "a contiguous record is the only one that reads as intact — this one must read broken"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn emit_fails_open_on_an_unwritable_path() {
        let dir = scratch("badparent");
        let path = dir.join("no-such-subdir").join("d.log");
        // must NOT panic and must NOT create anything — a diagnostic never affects the turn
        emit(Some(&path), "boom\n");
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn line_shapes_match_the_contract() {
        assert_eq!(
            thread_line("s1", "t1", "cursor: set active=\"build the table\""),
            "[thread] sid=s1 tid=t1 cursor: set active=\"build the table\"\n"
        );
        assert_eq!(
            recalled_line("s1", "t1", 4, 9, "sqlite", 12, 3, 1, 2, 1),
            "[dynmem] recalled: total=4 hits=9 backend=sqlite ms=12 pins=3 done=1 inject=2 \
             qexpand=1 sid=s1 tid=t1\n"
        );
        assert_eq!(
            sufficiency_line("s1", "t1", Some(0.8333), 4),
            "[dynmem] sufficiency: p=0.83 recalled=4 sid=s1 tid=t1\n"
        );
        assert_eq!(
            sufficiency_line("s1", "t1", None, 0),
            "[dynmem] sufficiency: p=null recalled=0 sid=s1 tid=t1\n"
        );
        assert_eq!(
            fold_line("s1", "t1", 2, 4, 16, 5_000, 3, 8),
            "[dynmem] FOLD #2: sid=s1 tid=t1 older=4 tail=16 tail_tokens=5000 recalled=3 \
             cap=8\n"
        );
    }

    #[test]
    fn thread_lines_start_with_the_thread_prefix() {
        // The #225 contract: EVERY thread-tier line starts `[thread] sid=<sid> `.
        let l = thread_line("abc", "xyz", "pinned: +\"q\"");
        assert!(l.starts_with("[thread] sid=abc "));
    }
}
