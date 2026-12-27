//! What a resumed session does with the watches its previous run was holding (#298).
//!
//! A session that dies — `SIGKILL`, an OOM kill, a crashed terminal — leaves its `Monitor` arms and
//! `Bash run_in_background` jobs behind. The script keeps running for a while, then is reaped; the
//! session that armed it is gone. The writer (`jack_tools::watches_record`) stamps every one of them
//! `interrupted_by_exit` on the way out, so the file is the one durable clue a resume has that work
//! was in flight, and it is the ONLY clue: the process's own registry died with the process.
//!
//! ## The split this module exists to enforce
//!
//! **The model judges, the code counts.** Deciding whether a two-hour-old `cargo build` is still
//! worth running is a judgement about intent, which is exactly what the model is for — a rule in
//! this file would have to guess at what the operator meant. So the code does only the mechanical
//! half: it lists every interrupted watch with enough context to judge it (command, cwd, purpose,
//! how long ago), re-arms the ones whose recorded `read_only` says re-running is free of side
//! effects, and closes the rest off. Everything the model needs to disagree with that is in the
//! block; nothing here decides relevance on the model's behalf.
//!
//! **A read-only watch is re-armed; anything else is proposed.** `grep`, `tail`, `curl` on a status
//! endpoint, `gh pr checks` — running those twice costs nothing and their whole point was a wake on
//! change. A build, a deploy, a `git push` is different: re-running it may duplicate the work or
//! push somebody else's commit again, so it is listed and left alone unless a human or the model
//! asks. The classification is the writer's recorded `read_only`, not a second opinion computed
//! here, so the two ends cannot disagree about whether a `grep` is a read.
//!
//! ## Only a resume, and only the same id
//!
//! The file is keyed by session id and lives beside that session's transcript, so a fresh session
//! inherits nothing by construction: it has no file of its own and reads no other id's. The
//! `interrupted_by_exit` filter is the second half of the same rule — a watch that reached `exited`
//! on its own already did its job and its answer is in the transcript, so offering it again would
//! be noise.
//!
//! ## Fail-open, always
//!
//! A resume must complete on a read-only home, a full disk and a dead board alike. Every write
//! here (the board mirror, the vitals record) is best-effort and silent on failure; the block and
//! the re-arm do not depend on any of them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use jack_provider::{ContentBlock, Message, Origin, Role};
use jack_tools::watches_record::{
    WatchLog, WatchRecord, EXITED, KIND_BACKGROUND_SHELL, KIND_MONITOR,
};
// `Tool` by name rather than `Tool as _`: the trait is the element type of the `Arc<dyn Tool>` both
// re-arm arms below return, so an anonymous import could not spell it.
use jack_tools::{BackgroundShells, MonitorSink, MonitorTool, Tool, ToolContext};

/// How much of a watch's log is carried into the block. Enough to see what the script was saying
/// when the session died, short enough that a chatty `curl --verbose` cannot flood the turn.
const TAIL_LINES: usize = 20;
/// Character cap on the whole tail, past the line cap.
const TAIL_CHARS: usize = 1_200;

/// Where the last restore's counts are written for the vitals row.
///
/// A file rather than process state so a standalone `jack vitals` can read it: the health check is
/// run from a separate process, where a session-local cell would be invisible. The last resume
/// wins, because the row describes the resume an operator just did.
#[must_use]
pub fn vitals_path(config_home: &Path) -> PathBuf {
    config_home.join("watches-restore.json")
}

/// Every watch the previous run of this session left unfinished, in write order.
///
/// A missing or unreadable file is an empty list, never an error: the ordinary resumed session has
/// no file at all, and one malformed line must not cost the rest of the set.
#[must_use]
pub fn carried(config_home: &Path, cwd: &Path, session_id: &str) -> Vec<WatchRecord> {
    let path = WatchLog::for_session(config_home, cwd, session_id)
        .path()
        .to_path_buf();
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter_map(|value| WatchRecord::from_value(&value))
        // Two filters, not one: a record with NO end reason is still live (its own process may even
        // be gone by now, but the file never saw it end), and one that ended itself was already
        // answered. Only the interrupted ones in between are this module's business.
        .filter(|record| record.end_reason.is_some())
        .filter(|record| !ended_by_itself(record))
        .collect()
}

/// Whether this record is a `Monitor` rather than a background shell.
fn is_monitor(record: &WatchRecord) -> bool {
    record.kind == KIND_MONITOR
}

