//! #298: the watch record, driven through the REAL arm path.
//!
//! `watches_record`'s unit tests already pin the file format; what they cannot pin is that anybody
//! writes it. This file arms a `Monitor` through the tool and reads the file **before any exit path
//! runs** — so moving the append to exit-only (the regression the issue exists for: a `SIGKILL` or
//! an OOM kill runs no exit hook at all) fails here instead of silently losing a resumed session's
//! watches.
//!
//! Serialised by [`GATE`]: the installed log is one process-global slot (that is what lets two
//! tools deep inside the crate write without a handle on every `ToolContext`), and rows that each
//! install their own would otherwise race on it. Every row is `multi_thread` so the tool's own
//! sampler thread keeps running while a row blocks waiting for it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_tools::watches_record::{
    carried_records, interrupt_all, WatchLog, EXITED, INTERRUPTED_BY_EXIT,
};
use jack_tools::{MonitorEvent, MonitorSink, MonitorTool, Outcome, Tool, ToolContext};
use tokio::sync::{Mutex, MutexGuard};

/// A TOKIO mutex, not a std one, and held with `.await`: the guarded section is an async body that
/// keeps the guard across awaits (arming, then waiting for a sampler thread), where a std
/// `MutexGuard` is `!Send`.
static GATE: Mutex<()> = Mutex::const_new(());

async fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().await
}

/// A sink with no registry: the tool then has no live set to dedupe against, which is what this
/// file wants — it is asserting the record, not the duplicate policy.
struct Dir(PathBuf);

impl MonitorSink for Dir {
    fn output_dir(&self) -> PathBuf {
        self.0.clone()
    }

    fn event(&self, _event: MonitorEvent) {}
}

fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        workspace_root: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        call_id: "watches-record".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: None,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    }
}

/// Point the process at a fresh log under `home` and hand back its path.
fn install(home: &Path, tag: &str) -> PathBuf {
    let path = home.join(format!("{tag}.watches.ndjson"));
    jack_tools::watches_record::install(Arc::new(WatchLog::new(&path)));
    path
}