/// The `Monitor`/`Bash` input that re-arms this watch, or `None` for a kind with no tool.
fn arm_input(record: &WatchRecord) -> Option<serde_json::Value> {
    if is_monitor(record) {
        let mut input = serde_json::json!({
            "command": record.command,
            "description": record.description,
        });
        if let Some(timeout) = record.timeout {
            input["timeoutSeconds"] = serde_json::json!(timeout);
        }
        // Re-arm under the same stated purpose: a second resume should see what the first one
        // already knew rather than a bare label.
        if let Some(purpose) = &record.purpose {
            input["purpose"] = serde_json::json!(purpose);
        }
        return Some(input);
    }
    if record.kind == KIND_BACKGROUND_SHELL {
        return Some(serde_json::json!({
            "command": record.command,
            "description": record.description,
            "run_in_background": true,
        }));
    }
    None
}

/// Where a watch's own log sits, for the kinds that have one.
///
/// The two tools put their output under different directories (`monitor/` and `jobs/`), both keyed
/// by the session id, so the tail is found from the id alone.
fn output_path(config_home: &Path, session_id: &str, record: &WatchRecord) -> PathBuf {
    let dir = if is_monitor(record) {
        "monitor"
    } else {
        "jobs"
    };
    config_home
        .join(dir)
        .join(session_id)
        .join(format!("{}.log", record.id))
}

/// The last few lines a watch logged before the run died, if its file is still there.
///
/// Capped twice (lines, then characters) because the point is "what was it saying", not the log.
fn output_tail(config_home: &Path, session_id: &str, record: &WatchRecord) -> Option<String> {
    let text = std::fs::read_to_string(output_path(config_home, session_id, record)).ok()?;
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }
    if lines.len() > TAIL_LINES {
        lines.drain(..lines.len() - TAIL_LINES);
    }
    let mut tail = lines.join("\n");
    if tail.chars().count() > TAIL_CHARS {
        tail = tail
            .chars()
            .skip(tail.chars().count() - TAIL_CHARS)
            .collect();
    }
    Some(tail)
}

/// One context block for the whole set: the model judges the set as a set ("the deploy this watch
/// was waiting for already happened") rather than one row at a time with no sight of the others.
#[must_use]
pub fn block(
    config_home: &Path,
    session_id: &str,
    watches: &[WatchRecord],
    restored: usize,
) -> String {
    let mut out = String::from(
        "This session was resumed. The watches below were armed by the run before it and were \
         interrupted when that run died. Judge each one: is it still relevant, and does it need to \
         be re-armed? ",
    );
    if restored > 0 {
        out.push_str(&format!(
            "The {restored} marked `read-only` have ALREADY been re-armed with their original \
             command, cwd and timeout, so do not arm them again — check their output instead. "
        ));
    }
    out.push_str(
        "Anything without `read-only` was left alone: re-running a build, deploy or push has side \
         effects, so say what you propose rather than assuming it. Tell the operator which you \
         dropped and why.\n",
    );
    for record in watches {
        out.push_str(&format!(
            "\n--- watch {} ({}) ---\n",
            record.id, record.kind
        ));
        out.push_str(&format!("command: {}\n", record.command));
        out.push_str(&format!("description: {}\n", record.description));
        out.push_str(&format!("cwd: {}\n", record.cwd));
        out.push_str(&format!("started_at: {}\n", record.started_at));
        match record.purpose.as_deref() {
            Some(purpose) => out.push_str(&format!("purpose: {purpose}\n")),
            None => out.push_str("purpose: (not given)\n"),
        }
        out.push_str(&format!("read_only: {}\n", record.read_only));
        match output_tail(config_home, session_id, record) {
            Some(tail) => out.push_str(&format!("last output (tail):\n{tail}\n")),
            None => out.push_str("last output (tail): (the log is gone)\n"),
        }
    }
    out
}

/// The block as the meta user turn the model reads it in.
///
/// `is_meta` so it never reads as the operator's own words: the transcript renders it as context
/// and `session_display_name` skips it when naming the session.
#[must_use]
pub fn message(block: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: block.to_string(),
        }],
        is_meta: true,
        origin: Origin::HarnessContinuation,
    }
}

/// What one restore did, for the notice and the vitals record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    /// How many interrupted watches the file offered.
    pub restorable: usize,
    /// How many of those code re-armed (the read-only ones whose tool answered).
    pub restored: usize,
    /// How many were left for the model and the operator to decide.
    pub dropped: usize,
}

impl Outcome {
    /// The one notice line, exactly the wording the issue asks for.
    #[must_use]
    pub fn notice(&self) -> String {
        format!(
            "restored {} watches, dropped {}",
            self.restored, self.dropped
        )
    }
}

/// Everything a restore needs from its driver: where the session is, and the two seams a re-arm
/// must go through so the watch it starts is an ordinary one.
pub struct Restore<'a> {
    /// The session's config home.
    pub config_home: &'a Path,
    /// The session's cwd, which is the record's own directory key.
    pub cwd: &'a Path,
    /// The session being resumed into.
    pub session_id: &'a str,
    /// The sink a re-armed `Monitor` reports through. `None` means this session has no watch
    /// surface, so monitors stay in the block for the model to propose.
    pub monitors: Option<Arc<dyn MonitorSink>>,
    /// The seam a re-armed background shell hands its lifecycle to, and the guard on running one
    /// at all: without it `Bash` refuses a background request rather than lying about it.
    pub jobs: Option<Arc<dyn BackgroundShells>>,
}

/// Read the interrupted watches, re-arm the read-only ones, mirror the set to the board, and hand
/// back the counts (and the block for the model).
///
/// Only call this on a resume of the session that wrote the file. A fresh session's record has no
/// `interrupted_by_exit` lines to find, so the cost of calling it wrongly is an empty set — but the
/// block would still say "this session was resumed", which is why the gate stays with the caller.
///
/// Silent on every failure: an arm that cannot be performed still leaves the watch in the block, so
/// the model can propose it rather than the watch vanishing between the file and the list.
#[allow(clippy::too_many_lines)]
#[must_use]
pub async fn restore(ctx: &Restore<'_>) -> (Outcome, Option<String>) {
    let watches = carried(ctx.config_home, ctx.cwd, ctx.session_id);
    if watches.is_empty() {
        return (Outcome::default(), None);
    }
    let mut restored = 0;
    for record in &watches {
        if !record.read_only {
            continue;
        }
        if let Some(input) = arm_input(record) {
            if rearm(ctx, record, input).await {
                restored += 1;
            }
        }
    }
    let outcome = Outcome {
        restorable: watches.len(),
        restored,
        dropped: watches.len().saturating_sub(restored),
    };
    // #330: a resumed session must start at the LIVE count. A re-arm whose command exits at once —
    // the `nohup … &` shape, whose launcher backgrounds a grandchild and returns — would otherwise
    // be armed and then counted for the rest of the session with nothing left to produce. The record
    // carries no process group of its own (it is written before the fork), so liveness is judged on
    // the groups the re-arms just created: every one that is already gone is swept here, before
    // anything reads the store.
    let _ = jack_tools::active_waits::sweep();
    let block = block(ctx.config_home, ctx.session_id, &watches, restored);
    mirror(ctx.config_home, ctx.session_id, &watches, restored);
    record_vitals(ctx.config_home, ctx.session_id, &outcome);
    (outcome, Some(block))
}

/// Call one tool to re-arm a watch. `false` when the seam is missing or the tool refused.
///
/// The tool's own `call` is used rather than a direct spawn so a re-armed watch is an ordinary
/// watch in every way that matters downstream: it lands in the same registry, writes its output
/// under the same directory, and wakes the same channel. The guard is built here from the
/// session's own sink and seam, which is what makes that true — a tool constructed with anything
/// else would arm the script but never let the session hear it again.
async fn rearm(ctx: &Restore<'_>, record: &WatchRecord, input: serde_json::Value) -> bool {
    let (tool, background): (Arc<dyn Tool>, Option<Arc<dyn BackgroundShells>>) =
        if is_monitor(record) {
            match &ctx.monitors {
                Some(sink) => (Arc::new(MonitorTool::new(Arc::clone(sink))), None),
                None => return false,
            }
        } else {
            match &ctx.jobs {
                Some(jobs) => (Arc::new(jack_tools::Bash::new()), Some(Arc::clone(jobs))),
                None => return false,
            }
        };
    // Restore in the watch's OWN directory when the record named one: the script was armed there
    // and a relative path in it only resolves there. The boundary is the same cwd, so a re-armed
    // command can reach exactly what its first run could.
    let cwd = if record.cwd.is_empty() {
        ctx.cwd.to_path_buf()
    } else {
        PathBuf::from(&record.cwd)
    };
    let tool_ctx = ToolContext {
        workspace_root: cwd.clone(),
        cwd,
        call_id: format!("restore-{}", record.id),
        allowed_roots: Vec::new(),
        output: None,
        background,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    };
    // An error or a denial is how a tool refuses (no monitor sink, no background seam, a permission
    // layer that would not pre-approve it). The watch stays in the block either way, so a refusal
    // is the model's cue to arm it itself rather than a lost watch.
    !matches!(
        tool.call(input, &tool_ctx).await,
        jack_tools::Outcome::Error { .. } | jack_tools::Outcome::Denied { .. }
    )
}