/// The lines on the file, parsed. Empty when it does not exist yet.
fn lines(path: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The tool under test. The binding matters: dropping the tool SIGKILLs every group it armed, so a
/// row that needs a watch to still be running must hold it.
fn tool(dir: &Path) -> MonitorTool {
    MonitorTool::new(Arc::new(Dir(dir.to_path_buf())))
        .with_sample_interval(Duration::from_millis(20))
        .with_confinement(false)
}

/// Block until `done` answers true, then return.
fn wait_for(mut done: impl FnMut() -> bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn end_reason(record: &serde_json::Value) -> Option<&str> {
    record.get("end_reason").and_then(|value| value.as_str())
}

/// The arm-time append: one line, every contract key, and a `read_only` that is the fence's answer
/// and not a literal.
///
/// The file is read here WITHOUT any exit or `interrupt_all` call in between — that is the whole
/// assertion. A record written only on the way out would leave this empty.
#[tokio::test(flavor = "multi_thread")]
async fn arming_a_monitor_writes_one_line_with_every_key_before_any_exit() {
    let _held = gate().await;
    let dir = jack_tools::scratch::ScratchDir::scratch("jack-298-arm");
    let log = install(dir.path(), "s");

    let writing = tool(dir.path());
    let out = writing
        .call(
            serde_json::json!({
                "command": "touch marker.txt",
                "description": "write a marker",
                "purpose": "know the writer ran",
                "timeoutSeconds": 600,
            }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");

    let armed = lines(&log);
    assert_eq!(armed.len(), 1, "one watch, one line: {armed:?}");
    let record = &armed[0];
    for key in [
        "id",
        "kind",
        "command",
        "description",
        "cwd",
        "started_at",
        "timeout",
        "purpose",
        "read_only",
        "ended_at",
        "end_reason",
    ] {
        assert!(record.get(key).is_some(), "missing contract key {key}");
    }
    assert_eq!(record["kind"], "monitor");
    assert_eq!(record["command"], "touch marker.txt");
    assert_eq!(record["description"], "write a marker");
    assert_eq!(record["purpose"], "know the writer ran");
    assert_eq!(record["timeout"], 600);
    assert_eq!(record["cwd"], dir.path().to_string_lossy().as_ref());
    assert_eq!(
        record["read_only"], false,
        "`touch` is not in the read-only fence's allowlist"
    );
    assert_eq!(record["ended_at"], serde_json::Value::Null);
    assert_eq!(record["end_reason"], serde_json::Value::Null);
    assert!(
        record["started_at"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')),
        "started_at must be a stamped RFC3339 instant: {}",
        record["started_at"]
    );

    // The same fence as a repeated poll: `echo` IS a read, so it is the re-armable half.
    let reading = tool(dir.path());
    let out = reading
        .call(
            serde_json::json!({ "command": "echo hi", "description": "read a greeting" }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");
    let both = lines(&log);
    assert_eq!(both.len(), 2, "second watch, second line: {both:?}");
    assert_eq!(both[1]["read_only"], true);
    assert_eq!(
        both[1]["purpose"],
        serde_json::Value::Null,
        "an absent purpose is null, never invented"
    );
    assert_eq!(
        both[1]["timeout"], 1200,
        "the default is recorded, not None"
    );
    drop(writing);
    drop(reading);
}

/// A watch that ends by itself is stamped `exited` — so a resumed session can tell it from one the
/// exit took, which is the only distinction a re-arm decision acts on.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_that_ends_by_itself_is_stamped_exited() {
    let _held = gate().await;
    let dir = jack_tools::scratch::ScratchDir::scratch("jack-298-exited");
    let log = install(dir.path(), "s");

    let watcher = tool(dir.path());
    let out = watcher
        .call(
            serde_json::json!({ "command": "echo done", "description": "one shot" }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");

    wait_for(
        || {
            lines(&log)
                .first()
                .is_some_and(|r| end_reason(r) == Some(EXITED))
        },
        "the script to be stamped exited",
    );
    let record = &lines(&log)[0];
    assert!(
        record["ended_at"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z')),
        "an ended watch carries its instant: {}",
        record["ended_at"]
    );
    drop(watcher);
}

/// The exit finaliser leaves an ended line alone and stamps the live one `interrupted_by_exit`.
#[tokio::test(flavor = "multi_thread")]
async fn the_finaliser_stamps_only_the_still_live_watch() {
    let _held = gate().await;
    let dir = jack_tools::scratch::ScratchDir::scratch("jack-298-interrupt");
    let log = install(dir.path(), "s");

    // Ends at once, well before the finaliser.
    let done = tool(dir.path());
    let out = done
        .call(
            serde_json::json!({ "command": "echo done", "description": "one shot" }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");
    wait_for(
        || {
            lines(&log)
                .first()
                .is_some_and(|r| end_reason(r) == Some(EXITED))
        },
        "the one-shot to exit",
    );
    drop(done);

    // Never ends: `while :` prints nothing and outlives both assertions.
    let watcher = tool(dir.path());
    let out = watcher
        .call(
            serde_json::json!({ "command": "while :; do sleep 0.2; done", "description": "forever" }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");

    assert_eq!(interrupt_all(), 1, "one line was live");
    let all = lines(&log);
    assert_eq!(
        end_reason(&all[0]),
        Some(EXITED),
        "an ended line is not re-stamped"
    );
    assert_eq!(end_reason(&all[1]), Some(INTERRUPTED_BY_EXIT));
    assert!(all[1]["ended_at"].as_str().is_some());
    assert_eq!(interrupt_all(), 0, "a second finaliser marks nothing twice");
    drop(watcher);
}

/// The `SessionEnd` payload carries the records the store just produced, so a user hook can act on
/// them; a run with no store omits the key instead of inventing an empty array.
#[tokio::test(flavor = "multi_thread")]
async fn the_session_end_payload_carries_the_watches() {
    let _held = gate().await;
    let dir = jack_tools::scratch::ScratchDir::scratch("jack-298-payload");
    let log = install(dir.path(), "s");

    let watcher = tool(dir.path());
    let out = watcher
        .call(
            serde_json::json!({ "command": "while :; do sleep 0.2; done", "description": "forever" }),
            &ctx(dir.path()),
        )
        .await;
    assert!(matches!(out, Outcome::Ok { .. }), "arm failed: {out:?}");
    interrupt_all();

    let records = carried_records().expect("a session installed a log");
    assert_eq!(
        records.len(),
        1,
        "the interrupted watch is carried: {records:?}"
    );
    let payload =
        jack_hooks::session_end_payload("sid", "/tmp/t.jsonl", "/work", "other", Some(&records));
    assert_eq!(payload["watches"][0]["id"], records[0]["id"]);
    assert_eq!(payload["watches"][0]["end_reason"], INTERRUPTED_BY_EXIT);
    assert_eq!(
        payload["reason"], "other",
        "the captured keys are untouched"
    );

    // And the omitted case.
    let bare = jack_hooks::session_end_payload("sid", "/tmp/t.jsonl", "/work", "other", None);
    assert!(bare.get("watches").is_none());
    assert_eq!(lines(&log).len(), 1);
    drop(watcher);
}