/// Mirror the set onto the local task board, one row per watch, and close the dropped ones.
///
/// The board is this box's `local-tasks.json`; there is no node in the path, so a "SAGE node down"
/// cannot take the mirror with it. Rows are keyed by the watch id, so a second resume finds the
/// first one's row instead of adding another. A row for a re-armed watch stays open (the work is
/// live again); a dropped one is closed `done` with the reason in the row's own text.
fn mirror(config_home: &Path, session_id: &str, watches: &[WatchRecord], restored: usize) {
    let store = jack_tasks::LocalTaskStore::new(config_home.to_path_buf());
    for (index, record) in watches.iter().enumerate() {
        let content = if index < restored {
            format!(
                "watch restored on resume ({} {}): {} — {}",
                record.kind, record.id, record.description, record.command
            )
        } else if record.read_only {
            format!(
                "watch restored on resume FAILED to re-arm ({} {}): {} — {}",
                record.kind, record.id, record.description, record.command
            )
        } else {
            format!(
                "watch dropped on resume, not re-run ({} {}): {} — {}",
                record.kind, record.id, record.description, record.command
            )
        };
        let key = format!("watch-restore:{}", record.id);
        let Ok(row) = store.create(&content, Some(session_id), Some(&key)) else {
            continue;
        };
        let Some(memory_id) = row.get("memory_id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if index >= restored {
            let _ = store.advance(memory_id, "done");
        }
    }
}

/// `<config-home>/watches-restore.json`, the last restore this box performed.
fn record_vitals(config_home: &Path, session_id: &str, outcome: &Outcome) {
    let value = serde_json::json!({
        "session": session_id,
        "restorable": outcome.restorable,
        "restored": outcome.restored,
        "dropped": outcome.dropped,
    });
    let path = vitals_path(config_home);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, value.to_string());
}

/// The counts from the last restore, or `None` when this box has not resumed anything.
///
/// Read by the `watches` vitals row. Values come from the file as written, so a hand-edited or
/// truncated record yields `None` rather than a wrong number.
#[must_use]
pub fn last_restore(config_home: &Path) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(vitals_path(config_home)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let number = |key: &str| value.get(key).and_then(serde_json::Value::as_u64);
    Some((number("restorable")?, number("restored")?))
}

/// Whether a written line is a watch this build can name, used by the reader's own selection.
///
/// Exposed for the test that pins the `exited` filter: a line that ended itself is a valid record
/// and must still not be offered.
#[must_use]
pub fn ended_by_itself(record: &WatchRecord) -> bool {
    record.end_reason == Some(EXITED)
}

#[cfg(test)]
mod tests {
    // The tests set `JACK_CONFIG_DIR` and then await the restore, so the guard is held across an
    // await on purpose: dropping it early would let a parallel case repoint the env under a live
    // call. An async mutex would not help — the shared state is the PROCESS env, not a value.
    #![allow(clippy::await_holding_lock)]

    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use jack_tools::watches_record::INTERRUPTED_BY_EXIT;
    use jack_tools::{MonitorEvent, MonitorJob, MonitorSink};

    use super::*;

    /// Serialises the env-var writes (`JACK_CONFIG_DIR`) these tests share.
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        static GUARD: Mutex<()> = Mutex::new(());
        GUARD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A fresh config home under the test temp dir, unique per test name, with the work directory
    /// the records are keyed and armed from.
    ///
    /// The work directory has to EXIST: a re-arm goes through the real `Monitor`/`Bash` tools, which
    /// set it as the child's `current_dir`, and a spawn into a missing directory is an error the
    /// tool reports as a refusal. A literal `/work/proj` would make every re-arm look refused here.
    fn site(label: &str) -> (PathBuf, PathBuf) {
        let home = std::env::temp_dir().join(format!("jack-watch-restore-{label}"));
        let _ = std::fs::remove_dir_all(&home);
        let cwd = home.join("proj");
        std::fs::create_dir_all(&cwd).expect("temp work dir");
        (home, cwd)
    }

    /// The sink a `Monitor` needs: it records what was armed, so a test can assert the command and
    /// timeout a re-arm used.
    #[derive(Default)]
    struct Armed(Mutex<Vec<MonitorJob>>);

    impl MonitorSink for Armed {
        fn output_dir(&self) -> PathBuf {
            std::env::temp_dir().join("jack-watch-restore-out")
        }

        fn started(&self, job: MonitorJob) {
            self.0.lock().unwrap().push(job);
        }

        fn event(&self, _event: MonitorEvent) {}
    }

    /// A background seam that records the shells it is handed, for the `Bash` re-arm.
    #[derive(Default)]
    struct Shells(Mutex<Vec<String>>);

    impl BackgroundShells for Shells {
        fn output_dir(&self) -> PathBuf {
            std::env::temp_dir().join("jack-watch-restore-jobs")
        }

        fn started(&self, job: &jack_tools::ShellJob) {
            self.0.lock().unwrap().push(job.command.clone());
        }

        fn finished(&self, _completion: jack_tools::ShellCompletion) {}
    }

    /// The armed monitors a test can read back.
    type Recorded = Arc<Armed>;

    /// The two seams a restore arms through, for `session` under `home`. The sink is what a
    /// `Monitor` re-arm lands in and doubles as the record a test asserts against; no tool set is
    /// involved, because removing that coupling is the point of the seam.
    fn seams<'a>(home: &'a Path, cwd: &'a Path, session: &'a str, armed: &Recorded) -> Restore<'a> {
        Restore {
            config_home: home,
            cwd,
            session_id: session,
            monitors: Some(Arc::clone(armed) as Arc<dyn MonitorSink>),
            jobs: Some(Arc::new(Shells::default()) as Arc<dyn BackgroundShells>),
        }
    }

    /// One fixture line, exactly the pinned schema, armed from `cwd`.
    fn line(
        cwd: &Path,
        id: &str,
        kind: &str,
        read_only: bool,
        end_reason: &str,
        command: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "kind": kind,
            "command": command,
            "description": format!("label for {id}"),
            "cwd": cwd.to_string_lossy(),
            "started_at": "2026-12-01T10:00:00.000Z",
            "timeout": 600,
            "purpose": format!("waiting on {id}"),
            "read_only": read_only,
            "ended_at": "2026-12-01T11:00:00.000Z",
            "end_reason": end_reason,
        })
    }

    /// Write a fixture holding `rows`, at the path the reader computes for `session`.
    fn fixture(home: &Path, cwd: &Path, session: &str, rows: &[serde_json::Value]) {
        let path = WatchLog::for_session(home, cwd, session)
            .path()
            .to_path_buf();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = rows.iter().map(|row| format!("{row}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    /// The issue's own first case: an interrupted read-only monitor is listed, re-armed with the
    /// same command/cwd/timeout, and counted `restored 1, dropped 0`.
    #[tokio::test]
    async fn an_interrupted_read_only_monitor_is_listed_and_re_armed() {
        let _guard = env_guard();
        let (home, cwd) = site("read-only-monitor");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-1",
            &[line(
                &cwd,
                "w1",
                KIND_MONITOR,
                true,
                INTERRUPTED_BY_EXIT,
                "gh pr checks 42 --watch",
            )],
        );
        let armed = Arc::new(Armed::default());
        let (outcome, block) = restore(&seams(&home, &cwd, "sid-1", &armed)).await;
        assert_eq!(outcome.restorable, 1);
        assert_eq!(outcome.restored, 1);
        assert_eq!(outcome.dropped, 0);
        assert_eq!(outcome.notice(), "restored 1 watches, dropped 0");
        // The re-arm went through `Monitor` with the RECORDED command and timeout.
        let jobs = armed.0.lock().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].command, "gh pr checks 42 --watch");
        assert_eq!(jobs[0].timeout_secs, 600);
        assert_eq!(jobs[0].description, "label for w1");
        let block = block.expect("a block for a pending set");
        assert!(block.contains("gh pr checks 42 --watch"));
        assert!(block.contains("purpose: waiting on w1"));
        assert!(block.contains(&cwd.to_string_lossy().into_owned()));
    }

    /// A non-read-only shell is listed but never re-run.
    #[tokio::test]
    async fn an_interrupted_writable_shell_is_listed_but_not_rerun() {
        let _guard = env_guard();
        let (home, cwd) = site("writable-shell");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-2",
            &[line(
                &cwd,
                "w2",
                KIND_BACKGROUND_SHELL,
                false,
                INTERRUPTED_BY_EXIT,
                "cargo build --release",
            )],
        );
        let armed = Arc::new(Armed::default());
        let shells = Arc::new(Shells::default());
        let (outcome, block) = restore(&Restore {
            jobs: Some(Arc::clone(&shells) as Arc<dyn BackgroundShells>),
            ..seams(&home, &cwd, "sid-2", &armed)
        })
        .await;
        assert_eq!(outcome.restorable, 1);
        assert_eq!(outcome.restored, 0);
        assert_eq!(outcome.dropped, 1);
        assert!(shells.0.lock().unwrap().is_empty());
        let block = block.expect("a block for a pending set");
        assert!(block.contains("cargo build --release"));
        assert!(block.contains("read_only: false"));
    }

    /// A watch that ended on its own was already answered, so it is never offered.
    #[tokio::test]
    async fn a_watch_that_exited_is_not_offered() {
        let _guard = env_guard();
        let (home, cwd) = site("exited");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-3",
            &[line(
                &cwd,
                "w3",
                KIND_MONITOR,
                true,
                EXITED,
                "tail -f app.log",
            )],
        );
        let armed = Arc::new(Armed::default());
        let (outcome, block) = restore(&seams(&home, &cwd, "sid-3", &armed)).await;
        assert_eq!(outcome, Outcome::default());
        assert!(block.is_none());
        assert!(armed.0.lock().unwrap().is_empty());
    }

    /// A fresh session in the same config home and cwd, opened on another id, sees nothing — and
    /// the SAME id still does, which proves the gate is the id and not an empty home.
    #[tokio::test]
    async fn a_fresh_session_inherits_nothing() {
        let _guard = env_guard();
        let (home, cwd) = site("fresh");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-old",
            &[line(
                &cwd,
                "w4",
                KIND_MONITOR,
                true,
                INTERRUPTED_BY_EXIT,
                "gh pr checks 7 --watch",
            )],
        );
        let armed = Arc::new(Armed::default());
        let (fresh, block) = restore(&seams(&home, &cwd, "sid-fresh", &armed)).await;
        assert_eq!(fresh, Outcome::default());
        assert!(block.is_none());

        let (same, _) = restore(&seams(&home, &cwd, "sid-old", &armed)).await;
        assert_eq!(same.restorable, 1);
    }

    /// A board that cannot be written is not a failed restore: the block and the re-arm still land,
    /// and the dropped row is still counted.
    #[tokio::test]
    async fn a_dead_board_does_not_stop_the_restore() {
        let _guard = env_guard();
        let (home, cwd) = site("dead-board");
        // `tasks/local-tasks.json` as a DIRECTORY: the store cannot read or write its own file.
        std::fs::create_dir_all(home.join("tasks").join("local-tasks.json")).unwrap();
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-5",
            &[
                line(
                    &cwd,
                    "w5",
                    KIND_MONITOR,
                    true,
                    INTERRUPTED_BY_EXIT,
                    "gh pr checks 9 --watch",
                ),
                line(
                    &cwd,
                    "w6",
                    KIND_BACKGROUND_SHELL,
                    false,
                    INTERRUPTED_BY_EXIT,
                    "git push",
                ),
            ],
        );
        let armed = Arc::new(Armed::default());
        let (outcome, block) = restore(&seams(&home, &cwd, "sid-5", &armed)).await;
        assert_eq!(outcome.restorable, 2);
        assert_eq!(outcome.restored, 1);
        assert_eq!(outcome.dropped, 1);
        assert_eq!(armed.0.lock().unwrap().len(), 1);
        assert!(block
            .expect("block survives a dead board")
            .contains("git push"));
    }

    /// The vitals file round-trips what the restore counted, so the row cannot report a number the
    /// restore did not produce.
    #[tokio::test]
    async fn the_vitals_record_matches_the_restore() {
        let _guard = env_guard();
        let (home, cwd) = site("vitals");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        fixture(
            &home,
            &cwd,
            "sid-6",
            &[line(
                &cwd,
                "w7",
                KIND_BACKGROUND_SHELL,
                false,
                INTERRUPTED_BY_EXIT,
                "cargo test",
            )],
        );
        let armed = Arc::new(Armed::default());
        let _ = restore(&seams(&home, &cwd, "sid-6", &armed)).await;
        assert_eq!(last_restore(&home), Some((1, 0)));
        assert!(!ended_by_itself(&WatchRecord::new(
            "x",
            KIND_MONITOR,
            "true",
            "d",
            &cwd,
            None,
            None
        )));
    }
}
